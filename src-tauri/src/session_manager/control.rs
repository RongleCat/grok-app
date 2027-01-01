//! Policy, model, disconnect, recycle, permission resolution.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};

use crate::acp_client::{AcpClient, AskUserOutcome, PermissionOutcome};
#[cfg(test)]
use crate::permission::PermissionPolicy;
use crate::process_limits::{normalize_idle_minutes, normalize_max_concurrent};
use crate::session_fsm::SessionState;
use crate::store::{self};

use super::*;

fn catalog_advertises_context_window(tokens: u64) -> bool {
    crate::models_catalog::list_available_models()
        .models
        .iter()
        .any(|model| crate::models_catalog::model_supports_context_window(model, tokens))
}

pub(super) struct DetachedRespawn {
    reason: String,
    live: bool,
    process_id: String,
    acp: Arc<AcpClient>,
}

impl SessionManager {
    /// Soft-drop live agent so next send re-spawns with new spawn flags / config.
    /// Keeps `agent_session_id` so reconnect can `session/load`; if load fails,
    /// journal bootstrap still fills the gap.
    ///
    /// **Never** kills a mid-turn live session (open tools / streaming). Callers
    /// that mutate MCP/prefs while busy should wait until Ready.
    /// Background busy sessions are left untouched.
    pub async fn soft_respawn(&self, app: &AppHandle) {
        self.soft_respawn_with_reason(app, "settings").await;
    }

    /// Clear the stored agent session id and drop any idle ACP for `session_id`.
    ///
    /// Process-level spawn flags (`--rules`, `--system-prompt-override`,
    /// folder trust / AGENTS.md) only apply on a fresh `session/new`. Keeping
    /// `agent_session_id` would resume via `session/load` and ignore the new
    /// flags — same class as effort/model changes.
    pub async fn invalidate_spawn_flags_for_session(
        &self,
        app: &AppHandle,
        session_id: &str,
        reason: &str,
    ) {
        self.invalidate_spawn_flags_inner(Some(app), session_id, reason)
            .await;
    }

