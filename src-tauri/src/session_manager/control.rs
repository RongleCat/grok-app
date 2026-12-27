//! Policy, model, disconnect, recycle, permission resolution.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};

use crate::acp_client::{AcpClient, AskUserOutcome, PermissionOutcome};
use crate::permission::PermissionPolicy;
use crate::process_limits::normalize_max_concurrent;
use crate::session_fsm::SessionState;
use crate::store::{self};

use super::*;

/// 判断该重启原因是否要求放弃 CLI resume id 并创建新会话。
pub(super) fn requires_session_id_clear(reason: &str) -> bool {
    matches!(
        reason,
        "effort"
            | "session_provider"
            | "provider_route"
            | "session_workspace"
            | "project_rules"
            | "session_extra_rules"
            | "session_system_prompt_override"
    )
}

impl SessionManager {
    /// 合并同一会话的重启原因，effort 失效必须保留到恢复 id 的安全清理点。
    pub(super) fn queue_pending_soft_respawn(&self, session_id: &str, reason: &str) {
        let mut pending = self.pending_soft_respawn.lock();
        let preserve_clear_reason = pending
            .get(session_id)
            .is_some_and(|existing| requires_session_id_clear(existing))
            && !requires_session_id_clear(reason);
        let next_reason = if preserve_clear_reason {
            pending
                .get(session_id)
                .cloned()
                .unwrap_or_else(|| reason.to_string())
        } else {
            reason.to_string()
        };
        pending.insert(session_id.to_string(), next_reason);
    }

    #[allow(dead_code)]
    pub fn set_permission_policy(&self, policy: PermissionPolicy) {
        if let Some(s) = self.inner.lock().as_mut() {
            s.policy = policy;
        }
    }

    /// Soft-drop live agent so next send re-spawns with new spawn flags / config.
    /// 保留 `agent_session_id` 以便重连时调用 `session/load`；连续性门仍会核验 Agent 历史，并按需从 App journal 恢复。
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

    /// 排队并统一执行 spawn flag 失效，忙碌会话保留 resume id 到安全清理点。
    async fn invalidate_spawn_flags_inner(
        &self,
        app: Option<&AppHandle>,
        session_id: &str,
        reason: &str,
    ) {
        self.queue_pending_soft_respawn(session_id, reason);
        self.flush_pending_soft_respawn_inner(app, session_id, false)
            .await;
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
        let live_session_id = self
            .inner
            .lock()
            .as_ref()
            .map(|session| session.app_session_id.clone());
        let pending_clear_session_id = live_session_id
            .as_deref()
            .and_then(|session_id| self.pending_soft_respawn.lock().get(session_id).cloned())
            .is_some_and(|pending_reason| requires_session_id_clear(&pending_reason));
        let (acp, sid, process_id, deferred) = {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                let sid = s.app_session_id.clone();
                let clear_session_id = requires_session_id_clear(reason)
                    || (live_session_id.as_deref() == Some(sid.as_str())
                        && pending_clear_session_id);
                if Self::live_session_is_busy(s) {
                    tracing::warn!(
                        "soft_respawn deferred: live session mid-turn sid={} state={:?} reason={}",
                        s.app_session_id,
                        s.fsm.state(),
                        reason
                    );
                    (None, Some(sid), String::new(), true)
                } else if clear_session_id {
                    if let Err(error) = store::clear_session_agent_session_id(&sid) {
                        tracing::error!(
                            session = %sid,
                            error = %error,
                            "failed to clear the agent session id before effort respawn"
                        );
                        (None, Some(sid), String::new(), true)
                    } else {
                        s.meta.agent_session_id = None;
                        if s.acp.is_none() {
                            (None, Some(sid), String::new(), false)
                        } else {
                            let process_id = s.process_id.clone();
                            let acp = s.acp.take();
                            s.continuity
                                .mark_unverified(crate::continuity::ContinuityReason::AgentChanged);
                            s.fsm.soft_disconnect();
                            s.process_id = String::new();
                            (acp, Some(sid), process_id, false)
                        }
                    }
                } else if s.acp.is_none() {
                    (None, Some(sid), String::new(), false)
                } else {
                    let process_id = s.process_id.clone();
                    let acp = s.acp.take();
                    // 下次连接会先核验 Agent 历史，再允许发送 prompt。
                    s.continuity
                        .mark_unverified(crate::continuity::ContinuityReason::AgentChanged);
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
                self.queue_pending_soft_respawn(sid, reason);
                return false;
            }
            if acp.is_none() {
                self.pending_soft_respawn.lock().remove(sid);
                return false;
            }
        }
        if let Some(acp) = acp {
            if let Some(sid) = sid.as_deref() {
                self.pending_soft_respawn.lock().remove(sid);
            }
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
            return true;
        }
        false
    }

    /// If a mid-turn policy/effort/proxy change queued a respawn, run it
    /// now that the session is idle (or drop a parked process so next
    /// connect cold-spawns with the new flags).
    pub async fn flush_pending_soft_respawn(&self, app: &AppHandle, session_id: &str) {
        self.flush_pending_soft_respawn_inner(Some(app), session_id, false)
            .await;
    }

    /// Ask one chat's agent process (live, background or parked) to respawn so
    /// new spawn-time env applies. Non-tracked chats return `false` (nothing to
    /// restart; the next spawn reads the new env). Keeps `agent_session_id` so
    /// the respawned process resumes the same agent session.
    pub async fn respawn_for_session_env(&self, app: &AppHandle, session_id: &str) -> bool {
        let tracked = self.is_live_session(session_id)
            || self.background.lock().contains_key(session_id)
            || self.parked.lock().contains_key(session_id);
        if !tracked {
            return false;
        }
        self.queue_pending_soft_respawn(session_id, "session_env");
        self.flush_pending_soft_respawn(app, session_id).await;
        true
    }

    pub(super) async fn flush_pending_soft_respawn_during_connect(
        &self,
        app: &AppHandle,
        session_id: &str,
    ) {
        self.flush_pending_soft_respawn_inner(Some(app), session_id, true)
            .await;
    }