    /// Clear one session's CLI resume id and drop only that session's process.
    ///
    /// `app` emits when the live slot actually respawns. Unit tests pass
    /// `None` (no `AppHandle`); the detach still runs, it just skips the event.
    async fn invalidate_spawn_flags_inner(
        &self,
        app: Option<&AppHandle>,
        session_id: &str,
        reason: &str,
    ) {
        let _ = store::clear_session_agent_session_id(session_id);
        // Keep in-memory meta aligned so a mid-turn no-op connect cannot
        // resume the pre-change agent id after the turn ends.
        {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                if s.app_session_id == session_id {
                    s.meta.agent_session_id = None;
                    s.needs_history_bootstrap = true;
                }
            }
        }
        if let Some(bg) = self.background.lock().get_mut(session_id) {
            bg.meta.agent_session_id = None;
            bg.needs_history_bootstrap = true;
        }
        if self.is_live_session(session_id) {
            // soft_respawn already defers when the live turn is busy.
            if self.detach_live_for_soft_respawn(reason).await {
                if let Some(app) = app {
                    let _ = app.emit(
                        "session://agent_soft_respawn",
                        serde_json::json!({ "reason": reason }),
                    );
                    Self::emit_state(app, &self.snapshot());
                }
            }
            return;
        }
        // Background mid-turn: queue like effort/policy changes. Dropping now
        // kills an in-flight answer and removes the map entry before
        // ProcessExited can finish journal / cancel bookkeeping (#1177 follow-up).
        let bg_busy = self
            .with_session_mut(session_id, |s| Self::live_session_is_busy(s))
            .unwrap_or(false);
        if bg_busy {
            self.pending_soft_respawn
                .lock()
                .insert(session_id.to_string(), reason.to_string());
            tracing::info!(
                session = %session_id,
                reason = %reason,
                "spawn-flag invalidate deferred: background session mid-turn"
            );
            return;
        }
        self.drop_idle_agent_for_session(session_id, reason).await;
    }

    /// Drop background / parked ACP so the next connect cold-spawns.
    pub async fn drop_idle_agent_for_session(&self, session_id: &str, reason: &str) {
        let background = self.background.lock().remove(session_id);
        if let Some(mut s) = background {
            let process_id = s.process_id.clone();
            if let Some(acp) = s.acp.take() {
                if self.has_other_process_tenant(&process_id, session_id) {
                    tracing::info!(
                        session = %session_id,
                        process = %process_id,
                        reason = %reason,
                        "invalidate spawn flags detached shared background ACP"
                    );
                } else {
                    Self::kill_acp_bounded(&acp).await;
                    tracing::info!(
                        session = %session_id,
                        reason = %reason,
                        "dropped background agent after spawn-flag invalidate"
                    );
                }
            }
            return;
        }
        let parked = self.parked.lock().remove(session_id);
        if let Some(p) = parked {
            if !self.has_other_process_tenant(&p.process_id, session_id) {
                Self::kill_acp_bounded(&p.acp).await;
                tracing::info!(
                    session = %session_id,
                    reason = %reason,
                    "dropped parked agent after spawn-flag invalidate"
                );
            }
        }
    }

    /// Runtime switches are copied once, at spawn, including on ownerless
    /// prewarms. Wait for a connect to finish publishing before invalidating
    /// the old bindings. Do not clear session IDs, approvals or turn state.
    pub(crate) async fn refresh_runtime_preferences(&self, app: &AppHandle) {
        let (prewarm, sessions) = {
            let _connect = self.connect_lock.lock().await;
            self.mark_runtime_preferences_changed()
        };
        // Sends and connects check the pending flag before reusing a binding.
        // A running parent or a detached child keeps it until safe to reload.
        let refresh = futures_util::future::join_all(
            sessions
                .iter()
                .map(|id| self.flush_pending_soft_respawn(app, id)),
        );
        // Teardown has a per-process timeout. A pool of idle agents must not
        // make a single settings save wait for those timeouts in sequence.
        tokio::join!(refresh, async {
            if let Some(acp) = prewarm {
                Self::kill_acp_bounded(&acp).await;
            }
        });
    }

    fn mark_runtime_preferences_changed(&self) -> (Option<Arc<AcpClient>>, Vec<String>) {
        let prewarm = self.retire_prewarm();
        let _handoff = self.focus_handoff.write();
        let mut ids = Vec::new();
        if let Some(s) = self.inner.lock().as_ref().filter(|s| s.acp.is_some()) {
            ids.push(s.app_session_id.clone());
        }
        for s in self.background.lock().values().filter(|s| s.acp.is_some()) {
            ids.push(s.app_session_id.clone());
        }
        ids.extend(self.parked.lock().keys().cloned());
        let mut pending = self.pending_soft_respawn.lock();
        for id in &ids {
            pending
                .entry(id.clone())
                .or_insert_with(|| "settings_spawn".into());
        }
        (prewarm, ids)
    }

    fn retire_prewarm(&self) -> Option<Arc<AcpClient>> {
        let mut slot = self.prewarm.lock();
        self.invalidate_prewarm_epoch();
        match std::mem::replace(&mut *slot, PrewarmState::None) {
            PrewarmState::Ready(p) => Some(p.acp),
            PrewarmState::Spawning { .. } | PrewarmState::None => None,
        }
    }

    /// Soft-respawn and tell the UI why the agent process was reloaded.
    pub async fn soft_respawn_with_reason(&self, app: &AppHandle, reason: &str) {
        if self.detach_live_for_soft_respawn(reason).await {
            let _ = app.emit(
                "session://agent_soft_respawn",
                serde_json::json!({ "reason": reason }),
            );
            Self::emit_state(app, &self.snapshot());
        }
    }

    /// Drop the live ACP so the next connect cold-spawns.
    ///
    /// Returns true when a process was detached and the UI should reload.
    /// Mid-turn and already-empty slots return false (no emit).
    async fn detach_live_for_soft_respawn(&self, reason: &str) -> bool {
        let (acp, sid, process_id, deferred) = {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                if s.acp.is_none() {
                    (None, Some(s.app_session_id.clone()), String::new(), false)
                } else if Self::live_session_is_busy(s)
                    || s.acp.as_ref().is_some_and(|c| c.has_active_subagents())
                {
                    tracing::warn!(
                        "soft_respawn deferred: live session mid-turn sid={} state={:?} reason={}",
                        s.app_session_id,
                        s.fsm.state(),
                        reason
                    );
                    (None, Some(s.app_session_id.clone()), String::new(), true)
                } else {
                    let sid = s.app_session_id.clone();
                    let process_id = s.process_id.clone();
                    let acp = s.acp.take();
                    // Prefer resume on next connect; bootstrap only if load fails.
                    s.needs_history_bootstrap = false;
                    s.fsm.soft_disconnect();
                    // New process gets a new id on next connect.
                    s.process_id = String::new();
                    (acp, Some(sid), process_id, false)
                }
            } else {
                (None, None, String::new(), false)
            }
        };
        if let Some(sid) = sid.as_deref() {
            if deferred {
                self.pending_soft_respawn
                    .lock()
                    .insert(sid.to_string(), reason.to_string());
                return false;
            }
            if acp.is_none() {
                self.pending_soft_respawn.lock().remove(sid);
                return false;
            }
        }
        if let Some(acp) = acp {
            let kill_allowed = sid
                .as_deref()
                .is_none_or(|session_id| !self.has_other_process_tenant(&process_id, session_id));
            if kill_allowed {
                Self::kill_acp_bounded(&acp).await;
            } else {
                tracing::info!(
                    reason = %reason,
                    "soft-respawn detached shared ACP without killing co-tenant"
                );
            }
            if let Some(sid) = sid {
                self.pending_soft_respawn.lock().remove(&sid);
            }
            return true;
        }
        false
    }

    /// Locate and detach exactly the requested chat, even if the user
    /// changed focus as its prompt finished. An idle parent can still have
    /// a child requesting permission. Leave its reload pending until safe.
    pub(super) fn take_pending_respawn(&self, id: &str) -> Option<DetachedRespawn> {
        let _handoff = self.focus_handoff.write();
        let reason = self.pending_soft_respawn.lock().get(id).cloned()?;
        let busy = |s: &LiveSession| {
            Self::live_session_is_busy(s)
                || s.acp.as_ref().is_some_and(|c| c.has_active_subagents())
        };
        {
            let mut live = self.inner.lock();
            if let Some(s) = live.as_mut().filter(|s| s.app_session_id == id) {
                if busy(s) {
                    return None;
                }
                self.pending_soft_respawn.lock().remove(id);
                let acp = s.acp.take()?;
                s.needs_history_bootstrap = false;
                s.fsm.soft_disconnect();
                return Some(DetachedRespawn {
                    reason,
                    live: true,
                    process_id: std::mem::take(&mut s.process_id),
                    acp,
                });
            }
        }
        {
            let mut background = self.background.lock();
            if background.get(id).is_some_and(busy) {
                return None;
            }
            if let Some(s) = background.remove(id) {
                self.pending_soft_respawn.lock().remove(id);
                return Some(DetachedRespawn {
                    reason,
                    live: false,
                    process_id: s.process_id,
                    acp: s.acp?,
                });
            }
        }
        let mut parked = self.parked.lock();
        if parked.get(id).is_some_and(|p| p.acp.has_active_subagents()) {
            return None;
        }
        self.pending_soft_respawn.lock().remove(id);
        let p = parked.remove(id)?;
        Some(DetachedRespawn {
            reason,
            live: false,
            process_id: p.process_id,
            acp: p.acp,
        })
    }

    pub async fn flush_pending_soft_respawn(&self, app: &AppHandle, session_id: &str) {
        let Some(detached) = self.take_pending_respawn(session_id) else {
            return;
        };
        if !self.has_other_process_tenant(&detached.process_id, session_id) {
            Self::kill_acp_bounded(&detached.acp).await;
        }
        if detached.live {
            let _ = app.emit(
                "session://agent_soft_respawn",
                serde_json::json!({ "reason": detached.reason }),
            );
            Self::emit_state(app, &self.snapshot());
        }
    }

    /// Counts of tracked live shell / background / parked entries (alive or not).
    /// Used by diagnostics and unit tests — not the same as `active_process_count`.
    #[allow(dead_code)]
    pub fn tracked_agent_map_counts(&self) -> (usize, usize, usize) {
        let live = self.inner.lock().is_some() as usize;
        let background = self.background.lock().len();
        let parked = self.parked.lock().len();
        (live, background, parked)
    }

    /// Observable process-budget occupancy for Settings / Reliability UI.
    ///
    /// Counts only **living** ACP children (same accounting as spawn capacity).
    /// Session ids only — never secrets, titles, or paths.
    pub fn process_budget_snapshot(&self) -> crate::process_limits::ProcessBudgetSnapshot {
        let settings = store::load_settings();
        let max = normalize_max_concurrent(settings.max_concurrent_agents);
        let idle = normalize_idle_minutes(settings.agent_idle_minutes);
        // Diagnostics must use the same process-level accounting as capacity;
        // a warm-reused ACP can appear in more than one session map entry.
        let mut seen_processes: HashSet<String> = HashSet::new();
        let mut claim_process = |process_id: &str| {
            if process_id.trim().is_empty() {
                // Unknown ids are transitional; count them conservatively.
                true
            } else {
                seen_processes.insert(process_id.to_string())
            }
        };

        let mut live_ids: Vec<String> = Vec::new();
        let live = {
            let guard = self.inner.lock();
            match guard.as_ref() {
                Some(s) if s.acp.as_ref().is_some_and(|c| c.is_alive()) => {
                    live_ids.push(s.app_session_id.clone());
                    claim_process(&s.process_id) as u32
                }
                _ => 0u32,
            }
        };

        let mut background_ids: Vec<String> = Vec::new();
        let background = {
            let bg = self.background.lock();
            for (id, s) in bg.iter() {
                if s.acp.as_ref().is_some_and(|c| c.is_alive()) {
                    background_ids.push(id.clone());
                }
            }
            bg.iter()
                .filter(|(_, s)| {
                    s.acp.as_ref().is_some_and(|c| c.is_alive()) && claim_process(&s.process_id)
                })
                .count() as u32
        };

        let mut parked_ids: Vec<String> = Vec::new();
        let parked = {
            let p = self.parked.lock();
            for (id, agent) in p.iter() {
                if agent.acp.is_alive() {
                    parked_ids.push(id.clone());
                }
            }
            p.iter()
                .filter(|(_, agent)| agent.acp.is_alive() && claim_process(&agent.process_id))
                .count() as u32
        };

        crate::process_limits::ProcessBudgetSnapshot::from_counts(
            live,
            background,
            parked,
            max,
            idle,
            live_ids,
            background_ids,
            parked_ids,
        )
    }

    /// Drop every warm agent process (live + background + parked + prewarm).
    ///
    /// Used when `session_data_mode` flips independent↔shared so no process keeps
    /// the previous `GROK_HOME`, when provider route changes, and after
    /// login/logout/account switch so no process keeps stale OIDC / api_key.
    /// App session meta + journals stay; live shell is soft-disconnected and its
    /// `agent_session_id` is cleared when the data root changes (reconnect should
    /// `session/new` + bootstrap). Emits `session://agents_recycled` for UI toasts.
    pub async fn recycle_all_agents(&self, app: &AppHandle, reason: &str) {
        // Collect pending permission/plan/ask gates *before* draining so the
        // UI can drop stale bars that would write to a dead stdin (#524).
        let invalidated = self.collect_pending_gate_invalidations();
        // Mid-turn hard kill (CLI upgrade, auth, provider route, …) must leave a
        // durable end-of-turn chip so the user sees *why* the turn stopped —
        // same row after reload as during the live hard end.
        self.journal_hard_end_for_busy_agents(app, reason);
        let drained = self.drain_all_agent_slots();
        let total = drained.acps.len();
        for acp in drained.acps {
            Self::kill_acp_bounded(&acp).await;
        }
        tracing::info!(
            "recycle_all_agents reason={reason} killed={total} (live_shell={} bg={} parked={} prewarm={}) pending_invalidated={}",
            drained.had_live_shell as u8,
            drained.background_count,
            drained.parked_count,
            drained.prewarm_count,
            invalidated.len()
        );
        if !invalidated.is_empty() {
            for row in &invalidated {
                if let Some(sid) = row.get("sessionId").and_then(|v| v.as_str()) {
                    crate::plan_chrome::mark_gate_stale(sid);
                }
            }
            let _ = app.emit(
                "session://permissions_invalidated",
                serde_json::json!({
                    "reason": reason,
                    "sessions": invalidated,
                }),
            );
        }
        let _ = app.emit(
            "session://agents_recycled",
            serde_json::json!({
                "reason": reason,
                "killed": total,
                "background": drained.background_count,
                "parked": drained.parked_count,
                "prewarm": drained.prewarm_count,
            }),
        );
        Self::emit_state(app, &self.snapshot());
    }

    /// Snapshot app session ids that still hold a pending human gate so the
    /// frontend can clear stale permission / plan / ask_user UI after kill.
    pub(super) fn collect_pending_gate_invalidations(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        let push = |out: &mut Vec<serde_json::Value>, s: &LiveSession| {
            if let Some(row) = Self::pending_gate_invalidation_row(s) {
                out.push(row);
            }
        };
        if let Some(s) = self.inner.lock().as_ref() {
            push(&mut out, s);
        }
        for s in self.background.lock().values() {
            push(&mut out, s);
        }
        out
    }

    /// One session's pending human-gate snapshot (permission / plan / ask_user).
    pub(super) fn pending_gate_invalidation_row(s: &LiveSession) -> Option<serde_json::Value> {
        if s.pending_permission_rpc_id.is_none()
            && s.pending_plan_rpc_id.is_none()
            && s.pending_ask_user_rpc_id.is_none()
        {
            return None;
        }
        Some(serde_json::json!({
            "sessionId": s.app_session_id,
            "permissionRpcId": s.pending_permission_rpc_id,
            "planRpcId": s.pending_plan_rpc_id,
            "askUserRpcId": s.pending_ask_user_rpc_id,
        }))
    }

    /// Clear pending human gates on a session and return the invalidation row
    /// (if any) so UI can drop Approve / plan review / ask_user chrome.
    pub(super) fn take_pending_gate_invalidation(s: &mut LiveSession) -> Option<serde_json::Value> {
        let row = Self::pending_gate_invalidation_row(s)?;
        s.pending_permission_rpc_id = None;
        s.pending_permission_options = None;
        s.pending_permission_tool_name = None;
        s.pending_permission_ui = None;
        s.pending_plan_rpc_id = None;
        s.pending_ask_user_rpc_id = None;
        Some(row)
    }

    /// Emit `session://permissions_invalidated` for one or more sessions.
    pub(super) fn emit_gates_invalidated(
        app: &AppHandle,
        reason: &str,
        sessions: Vec<serde_json::Value>,
    ) {
        if sessions.is_empty() {
            return;
        }
        let _ = app.emit(
            "session://permissions_invalidated",
            serde_json::json!({
                "reason": reason,
                "sessions": sessions,
            }),
        );
    }

    /// Take live ACP + all background/parked/prewarm agents out of maps (no kill).
    /// Live shell stays (soft-disconnected, agent_session_id cleared when present).
    /// Background/parked/prewarm maps are emptied.
    ///
    /// **Must** include prewarm: login/route changes that only killed live/parked
    /// still left a Ready prewarm (spawned with stale/missing auth) for the next
    /// connect to consume → intermittent 401 after re-login (CharlieLam 2026-08-05).
    pub(super) fn drain_all_agent_slots(&self) -> DrainedAgents {
        let mut acps: Vec<Arc<AcpClient>> = Vec::new();
        let mut had_live_shell = false;

        // Live
        {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                had_live_shell = true;
                if let Some(h) = s.mock_stream.take() {
                    h.request_stop();
                }
                // Persist any in-flight assistant text before we drop the process.
                Self::maybe_flush_stream_journal(s, true, false);
                s.stream_buf.clear();
                s.stream_thought.clear();
                s.stream_last_was_assistant = false;
                s.stream_attachments.clear();
                s.journal_throttle.reset();
                s.streaming_message_id = None;
                s.active_turn_id = None;
                s.stream_message_id_locked = false;
                s.reset_turn_tools();
                s.deferred_prompt_complete = None;
                s.tools_this_turn = 0;
                s.pending_plan_rpc_id = None;
                s.pending_ask_user_rpc_id = None;
                s.pending_permission_rpc_id = None;
                s.pending_permission_options = None;
                s.pending_permission_tool_name = None;
                s.pending_permission_ui = None;
                Self::clear_provider_retry_memory(s);
                // Leave AwaitingPermission / Streaming so UI busy clears after recycle.
                if matches!(
                    s.fsm.state(),
                    SessionState::AwaitingPermission | SessionState::Streaming
                ) {
                    let _ = s.fsm.end_stream();
                }
                s.prompt_in_flight = false;
                if let Some(acp) = s.acp.take() {
                    acps.push(acp);
                }
                s.fsm.soft_disconnect();
                s.process_id = String::new();
                // Old agent session lives under previous GROK_HOME — do not resume.
                if s.meta.agent_session_id.take().is_some() {
                    let _ = store::update_session_meta(&s.meta);
                }
                // Connect will set bootstrap from journal when session/new runs.
                s.needs_history_bootstrap = false;
            }
        }

        // Background busy streams
        let background: HashMap<String, LiveSession> = {
            let mut bg = self.background.lock();
            std::mem::take(&mut *bg)
        };
        let background_count = background.len();
        for (_, mut s) in background {
            if let Some(h) = s.mock_stream.take() {
                h.request_stop();
            }
            Self::maybe_flush_stream_journal(&mut s, true, false);
            s.pending_permission_rpc_id = None;
            s.pending_permission_options = None;
            s.pending_permission_tool_name = None;
            s.pending_permission_ui = None;
            s.pending_plan_rpc_id = None;
            s.pending_ask_user_rpc_id = None;
            s.prompt_in_flight = false;
            if let Some(acp) = s.acp.take() {
                acps.push(acp);
            }
        }

        // Parked warm agents
        let parked: HashMap<String, ParkedAgent> = {
            let mut p = self.parked.lock();
            std::mem::take(&mut *p)
        };
        let parked_count = parked.len();
        for (_, p) in parked {
            acps.push(p.acp);
        }

        // New-chat prewarm (spawn+init+auth, no session). Connect prefers this
        // slot — leaving it alive after auth rebind reuses stale credentials.
        let prewarm_count = if let Some(acp) = self.retire_prewarm() {
            acps.push(acp);
            1
        } else {
            0
        };

        DrainedAgents {
            acps,
            had_live_shell,
            background_count,
            parked_count,
            prewarm_count,
        }
    }

    /// Keep the in-memory row aligned with a provider just written to disk.
    ///
    /// Later `update_session_meta` calls replace the whole row. A snapshot taken
    /// at connect time would otherwise erase `provider_id`.
    pub fn remember_session_provider(&self, session_id: &str, provider_id: &str) {
        let provider_id = provider_id.trim();
        if session_id.is_empty() || provider_id.is_empty() {
            return;
        }
        let owned = provider_id.to_string();
        {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                if s.app_session_id == session_id {
                    s.meta.provider_id = Some(owned.clone());
                }
            }
        }
        if let Some(s) = self.background.lock().get_mut(session_id) {
            s.meta.provider_id = Some(owned);
        }
    }

    /// Apply model id on the live ACP session (best-effort session/set_model).
    ///
    /// `session_id` is the chat the change belongs to. Only that chat gets
    /// retuned when it owns the live slot — a draft, parked, or background
    /// chat owns no agent here, and applying its model to the live slot used
    /// to retune an unrelated conversation (same class as the effort scoping
    /// fix). Other chats pick the model up from their saved prefs at connect.
    pub async fn set_model(
        &self,
        model_id: String,
        session_id: Option<&str>,
    ) -> Result<(), String> {
        let model_id = model_id.trim().to_string();
        if model_id.is_empty() {
            return Err("model id empty".into());
        }
        // Store composer preference; agent receives channel-resolved id.
        // Disk is the source of truth. The live meta snapshot can predate
        // `save_provider_on_session`, and replacing the row would wipe it.
        let stored_provider = session_id.and_then(|id| {
            crate::store::load_sessions_index()
                .into_iter()
                .find(|s| s.id == id)
                .and_then(|s| s.provider_id)
        });
        let provider = stored_provider
            .clone()
            .unwrap_or_else(|| crate::providers::session_route_provider_id(None));
        let agent_model = crate::providers::session_set_model_id_for(&provider, &model_id);
        let (acp, sid) = {
            let mut guard = self.inner.lock();
            match guard.as_mut() {
                Some(s) if session_id.is_some_and(|id| id == s.app_session_id) => {
                    s.model_id = Some(model_id.clone());
                    s.meta.model_id = Some(model_id.clone());
                    if let Some(pid) = stored_provider.clone() {
                        s.meta.provider_id = Some(pid);
                    }
                    let _ = store::update_session_meta(&s.meta);
                    (s.acp.clone(), s.meta.agent_session_id.clone())
                }
                _ => (None, None),
            }
        };
        // Target the live session explicitly (shared process safety).
        if let (Some(acp), Some(sid)) = (acp, sid) {
            acp.set_model_for(&sid, &agent_model).await?;
        }
        Ok(())
    }

    /// Set the live session's context window without changing the stored model.
    ///
    /// Wire shape matches Grok Build: `session/set_model` with
    /// `_meta.contextWindow` only, so reasoning effort is preserved. The size
    /// must be the model's catalog default or one of its advertised windows.
    /// A chat that does not own the live slot is not retuned.
    pub async fn set_context_window(
        &self,
        tokens: u64,
        session_id: Option<&str>,
    ) -> Result<(), String> {
        if tokens == 0 {
            return Err("context window must be positive".into());
        }
        let Some(app_session_id) = session_id.map(str::trim).filter(|id| !id.is_empty()) else {
            // New-chat composer: the CLI already has a process, but this app
            // has not called session/new. Remember the size and send it with
            // the first set_model. Grok Build can switch immediately because
            // its TUI creates that session at startup.
            if !catalog_advertises_context_window(tokens) {
                return Err(format!(
                    "context window {tokens} is not one of the advertised sizes"
                ));
            }
            *self.pending_context_window.lock() = Some(tokens);
            return Ok(());
        };
        let (acp, agent_sid, model_id) = {
            let guard = self.inner.lock();
            let Some(s) = guard.as_ref() else {
                return Err("No active session yet; retry once it starts".into());
            };
            if s.app_session_id != app_session_id {
                return Err("No active session yet; retry once it starts".into());
            }
            let model = s
                .model_id
                .clone()
                .or_else(|| s.meta.model_id.clone())
                .filter(|m| !m.trim().is_empty());
            (
                s.acp.clone(),
                s.meta
                    .agent_session_id
                    .clone()
                    .filter(|sid| !sid.is_empty()),
                model,
            )
        };
        let (Some(acp), Some(agent_sid)) = (acp, agent_sid) else {
            return Err("No active session yet; retry once it starts".into());
        };
        let Some(model_id) = model_id else {
            return Err("No active model".into());
        };
        let stored_provider = crate::store::load_sessions_index()
            .into_iter()
            .find(|s| s.id == app_session_id)
            .and_then(|s| s.provider_id);
        let provider =
            stored_provider.unwrap_or_else(|| crate::providers::session_route_provider_id(None));
        let agent_model = crate::providers::session_set_model_id_for(&provider, &model_id);
        let catalog = crate::models_catalog::list_available_models();
        let supported = catalog
            .models
            .iter()
            .find(|m| m.id == agent_model || m.id == model_id)
            .is_some_and(|m| crate::models_catalog::model_supports_context_window(m, tokens));
        if !supported {
            return Err(format!(
                "model '{agent_model}' does not support context window {tokens}"
            ));
        }
        acp.set_context_window_for(&agent_sid, &agent_model, tokens)
            .await?;
        *self.pending_context_window.lock() = None;
        Ok(())
    }

    /// Live `x.ai/session/info`. `/context` reads `context` from this object.
    /// A chat that does not own the live slot has nothing to show.
    pub async fn session_context_info(
        &self,
        session_id: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let Some(app_session_id) = session_id.map(str::trim).filter(|id| !id.is_empty()) else {
            return Err("No active session".into());
        };
        let (acp, agent_sid) = {
            let guard = self.inner.lock();
            let Some(s) = guard.as_ref() else {
                return Err("No active session".into());
            };
            if s.app_session_id != app_session_id {
                return Err("No active session".into());
            }
            (
                s.acp.clone(),
                s.meta
                    .agent_session_id
                    .clone()
                    .filter(|sid| !sid.is_empty()),
            )
        };
        let (Some(acp), Some(agent_sid)) = (acp, agent_sid) else {
            return Err("No active session".into());
        };
        acp.session_info(&agent_sid).await
    }

    /// Apply product mode via session/set_mode; soft-respawn if agent rejects.
    pub async fn apply_product_mode(&self, app: &AppHandle, mode: String) -> Result<(), String> {
        let mode = mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "agent" | "plan" | "ask") {
            return Err(format!("invalid mode: {mode}"));
        }
        let (acp, sid) = {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                let same = s.product_mode.as_deref() == Some(mode.as_str());
                s.product_mode = Some(mode.clone());
                s.meta.mode = Some(mode.clone());
                let _ = store::update_session_meta(&s.meta);
                if same {
                    (None, None)
                } else {
                    (s.acp.clone(), s.meta.agent_session_id.clone())
                }
            } else {
                (None, None)
            }
        };
        // Target the live session explicitly (shared process safety).
        if let (Some(acp), Some(sid)) = (acp, sid) {
            if let Err(e) = acp.set_mode_for(&sid, &mode).await {
                tracing::warn!("set_mode failed, soft-respawn: {e}");
                self.soft_respawn(app).await;
            }
        }
        Ok(())
    }

    /// Soft-respawn when MCP enable prefs change so the next connect injects
    /// the updated `mcpServers` set (and agent-home config is re-read).
    ///
    /// Prefers a hot `_x.ai/session/update_mcp_servers` swap on a live Ready
    /// session — kills the process only when the hot path fails or the turn is
    /// busy (mid-turn swaps are deferred to the next connect injection).
    pub async fn apply_extensions_mcp_change(&self, app: &AppHandle) {
        let hot = {
            let guard = self.inner.lock();
            guard.as_ref().and_then(|s| {
                let acp = s.acp.as_ref()?;
                if !acp.is_alive() || Self::live_session_is_busy(s) {
                    return None;
                }
                Some((
                    acp.clone(),
                    s.meta.agent_session_id.clone()?,
                    s.project_path.clone()?,
                    s.app_session_id.clone(),
                ))
            })
        };
        if let Some((acp, sid, cwd, app_sid)) = hot {
            let build_sid = app_sid.clone();
            let custom_route = acp.is_custom_route();
            let servers = tauri::async_runtime::spawn_blocking(move || {
                crate::extensions::build_session_mcp_servers(
                    Some(cwd.as_str()),
                    Some(build_sid.as_str()),
                    custom_route,
                )
            })
            .await
            .unwrap_or_else(|_| serde_json::json!([]));
            if acp.is_alive() {
                match acp.update_mcp_servers(&sid, servers).await {
                    Ok(_) => {
                        tracing::info!(
                            "extensions: MCP prefs changed — hot-swapped mcpServers on live agent sid={sid}"
                        );
                        let _ = app.emit(
                            "session://mcp_hot_updated",
                            serde_json::json!({ "sessionId": app_sid }),
                        );
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(
                            "extensions: MCP hot update failed ({e}); falling back to soft-respawn"
                        );
                    }
                }
            }
        }
        let live = self
            .inner
            .lock()
            .as_ref()
            .map(|s| s.acp.is_some())
            .unwrap_or(false);
        if live {
            tracing::info!("extensions: MCP prefs changed — soft-respawn live agent");
            self.soft_respawn(app).await;
        }
    }

    /// Record desired effort. CLI has no mid-session set_effort RPC; soft-drop the
    /// live agent so the next connect re-spawns with `--reasoning-effort`.
    ///
    /// `session_id` is the chat the change belongs to. A draft chat (`None`) or a
    /// background chat owns no agent here, and applying its effort to the live
    /// slot used to retune — and soft-respawn — an unrelated conversation.
    pub async fn set_effort_and_respawn_needed(
        &self,
        app: &AppHandle,
        effort: String,
        session_id: Option<&str>,
        effort_changed: bool,
    ) -> Result<(), String> {
        let effort = effort.trim().to_string();
        // Accept CLI catalog values; unknown efforts still fail closed with a clear error.
        let ok = matches!(
            effort.as_str(),
            "low" | "medium" | "high" | "xhigh" | "max" | "none"
        ) || (effort
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && (2..=32).contains(&effort.len()));
        if !ok {
            return Err(format!("invalid effort: {effort}"));
        }
        // Grok Build's session/load restores the old model and reasoning effort,
        // overriding this process's fresh spawn flags. On a real effort change,
        // force session/new; the existing journal bootstrap preserves continuity.
        if effort_changed {
            if let Some(sid) = session_id {
                store::clear_session_agent_session_id(sid)?;
            }
        }
        let need = {
            let mut guard = self.inner.lock();
            match guard.as_mut() {
                Some(s) if session_id.is_some_and(|id| id == s.app_session_id) => {
                    let same = s.effort.as_deref() == Some(effort.as_str());
                    s.effort = Some(effort.clone());
                    s.meta.effort = Some(effort.clone());
                    if effort_changed {
                        s.meta.agent_session_id = None;
                    }
                    let _ = store::update_session_meta(&s.meta);
                    !same && s.acp.is_some()
                }
                _ => false,
            }
        };
        // Parked / background chats own their process — updating only the live
        // slot left them running the previous `--reasoning-effort` (#598).
        if let Some(sid) = session_id {
            let background_needs_respawn = if let Some(s) = self.background.lock().get_mut(sid) {
                let same = s.effort.as_deref() == Some(effort.as_str());
                s.effort = Some(effort.clone());
                s.meta.effort = Some(effort.clone());
                if effort_changed {
                    s.meta.agent_session_id = None;
                }
                let _ = store::update_session_meta(&s.meta);
                !same && s.acp.is_some()
            } else {
                false
            };
            if background_needs_respawn {
                self.pending_soft_respawn
                    .lock()
                    .insert(sid.to_string(), "effort".into());
            }
            // Let-binding so the parking_lot guard drops before the if-let body
            // (edition 2021 keeps if-let temps alive through else — re-lock deadlock).
            let removed = self.parked.lock().remove(sid);
            if let Some(p) = removed {
                if p.effort.as_deref() != Some(effort.as_str()) {
                    if !self.has_other_process_tenant(&p.process_id, sid) {
                        tokio::spawn(async move {
                            SessionManager::kill_acp_bounded(&p.acp).await;
                        });
                    } else {
                        tracing::info!(
                            session = %sid,
                            process = %p.process_id,
                            "effort change: removed parked entry, skip kill (mid-turn cohabitant)"
                        );
                    }
                } else {
                    self.parked.lock().insert(sid.to_string(), p);
                }
            }
        }
        if need {
            self.soft_respawn_with_reason(app, "effort").await;
            if let Some(sid) = session_id {
                self.flush_pending_soft_respawn(app, sid).await;
            }
        }
        Ok(())
    }

    pub fn current_context_ids(&self) -> (Option<String>, Option<String>) {
        let guard = self.inner.lock();
        match guard.as_ref() {
            Some(s) => (s.meta.project_id.clone(), Some(s.app_session_id.clone())),
            None => (None, None),
        }
    }

    /// Answer a pending tool permission for `session_id` (defaults to live).
    ///
    /// `session_id` comes from `session://permission`; background turns raise
    /// permissions too (`session://background_permission`), and their rpc id
    /// belongs to *their* ACP child. Resolving against the live slot dropped the
    /// answer on the wrong process and left the background turn stuck forever.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_permission(
        self: &Arc<Self>,
        app: AppHandle,
        rpc_id: u64,
        decision: String,
        option_id: Option<String>,
        scope: Option<String>,
        session_id: Option<String>,
        // UI options snapshot when Host pending list is empty (#542).
        client_options: Option<serde_json::Value>,
        // UI tool name when Host pending tool was cleared (#542).
        client_tool_name: Option<String>,
    ) -> Result<SessionSnapshot, String> {
        let target = self.resolve_target_session(session_id)?;
        // Collect ACP + option material only — do **not** mutate FSM / allow_cache
        // until respond_permission succeeds (failed RPC must leave gate intact).
        let scope_to_cache = if decision == "allow_session" || decision == "allow_for_session" {
            scope.filter(|s| !s.trim().is_empty())
        } else {
            None
        };
        let (acp, project_path, pending_options, tool_name, pending_rpc, reply) = self
            .with_permission_session_mut(&target, |s| {
                Self::touch_activity_locked(s);
                let opts = s
                    .pending_permission_options
                    .clone()
                    .unwrap_or_else(|| serde_json::json!([]));
                let tool = s
                    .pending_permission_tool_name
                    .clone()
                    .filter(|t| !t.is_empty())
                    .or_else(|| {
                        client_tool_name
                            .as_ref()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_default();
                (
                    s.acp.clone(),
                    s.project_path.clone(),
                    opts,
                    tool,
                    s.pending_permission_rpc_id,
                    s.pending_permission_ui
                        .as_ref()
                        .map(|card| Arc::clone(&card.reply).try_lock_owned()),
                )
            })
            .ok_or("no session")?;
        // Stale / double-click / recycled Approve must not write an arbitrary
        // rpc_id into a live process (P1-18).
        match pending_rpc {
            Some(id) if id == rpc_id => {}
            Some(_) => {
                return Err(
                    "stale permission request — this approval no longer matches the pending gate"
                        .into(),
                );
            }
            None => {
                return Err(
                    "no pending permission on this chat — request expired or was cancelled".into(),
                );
            }
        }

        // Prefer Host-stored options; if empty, accept the UI snapshot so we
        // can still coerce tool-scoped ids (shell allow-always-command, …).
        let options = {
            let host_nonempty = pending_options
                .as_array()
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if host_nonempty {
                pending_options
            } else if let Some(co) =
                client_options.filter(|v| v.as_array().map(|a| !a.is_empty()).unwrap_or(false))
            {
                co
            } else {
                pending_options
            }
        };

        let Some(acp) = acp else {
            return Err("no agent process for this chat; permission request expired".into());
        };
        // Dead agent after recycle/provider switch: refuse stale UI answers (#524).
        if !acp.is_alive() {
            return Err(
                "agent process is no longer running; permission request expired — reopen the chat"
                    .into(),
            );
        }
        let outcome = match decision.as_str() {
            "cancel" => PermissionOutcome::Cancelled,
            other => {
                // Re-pick from the ACP options list when the UI sends a
                // generic fallback not published for this tool (e.g.
                // `always-allow` vs shell `allow-always-command`).
                // Otherwise CLI returns "unknown permission option" and
                // cancels the turn (#523 / #542).
                let wire = crate::permission::coerce_wire_option_id_for_tool(
                    other,
                    option_id.as_deref(),
                    &options,
                    &tool_name,
                );
                if option_id.as_deref() != Some(wire.as_str()) {
                    tracing::info!(
                        decision = %other,
                        client = ?option_id,
                        wire = %wire,
                        tool = %tool_name,
                        "permission optionId coerced to CLI wire id"
                    );
                }
                PermissionOutcome::Selected { option_id: wire }
            }
        };
        let reply = reply
            .transpose()
            .map_err(|_| "permission reply already in progress")?;
        acp.respond_permission(rpc_id, outcome).await?;

        // Success path only: clear pending, cache session-allow, leave AwaitingPermission.
        let mut pending_emits = Vec::new();
        let mut pending_persists = Vec::new();
        let empty_run = self
            .with_permission_session_mut(&target, |s| {
                if s.pending_permission_rpc_id != Some(rpc_id)
                    || reply.as_ref().is_some_and(|claim| {
                        s.pending_permission_ui.as_ref().is_none_or(|card| {
                            !Arc::ptr_eq(&card.reply, tokio::sync::OwnedMutexGuard::mutex(claim))
                        })
                    })
                    || !s
                        .acp
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &acp))
                {
                    return None;
                }
                s.pending_permission_rpc_id = None;
                s.pending_permission_options = None;
                s.pending_permission_tool_name = None;
                s.pending_permission_ui = None;
                if let Some(sk) = scope_to_cache {
                    s.allow_cache.allow(sk);
                    if crate::permission::should_widen_session_allow(s.policy) {
                        s.allow_cache.allow_tool_family(&tool_name);
                    }
                }
                Self::continue_after_permission(s);
                // Permission cleared — may finish a deferred prompt_complete (#52).
                Self::try_finish_deferred_prompt_complete(
                    s,
                    Some(&mut pending_emits),
                    Some(&mut pending_persists),
                )
                .flatten()
            })
            .flatten();
        Self::emit_stream_payloads(&app, pending_emits);
        Self::commit_session_persists(Some(&app), pending_persists);

        // Cross-session permission audit (user decision). Soft-fail.
        crate::audit_ledger::record_permission_resolve(
            Some(&target),
            project_path.as_deref(),
            rpc_id,
            &decision,
        );
        self.emit_for_session(&app, &target);
        self.promote_background_ready_to_parked(&target);
        Self::emit_empty_run_if_any(&app, empty_run);
        Ok(self.snapshot())
    }

    /// Session a gate answer applies to: explicit id, else the live focus slot.
    pub(super) fn resolve_target_session(
        &self,
        session_id: Option<String>,
    ) -> Result<String, String> {
        match session_id {
            Some(sid) if !sid.is_empty() => Ok(sid),
            _ => self
                .inner
                .lock()
                .as_ref()
                .map(|s| s.app_session_id.clone())
                .ok_or_else(|| "no session".to_string()),
        }
    }

    /// Still-pending permission card for a chat (live or background slot).
    ///
    /// `session://permission` is a one-shot emit: a WebView that reloads or a
    /// window that remounts while a turn waits on approval misses it, and the
    /// chat looks stuck "thinking" with no way to answer (diag f1daa64c). The
    /// frontend pulls this on session open to restore the approval bar.
    pub fn pending_permission(&self, session_id: Option<String>) -> Option<UiPermissionRequest> {
        let target = self.resolve_target_session(session_id).ok()?;
        self.with_permission_session_mut(&target, |s| {
            // Gate on rpc_id: it is the field every invalidation path clears.
            if s.pending_permission_rpc_id.is_some() {
                s.pending_permission_ui.clone()
            } else {
                None
            }
        })
        .flatten()
    }

    /// Still-pending questionnaire for a chat (live or background slot).
    ///
    /// Same one-shot problem as `pending_permission`, with a worse failure mode:
    /// the agent blocks on the `_x.ai/ask_user_question` reverse RPC, and the
    /// stall watchdog skips sessions holding an ask gate, so a missed
    /// `session://ask_user` emit left the chat "thinking" forever with nothing
    /// to click. The frontend pulls this on session open.
    pub fn pending_ask_user(&self, session_id: Option<String>) -> Option<UiAskUserRequest> {
        let target = self.resolve_target_session(session_id).ok()?;
        self.with_session_mut(&target, |s| {
            // Gate on rpc_id: it is the field every invalidation path clears.
            if s.pending_ask_user_rpc_id.is_some() {
                s.pending_ask_user_ui.clone()
            } else {
                None
            }
        })
        .flatten()
    }

    /// Resolve pending `_x.ai/exit_plan_mode` (Approve & build / request changes / abandon).
    ///
    /// `decision`: "approved" | "cancelled" | "abandoned"
    /// Optional `feedback` is sent only with cancelled (revise).
    pub async fn resolve_plan(
        &self,
        app: AppHandle,
        decision: String,
        feedback: Option<String>,
        rpc_id: Option<u64>,
        session_id: Option<String>,
    ) -> Result<SessionSnapshot, String> {
        let target = self.resolve_target_session(session_id)?;
        // Peek pending id without taking — only clear after a successful RPC.
        let (acp, id) = self
            .with_session_mut(&target, |s| {
                Self::touch_activity_locked(s);
                let id = rpc_id.or(s.pending_plan_rpc_id);
                (s.acp.clone(), id)
            })
            .ok_or("no session")?;
        let id = id.ok_or_else(|| "no pending plan approval".to_string())?;
        let acp = acp.ok_or_else(|| "ACP client missing".to_string())?;
        acp.respond_exit_plan_mode(id, &decision, feedback).await?;
        let mut pending_emits = Vec::new();
        let mut pending_persists = Vec::new();
        let empty_run = self
            .with_session_mut(&target, |s| {
                if s.pending_plan_rpc_id == Some(id) || rpc_id == Some(id) {
                    s.pending_plan_rpc_id = None;
                }
                Self::try_finish_deferred_prompt_complete(
                    s,
                    Some(&mut pending_emits),
                    Some(&mut pending_persists),
                )
                .flatten()
            })
            .flatten();
        Self::emit_stream_payloads(&app, pending_emits);
        Self::commit_session_persists(Some(&app), pending_persists);
        self.emit_for_session(&app, &target);
        Self::emit_empty_run_if_any(&app, empty_run);
        Ok(self.snapshot())
    }

    /// Resolve pending `_x.ai/ask_user_question` (answers or cancel).
    ///
    /// `decision`: "accepted" | "cancelled"
    /// `answers`: object map of question text → answer string (required for accepted).
    pub async fn resolve_ask_user(
        &self,
        app: AppHandle,
        decision: String,
        answers: Option<serde_json::Value>,
        rpc_id: Option<u64>,
        session_id: Option<String>,
    ) -> Result<SessionSnapshot, String> {
        let target = self.resolve_target_session(session_id)?;
        // Peek pending id without taking — only clear after a successful RPC.
        let (acp, id) = self
            .with_session_mut(&target, |s| {
                let id = rpc_id.or(s.pending_ask_user_rpc_id);
                (s.acp.clone(), id)
            })
            .ok_or("no session")?;
        let id = id.ok_or_else(|| "no pending ask_user_question".to_string())?;
        let acp = acp.ok_or_else(|| "ACP client missing".to_string())?;
        let outcome = match decision.as_str() {
            "accepted" | "answered" | "accept" => {
                let answers = answers.unwrap_or_else(|| serde_json::json!({}));
                AskUserOutcome::Accepted { answers }
            }
            _ => AskUserOutcome::Cancelled,
        };
        acp.respond_ask_user_question(id, outcome).await?;
        let mut pending_emits = Vec::new();
        let mut pending_persists = Vec::new();
        let empty_run = self
            .with_session_mut(&target, |s| {
                if s.pending_ask_user_rpc_id == Some(id) || rpc_id == Some(id) {
                    s.pending_ask_user_rpc_id = None;
                }
                Self::try_finish_deferred_prompt_complete(
                    s,
                    Some(&mut pending_emits),
                    Some(&mut pending_persists),
                )
                .flatten()
            })
            .flatten();
        Self::emit_stream_payloads(&app, pending_emits);
        Self::commit_session_persists(Some(&app), pending_persists);
        self.emit_for_session(&app, &target);
        Self::emit_empty_run_if_any(&app, empty_run);
        Ok(self.snapshot())
    }

    /// Clear the live focus slot without aborting mid-turn work.
    /// - Busy (streaming / open tools) → demote to `background` (keeps ACP + pump).
    /// - Idle Ready → warm `parked`.
    /// - Only kills when there is a leftover dead/orphan acp that could not be parked.
    pub(super) async fn disconnect_inner(&self, app: &AppHandle) {
        // Prefer demote/park over kill so "new chat" / UI clear never aborts turns.
        if let Err(e) = self.try_park_live_emit(app) {
            tracing::warn!(
                "disconnect demote/park soft-fail: {} {}",
                e.code.as_str(),
                e.message
            );
        }
        // If something is still live with a healthy acp, force another demote.
        if self
            .inner
            .lock()
            .as_ref()
            .is_some_and(|s| s.acp.as_ref().is_some_and(|c| c.is_alive()))
        {
            let _ = self.try_park_live();
        }
        // Drop empty shells only; never Drop a LiveSession that still owns acp.
        let orphan = {
            let mut guard = self.inner.lock();
            match guard.as_mut() {
                Some(s) if s.acp.as_ref().is_some_and(|c| c.is_alive()) => {
                    // Still couldn't park — last resort keep process in background.
                    tracing::warn!(
                        "disconnect: forcing background for sid={}",
                        s.app_session_id
                    );
                    drop(guard);
                    let _ = self.try_park_live();
                    None
                }
                Some(s) => {
                    if let Some(h) = s.mock_stream.take() {
                        h.request_stop();
                    }
                    let acp = s.acp.take();
                    let _ = guard.take();
                    acp
                }
                None => None,
            }
        };
        if let Some(acp) = orphan {
            // Dead / non-alive client handle only.
            if !acp.is_alive() {
                Self::kill_acp_bounded(&acp).await;
            } else {
                // Alive but unparkable — do not kill; leave Arc drop alone would kill.
                // Re-insert as anonymous? Safer to kill only if not busy — we already
                // tried demote. Keep process alive by forgetting kill.
                tracing::warn!("disconnect: orphan alive acp left without map entry — killing");
                Self::kill_acp_bounded(&acp).await;
            }
        }
        Self::emit_state(app, &self.snapshot());
    }

    pub async fn disconnect(self: &Arc<Self>, app: AppHandle) -> Result<SessionSnapshot, String> {
        // Serialize with connect / send focus windows: disconnect parks or
        // demotes the live slot (inner→background/parked lock order) and must
        // never interleave with a background→live promote in `connect_inner`
        // / `focus_session`. All callers are top-level commands, so no caller
        // already holds `connect_lock`.
        let Some(_connect_guard) = self
            .try_lock_connect(Duration::from_secs(CONNECT_WALL_CLOCK_SECS))
            .await
        else {
            return Err(format!(
                "{}: {}",
                crate::error::AgentErrorCode::ConnectFailed.as_str(),
                connect_gave_up_reason(false)
            ));
        };
        // Clear live focus without aborting background/parked multi-session work.
        self.disconnect_inner(&app).await;
        Ok(self.snapshot())
    }

    /// Mid-turn live or background chat — moving cwd would orphan in-flight tools.
    pub fn session_is_busy(&self, session_id: &str) -> bool {
        self.with_session_mut(session_id, |s| Self::live_session_is_busy(s))
            .unwrap_or(false)
    }

    /// Kill live + background + parked ACP for this App session so the next
    /// connect is `session/new` under the new cwd.
    pub async fn drop_session_agent(&self, app: &AppHandle, session_id: &str) {
        self.detach_session_agent(session_id).await;
        Self::emit_state(app, &self.snapshot());
    }

    pub(super) async fn detach_session_agent(&self, session_id: &str) {
        let (live_acp, live_process_id) = {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                if s.app_session_id == session_id {
                    let process_id = s.process_id.clone();
                    let acp = s.acp.take();
                    s.needs_history_bootstrap = false;
                    s.fsm.soft_disconnect();
                    s.process_id = String::new();
                    s.meta.agent_session_id = None;
                    s.meta.fork_agent_session = false;
                    s.meta.fork_rewind_prompt_index = None;
                    s.sent_prompt_this_visit = false;
                    (acp, process_id)
                } else {
                    (None, String::new())
                }
            } else {
                (None, String::new())
            }
        };
        let (bg_acp, bg_process_id) = {
            let mut bg = self.background.lock();
            match bg.remove(session_id) {
                Some(mut s) => (s.acp.take(), s.process_id),
                None => (None, String::new()),
            }
        };
        let parked = self.parked.lock().remove(session_id);
        if let Some(acp) = live_acp {
            if !self.has_other_process_tenant(&live_process_id, session_id) {
                Self::kill_acp_bounded(&acp).await;
            }
        }
        if let Some(acp) = bg_acp {
            if !self.has_other_process_tenant(&bg_process_id, session_id) {
                Self::kill_acp_bounded(&acp).await;
            }
        }
        if let Some(p) = parked {
            if !self.has_other_process_tenant(&p.process_id, session_id) {
                Self::kill_acp_bounded(&p.acp).await;
            }
        }
        self.pending_soft_respawn.lock().remove(session_id);
    }

    pub async fn reattach(self: &Arc<Self>, app: AppHandle) -> Result<SessionSnapshot, String> {
        let (project, sid) = {
            let guard = self.inner.lock();
            match guard.as_ref() {
                Some(s) => (s.project_path.clone(), Some(s.app_session_id.clone())),
                None => (None, None),
            }
        };
        self.connect(app, project, sid, None, None).await
    }
}

#[cfg(test)]
mod recycle_tests {
    use super::*;
    use std::time::Instant;

    use crate::journal_throttle::JournalWriteThrottle;
    use crate::permission::SessionAllowCache;
    use crate::session_fsm::SessionFsm;
    use crate::store::SessionMeta;

    include!("relocation_tests.rs");

    #[test]
    fn runtime_refresh_discards_ready_and_inflight_prewarms() {
        let mgr = SessionManager::new();
        let acp = AcpClient::test_stub(true);
        *mgr.prewarm.lock() = PrewarmState::Ready(PrewarmedProcess {
            acp: acp.clone(),
            process_id: "warming".into(),
            policy: PermissionPolicy::Ask,
            effort: None,
            sandbox_profile: None,
            model_id: None,
            created_at: Instant::now(),
            created_wall: chrono::Utc::now(),
            backend: "grok_agent_stdio".into(),
        });
        let (retired, ids) = mgr.mark_runtime_preferences_changed();
        assert!(Arc::ptr_eq(&retired.unwrap(), &acp));
        assert!(ids.is_empty());
        assert!(matches!(*mgr.prewarm.lock(), PrewarmState::None));

        let epoch = mgr.prewarm_epoch.load(std::sync::atomic::Ordering::SeqCst);
        *mgr.prewarm.lock() = PrewarmState::Spawning {
            since: Instant::now(),
        };
        assert!(mgr.mark_runtime_preferences_changed().0.is_none());
        assert!(matches!(*mgr.prewarm.lock(), PrewarmState::None));
        assert_ne!(
            mgr.prewarm_epoch.load(std::sync::atomic::Ordering::SeqCst),
            epoch
        );
    }