    async fn flush_pending_soft_respawn_inner(
        &self,
        app: Option<&AppHandle>,
        session_id: &str,
        connect_lock_held: bool,
    ) {
        let Some(reason) = self.take_pending_soft_respawn(session_id) else {
            return;
        };
        if self.is_live_session(session_id) {
            if self.detach_live_for_soft_respawn(&reason).await {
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
        self.flush_non_live_pending_soft_respawn(session_id, reason, connect_lock_held)
            .await;
    }

    async fn flush_non_live_pending_soft_respawn(
        &self,
        session_id: &str,
        reason: String,
        connect_lock_held: bool,
    ) {
        // A background session can be idle after its turn completed. Pending
        // respawn flags still belong to that session; leaving its old ACP in
        // `background` lets connect promote it and silently ignore the new
        // process-level settings.
        let background = {
            let mut guard = self.background.lock();
            if let Some(session) = guard.get_mut(session_id) {
                if Self::live_session_is_busy(session) {
                    self.queue_pending_soft_respawn(session_id, &reason);
                    return;
                }
                if requires_session_id_clear(&reason) {
                    if let Err(error) = store::clear_session_agent_session_id(session_id) {
                        tracing::error!(
                            session = %session_id,
                            error = %error,
                            "failed to clear background agent session id before effort respawn"
                        );
                        self.queue_pending_soft_respawn(session_id, &reason);
                        return;
                    }
                    session.meta.agent_session_id = None;
                }
                guard.remove(session_id)
            } else {
                None
            }
        };
        if let Some(mut s) = background {
            let process_id = s.process_id.clone();
            if let Some(acp) = s.acp.take() {
                if self.has_other_process_tenant(&process_id, session_id) {
                    tracing::info!(
                        session = %session_id,
                        process = %process_id,
                        reason = %reason,
                        "pending soft-respawn detached shared background ACP without killing co-tenant"
                    );
                } else {
                    Self::kill_acp_bounded(&acp).await;
                    tracing::info!(
                        session = %session_id,
                        reason = %reason,
                        "dropped background agent for pending soft-respawn"
                    );
                }
            }
            return;
        }
        // Parked: drop the warm entry so the next connect respawns.
        // Take the entry first — parking_lot guards are !Send across await.
        // Do not kill a process that still hosts a mid-turn cohabitant.
        let parked = {
            let mut guard = self.parked.lock();
            if guard.contains_key(session_id) {
                let clear_session_id = requires_session_id_clear(&reason)
                    || self
                        .pending_soft_respawn
                        .lock()
                        .get(session_id)
                        .is_some_and(|pending_reason| requires_session_id_clear(pending_reason));
                if clear_session_id {
                    if let Err(error) = store::clear_session_agent_session_id(session_id) {
                        tracing::error!(
                            session = %session_id,
                            error = %error,
                            "failed to clear parked agent session id before effort respawn"
                        );
                        self.queue_pending_soft_respawn(session_id, &reason);
                        return;
                    }
                }
                guard.remove(session_id)
            } else {
                None
            }
        };
        if let Some(p) = parked {
            if !self.has_other_process_tenant(&p.process_id, session_id) {
                Self::kill_acp_bounded(&p.acp).await;
                tracing::info!(
                    session = %session_id,
                    reason = %reason,
                    "dropped parked agent for pending soft-respawn"
                );
            } else {
                tracing::info!(
                    session = %session_id,
                    process = %p.process_id,
                    reason = %reason,
                    "pending soft-respawn: removed parked entry, skip kill (mid-turn cohabitant)"
                );
            }
        } else if requires_session_id_clear(&reason) {
            let _connect_guard = if connect_lock_held {
                None
            } else {
                self.connect_lock.try_lock().ok()
            };
            if !connect_lock_held && _connect_guard.is_none() {
                self.queue_pending_soft_respawn(session_id, &reason);
                return;
            }
            if let Err(error) = store::clear_session_agent_session_id(session_id) {
                tracing::error!(
                    session = %session_id,
                    error = %error,
                    "failed to clear untracked agent session id before effort respawn"
                );
                self.queue_pending_soft_respawn(session_id, &reason);
            }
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
                Self::maybe_flush_stream_journal(s, true);
                s.stream_buf.clear();
                s.stream_thought.clear();
                s.stream_last_was_assistant = false;
                s.stream_attachments.clear();
                s.journal_throttle.reset();
                s.streaming_message_id = None;
                s.active_turn_id = None;
                s.stream_message_id_locked = false;
                s.open_tool_ids.clear();
                s.terminal_tool_ids.clear();
                s.open_tool_seen_at.clear();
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
                // 下次连接先核验历史；必要时从 journal 恢复。
                s.continuity
                    .mark_unverified(crate::continuity::ContinuityReason::AgentChanged);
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
            Self::maybe_flush_stream_journal(&mut s, true);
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
        self.invalidate_prewarm_epoch();
        let prewarm_count = {
            let mut pw = self.prewarm.lock();
            match std::mem::replace(&mut *pw, PrewarmState::None) {
                PrewarmState::Ready(p) => {
                    acps.push(p.acp);
                    1
                }
                PrewarmState::Spawning { .. } | PrewarmState::None => 0,
            }
        };

        DrainedAgents {
            acps,
            had_live_shell,
            background_count,
            parked_count,
            prewarm_count,
        }
    }

    /// Apply permission: Host policy + agent-home config + respawn when process flags change.
    pub async fn apply_permission_policy(
        &self,
        app: &AppHandle,
        policy_str: &str,
    ) -> Result<(), String> {
        let policy = PermissionPolicy::parse(policy_str);
        let settings = store::load_settings();
        let _ = crate::agent_prefs::sync_permission_to_agent_profile(
            &settings.session_data_mode,
            policy.as_str(),
        );

        let (need_respawn, live_sid) = {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                let prev = s.policy;
                s.policy = policy;
                s.meta.permission_policy = Some(policy.as_str().into());
                let _ = store::update_session_meta(&s.meta);
                // Any policy change can affect agent-side enforcement / --always-approve.
                (
                    prev != policy && s.acp.is_some(),
                    Some(s.app_session_id.clone()),
                )
            } else {
                (false, None)
            }
        };
        // Background turns keep using s.policy for auto-allow (P1-19).
        let background_respawn_ids: Vec<String> = {
            let mut bg = self.background.lock();
            bg.values_mut()
                .filter_map(|s| {
                    s.policy = policy;
                    s.meta.permission_policy = Some(policy.as_str().into());
                    let _ = store::update_session_meta(&s.meta);
                    s.acp.as_ref().map(|_| s.app_session_id.clone())
                })
                .collect()
        };
        for sid in background_respawn_ids {
            self.queue_pending_soft_respawn(&sid, "permission_policy");
        }
        {
            let removed: Vec<(String, ParkedAgent)> = {
                let mut parked = self.parked.lock();
                let stale: Vec<String> = parked
                    .iter()
                    .filter(|(_, p)| p.policy != policy)
                    .map(|(id, _)| id.clone())
                    .collect();
                let mut removed = Vec::with_capacity(stale.len());
                for id in stale {
                    // Remove while holding the map lock; process ownership is
                    // checked after the guard drops so the helper can inspect
                    // all tenant maps without self-deadlocking.
                    let Some(p) = parked.remove(&id) else {
                        continue;
                    };
                    removed.push((id, p));
                }
                removed
            };
            for (id, p) in removed {
                if self.has_other_process_tenant(&p.process_id, &id) {
                    tracing::info!(
                        session = %id,
                        process = %p.process_id,
                        "permission policy: removed parked entry, skip kill (co-tenant)"
                    );
                    continue;
                }
                let acp = p.acp;
                // Kill after drop to avoid holding the map lock across await.
                tokio::spawn(async move {
                    SessionManager::kill_acp_bounded(&acp).await;
                });
            }
        }
        if need_respawn {
            self.soft_respawn_with_reason(app, "permission_policy")
                .await;
            if let Some(sid) = live_sid {
                self.flush_pending_soft_respawn(app, &sid).await;
            }
        }
        Ok(())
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

    /// Drop warm processes that run on `provider_id` after its config changed
    /// or the provider was removed. Other chats keep their process.
    pub async fn invalidate_sessions_for_provider(
        &self,
        app: &AppHandle,
        provider_id: &str,
        reason: &str,
    ) {
        let provider_id = provider_id.trim();
        if provider_id.is_empty() {
            return;
        }
        let provider_id = provider_id.to_string();
        let session_ids = tauri::async_runtime::spawn_blocking(move || {
            store::load_sessions_index()
                .into_iter()
                .filter(|session| session.provider_id.as_deref() == Some(provider_id.as_str()))
                .map(|session| session.id)
                .collect::<Vec<_>>()
        })
        .await;
        let session_ids = match session_ids {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!("provider session invalidation lookup failed: {error}");
                return;
            }
        };
        for session_id in session_ids {
            self.invalidate_spawn_flags_for_session(app, &session_id, reason)
                .await;
        }
        self.retire_prewarm().await;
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
        let provider = crate::providers::existing_session_route(
            &crate::providers::session_route_provider_id(stored_provider.as_deref()),
            &model_id,
            true,
        );
        let agent_model = crate::providers::session_set_model_id_for(&provider, &model_id);
        // A model switch must not keep the previous model's window. Resolve
        // the target model's configured size and send it in the same
        // `session/set_model` call; custom providers fall back to the 1M
        // convenience default, an official model without a catalog window
        // leaves the CLI value.
        let window = if crate::providers::is_session_provider_official(&provider) {
            crate::models_catalog::effective_model_window(&agent_model)
        } else {
            crate::providers::provider_model_context_window(&provider, &agent_model)
        };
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
            if let Some(window) = window {
                if let Err(e) = acp.set_context_window_for(&sid, &agent_model, window).await {
                    // A relay may ignore `_meta.contextWindow`; still apply
                    // the model so the chat does not stay on the old one.
                    tracing::warn!(
                        target: "session",
                        "set_model context window soft-fail: {e}"
                    );
                    acp.set_model_for(&sid, &agent_model).await?;
                }
            } else {
                acp.set_model_for(&sid, &agent_model).await?;
            }
        }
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

    /// Soft-respawn when MCP enable prefs change so the next connect injects
    /// the updated `mcpServers` set (and agent-home config is re-read).
    ///
    /// Prefers a hot `_x.ai/session/update_mcp_servers` swap on a live Ready
    /// session — kills the process only when the hot path fails or the turn is
    /// busy (mid-turn swaps are deferred to the next connect injection).
    pub async fn apply_extensions_mcp_change(&self, app: &AppHandle) {
        let (hot_sid, hot_busy, cwd, custom_route) = {
            let guard = self.inner.lock();
            match guard.as_ref() {
                Some(s) if s.acp.as_ref().is_some_and(|c| c.is_alive()) => (
                    s.meta.agent_session_id.clone(),
                    Self::live_session_is_busy(s),
                    s.project_path.clone(),
                    s.acp.as_ref().is_some_and(|c| c.is_custom_route()),
                ),
                _ => (None, false, None, false),
            }
        };
        if let (Some(sid), false, Some(cwd)) = (hot_sid, hot_busy, cwd) {
            let app_sid = self.inner.lock().as_ref().map(|s| s.app_session_id.clone());
            let build_sid = app_sid.clone();
            let servers = tauri::async_runtime::spawn_blocking(move || {
                crate::extensions::build_session_mcp_servers(
                    Some(cwd.as_str()),
                    build_sid.as_deref(),
                    custom_route,
                )
            })
            .await
            .unwrap_or_else(|_| serde_json::json!([]));
            let acp = self.inner.lock().as_ref().and_then(|s| s.acp.clone());
            if let Some(acp) = acp {
                match acp.update_mcp_servers(&sid, servers).await {
                    Ok(_) => {
                        tracing::info!(
                            "extensions: MCP prefs changed — hot-swapped mcpServers on live agent sid={sid}"
                        );
                        if let Some(asid) = app_sid {
                            let _ = app.emit(
                                "session://mcp_hot_updated",
                                serde_json::json!({ "sessionId": asid }),
                            );
                        }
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

    /// 更新单会话的存储档位；忙碌中的 Agent session id 保留到 turn-end flush。
    // 回落路径的记账全部落在 stage_effort_change 内；不再返回"调用方需要
    // 立即做什么"的阶段值——进程重建由下一次 connect / turn-end flush 消费。
    fn stage_effort_change(
        &self,
        session_id: &str,
        stored_effort: &str,
        effective_effort: Option<&str>,
        changed: bool,
    ) -> Result<(), String> {
        let stored = stored_effort.trim().to_string();
        let effective = effective_effort.map(str::to_string);
        let mut found = false;

        {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut().filter(|s| s.app_session_id == session_id) {
                found = true;
                let needs_respawn = changed || s.effort.as_deref() != effective.as_deref();
                if needs_respawn {
                    if Self::live_session_is_busy(s) || s.acp.is_some() {
                        // mid-turn 或进程仍在：保留 stamp 到 connect / turn-end。
                        self.queue_pending_soft_respawn(session_id, "effort");
                    } else {
                        if let Err(error) = store::clear_session_agent_session_id(session_id) {
                            tracing::error!(
                                session = %session_id,
                                error = %error,
                                "failed to clear live agent session id for changed effort"
                            );
                            return Err(error);
                        }
                        s.meta.agent_session_id = None;
                    }
                }
                s.effort = effective.clone();
                s.meta.effort = Some(stored.clone());
                if let Err(error) = store::update_session_meta(&s.meta) {
                    tracing::warn!(
                        session = %session_id,
                        error = %error,
                        "failed to persist live session effort metadata"
                    );
                }
            }
        }

        // 背景 turn 忙碌时保留 stamp，直到 turn-end flush 完成路由更新。
        {
            let mut bg = self.background.lock();
            if let Some(s) = bg.get_mut(session_id) {
                found = true;
                let needs_respawn = changed || s.effort.as_deref() != effective.as_deref();
                if needs_respawn {
                    self.queue_pending_soft_respawn(session_id, "effort");
                }
                s.effort = effective.clone();
                s.meta.effort = Some(stored.clone());
                if let Err(error) = store::update_session_meta(&s.meta) {
                    tracing::warn!(
                        session = %session_id,
                        error = %error,
                        "failed to persist background session effort metadata"
                    );
                }
            }
        }

        // Parked 进程保持原样（其 effort 字段记录进程真实 spawn 值）；
        // 档位失配时只排队 pending，由下一次 connect / unpark 门控
        // 消费并冷启动——不在改档位瞬间杀后台预热进程。
        {
            let mut parked = self.parked.lock();
            if let Some(p) = parked.get_mut(session_id) {
                found = true;
                if p.effort.as_deref() != effective.as_deref() {
                    self.queue_pending_soft_respawn(session_id, "effort");
                }
                p.meta.effort = Some(stored.clone());
                if let Err(error) = store::update_session_meta(&p.meta) {
                    tracing::warn!(
                        session = %session_id,
                        error = %error,
                        "failed to persist parked session effort metadata"
                    );
                }
            }
        }

        if changed && !found {
            if let Err(error) = store::clear_session_agent_session_id(session_id) {
                tracing::error!(
                    session = %session_id,
                    error = %error,
                    "failed to clear untracked agent session id for changed effort"
                );
                return Err(error);
            }
        }
        Ok(())
    }

    /// Remove a pending respawn only when the chat is idle. A still-busy turn
    /// keeps the entry queued for the next turn-end flush.
    pub(super) fn take_pending_soft_respawn(&self, session_id: &str) -> Option<String> {
        let reason = { self.pending_soft_respawn.lock().remove(session_id) }?;
        let busy = self
            .with_session_mut(session_id, |s| Self::live_session_is_busy(s))
            .unwrap_or(false);
        if busy {
            self.queue_pending_soft_respawn(session_id, &reason);
            return None;
        }
        Some(reason)
    }

    /// Apply one chat's effective effort after prefs / model changes.
    ///
    /// `None` means the provider/model cannot express a reasoning effort, so
    /// the CLI spawns without `--reasoning-effort`. The stored value is kept
    /// in session meta so switching back to a supporting model restores it.
    pub async fn apply_effective_effort(
        &self,
        session_id: &str,
        stored_effort: &str,
        effective_effort: Option<&str>,
        effective_changed: bool,
    ) -> Result<(), String> {
        if let Some(effort) = effective_effort {
            let effort = effort.trim();
            if !crate::acp_client::is_spawnable_reasoning_effort(effort) {
                return Err(format!("invalid effort: {effort}"));
            }
        }
        // 热路径：live 空闲会话直接让 CLI 在本进程内换档（标准 ACP
        // `session/set_config_option`）。成功则保留进程与 resume id。
        if self
            .try_hot_effort_apply(session_id, stored_effort, effective_effort)
            .await
        {
            return Ok(());
        }
        self.stage_effort_change(
            session_id,
            stored_effort,
            effective_effort,
            effective_changed,
        )?;
        Ok(())
    }

    /// 尝试通过标准 ACP `session/set_config_option`（`configId:
    /// reasoning_effort`，纯字符串 value）在本进程内换档。仅作用于当前
    /// live、空闲、持有 agent id 且档位确实变化的目标会话；其余情况
    /// （draft / background / parked / mid-turn / 无 agent id / 档位不变 /
    /// 不支持推理）返回 false，由调用方走 stage 回落路径。
    ///
    /// value 直接透传用户配置的原始档位 id：CLI 允许自定义思考强度，
    /// 非法值由网关上游报错，Host 不在 RPC 档集层过滤。RPC 失败（含
    /// 上游拒绝）软失败回落 stage 路径（spawn flag 为权威）。记账
    /// （live 槽与 meta）保留原始 effective id，复用门控不感知 wire 映射。
    async fn try_hot_effort_apply(
        &self,
        session_id: &str,
        stored_effort: &str,
        effective_effort: Option<&str>,
    ) -> bool {
        let Some(effort) = effective_effort.map(str::trim).filter(|e| !e.is_empty()) else {
            return false;
        };
        let (acp, agent_sid, needs_change) = {
            let guard = self.inner.lock();
            let Some(s) = guard.as_ref().filter(|s| s.app_session_id == session_id) else {
                return false;
            };
            let Some(acp) = s.acp.clone() else {
                return false;
            };
            if !acp.is_alive() || Self::live_session_is_busy(s) {
                return false;
            }
            let Some(agent_sid) = s.meta.agent_session_id.clone() else {
                return false;
            };
            let needs_change = s.effort.as_deref() != Some(effort);
            (acp, agent_sid, needs_change)
        };
        if !needs_change {
            // 档位未变：直接记账返回，避免多余 RPC 与重启。
            self.finish_hot_effort_apply(session_id, stored_effort, effort);
            return true;
        }
        // value 原样透传用户配置的档位 id（含 none / max / 自定义 id）：
        // CLI 允许自定义思考强度，非法值由网关上游拒绝；RPC 软失败时
        // 回落 stage 路径（spawn flag 为权威）。
        let wire = effort;
        // 测试接缝：绕过真实 RPC，直接注入 set_config_option 结果。
        #[cfg(test)]
        {
            if let Some(result) = self.hot_effort_result.lock().take() {
                if result.is_err() {
                    return false;
                }
                self.finish_hot_effort_apply(session_id, stored_effort, effort);
                return true;
            }
        }
        match acp
            .set_config_option_str(&agent_sid, "reasoning_effort", wire)
            .await
        {
            Ok(()) => {
                tracing::info!(
                    session = %session_id,
                    effort = %effort,
                    wire = %wire,
                    "effort hot-applied via session/set_config_option (no respawn)"
                );
                self.finish_hot_effort_apply(session_id, stored_effort, effort);
                true
            }
            Err(e) => {
                tracing::info!(
                    session = %session_id,
                    error = %e,
                    "effort hot apply unavailable — lazy respawn queued"
                );
                false
            }
        }
    }

    /// 热路径成功后的记账：对齐 live 槽与持久化 meta，撤销已排队的
    /// effort 类重启（进程保留，会话连续性不变）。
    fn finish_hot_effort_apply(&self, session_id: &str, stored_effort: &str, effort: &str) {
        {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut().filter(|s| s.app_session_id == session_id) {
                s.effort = Some(effort.to_string());
                s.meta.effort = Some(stored_effort.to_string());
                let _ = store::update_session_meta(&s.meta);
            }
        }
        if self
            .pending_soft_respawn
            .lock()
            .get(session_id)
            .map(String::as_str)
            == Some("effort")
        {
            self.pending_soft_respawn.lock().remove(session_id);
        }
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
        let (acp, project_path, pending_options, tool_name, pending_rpc) = self
            .with_session_mut(&target, |s| {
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
        acp.respond_permission(rpc_id, outcome).await?;

        // Success path only: clear pending, cache session-allow, leave AwaitingPermission.
        let mut pending_emits = Vec::new();
        let mut pending_persists = Vec::new();
        let empty_run = self
            .with_session_mut(&target, |s| {
                if s.pending_permission_rpc_id == Some(rpc_id) {
                    s.pending_permission_rpc_id = None;
                    s.pending_permission_options = None;
                    s.pending_permission_tool_name = None;
                    s.pending_permission_ui = None;
                }
                if let Some(sk) = scope_to_cache {
                    s.allow_cache.allow(sk);
                    if crate::permission::should_widen_session_allow(s.policy) {
                        s.allow_cache.allow_tool_family(&tool_name);
                    }
                }
                if s.fsm.state() == SessionState::AwaitingPermission {
                    let _ = s.fsm.permission_resolved_continue();
                }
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
        self.with_session_mut(&target, |s| {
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
        let (live_acp, live_process_id) = {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                if s.app_session_id == session_id {
                    let process_id = s.process_id.clone();
                    let acp = s.acp.take();
                    s.continuity
                        .mark_unverified(crate::continuity::ContinuityReason::AgentChanged);
                    s.fsm.soft_disconnect();
                    s.process_id = String::new();
                    s.meta.agent_session_id = None;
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
        Self::emit_state(app, &self.snapshot());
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
pub(crate) mod recycle_tests {
    use super::*;
    use std::time::Instant;

    use crate::journal_throttle::JournalWriteThrottle;
    use crate::permission::SessionAllowCache;
    use crate::session_fsm::SessionFsm;
    use crate::store::SessionMeta;

    #[test]
    fn session_is_busy_is_false_when_untracked() {
        let mgr = SessionManager::new();
        assert!(!mgr.session_is_busy("missing"));
    }

    #[test]
    fn mid_turn_effort_changes_keep_the_running_turn() {
        // Arrange — a live agent is streaming an answer for this chat
        let mgr = SessionManager::new();
        let mut live = ready_session("sess-effort", "proc-effort", "agent-effort", "official");
        let _ = live.fsm.begin_stream();
        live.prompt_in_flight = true;
        *mgr.inner.lock() = Some(live);

        // Assert — effort retuning must defer to turn end, not kill the turn
        assert!(mgr.session_is_busy("sess-effort"));
        let guard = mgr.inner.lock();
        let live = guard.as_ref().expect("live session");
        assert!(SessionManager::should_preserve_live_process(live));
        drop(guard);
        assert!(!mgr.pending_soft_respawn.lock().contains_key("sess-effort"));
    }

    #[test]
    fn busy_route_invalidation_keeps_agent_session_id_until_turn_end() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let home = std::env::temp_dir().join(format!(
            "grok-app-busy-route-invalidation-{}",
            uuid::Uuid::new_v4()
        ));
        let previous = std::env::var_os("GROK_APP_HOME");
        std::env::set_var("GROK_APP_HOME", &home);
        let _ = crate::paths::ensure_app_dirs();
        let mgr = SessionManager::new();
        let mut live = ready_session("sess-route", "proc-route", "agent-route", "relay");
        let _ = live.fsm.begin_stream();
        live.prompt_in_flight = true;
        crate::store::save_sessions_index(std::slice::from_ref(&live.meta)).expect("seed session");
        *mgr.inner.lock() = Some(live);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");

        runtime.block_on(mgr.invalidate_spawn_flags_inner(None, "sess-route", "session_provider"));

        assert_eq!(
            mgr.pending_soft_respawn
                .lock()
                .get("sess-route")
                .map(String::as_str),
            Some("session_provider")
        );
        {
            let guard = mgr.inner.lock();
            assert_eq!(
                guard
                    .as_ref()
                    .expect("live session")
                    .meta
                    .agent_session_id
                    .as_deref(),
                Some("agent-route")
            );
        }
        assert_eq!(
            crate::store::load_sessions_index()[0]
                .agent_session_id
                .as_deref(),
            Some("agent-route")
        );

        match previous {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn mid_turn_effort_change_queues_until_turn_end_and_leaves_other_sessions() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "grok-app-effort-stage-{}-{}",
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

        let mgr = SessionManager::new();
        let mut live = ready_session("sess-a", "proc-a", "agent-a", "relay");
        live.effort = Some("high".into());
        live.meta.effort = Some("high".into());
        let _ = live.fsm.begin_stream();
        live.prompt_in_flight = true;
        let mut other = ready_session("sess-b", "proc-b", "agent-b", "official");
        other.effort = Some("medium".into());
        other.meta.effort = Some("medium".into());
        crate::store::save_sessions_index(&[live.meta.clone(), other.meta.clone()])
            .expect("seed sessions");
        *mgr.inner.lock() = Some(live);
        mgr.background.lock().insert("sess-b".into(), other);

        // Act — the effective id changes while the live turn is still running
        mgr.stage_effort_change("sess-a", "low", Some("low"), true)
            .expect("stage effort change");

        // Assert — the turn is untouched; the respawn waits for turn end
        assert!(mgr.session_is_busy("sess-a"));
        {
            let guard = mgr.inner.lock();
            let s = guard.as_ref().expect("live session");
            assert_eq!(s.effort.as_deref(), Some("low"));
            assert_eq!(s.meta.effort.as_deref(), Some("low"));
            assert!(s.prompt_in_flight);
            assert!(matches!(s.fsm.state(), SessionState::Streaming));
            assert_eq!(s.meta.agent_session_id.as_deref(), Some("agent-a"));
        }
        assert!(mgr.pending_soft_respawn.lock().contains_key("sess-a"));

        // Unrelated background session keeps its process and preference.
        {
            let bg = mgr.background.lock();
            let s = bg.get("sess-b").expect("background session");
            assert_eq!(s.effort.as_deref(), Some("medium"));
            assert_eq!(s.meta.effort.as_deref(), Some("medium"));
            assert_eq!(s.meta.agent_session_id.as_deref(), Some("agent-b"));
        }
        assert!(!mgr.pending_soft_respawn.lock().contains_key("sess-b"));

        // Still busy: the queued respawn stays parked.
        assert!(mgr.take_pending_soft_respawn("sess-a").is_none());
        assert!(mgr.pending_soft_respawn.lock().contains_key("sess-a"));
        {
            let guard = mgr.inner.lock();
            assert_eq!(
                guard
                    .as_ref()
                    .expect("live session")
                    .meta
                    .agent_session_id
                    .as_deref(),
                Some("agent-a")
            );
        }

        // 回合结束后取出原因；若新回合抢先开始，flush 必须保留 session id。
        {
            let mut guard = mgr.inner.lock();
            let s = guard.as_mut().expect("live session");
            s.prompt_in_flight = false;
            let _ = s.fsm.end_stream();
        }
        assert_eq!(
            mgr.take_pending_soft_respawn("sess-a").as_deref(),
            Some("effort")
        );
        assert!(!mgr.pending_soft_respawn.lock().contains_key("sess-a"));
        {
            let mut guard = mgr.inner.lock();
            let s = guard.as_mut().expect("live session");
            assert_eq!(s.meta.agent_session_id.as_deref(), Some("agent-a"));
            s.prompt_in_flight = true;
            let _ = s.fsm.begin_stream();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        assert!(!runtime.block_on(mgr.detach_live_for_soft_respawn("effort")));
        assert!(mgr.pending_soft_respawn.lock().contains_key("sess-a"));
        {
            let guard = mgr.inner.lock();
            assert_eq!(
                guard
                    .as_ref()
                    .expect("live session")
                    .meta
                    .agent_session_id
                    .as_deref(),
                Some("agent-a")
            );
        }

        // 下一回合结束后，在同一空闲检查中清除 agent id 并软重启。
        {
            let mut guard = mgr.inner.lock();
            let s = guard.as_mut().expect("live session");
            s.prompt_in_flight = false;
            let _ = s.fsm.end_stream();
        }
        assert_eq!(
            mgr.take_pending_soft_respawn("sess-a").as_deref(),
            Some("effort")
        );
        assert!(!runtime.block_on(mgr.detach_live_for_soft_respawn("effort")));
        assert!(!mgr.pending_soft_respawn.lock().contains_key("sess-a"));
        {
            let guard = mgr.inner.lock();
            assert!(guard
                .as_ref()
                .expect("live session")
                .meta
                .agent_session_id
                .is_none());
        }

        match previous {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn idle_background_effort_change_flushes_before_reuse() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!(
            "grok-app-background-effort-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let previous = std::env::var_os("GROK_APP_HOME");
        std::env::set_var("GROK_APP_HOME", &home);
        let _ = crate::paths::ensure_app_dirs();

        let mgr = SessionManager::new();
        let background = ready_session("sess-bg", "proc-bg", "agent-bg", "relay");
        crate::store::save_sessions_index(std::slice::from_ref(&background.meta))
            .expect("seed session");
        mgr.background.lock().insert("sess-bg".into(), background);

        mgr.stage_effort_change("sess-bg", "low", Some("low"), true)
            .expect("stage effort change");
        assert_eq!(
            mgr.take_pending_soft_respawn("sess-bg").as_deref(),
            Some("effort")
        );

        {
            let mut background = mgr.background.lock();
            let session = background.get_mut("sess-bg").expect("background session");
            session.prompt_in_flight = true;
            let _ = session.fsm.begin_stream();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        runtime.block_on(mgr.flush_non_live_pending_soft_respawn(
            "sess-bg",
            "effort".into(),
            false,
        ));
        assert!(mgr.pending_soft_respawn.lock().contains_key("sess-bg"));
        assert_eq!(
            mgr.background.lock()["sess-bg"]
                .meta
                .agent_session_id
                .as_deref(),
            Some("agent-bg")
        );

        {
            let mut background = mgr.background.lock();
            let session = background.get_mut("sess-bg").expect("background session");
            session.prompt_in_flight = false;
            let _ = session.fsm.end_stream();
        }
        assert_eq!(
            mgr.take_pending_soft_respawn("sess-bg").as_deref(),
            Some("effort")
        );
        runtime.block_on(mgr.flush_non_live_pending_soft_respawn(
            "sess-bg",
            "effort".into(),
            false,
        ));
        assert!(!mgr.pending_soft_respawn.lock().contains_key("sess-bg"));
        assert!(!mgr.background.lock().contains_key("sess-bg"));
        assert!(crate::store::load_sessions_index()[0]
            .agent_session_id
            .is_none());

        match previous {
            Some(value) => std::env::set_var("GROK_APP_HOME", value),
            None => std::env::remove_var("GROK_APP_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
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
    fn queued_effort_reason_survives_other_respawn_reasons() {
        let mgr = SessionManager::new();

        mgr.queue_pending_soft_respawn("session-a", "effort");
        mgr.queue_pending_soft_respawn("session-a", "permission_policy");
        assert_eq!(
            mgr.pending_soft_respawn
                .lock()
                .get("session-a")
                .map(String::as_str),
            Some("effort")
        );

        mgr.queue_pending_soft_respawn("session-b", "permission_policy");
        mgr.queue_pending_soft_respawn("session-b", "effort");
        assert_eq!(
            mgr.pending_soft_respawn
                .lock()
                .get("session-b")
                .map(String::as_str),
            Some("effort")
        );
    }

    #[test]
    fn set_model_retunes_only_the_live_target_session() {
        let _home = crate::test_support::TestAppHome::new("set-model-scope");

        let mgr = SessionManager::new();
        let mut fsm = SessionFsm::new();
        let _ = fsm.start_connect();
        let _ = fsm.handshake_ok();
        let now = Instant::now();
        *mgr.inner.lock() = Some(LiveSession {
            app_session_id: "session-1".into(),
            process_id: "process-1".into(),
            meta: SessionMeta {
                remote_im: None,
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
            project_path: None,
            allow_cache: SessionAllowCache::default(),
            policy: PermissionPolicy::default(),
            provider_retry_attempt: 0,
            provider_retry_aborted: false,
            last_provider_retry: None,
            continuity: crate::continuity::ContinuityCheckpoint::default(),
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
            deferred_prompt_complete: None,
            tools_this_turn: 0,
            saw_model_output: false,
            prompt_in_flight: false,
            sent_prompt_this_visit: false,
            pending_stream_emit: None,
            stream_emit_flush_gen: 0,
            stream_emit_timer_armed: false,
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
    }

    // ───────────── set_config_option 热路径（免重启换档） ─────────────
    // 直接驱动 try_hot_effort_apply / stage_effort_change：apply_effective_effort
    // 仅做编排（tauri AppHandle 无法在单测中构造，见文件头注释）。

    fn hot_effort_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
    }

    fn isolated_hot_home(tag: &str) -> crate::test_support::TestAppHome {
        crate::test_support::TestAppHome::new(&format!("hot-effort-{tag}"))
    }

    /// 热路径成功：进程保留、effort 对齐、无 pending 重启、resume id 不清。
    /// vendor 原始 id（balanced）经 canonical 映射后 RPC 成功，记账保留原始 id。
    #[test]
    fn hot_effort_apply_keeps_process_and_clears_pending_effort_marker() {
        let _home = isolated_hot_home("ok");
        let mgr = SessionManager::new();
        let mut live = ready_session("hot-ok", "proc-hot", "agent-hot", "relay");
        live.effort = Some("low".into());
        live.acp = Some(crate::acp_client::AcpClient::test_stub(true));
        *mgr.inner.lock() = Some(live);
        // 预置一个早前排队但尚未消费的 effort 重启，热成功后应撤销。
        mgr.pending_soft_respawn
            .lock()
            .insert("hot-ok".into(), "effort".into());
        *mgr.hot_effort_result.lock() = Some(Ok(()));

        let rt = hot_effort_runtime();
        assert!(rt.block_on(mgr.try_hot_effort_apply("hot-ok", "balanced", Some("balanced"))));

        let guard = mgr.inner.lock();
        let s = guard.as_ref().expect("live kept");
        assert!(s.acp.as_ref().is_some_and(|c| c.is_alive()), "进程保留");
        assert_eq!(
            s.effort.as_deref(),
            Some("balanced"),
            "记账保留原始 effective id"
        );
        assert_eq!(s.meta.effort.as_deref(), Some("balanced"));
        assert_eq!(
            s.meta.agent_session_id.as_deref(),
            Some("agent-hot"),
            "resume id 保留"
        );
        drop(guard);
        assert!(
            !mgr.pending_soft_respawn.lock().contains_key("hot-ok"),
            "热成功撤销 pending effort 重启"
        );
    }

    /// 热路径失败（旧 CLI / 档位不在菜单）：回落惰性失效，同样不杀进程。
    #[test]
    fn hot_effort_failure_falls_back_to_lazy_pending_without_kill() {
        let _home = isolated_hot_home("err");
        let mgr = SessionManager::new();
        let mut live = ready_session("hot-err", "proc-err", "agent-err", "relay");
        live.effort = Some("low".into());
        live.acp = Some(crate::acp_client::AcpClient::test_stub(true));
        *mgr.inner.lock() = Some(live);
        *mgr.hot_effort_result.lock() = Some(Err("unknown reasoning_effort value".into()));

        let rt = hot_effort_runtime();
        assert!(!rt.block_on(mgr.try_hot_effort_apply("hot-err", "high", Some("high"))));

        mgr.stage_effort_change("hot-err", "high", Some("high"), true)
            .expect("stage");
        let guard = mgr.inner.lock();
        let s = guard.as_ref().expect("live kept");
        assert!(
            s.acp.as_ref().is_some_and(|c| c.is_alive()),
            "回落也不杀进程"
        );
        drop(guard);
        assert_eq!(
            mgr.pending_soft_respawn
                .lock()
                .get("hot-err")
                .map(String::as_str),
            Some("effort"),
            "回落路径只排队标记"
        );
    }

    /// mid-turn：热路径跳过（即使 RPC 可用），排队等待 turn-end flush。
    #[test]
    fn hot_effort_skipped_while_mid_turn() {
        let _home = isolated_hot_home("busy");
        let mgr = SessionManager::new();
        let mut live = ready_session("hot-busy", "proc-busy", "agent-busy", "relay");
        live.effort = Some("low".into());
        live.acp = Some(crate::acp_client::AcpClient::test_stub(true));
        let _ = live.fsm.begin_stream();
        live.prompt_in_flight = true;
        *mgr.inner.lock() = Some(live);
        *mgr.hot_effort_result.lock() = Some(Ok(()));

        let rt = hot_effort_runtime();
        assert!(!rt.block_on(mgr.try_hot_effort_apply("hot-busy", "none", Some("none"))));

        mgr.stage_effort_change("hot-busy", "none", Some("none"), true)
            .expect("stage");
        assert_eq!(
            mgr.pending_soft_respawn
                .lock()
                .get("hot-busy")
                .map(String::as_str),
            Some("effort"),
            "mid-turn 排队到 turn end"
        );
    }

    /// `none` / `max` / 自定义 id 原样透传 RPC：不再经固定档集过滤，
    /// 非法值由网关上游拒绝（RPC 失败时回落 stage 路径）。
    #[test]
    fn hot_effort_passes_raw_ids_through_to_rpc() {
        let _home = isolated_hot_home("wire");
        let mgr = SessionManager::new();
        let mut live = ready_session("hot-wire", "proc-wire", "agent-wire", "relay");
        live.effort = Some("low".into());
        live.acp = Some(crate::acp_client::AcpClient::test_stub(true));
        *mgr.inner.lock() = Some(live);
        // 注入 Ok 结果证明档位原样抵达 RPC 接缝（未被档集过滤拦截）。
        *mgr.hot_effort_result.lock() = Some(Ok(()));

        let rt = hot_effort_runtime();
        assert!(rt.block_on(mgr.try_hot_effort_apply("hot-wire", "none", Some("none"))));
        assert!(
            mgr.hot_effort_result.lock().is_none(),
            "RPC 接缝被消费（none 未被过滤）"
        );

        // 换回 max：同样直达 RPC。
        mgr.inner.lock().as_mut().unwrap().effort = Some("low".into());
        *mgr.hot_effort_result.lock() = Some(Ok(()));
        assert!(rt.block_on(mgr.try_hot_effort_apply("hot-wire", "max", Some("max"))));
        assert!(mgr.hot_effort_result.lock().is_none());

        // 自定义档位 id 同样透传。
        mgr.inner.lock().as_mut().unwrap().effort = Some("low".into());
        *mgr.hot_effort_result.lock() = Some(Ok(()));
        assert!(rt.block_on(mgr.try_hot_effort_apply("hot-wire", "tier.2", Some("tier.2"))));
        assert!(mgr.hot_effort_result.lock().is_none());
    }

    /// 网关上游拒绝自定义/非法档位：RPC 失败软回落 stage 路径，不杀进程。
    #[test]
    fn hot_effort_upstream_rejection_falls_back_to_stage() {
        let _home = isolated_hot_home("rej");
        let mgr = SessionManager::new();
        let mut live = ready_session("hot-rej", "proc-rej", "agent-rej", "relay");
        live.effort = Some("low".into());
        live.acp = Some(crate::acp_client::AcpClient::test_stub(true));
        *mgr.inner.lock() = Some(live);
        *mgr.hot_effort_result.lock() = Some(Err("unknown reasoning_effort value".into()));

        let rt = hot_effort_runtime();
        assert!(!rt.block_on(mgr.try_hot_effort_apply("hot-rej", "tier.9", Some("tier.9"))));
        assert!(
            mgr.inner
                .lock()
                .as_ref()
                .is_some_and(|s| s.acp.as_ref().is_some_and(|c| c.is_alive())),
            "回落不杀进程"
        );
    }

    /// 档位不变：不发 RPC，也不产生任何重启标记。
    #[test]
    fn hot_effort_no_change_is_a_noop() {
        let _home = isolated_hot_home("same");
        let mgr = SessionManager::new();
        let mut live = ready_session("hot-same", "proc-same", "agent-same", "relay");
        live.effort = Some("low".into());
        live.acp = Some(crate::acp_client::AcpClient::test_stub(true));
        *mgr.inner.lock() = Some(live);

        let rt = hot_effort_runtime();
        assert!(rt.block_on(mgr.try_hot_effort_apply("hot-same", "low", Some("low"))));
        assert!(mgr.pending_soft_respawn.lock().is_empty());
    }

    pub(crate) fn ready_session(
        id: &str,
        process_id: &str,
        agent_id: &str,
        provider_id: &str,
    ) -> LiveSession {
        let mut fsm = SessionFsm::new();
        let _ = fsm.start_connect();
        let _ = fsm.handshake_ok();
        let now = Instant::now();
        LiveSession {
            app_session_id: id.into(),
            process_id: process_id.into(),
            meta: SessionMeta {
                remote_im: None,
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
            project_path: None,
            allow_cache: SessionAllowCache::default(),
            policy: PermissionPolicy::default(),
            provider_retry_attempt: 0,
            provider_retry_aborted: false,
            last_provider_retry: None,
            continuity: crate::continuity::ContinuityCheckpoint::default(),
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
            deferred_prompt_complete: None,
            tools_this_turn: 0,
            saw_model_output: false,
            prompt_in_flight: false,
            sent_prompt_this_visit: false,
            pending_stream_emit: None,
            stream_emit_flush_gen: 0,
            stream_emit_timer_armed: false,
            last_tool_heartbeat_emit: None,
        }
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