    #[test]
    fn runtime_refresh_preserves_busy_parents_children_and_existing_policy_changes() {
        use crate::acp_client::{parse_subagent_update, AcpEvent};
        let mgr = SessionManager::new();
        let mut parent = ready_session("parent", "parent-p", "wire", "official");
        let child_owner = AcpClient::test_stub(true);
        parent.acp = Some(child_owner.clone());
        parent.sent_prompt_this_visit = true;
        *mgr.inner.lock() = Some(parent);
        mgr.try_park_live().unwrap();
        let note = |kind| {
            let Some(AcpEvent::Subagent(sub)) =
                parse_subagent_update(kind, &serde_json::json!({"subagent_id": "child"}))
            else {
                panic!("missing subagent event");
            };
            child_owner.note_subagent("wire", &sub);
        };
        note("subagent_spawned");

        let mut bg = ready_session("background", "bg-p", "bg-wire", "official");
        bg.acp = Some(AcpClient::test_stub(true));
        bg.prompt_in_flight = true;
        mgr.background.lock().insert("background".into(), bg);
        let mut live = ready_session("live", "live-p", "live-wire", "official");
        live.acp = Some(AcpClient::test_stub(true));
        live.policy = PermissionPolicy::Deny;
        live.pending_permission_rpc_id = Some(8);
        *mgr.inner.lock() = Some(live);
        mgr.pending_soft_respawn
            .lock()
            .insert("live".into(), "permission_policy".into());

        let (_, ids) = mgr.mark_runtime_preferences_changed();
        assert_eq!(ids.len(), 3);
        for id in &ids {
            assert!(mgr.take_pending_respawn(id).is_none());
        }
        assert!(child_owner.is_alive());
        assert_eq!(mgr.pending_soft_respawn.lock().len(), 3);
        {
            let mut live = mgr.inner.lock();
            let s = live.as_mut().unwrap();
            assert_eq!(s.policy, PermissionPolicy::Deny);
            assert_eq!(s.pending_permission_rpc_id.take(), Some(8));
        }
        let detached = mgr.take_pending_respawn("live").unwrap();
        assert!(detached.live);
        assert_eq!(detached.reason, "permission_policy");
        let live = mgr.inner.lock();
        let s = live.as_ref().unwrap();
        assert_eq!(s.meta.agent_session_id.as_deref(), Some("live-wire"));
        assert!(s.acp.is_none());
        drop(live);
        mgr.background
            .lock()
            .get_mut("background")
            .unwrap()
            .prompt_in_flight = false;
        assert!(!mgr.take_pending_respawn("background").unwrap().live);
        note("subagent_finished");
        assert!(!mgr.take_pending_respawn("parent").unwrap().live);
        assert!(mgr.pending_soft_respawn.lock().is_empty());
    }

    #[test]
    fn session_is_busy_is_false_when_untracked() {
        let mgr = SessionManager::new();
        assert!(!mgr.session_is_busy("missing"));
    }

    #[test]
    fn drain_all_agent_slots_clears_empty_maps() {
        let mgr = SessionManager::new();
        assert_eq!(mgr.tracked_agent_map_counts(), (0, 0, 0));
        assert_eq!(mgr.active_process_count(), 0);

        let drained = mgr.drain_all_agent_slots();
        assert!(drained.acps.is_empty());
        assert!(!drained.had_live_shell);
        assert_eq!(drained.background_count, 0);
        assert_eq!(drained.parked_count, 0);
        assert_eq!(drained.prewarm_count, 0);

        // Maps stay empty; safe to call again (idempotent).
        assert_eq!(mgr.tracked_agent_map_counts(), (0, 0, 0));
        assert_eq!(mgr.active_process_count(), 0);
        let again = mgr.drain_all_agent_slots();
        assert!(again.acps.is_empty());
        assert_eq!(again.background_count, 0);
        assert_eq!(again.parked_count, 0);
        assert_eq!(again.prewarm_count, 0);
        // Prewarm slot must be empty after drain (no leftover Spawning/Ready).
        assert!(matches!(*mgr.prewarm.lock(), PrewarmState::None));
    }

    #[test]
    fn drain_all_agent_slots_clears_spawning_prewarm_slot() {
        let mgr = SessionManager::new();
        *mgr.prewarm.lock() = PrewarmState::Spawning {
            since: Instant::now(),
        };
        let drained = mgr.drain_all_agent_slots();
        assert_eq!(drained.prewarm_count, 0);
        assert!(drained.acps.is_empty());
        assert!(matches!(*mgr.prewarm.lock(), PrewarmState::None));
    }

    #[test]
    fn forget_deleted_session_drops_pending_soft_respawn() {
        let mgr = SessionManager::new();
        mgr.pending_soft_respawn
            .lock()
            .insert("gone".into(), "effort".into());
        mgr.pending_soft_respawn
            .lock()
            .insert("keep".into(), "permission_policy".into());
        mgr.forget_deleted_session("gone");
        let map = mgr.pending_soft_respawn.lock();
        assert!(!map.contains_key("gone"));
        assert_eq!(
            map.get("keep").map(String::as_str),
            Some("permission_policy")
        );
    }

    #[test]
    fn set_model_retunes_only_the_live_target_session() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp =
            std::env::temp_dir().join(format!("grok-app-set-model-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::create_dir_all(&tmp);
        std::env::set_var("GROK_APP_HOME", &tmp);
        let _ = crate::paths::ensure_app_dirs();

        let mgr = SessionManager::new();
        let mut fsm = SessionFsm::new();
        let _ = fsm.start_connect();
        let _ = fsm.handshake_ok();
        let now = Instant::now();
        *mgr.inner.lock() = Some(LiveSession {
            app_session_id: "session-1".into(),
            process_id: "process-1".into(),
            meta: SessionMeta {
                id: "session-1".into(),
                project_id: None,
                title: "Test".into(),
                agent_session_id: None,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                model_id: None,
                archived: false,
                pinned: false,
                effort: None,
                mode: None,
                permission_policy: None,
                json_schema: None,
                scheduled: false,
                worktree_path: None,
                worktree_branch: None,
                is_worktree_session: false,
                plugin_dirs: Vec::new(),
                extra_rules: None,
                max_agent_turns: None,
                system_prompt_override: None,
                fork_agent_session: false,
                fork_rewind_prompt_index: None,
                no_ask_user: None,
                workspace_id: None,
                workspace_root_snapshot: None,
                workspace_capability: None,
                provider_id: None,
                source: None,
            },
            fsm,
            backend: "mock_acp".into(),
            acp: None,
            mock_stream: None,
            streaming_message_id: None,
            active_turn_id: None,
            stream_message_id_locked: false,
            stream_buf: String::new(),
            stream_thought: String::new(),
            stream_last_was_assistant: false,
            stream_attachments: Vec::new(),
            model_id: None,
            effort: None,
            product_mode: None,
            project_path: None,
            allow_cache: SessionAllowCache::default(),
            policy: PermissionPolicy::default(),
            provider_retry_attempt: 0,
            provider_retry_aborted: false,
            last_provider_retry: None,
            needs_history_bootstrap: false,
            pending_plan_rpc_id: None,
            pending_permission_rpc_id: None,
            pending_permission_options: None,
            pending_permission_tool_name: None,
            pending_permission_ui: None,
            pending_ask_user_rpc_id: None,
            pending_ask_user_ui: None,
            last_activity: now,
            last_stream_progress: now,
            last_stall_emit: None,
            stall_soft_emits: 0,
            journal_throttle: JournalWriteThrottle::with_default_interval(),
            open_tool_ids: HashSet::new(),
            open_tool_seen_at: HashMap::new(),
            terminal_tool_ids: HashSet::new(),
            tool_identities: HashMap::new(),
            deferred_prompt_complete: None,
            tools_this_turn: 0,
            saw_model_output: false,
            prompt_in_flight: false,
            sent_prompt_this_visit: false,
            pending_stream_emit: None,
            stream_emit_flush_gen: 0,
            last_tool_heartbeat_emit: None,
        });

        // A model change aimed at another chat (draft, parked, background, or a
        // scheduled automation's new session before it connects) must not
        // retune the conversation that happens to be open.
        tauri::async_runtime::block_on(mgr.set_model("grok-4.6".into(), Some("other-chat")))
            .expect("non-target apply is a no-op, not an error");
        // Draft / global scope (no session id) keeps the live agent alone too.
        tauri::async_runtime::block_on(mgr.set_model("grok-4.6".into(), None))
            .expect("unscoped apply is a no-op, not an error");
        {
            let guard = mgr.inner.lock();
            let s = guard.as_ref().expect("live session");
            assert_eq!(s.model_id, None);
            assert_eq!(s.meta.model_id, None);
        }

        // The chat that owns the live slot still retunes in place.
        tauri::async_runtime::block_on(mgr.set_model("grok-4.7".into(), Some("session-1")))
            .expect("live target applies");
        {
            let guard = mgr.inner.lock();
            let s = guard.as_ref().expect("live session");
            assert_eq!(s.model_id.as_deref(), Some("grok-4.7"));
            assert_eq!(s.meta.model_id.as_deref(), Some("grok-4.7"));
        }

        std::env::remove_var("GROK_APP_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn ready_session(id: &str, process_id: &str, agent_id: &str, provider_id: &str) -> LiveSession {
        let mut fsm = SessionFsm::new();
        let _ = fsm.start_connect();
        let _ = fsm.handshake_ok();
        let now = Instant::now();
        LiveSession {
            app_session_id: id.into(),
            process_id: process_id.into(),
            meta: SessionMeta {
                id: id.into(),
                project_id: None,
                title: id.into(),
                agent_session_id: Some(agent_id.into()),
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                model_id: None,
                archived: false,
                pinned: false,
                effort: None,
                mode: None,
                permission_policy: None,
                json_schema: None,
                scheduled: false,
                worktree_path: None,
                worktree_branch: None,
                is_worktree_session: false,
                plugin_dirs: Vec::new(),
                extra_rules: None,
                max_agent_turns: None,
                system_prompt_override: None,
                fork_agent_session: false,
                fork_rewind_prompt_index: None,
                no_ask_user: None,
                workspace_id: None,
                workspace_root_snapshot: None,
                workspace_capability: None,
                provider_id: Some(provider_id.into()),
                source: None,
            },
            fsm,
            backend: "mock_acp".into(),
            acp: None,
            mock_stream: None,
            streaming_message_id: None,
            active_turn_id: None,
            stream_message_id_locked: false,
            stream_buf: String::new(),
            stream_thought: String::new(),
            stream_last_was_assistant: false,
            stream_attachments: Vec::new(),
            model_id: None,
            effort: None,
            product_mode: None,
            project_path: None,
            allow_cache: SessionAllowCache::default(),
            policy: PermissionPolicy::default(),
            provider_retry_attempt: 0,
            provider_retry_aborted: false,
            last_provider_retry: None,
            needs_history_bootstrap: false,
            pending_plan_rpc_id: None,
            pending_permission_rpc_id: None,
            pending_permission_options: None,
            pending_permission_tool_name: None,
            pending_permission_ui: None,
            pending_ask_user_rpc_id: None,
            pending_ask_user_ui: None,
            last_activity: now,
            last_stream_progress: now,
            last_stall_emit: None,
            stall_soft_emits: 0,
            journal_throttle: JournalWriteThrottle::with_default_interval(),
            open_tool_ids: HashSet::new(),
            open_tool_seen_at: HashMap::new(),
            terminal_tool_ids: HashSet::new(),
            tool_identities: HashMap::new(),
            deferred_prompt_complete: None,
            tools_this_turn: 0,
            saw_model_output: false,
            prompt_in_flight: false,
            sent_prompt_this_visit: false,
            pending_stream_emit: None,
            stream_emit_flush_gen: 0,
            last_tool_heartbeat_emit: None,
        }
    }

    #[test]
    fn fast_preflight_fences_stopped_retuned_reconnected_or_replaced_sessions() {
        let choice = || crate::acp_client::FastMode {
            model_id: "grok-4.7".into(),
            enabled: true,
        };
        let manager = SessionManager::new();
        let mut chat = ready_session("a", "p", "agent-a", "official");
        chat.backend = "grok_agent_stdio".into();
        chat.model_id = Some("grok-4.7".into());
        let client = AcpClient::test_stub(true);
        chat.acp = Some(Arc::clone(&client));
        *manager.inner.lock() = Some(chat);
        assert!(manager.reserve_fast_send(None, choice()).is_err());
        let mut send = manager.reserve_fast_send(Some("a"), choice()).unwrap();
        send.bind().unwrap();
        assert!(manager.reserve_fast_send(Some("a"), choice()).is_err());
        assert!(manager.reserve_fast_send(Some("b"), choice()).is_ok());
        // Switching tabs during the ACP round trip must not detach the
        // target. Even the idle sweep must leave its binding reachable.
        manager.try_park_live().unwrap();
        manager.sweep_finished_background_to_parked();
        assert!(manager.background.lock().contains_key("a"));
        manager
            .with_session_mut("a", |s| {
                send.verify(s).unwrap();
                s.model_id = Some("grok-4.6".into());
                assert!(send.verify(s).is_err());
                s.model_id = Some("grok-4.7".into());
                s.meta.provider_id = Some("relay".into());
                assert!(send.verify(s).is_err());
                s.meta.provider_id = Some("official".into());
                s.acp = Some(AcpClient::test_stub(true));
                assert!(send.verify(s).is_err());
                s.acp = Some(client);
                s.meta.agent_session_id = Some("agent-b".into());
                assert!(send.verify(s).is_err());
                s.meta.agent_session_id = Some("agent-a".into());
                send.verify(s).unwrap();
                manager.cancel_fast_send("a");
                assert!(send.verify(s).unwrap_err().starts_with("TURN_CANCELLED"));
                assert!(!s.prompt_in_flight);
                assert_eq!(s.fsm.state(), SessionState::Ready);
            })
            .unwrap();
        drop(send);
        assert!(manager.pending_fast_sends.lock().is_empty());
        manager.sweep_finished_background_to_parked();
        assert!(manager.parked.lock().contains_key("a"));
    }

    fn seed_official_and_custom(mgr: &SessionManager, custom_is_live: bool) {
        let official = ready_session("sess-a", "proc-a", "agent-a", "official");
        let custom = ready_session("sess-b", "proc-b", "agent-b", "relay-b");
        crate::store::save_sessions_index(&[official.meta.clone(), custom.meta.clone()])
            .expect("seed sessions");
        if custom_is_live {
            *mgr.inner.lock() = Some(custom);
            mgr.background.lock().insert("sess-a".into(), official);
        } else {
            *mgr.inner.lock() = Some(official);
            mgr.background.lock().insert("sess-b".into(), custom);
        }
        *mgr.prewarm.lock() = PrewarmState::Spawning {
            since: Instant::now(),
        };
    }

    fn assert_disk_agent_ids(official_kept: &str) {
        let rows = crate::store::load_sessions_index();
        let official = rows
            .iter()
            .find(|s| s.id == "sess-a")
            .expect("official row");
        let custom = rows.iter().find(|s| s.id == "sess-b").expect("custom row");
        assert_eq!(official.agent_session_id.as_deref(), Some(official_kept));
        assert_eq!(official.provider_id.as_deref(), Some("official"));
        assert!(custom.agent_session_id.is_none());
        assert_eq!(custom.provider_id.as_deref(), Some("relay-b"));
    }

    #[test]
    fn switching_custom_chat_leaves_official_process_and_clears_custom_id() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "grok-app-provider-switch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("temp home");
        let previous = std::env::var_os("GROK_APP_HOME");
        std::env::set_var("GROK_APP_HOME", &tmp);
        let _ = crate::paths::ensure_app_dirs();

        // B (custom) is background. Switching it drops only B.
        // A (official) keeps its live process and CLI session id.
        let mgr = SessionManager::new();
        seed_official_and_custom(&mgr, false);
        tauri::async_runtime::block_on(mgr.invalidate_spawn_flags_inner(
            None,
            "sess-b",
            "session_provider",
        ));
        {
            let guard = mgr.inner.lock();
            let official = guard.as_ref().expect("official stays live");
            assert_eq!(official.app_session_id, "sess-a");
            assert_eq!(official.process_id, "proc-a");
            assert_eq!(official.meta.agent_session_id.as_deref(), Some("agent-a"));
            assert_eq!(official.meta.provider_id.as_deref(), Some("official"));
        }
        assert!(mgr.background.lock().get("sess-b").is_none());
        assert!(mgr.parked.lock().is_empty());
        assert!(matches!(*mgr.prewarm.lock(), PrewarmState::Spawning { .. }));
        assert_disk_agent_ids("agent-a");

        // B (custom) is the live chat being switched. A stays in the background
        // with the same process and CLI session id. B's resume id is cleared.
        let mgr = SessionManager::new();
        seed_official_and_custom(&mgr, true);
        tauri::async_runtime::block_on(mgr.invalidate_spawn_flags_inner(
            None,
            "sess-b",
            "session_provider",
        ));
        {
            let guard = mgr.inner.lock();
            let custom = guard.as_ref().expect("custom stays the live slot");
            assert_eq!(custom.app_session_id, "sess-b");
            assert!(custom.meta.agent_session_id.is_none());
            assert_eq!(custom.meta.provider_id.as_deref(), Some("relay-b"));
        }
        {
            let bg = mgr.background.lock();
            let official = bg.get("sess-a").expect("official process stays");
            assert_eq!(official.process_id, "proc-a");
            assert_eq!(official.meta.agent_session_id.as_deref(), Some("agent-a"));
            assert_eq!(official.meta.provider_id.as_deref(), Some("official"));
        }
        assert!(matches!(*mgr.prewarm.lock(), PrewarmState::Spawning { .. }));
        assert!(!mgr.pending_soft_respawn.lock().contains_key("sess-a"));
        assert_disk_agent_ids("agent-a");

        match previous {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn empty_stored_provider_matching_global_route_keeps_process_and_resume_id() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "grok-app-empty-provider-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("temp home");
        let previous = std::env::var_os("GROK_APP_HOME");
        std::env::set_var("GROK_APP_HOME", &tmp);
        let _ = crate::paths::ensure_app_dirs();

        // No custom default in this home, so an empty provider follows official.
        assert_eq!(
            crate::providers::session_route_provider_id(None),
            crate::providers::SESSION_PROVIDER_OFFICIAL
        );
        assert_eq!(
            crate::providers::session_provider_pick(false, Some(""), Some("official")),
            crate::providers::SessionProviderPick::SameRoute
        );
        let mgr = SessionManager::new();
        let mut background = ready_session("sess-a", "proc-a", "agent-a", "official");
        background.meta.provider_id = None;
        crate::store::save_sessions_index(&[background.meta.clone()]).expect("seed");
        mgr.background.lock().insert("sess-a".into(), background);
        *mgr.prewarm.lock() = PrewarmState::Spawning {
            since: Instant::now(),
        };

        let route_changed = matches!(
            crate::providers::session_provider_pick(false, None, Some("official")),
            crate::providers::SessionProviderPick::RouteChanged
        );
        assert!(
            !route_changed,
            "writing the global route onto an empty provider is not a switch"
        );
        if route_changed {
            tauri::async_runtime::block_on(mgr.invalidate_spawn_flags_inner(
                None,
                "sess-a",
                "session_provider",
            ));
        }
        {
            let bg = mgr.background.lock();
            let kept = bg.get("sess-a").expect("process slot stays");
            assert_eq!(kept.process_id, "proc-a");
            assert_eq!(kept.meta.agent_session_id.as_deref(), Some("agent-a"));
        }
        let row = crate::store::load_sessions_index()
            .into_iter()
            .find(|s| s.id == "sess-a")
            .expect("row");
        assert_eq!(row.agent_session_id.as_deref(), Some("agent-a"));
        assert!(row.provider_id.is_none());
        assert!(matches!(*mgr.prewarm.lock(), PrewarmState::Spawning { .. }));

        assert_eq!(
            crate::providers::session_provider_pick(false, None, Some("relay-b")),
            crate::providers::SessionProviderPick::RouteChanged
        );
        tauri::async_runtime::block_on(mgr.invalidate_spawn_flags_inner(
            None,
            "sess-a",
            "session_provider",
        ));
        assert!(mgr.background.lock().get("sess-a").is_none());
        let row = crate::store::load_sessions_index()
            .into_iter()
            .find(|s| s.id == "sess-a")
            .expect("row");
        assert!(row.agent_session_id.is_none());

        match previous {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
