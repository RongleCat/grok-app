//! Live ACP event pump handler.

use std::sync::Arc;

use tauri::{AppHandle, Emitter};
use uuid::Uuid;

use crate::acp_client::{
    provider_retry_abort_error, provider_retry_abort_rpc_message, should_abort_provider_retry_ex,
    AcpEvent, PermissionOutcome, StreamKind, HOST_PROVIDER_MAX_RETRIES,
};
use crate::permission::{
    coerce_wire_option_id_for_tool, extract_shell_command, may_auto_allow, may_auto_deny,
    permission_path_target, permission_preview_text, resolve_reject_option_id, scope_key,
};
use crate::session_fsm::SessionState;
use crate::store::{self, ChatMessageStored};

use super::*;

const CHILD_SESSION_ID_MAX_CHARS: usize = 512;
const SUBAGENT_TEXT_MAX_CHARS: usize = 16_000;
const SUBAGENT_TEXT_MAX_BYTES: usize = 32_768;
const CHILD_TOOL_MAX_DEPTH: usize = 6;
const CHILD_TOOL_MAX_ITEMS: usize = 16;
const CHILD_TOOL_JSON_TEXT_BUDGET: usize = 512;
const CHILD_TOOL_FIELD_MAX_BYTES: usize = 256;
const CHILD_TOOL_KEY_MAX_BYTES: usize = 24;

fn bounded_tool_field(text: &str) -> String {
    let marker = "… [truncated]";
    if text.len() <= CHILD_TOOL_FIELD_MAX_BYTES {
        return text.to_string();
    }
    let mut end = text.len().min(CHILD_TOOL_FIELD_MAX_BYTES - marker.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], marker)
}

fn bounded_tool_key(key: &str) -> String {
    let marker = "…";
    if key.len() <= CHILD_TOOL_KEY_MAX_BYTES {
        return key.to_string();
    }
    let mut end = key.len().min(CHILD_TOOL_KEY_MAX_BYTES - marker.len());
    while !key.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &key[..end], marker)
}

fn unique_truncation_key(values: &serde_json::Map<String, serde_json::Value>) -> String {
    (0..=CHILD_TOOL_MAX_ITEMS)
        .map(|index| {
            if index == 0 {
                "… [truncated]".to_string()
            } else {
                format!("… [truncated {index}]")
            }
        })
        .find(|key| !values.contains_key(key))
        .expect("bounded tool object has room for a unique truncation key")
}

fn bounded_tool_value(
    value: &serde_json::Value,
    depth: usize,
    items: &mut usize,
    text_budget: &mut usize,
) -> serde_json::Value {
    use serde_json::Value;

    if depth >= CHILD_TOOL_MAX_DEPTH || *items >= CHILD_TOOL_MAX_ITEMS {
        return Value::String("… [truncated]".into());
    }
    *items += 1;
    match value {
        Value::String(text) => {
            let mut end = text.len().min(*text_budget);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            *text_budget -= end;
            if end < text.len() {
                Value::String(format!("{}… [truncated]", &text[..end]))
            } else {
                value.clone()
            }
        }
        Value::Array(values) => {
            let limit = CHILD_TOOL_MAX_ITEMS
                .saturating_sub(*items)
                .saturating_sub(1);
            let mut bounded = values
                .iter()
                .take(limit)
                .map(|item| bounded_tool_value(item, depth + 1, items, text_budget))
                .collect::<Vec<_>>();
            if values.len() > limit {
                if *items < CHILD_TOOL_MAX_ITEMS {
                    bounded.push(Value::String("… [truncated]".into()));
                    *items += 1;
                } else if !bounded.is_empty() {
                    bounded.pop();
                    bounded.push(Value::String("… [truncated]".into()));
                }
            }
            Value::Array(bounded)
        }
        Value::Object(values) => {
            let mut bounded = serde_json::Map::new();
            let limit = CHILD_TOOL_MAX_ITEMS
                .saturating_sub(*items)
                .saturating_sub(1);
            let mut key_collision = false;
            for (key, item) in values.iter().take(limit) {
                if *items >= CHILD_TOOL_MAX_ITEMS {
                    break;
                }
                let key = bounded_tool_key(key);
                if bounded.contains_key(&key) {
                    key_collision = true;
                    continue;
                }
                bounded.insert(key, bounded_tool_value(item, depth + 1, items, text_budget));
            }
            if (values.len() > limit || key_collision) && *items < CHILD_TOOL_MAX_ITEMS {
                let message = if key_collision {
                    "keys omitted because truncated keys collided"
                } else {
                    "items omitted"
                };
                let marker_key = unique_truncation_key(&bounded);
                bounded.insert(marker_key, Value::String(message.into()));
                *items += 1;
            } else if key_collision || values.len() > limit {
                if let Some(last_key) = bounded.keys().next_back().cloned() {
                    bounded.remove(&last_key);
                    let marker_key = unique_truncation_key(&bounded);
                    let message = if key_collision {
                        "keys omitted because truncated keys collided"
                    } else {
                        "items omitted"
                    };
                    bounded.insert(marker_key, Value::String(message.into()));
                }
            }
            Value::Object(bounded)
        }
        _ => value.clone(),
    }
}

fn child_tool_value_text(
    value: &serde_json::Value,
    items: &mut usize,
    budget: &mut usize,
) -> String {
    fn fit_budget(text: &str, budget: &mut usize) -> String {
        if text.len() <= *budget {
            *budget -= text.len();
            return text.to_string();
        }
        let marker = "... [truncated]";
        let prefix_budget = (*budget).saturating_sub(marker.len());
        let mut end = prefix_budget.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let marker_end = (*budget).min(marker.len());
        let result = format!("{}{}", &text[..end], &marker[..marker_end]);
        *budget = 0;
        result
    }

    match value {
        serde_json::Value::String(text) => fit_budget(text, budget),
        serde_json::Value::Null => String::new(),
        other => {
            let mut source_budget = *budget;
            let normalized = bounded_tool_value(other, 0, items, &mut source_budget);
            let serialized = serde_json::to_string_pretty(&normalized)
                .unwrap_or_else(|_| "… [truncated]".into());
            fit_budget(&serialized, budget)
        }
    }
}

fn bounded_subagent_text(text: &str) -> (String, bool) {
    let mut start = text.len();
    let mut bytes = 0;
    for (chars, (index, character)) in text.char_indices().rev().enumerate() {
        if chars == SUBAGENT_TEXT_MAX_CHARS
            || bytes + character.len_utf8() > SUBAGENT_TEXT_MAX_BYTES
        {
            break;
        }
        start = index;
        bytes += character.len_utf8();
    }
    (text[start..].to_string(), start > 0)
}

/// Lock-free work returned by a stream chunk application, committed after
/// the session guard is dropped.
pub(super) struct StreamApplyOutcome {
    need_schedule: Option<(String, u64, u64)>,
    pending_journal: Option<PendingStreamJournalFlush>,
    pending_emits: Vec<StreamEmitPayload>,
}

impl SessionManager {
    pub(super) fn record_child_route(
        &self,
        process_id: &str,
        app_session_id: &str,
        sub: &crate::acp_client::SubagentUpdate,
    ) {
        let Some(child_session_id) = sub
            .child_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.chars().count() <= CHILD_SESSION_ID_MAX_CHARS)
        else {
            return;
        };
        let mut routes = self.child_sessions.lock();
        let total: usize = routes.values().map(HashMap::len).sum();
        let children = routes.entry(process_id.to_string()).or_default();
        if total < 1024 || children.contains_key(child_session_id) {
            let existing = children.insert(
                child_session_id.to_string(),
                ChildSessionRoute {
                    app_session_id: app_session_id.to_string(),
                    subagent_id: sub.subagent_id.clone(),
                },
            );
            if existing.is_none() {
                self.child_route_count
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    fn child_route(&self, process_id: &str, agent_session_id: &str) -> Option<ChildSessionRoute> {
        let routes = self.child_sessions.lock();
        routes
            .get(process_id)
            .and_then(|children| children.get(agent_session_id))
            .cloned()
    }

    fn remove_process_child_routes(&self, process_id: &str) {
        let removed = self
            .child_sessions
            .lock()
            .remove(process_id)
            .map_or(0, |children| children.len());
        if removed > 0 {
            self.child_route_count
                .fetch_sub(removed, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(super) fn remove_session_child_routes(&self, app_session_id: &str) {
        let mut routes = self.child_sessions.lock();
        let mut removed = 0usize;
        for children in routes.values_mut() {
            let before = children.len();
            children.retain(|_, route| route.app_session_id != app_session_id);
            removed += before - children.len();
        }
        routes.retain(|_, children| !children.is_empty());
        if removed > 0 {
            self.child_route_count
                .fetch_sub(removed, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn route_child_text(
        &self,
        app: &AppHandle,
        process_id: &str,
        session_id: Option<&str>,
        ev: &AcpEvent,
    ) -> bool {
        if self
            .child_route_count
            .load(std::sync::atomic::Ordering::Relaxed)
            == 0
        {
            return matches!(ev, AcpEvent::SubagentUserMessage);
        }
        if let Some(payload) = session_id.and_then(|agent_session_id| {
            self.child_activity_payload(process_id, agent_session_id, ev)
        }) {
            let _ = app.emit("session://subagent-activity", payload);
            return true;
        }
        matches!(ev, AcpEvent::SubagentUserMessage)
    }

    fn child_activity_payload(
        &self,
        process_id: &str,
        agent_session_id: &str,
        ev: &AcpEvent,
    ) -> Option<serde_json::Value> {
        let route = self.child_route(process_id, agent_session_id)?;
        let payload = match ev {
            AcpEvent::Stream {
                done: true, text, ..
            } if text.is_empty() => Some(("boundary", "", None, None)),
            AcpEvent::Stream {
                kind: StreamKind::Assistant,
                text,
                message_id,
                ..
            } => Some(("assistant", text.as_str(), message_id.as_deref(), None)),
            AcpEvent::Stream {
                kind: StreamKind::Thought,
                text,
                message_id,
                ..
            } => Some(("thought", text.as_str(), message_id.as_deref(), None)),
            AcpEvent::ToolCall {
                tool_call_id,
                title,
                status,
                raw,
                ..
            } => {
                let input = raw.get("rawInput").or_else(|| raw.get("input"));
                let output = raw.get("rawOutput").or_else(|| raw.get("output"));
                let mut items = 0;
                let mut budget = CHILD_TOOL_JSON_TEXT_BUDGET;
                let input =
                    input.map(|value| child_tool_value_text(value, &mut items, &mut budget));
                let output =
                    output.map(|value| child_tool_value_text(value, &mut items, &mut budget));
                let bounded_title = bounded_tool_field(title);
                let status = bounded_tool_field(status);
                let data = serde_json::json!({
                    "toolCallId": bounded_tool_field(tool_call_id),
                    "title": bounded_title,
                    "status": status,
                    "input": input,
                    "output": output,
                });
                Some(("tool", "", None, Some(data)))
            }
            _ => return None,
        };
        let (kind, text, message_id, details) = payload?;
        let (text, truncated) = bounded_subagent_text(text);
        let mut event = serde_json::json!({
            "sessionId": route.app_session_id,
            "childId": route.subagent_id,
            "childSessionId": agent_session_id,
            "kind": kind,
            "text": text,
            "truncated": truncated,
        });
        if let Some(message_id) = message_id {
            event["messageId"] = serde_json::json!(message_id);
        }
        if let Some(details) = details {
            event.as_object_mut()?.extend(details.as_object()?.clone());
        }
        Some(event)
    }

    /// App session of a parked chat that should wake for this follow-up.
    ///
    /// A cue does not wake it. An end wakes it only when that prompt is already
    /// armed. The route-drop path and the live-slot mismatch path both call this.
    pub(super) fn parked_session_for_followup(
        &self,
        process_id: &str,
        agent_session: Option<&str>,
        ev: &AcpEvent,
    ) -> Option<String> {
        let wire = match ev {
            AcpEvent::WorkflowFollowup(wire) => wire,
            _ => return None,
        };
        let agent = agent_session?;
        let sid = self
            .parked
            .lock()
            .values()
            .find(|p| {
                p.process_id == process_id && p.meta.agent_session_id.as_deref() == Some(agent)
            })
            .map(|p| p.app_session_id.clone())?;
        let armed = crate::workflow_followup::armed_prompt(&sid);
        crate::workflow_followup::requeues_parked(wire, armed.as_deref()).then_some(sid)
    }

    /// Move a parked chat to background and apply the follow-up.
    /// False means this event is not that case; the caller drops it.
    fn try_adopt_parked_followup(
        &self,
        app: &AppHandle,
        process_id: &str,
        agent_session: Option<&str>,
        ev: &AcpEvent,
    ) -> bool {
        let Some(sid) = self.parked_session_for_followup(process_id, agent_session, ev) else {
            return false;
        };
        let delivered = self.requeue_parked_as_background(&sid) || self.is_live_session(&sid);
        if !delivered {
            return false;
        }
        if let AcpEvent::WorkflowFollowup(wire) = ev {
            self.handle_workflow_followup(app, &sid, wire.clone());
        }
        true
    }

    /// Apply one stream chunk to the focused live session under its lock.
    /// Returns `None` when the chunk is dropped (load replay / missing slot).
    fn apply_live_stream_chunk(
        s: &mut LiveSession,
        kind: StreamKind,
        message_id: Option<String>,
        text: String,
        done: bool,
    ) -> Option<StreamApplyOutcome> {
        Self::apply_stream_chunk(s, kind, message_id, text, done, false)
    }

    /// Same state transition for a background session (only emit/journal rules
    /// and diagnostics differ from the focused slot).
    pub(super) fn apply_background_stream_chunk(
        s: &mut LiveSession,
        kind: StreamKind,
        message_id: Option<String>,
        text: String,
        done: bool,
    ) -> Option<StreamApplyOutcome> {
        Self::apply_stream_chunk(s, kind, message_id, text, done, true)
    }

    fn apply_stream_chunk(
        s: &mut LiveSession,
        kind: StreamKind,
        message_id: Option<String>,
        text: String,
        done: bool,
        background_slot: bool,
    ) -> Option<StreamApplyOutcome> {
        // Replay guard: on session resume (`session/load`) the CLI replays the
        // past transcript as agent_message_chunk notifications.
        if Self::is_session_load_replay(s) {
            if background_slot {
                tracing::warn!(
                    "background stream chunk dropped after turn close sid={} fsm={:?} len={}",
                    s.app_session_id,
                    s.fsm.state(),
                    text.len()
                );
            } else {
                tracing::debug!(
                    "acp stream dropped: no prompt in flight (fsm={:?}) — replay",
                    s.fsm.state()
                );
            }
            return None;
        }
        // Agent resumed talking after an early prompt_complete — re-open the
        // turn so the tail is captured and shown.
        if s.fsm.state() == SessionState::Ready && s.fsm.begin_stream().is_ok() && !background_slot
        {
            tracing::info!(
                "acp turn re-opened: chunk after early prompt_complete sid={}",
                s.app_session_id
            );
        }
        Self::touch_stream_progress_locked(s);
        Self::ensure_stream_message_id(s, kind, message_id);
        let thought_phase = match kind {
            StreamKind::Thought => {
                let phase = if s.stream_last_was_assistant {
                    if !s.stream_thought.is_empty() {
                        s.stream_thought.push_str("\n\n⟪phase⟫\n\n");
                    }
                    s.stream_last_was_assistant = false;
                    "new"
                } else if s.stream_thought.is_empty() {
                    "open"
                } else {
                    "continue"
                };
                s.stream_thought.push_str(&text);
                phase
            }
            StreamKind::Assistant => {
                s.stream_buf.push_str(&text);
                if !text.trim().is_empty() {
                    s.stream_last_was_assistant = true;
                    s.saw_model_output = true;
                }
                "none"
            }
        };
        let emit_done = done
            && (background_slot
                || crate::turn_complete::should_emit_stream_done(
                    s.prompt_in_flight,
                    s.fsm.state() == SessionState::AwaitingPermission,
                    s.pending_plan_rpc_id.is_some(),
                    s.pending_ask_user_rpc_id.is_some(),
                    s.open_tool_ids.len(),
                ));
        let pending_journal = Self::prepare_stream_journal_flush(s, emit_done);
        let (need, pending_emits) = Self::queue_stream_emit(
            s,
            kind,
            None,
            text,
            thought_phase,
            emit_done,
            background_slot,
        );
        Some(StreamApplyOutcome {
            need_schedule: Self::take_stream_emit_schedule(s, need),
            pending_journal,
            pending_emits,
        })
    }

    /// Emit IPC and commit disk writes after the session lock has been released.
    pub(super) fn finish_stream_apply(
        self: &Arc<Self>,
        app: &AppHandle,
        outcome: Option<StreamApplyOutcome>,
    ) {
        let Some(StreamApplyOutcome {
            need_schedule,
            pending_journal,
            pending_emits,
        }) = outcome
        else {
            return;
        };
        Self::emit_stream_payloads(app, pending_emits);
        if let Some(pending) = pending_journal {
            Self::commit_stream_journal_flush(pending);
        }
        if let Some((sid, gen, delay_ms)) = need_schedule {
            self.schedule_stream_emit_flush(app.clone(), sid, gen, delay_ms);
        }
    }

    pub(super) async fn handle_acp_event(
        self: &Arc<Self>,
        app: &AppHandle,
        process_id: &str,
        session_id: Option<&str>,
        ev: AcpEvent,
    ) {
        // Fast path: focused live stream chunk (hot path). Exact agent sid is
        // required here; unstamped events keep the background-preference route
        // logic below. With no child routes registered this turns 3–4 `inner`
        // locks per token into one.
        if let Some(sid) = session_id {
            if self
                .child_route_count
                .load(std::sync::atomic::Ordering::Relaxed)
                == 0
                && matches!(&ev, AcpEvent::Stream { .. })
            {
                let mut guard = self.inner.lock();
                let live_matches = guard.as_ref().is_some_and(|s| {
                    s.process_id == process_id && s.meta.agent_session_id.as_deref() == Some(sid)
                });
                if live_matches {
                    if let AcpEvent::Stream {
                        kind,
                        text,
                        message_id,
                        done,
                    } = ev
                    {
                        let outcome = {
                            let s = guard.as_mut().expect("live slot checked above");
                            Self::apply_live_stream_chunk(s, kind, message_id, text, done)
                        };
                        drop(guard);
                        self.finish_stream_apply(app, outcome);
                        return;
                    }
                }
                // Non-live / unbound-route stream falls through to full routing.
            }
        }
        // Process death is process-scoped: always scrub co-tenants first, then
        // deliver to live if this process is the focused shell.
        if let AcpEvent::ProcessExited { code } = &ev {
            let exit_code = *code;
            self.remove_process_child_routes(process_id);
            {
                let doomed: Vec<String> = {
                    let mut parked = self.parked.lock();
                    let doomed: Vec<String> = parked
                        .iter()
                        .filter(|(_, p)| p.process_id == process_id)
                        .map(|(id, _)| id.clone())
                        .collect();
                    parked.retain(|_, p| p.process_id != process_id);
                    doomed
                };
                for id in doomed {
                    crate::workflow_followup::disarm(&id);
                }
            }
            // Background mid-turn shells need their own cancel path.
            let bg_ids: Vec<String> = self
                .background
                .lock()
                .iter()
                .filter(|(_, s)| s.process_id == process_id)
                .map(|(id, _)| id.clone())
                .collect();
            for bg_id in bg_ids {
                self.handle_acp_event_on_background(
                    app,
                    &bg_id,
                    process_id,
                    None,
                    AcpEvent::ProcessExited { code: exit_code },
                )
                .await;
            }
            let live_sid = self
                .inner
                .lock()
                .as_ref()
                .filter(|s| s.process_id == process_id)
                .map(|s| s.app_session_id.clone());
            if live_sid.is_none() {
                return;
            }
            // Fall through to live ProcessExited handling below.
        } else {
            if self.route_child_text(app, process_id, session_id, &ev) {
                return;
            }
            // Multi-session safety (P0): route by agent sessionId when present;
            // never rescue a parked co-tenant into a fake mid-turn (that wrote
            // foreign session/load replay into the wrong App journal).
            // A parked chat still owns the ACP process. Only a workflow start
            // (or an end for a turn already armed) may move that chat to
            // background. A synthetic cue must not. The live-slot check below
            // uses the same rule when focus changed before this event landed.
            match self.resolve_turn_event_route_now(process_id, session_id) {
                TurnEventRoute::Background(bg_sid) => {
                    self.handle_acp_event_on_background(app, &bg_sid, process_id, session_id, ev)
                        .await;
                    return;
                }
                TurnEventRoute::Drop => {
                    if !self.try_adopt_parked_followup(app, process_id, session_id, &ev)
                        && Self::event_carries_turn_output(&ev)
                    {
                        tracing::debug!(
                            "acp event dropped: no apply target process={process_id} agent_sid={session_id:?} ev={}",
                            Self::event_kind_name(&ev)
                        );
                    }
                    return;
                }
                TurnEventRoute::Live => {
                    // Fall through to live match below.
                }
            }
        }

        // The route snapshot above is advisory. Re-check the live slot before
        // applying the event so a concurrent focus/park transition cannot
        // deliver a late process event to the next chat occupying the slot.
        let live_route_matches = self.inner.lock().as_ref().is_some_and(|s| {
            s.process_id == process_id
                && session_id.is_none_or(|sid| {
                    // Once the wire event carries a session id, require an
                    // exact owner match. Treating an unbound live hint as a
                    // wildcard lets late events from a co-tenant land in the
                    // newly focused session during connect/park races.
                    s.meta.agent_session_id.as_deref() == Some(sid)
                })
        });
        if !live_route_matches {
            // The snapshot said Live, then focus moved. A parked follow-up
            // still has to be requeued; dropping it here lost the result.
            if !self.try_adopt_parked_followup(app, process_id, session_id, &ev)
                && Self::event_carries_turn_output(&ev)
            {
                tracing::debug!(
                    process = %process_id,
                    agent = ?session_id,
                    ev = Self::event_kind_name(&ev),
                    "live ACP event dropped after route changed"
                );
            }
            return;
        }

        match ev {
            AcpEvent::StreamActivity => {
                // Hidden Thinking blocks dropped the thought chunks; keep the
                // same liveness touch a streamed thought would have given.
                let mut guard = self.inner.lock();
                if let Some(s) = guard.as_mut() {
                    Self::touch_stream_progress_unless_replay(s);
                }
            }
            AcpEvent::Stream {
                kind,
                text,
                message_id,
                done,
            } => {
                let outcome = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        Self::apply_live_stream_chunk(s, kind, message_id, text, done)
                    } else {
                        return;
                    }
                };
                self.finish_stream_apply(app, outcome);
            }
            AcpEvent::PromptComplete {
                stop_reason,
                authoritative,
            } => {
                let mut pending_emits = Vec::new();
                let mut pending_persists = Vec::new();
                let empty_run = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        // A non-authoritative completion is progress: flush the
                        // buffered text. An authoritative result is the turn
                        // terminal — leave the pending payload for the finish
                        // path, which takes it with `done: true` so the UI
                        // stream settles (this replaced prompt_for's extra
                        // done tick).
                        if !authoritative {
                            if let Some(p) = Self::take_pending_stream_emit(s) {
                                pending_emits.push(p);
                            }
                        }
                        Self::touch_stream_progress_locked(s);
                        // Only the RPC result ends the turn. It is ordered after
                        // every chunk, so clearing here cannot truncate output.
                        if authoritative {
                            s.prompt_in_flight = false;
                        }
                        if !Self::should_rearm_deferred_prompt_complete(s) {
                            None
                        } else {
                            s.deferred_prompt_complete = Some(stop_reason.clone());
                            // #52: do not Ready the UI while tools / permission / ask_user / plan
                            // are still open — agent often fires prompt_complete early.
                            match Self::try_finish_deferred_prompt_complete(
                                s,
                                Some(&mut pending_emits),
                                Some(&mut pending_persists),
                            ) {
                                None => {
                                    tracing::info!(
                                        "acp prompt_complete deferred stop={stop_reason} tools={} perm={} plan={} ask={}",
                                        s.open_tool_ids.len(),
                                        s.fsm.state() == SessionState::AwaitingPermission,
                                        s.pending_plan_rpc_id.is_some(),
                                        s.pending_ask_user_rpc_id.is_some(),
                                    );
                                    None
                                }
                                Some(empty) => empty,
                            }
                        }
                    } else {
                        None
                    }
                };
                Self::emit_stream_payloads(app, pending_emits);
                Self::commit_session_persists(Some(app), pending_persists);
                Self::emit_state(app, &self.snapshot());
                Self::emit_empty_run_if_any(app, empty_run);
            }
            AcpEvent::PermissionRequest {
                rpc_id,
                tool_call_id,
                tool_name,
                title,
                options,
                raw,
            } => {
                // During session/load replay, never surface a permission UI or
                // leave the agent blocked on a historical tool approval.
                let replay_acp = {
                    let guard = self.inner.lock();
                    guard.as_ref().and_then(|s| {
                        if Self::is_session_load_replay(s) {
                            s.acp.clone()
                        } else {
                            None
                        }
                    })
                };
                if let Some(acp) = replay_acp {
                    // CLI wire optionIds are hyphenated (#523 / #542).
                    let option_id =
                        coerce_wire_option_id_for_tool("allow_once", None, &options, &tool_name);
                    tracing::debug!(
                        "acp permission auto-resolved during load replay tool={tool_name}"
                    );
                    let _ = acp
                        .respond_permission(rpc_id, PermissionOutcome::Selected { option_id })
                        .await;
                    return;
                }

                let preview = permission_preview_text(&raw, &title);
                let path_target = permission_path_target(&raw, &tool_name);
                let shell_command = extract_shell_command(&raw);
                let sk_source = if path_target.is_empty() {
                    title.clone()
                } else {
                    path_target.clone()
                };
                let sk = scope_key(&tool_name, &sk_source);
                let (auto, auto_deny, session_id, project_path) = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        Self::touch_activity_locked(s);
                        let _ = s.fsm.await_permission();
                        // Use live session policy (updated by chip / settings_set / set_policy).
                        // Do NOT re-read only global settings — project/session scope would break.
                        let root = s.project_path.as_ref().map(std::path::PathBuf::from);
                        // 非 loopback 的框架 DevTools 注册只在 Agent 权限这一层拦截：
                        // 宿主从不自动放行（会话 allow 缓存与 YOLO 都不例外），也不碰
                        // 用户自己的浏览行为。
                        let must_ask =
                            crate::side_browser_devtools::requires_user_approval(&tool_name, &raw);
                        let auto = !must_ask
                            && may_auto_allow(
                                s.policy,
                                &s.allow_cache,
                                &sk,
                                root.as_deref(),
                                &path_target,
                                &tool_name,
                                &shell_command,
                            );
                        let auto_deny = !auto && may_auto_deny(s.policy);
                        (
                            auto,
                            auto_deny,
                            s.app_session_id.clone(),
                            s.project_path.clone(),
                        )
                    } else {
                        return;
                    }
                };
                if auto {
                    let acp = self.inner.lock().as_ref().and_then(|s| s.acp.clone());
                    if let Some(acp) = acp {
                        // Grok Build CLI publishes hyphenated wire optionIds
                        // (`allow-once`, `always-allow`, …). Underscore fallbacks
                        // are rejected as "unknown permission option" (#523 / #542).
                        let option_id = coerce_wire_option_id_for_tool(
                            "allow_once",
                            None,
                            &options,
                            &tool_name,
                        );
                        let _ = acp
                            .respond_permission(rpc_id, PermissionOutcome::Selected { option_id })
                            .await;
                        crate::audit_ledger::record_permission(
                            Some(&session_id),
                            project_path.as_deref(),
                            &tool_name,
                            "auto_allow",
                            Some(&title),
                        );
                        let mut pending_emits = Vec::new();
                        let mut pending_persists = Vec::new();
                        let empty = {
                            let mut guard = self.inner.lock();
                            if let Some(s) = guard.as_mut() {
                                if s.fsm.state() == SessionState::AwaitingPermission {
                                    let _ = s.fsm.permission_resolved_continue();
                                }
                                Self::try_finish_deferred_prompt_complete(
                                    s,
                                    Some(&mut pending_emits),
                                    Some(&mut pending_persists),
                                )
                                .flatten()
                            } else {
                                None
                            }
                        };
                        Self::emit_stream_payloads(app, pending_emits);
                        Self::commit_session_persists(Some(app), pending_persists);
                        Self::emit_empty_run_if_any(app, empty);
                    }
                } else if auto_deny {
                    let acp = self.inner.lock().as_ref().and_then(|s| s.acp.clone());
                    if let Some(acp) = acp {
                        let option_id = resolve_reject_option_id(&options);
                        let _ = acp
                            .respond_permission(rpc_id, PermissionOutcome::Selected { option_id })
                            .await;
                        crate::audit_ledger::record_permission(
                            Some(&session_id),
                            project_path.as_deref(),
                            &tool_name,
                            "auto_deny",
                            Some(&title),
                        );
                        let mut pending_emits = Vec::new();
                        let mut pending_persists = Vec::new();
                        let empty = {
                            let mut guard = self.inner.lock();
                            if let Some(s) = guard.as_mut() {
                                if s.fsm.state() == SessionState::AwaitingPermission {
                                    let _ = s.fsm.permission_resolved_continue();
                                }
                                Self::try_finish_deferred_prompt_complete(
                                    s,
                                    Some(&mut pending_emits),
                                    Some(&mut pending_persists),
                                )
                                .flatten()
                            } else {
                                None
                            }
                        };
                        Self::emit_stream_payloads(app, pending_emits);
                        Self::commit_session_persists(Some(app), pending_persists);
                        Self::emit_empty_run_if_any(app, empty);
                    }
                } else {
                    crate::audit_ledger::remember_permission(
                        &session_id,
                        rpc_id,
                        &tool_name,
                        Some(&title),
                    );
                    let req = UiPermissionRequest {
                        rpc_id,
                        session_id,
                        tool_call_id: tool_call_id.clone(),
                        tool_name: tool_name.clone(),
                        title,
                        preview: preview.chars().take(2000).collect(),
                        scope_key: sk,
                        options: options.clone(),
                    };
                    // Track pending permission + process generation so recycle
                    // can invalidate stale UI bars (#524). Keep the full UI
                    // payload so a remounted WebView can recover the card.
                    {
                        let mut guard = self.inner.lock();
                        if let Some(s) = guard.as_mut() {
                            s.pending_permission_rpc_id = Some(rpc_id);
                            s.pending_permission_options = Some(options);
                            s.pending_permission_tool_name = Some(tool_name.clone());
                            s.pending_permission_ui = Some(req.clone());
                            let command = crate::session_manager::extract_tool_input(&raw)
                                .unwrap_or_default();
                            crate::turn_lease::update_active(
                                &s.app_session_id,
                                "permission_prompt",
                                true,
                                Some(crate::turn_lease::PendingTool {
                                    tool_call_id: tool_call_id.clone(),
                                    tool_name: tool_name.clone(),
                                    title: req.title.clone(),
                                    command,
                                }),
                            );
                        }
                    }
                    crate::mirror::fanout_event(app, "session://permission", &req);
                    Self::emit_state(app, &self.snapshot());
                }
            }
            AcpEvent::ToolCall {
                tool_call_id,
                title,
                kind,
                status,
                raw,
            } => {
                // Replay guard (P0): session/load floods tool_call history.
                // UI journal is source of truth — do not re-emit, re-write journal,
                // or mutate open_tool_ids during resume.
                {
                    let guard = self.inner.lock();
                    if let Some(s) = guard.as_ref() {
                        if Self::is_session_load_replay(s) {
                            tracing::debug!(
                                "acp tool_call dropped: no prompt in flight (replay) id={tool_call_id} status={status}"
                            );
                            return;
                        }
                    } else {
                        return;
                    }
                }

                // Project path for soft-attach gating (workspace media only).
                let (app_sid, project_path) = {
                    let guard = self.inner.lock();
                    (
                        guard.as_ref().map(|s| s.app_session_id.clone()),
                        guard.as_ref().and_then(|s| s.project_path.clone()),
                    )
                };

                // Tool identity for freeform-media gating: terminal / file /
                // search tool output is arbitrary text — a curl scrape printing
                // image URLs must not become an unrelated chat image card.
                // Structured `rawOutput` media stays trusted unconditionally.
                let (title_id, kind_id, name_id, _input_id) = resolve_tool_identity(
                    &self.tool_identities,
                    app_sid.as_deref().unwrap_or(""),
                    &tool_call_id,
                    &title,
                    &kind,
                );
                let (kind_enr_id, title_enr_id) =
                    enrich_tool_identity_from_raw(&raw, &title_id, &kind_id);
                let freeform_media_capable =
                    tool_is_media_capable(&name_id, &kind_enr_id, &title_enr_id, &raw);

                // Structured (force-grant) vs freeform (soft: allowlist/project only).
                // Soft avoids incidental tool reads of plugin logos under ~/.codex
                // becoming undeliverable paperclip thumbs.
                let structured_media = if status == "completed" {
                    extract_structured_media_path(&raw)
                } else {
                    None
                };
                let freeform_media = if status == "completed"
                    && structured_media.is_none()
                    && freeform_media_capable
                {
                    extract_freeform_media_path(&raw)
                } else {
                    None
                };

                let (detail, path_hint) = extract_tool_ui_fields(&raw);
                let path_out = structured_media
                    .clone()
                    .or_else(|| freeform_media.clone())
                    .or(path_hint)
                    .filter(|p| !p.is_empty());
                let (before_snip, after_snip) = extract_tool_content_snippets(&raw);
                // Real tool output (ACP `content[]`) — powers the expandable body.
                let output = extract_tool_output(&raw);

                let prepared = completed_tool_media_attachment(
                    &raw,
                    &name_id,
                    &kind_enr_id,
                    &title_enr_id,
                    project_path.as_deref(),
                    &status,
                );

                if let Some(path) = prepared {
                    // Local file (granted) or remote https media (ChatCut S3).
                    let att = attachment_from_path(&path);
                    let (app_sid, mid) = {
                        let mut guard = self.inner.lock();
                        if let Some(s) = guard.as_mut() {
                            Self::touch_stream_progress_locked(s);
                            if !s.stream_attachments.iter().any(|a| a.path == att.path) {
                                s.stream_attachments.push(att.clone());
                            }
                            (
                                s.app_session_id.clone(),
                                s.streaming_message_id.clone().unwrap_or_default(),
                            )
                        } else {
                            (String::new(), String::new())
                        }
                    };
                    // Keep event name for backward compat; used for image + video.
                    let _ = app.emit(
                        "session://generated_image",
                        serde_json::json!({
                            "sessionId": app_sid,
                            "messageId": mid,
                            "path": att.path,
                            "name": att.name,
                            "toolCallId": tool_call_id,
                            "kind": if is_video_fs_path(&att.path) { "video" } else { "image" },
                        }),
                    );
                }

                let mut pending_emits = Vec::new();
                let mut pending_persists = Vec::new();
                let (app_sid, project_path, empty_run, open_changed, already_terminal) = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        // Tool events count as progress so long tools never false-stall (I06).
                        Self::touch_stream_progress_locked(s);
                        let already_terminal =
                            !tool_call_id.is_empty() && s.terminal_tool_ids.contains(&tool_call_id);
                        let open_changed = if !tool_call_id.is_empty() {
                            Self::note_tool_status_on_session(s, &tool_call_id, &status)
                        } else {
                            false
                        };
                        s.tools_this_turn = s.tools_this_turn.saturating_add(1);
                        // Tools settled → apply deferred prompt_complete if any (#52).
                        let finished = Self::try_finish_deferred_prompt_complete(
                            s,
                            Some(&mut pending_emits),
                            Some(&mut pending_persists),
                        );
                        (
                            s.app_session_id.clone(),
                            s.project_path.clone(),
                            finished,
                            open_changed,
                            already_terminal,
                        )
                    } else {
                        (String::new(), None, None, false, false)
                    }
                };
                Self::emit_stream_payloads(app, pending_emits);
                Self::commit_session_persists(Some(app), pending_persists);
                Self::emit_empty_run_if_any(app, empty_run.clone().flatten());
                // Live ToolCall used to flatten away Some(None)=finished, so
                // Ready never reached the UI and the composer stayed on Stop.
                if empty_run.is_some() {
                    Self::emit_state(app, &self.snapshot());
                }

                // Live tool activity for UI — recover identity when completed
                // updates omit title/kind (sparse status-only payloads).
                if !app_sid.is_empty() {
                    remember_tool_identity(
                        &self.tool_identities,
                        &app_sid,
                        &tool_call_id,
                        &title,
                        &kind,
                        &raw,
                    );
                }
                let (title2, kind2, name2, input2) = resolve_tool_identity(
                    &self.tool_identities,
                    &app_sid,
                    &tool_call_id,
                    &title,
                    &kind,
                );
                let (kind_enriched, title_enriched) =
                    enrich_tool_identity_from_raw(&raw, &title2, &kind2);
                let kind_j = normalize_tool_kind_for_journal(&kind_enriched, &title_enriched);
                let kind_j = if kind_j.is_empty() {
                    kind_enriched.clone()
                } else {
                    kind_j
                };
                // Journal kind = machine tool name when known (read_file,
                // run_terminal_command…). The UI maps names to typed icons +
                // localized labels; bare category kinds are the fallback.
                let kind_store = if !name2.is_empty() && !name2.eq_ignore_ascii_case("tool") {
                    name2.clone()
                } else {
                    kind_j.clone()
                };
                let live_title =
                    tool_journal_label(&title_enriched, &kind_store, &detail, &path_out);
                let live_title =
                    if !live_title.is_empty() && !live_title.eq_ignore_ascii_case("tool") {
                        live_title
                    } else if !title_enriched.is_empty() {
                        title_enriched.clone()
                    } else if let Some(ref d) = detail {
                        d.clone()
                    } else if let Some(ref p) = path_out {
                        p.clone()
                    } else if !kind_j.is_empty() && !kind_j.eq_ignore_ascii_case("tool") {
                        kind_j.replace('_', " ")
                    } else {
                        "tool".into()
                    };
                // Cross-session tool audit (soft-fail; redacted summary).
                if !app_sid.is_empty() {
                    let audit_name = if !kind.is_empty() {
                        kind.as_str()
                    } else if !title.is_empty() {
                        title.as_str()
                    } else {
                        "tool"
                    };
                    let audit_summary = if !live_title.is_empty() {
                        Some(live_title.as_str())
                    } else {
                        detail.as_deref().or(path_out.as_deref())
                    };
                    Self::audit_tool_call(
                        &app_sid,
                        project_path.as_deref(),
                        audit_name,
                        &status,
                        audit_summary,
                        open_changed,
                        already_terminal,
                    );
                }
                let _ = app.emit(
                    "session://tool",
                    serde_json::json!({
                        "sessionId": app_sid,
                        "toolCallId": tool_call_id,
                        "title": live_title,
                        "kind": if kind_j.is_empty() { kind.clone() } else { kind_j.clone() },
                        "status": if status.is_empty() { "in_progress" } else { &status },
                        "path": path_out,
                        "detail": detail,
                        // Call argument (target file / command / query) for primary labels.
                        "input": input2,
                        // What the tool actually produced (stdout / file text) — expand body.
                        "output": output,
                        // Optional content snippets for the session Changes / diff panel.
                        "before": before_snip,
                        "after": after_snip,
                    }),
                );

                // Persist completed/failed tool steps so reload still shows work trail.
                let st = if status.is_empty() {
                    "in_progress"
                } else {
                    status.as_str()
                };
                if matches!(st, "completed" | "failed" | "error" | "cancelled")
                    && !app_sid.is_empty()
                    && !tool_call_id.is_empty()
                {
                    let label =
                        tool_journal_label(&title_enriched, &kind_store, &detail, &path_out);
                    let label = if label.is_empty() || label.eq_ignore_ascii_case("tool") {
                        live_title.clone()
                    } else {
                        label
                    };
                    let label_line = tool_journal_one_line(&label, 240);
                    let mut content = format!("tool_step|{st}|{kind_store}|{label_line}");
                    if let Some(inp) = input2.as_deref().filter(|s| !s.trim().is_empty()) {
                        // Call argument (target file / command / query) — the
                        // UI shows this as the specific tool detail.
                        // One line only so `input:` is always rest[0] for the parser.
                        content.push('\n');
                        content.push_str("input:");
                        content.push_str(&tool_journal_one_line(inp, 400));
                    }
                    if let Some(ref d) = detail {
                        content.push('\n');
                        content.push_str(&d.chars().take(400).collect::<String>());
                    }
                    if let Some(ref p) = path_out {
                        // Always persist path/url so reload can paint “Browsed …”.
                        content.push('\n');
                        content.push_str(p);
                    }
                    // Real tool output last, behind a sentinel line, so everything
                    // above stays byte-identical to the legacy layout (old rows and
                    // the positional detail/path heuristic keep parsing unchanged).
                    if let Some(ref o) = output {
                        content.push('\n');
                        content.push_str(TOOL_OUTPUT_SENTINEL);
                        content.push('\n');
                        content.push_str(o);
                    }
                    let mid = format!("tool-{tool_call_id}");
                    let is_error = matches!(st, "failed" | "error");
                    // Disk RMW must not stall the ACP pump (later stream tokens).
                    schedule_completed_tool_journal_persist(PendingCompletedToolJournal {
                        app_sid: app_sid.clone(),
                        tool_call_id: tool_call_id.clone(),
                        mid,
                        content,
                        is_error,
                    });
                }
            }
            AcpEvent::BackgroundTask(task) => {
                let app_sid = self.inner.lock().as_ref().map(|s| s.app_session_id.clone());
                if let Some(app_sid) = app_sid.filter(|sid| !sid.is_empty()) {
                    let _ = app.emit("session://background_task", task.to_wire(&app_sid));
                }
            }
            AcpEvent::ToolOpenReleased { tool_call_id } => {
                let mut pending_emits = Vec::new();
                let mut pending_persists = Vec::new();
                let empty_run = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        if Self::is_session_load_replay(s) {
                            return;
                        }
                        Self::release_tool_open_on_session(s, &tool_call_id);
                        // Progress without re-arming a false open tool.
                        Self::touch_stream_progress_locked(s);
                        Self::try_finish_deferred_prompt_complete(
                            s,
                            Some(&mut pending_emits),
                            Some(&mut pending_persists),
                        )
                        .flatten()
                    } else {
                        None
                    }
                };
                Self::emit_stream_payloads(app, pending_emits);
                Self::commit_session_persists(Some(app), pending_persists);
                Self::emit_empty_run_if_any(app, empty_run);
                Self::emit_state(app, &self.snapshot());
            }
            AcpEvent::Plan {
                entries,
                body,
                rpc_id,
                tool_call_id,
            } => {
                let app_sid = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        // Do not use bare is_session_load_replay: Build re-parks
                        // exit_plan_mode after session/load with no prompt in flight.
                        if Self::should_drop_plan_event(
                            s.prompt_in_flight,
                            s.deferred_prompt_complete.is_some(),
                            s.pending_plan_rpc_id.is_some(),
                            rpc_id.is_some(),
                        ) {
                            tracing::debug!(
                                "acp plan dropped: idle load-replay (no rpc, no pending gate)"
                            );
                            return;
                        }
                        if let Some(id) = rpc_id {
                            s.pending_plan_rpc_id = Some(id);
                            Self::touch_activity_locked(s);
                        }
                        s.app_session_id.clone()
                    } else {
                        return;
                    }
                };
                crate::plan_chrome::upsert_from_plan_event(
                    &app_sid,
                    &entries,
                    &body,
                    rpc_id,
                    &tool_call_id,
                );
                let _ = app.emit(
                    "session://plan",
                    serde_json::json!({
                        "sessionId": app_sid,
                        "entries": entries,
                        "body": body,
                        "rpcId": rpc_id,
                        "toolCallId": tool_call_id,
                        "waiting": rpc_id.is_none(),
                    }),
                );
            }
            AcpEvent::AskUserQuestion {
                rpc_id,
                tool_call_id,
                questions,
                raw: _,
            } => {
                let pending = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        // Live reverse-RPC — never drop as session/load replay.
                        if Self::should_drop_ask_user_event(s.prompt_in_flight) {
                            return;
                        }
                        s.pending_ask_user_rpc_id = Some(rpc_id);
                        let pending = UiAskUserRequest {
                            rpc_id,
                            session_id: s.app_session_id.clone(),
                            tool_call_id,
                            questions,
                        };
                        s.pending_ask_user_ui = Some(pending.clone());
                        Self::touch_activity_locked(s);
                        pending
                    } else {
                        return;
                    }
                };
                // Emit the stored payload so a restore and a live emit cannot drift.
                crate::mirror::fanout_event(app, "session://ask_user", &pending);
            }
            AcpEvent::Error { error } => {
                let session_id = self.inner.lock().as_ref().map(|s| s.app_session_id.clone());
                let turn_id = session_id.as_deref().and_then(|sid| {
                    self.with_session_mut(sid, |s| {
                        if s.prompt_in_flight && !s.provider_retry_aborted {
                            s.active_turn_id.clone()
                        } else {
                            None
                        }
                    })
                    .flatten()
                });
                if let Some(session_id) = session_id {
                    self.handle_acp_failure(app.clone(), &session_id, turn_id, &error);
                }
            }
            AcpEvent::ProcessExited { code } => {
                let mut gate_invalidations: Vec<serde_json::Value> = Vec::new();
                let mut pending_emits = Vec::new();
                let mut pending_persists = Vec::new();
                {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        let pending_reason =
                            self.pending_soft_respawn.lock().remove(&s.app_session_id);
                        if pending_reason
                            .as_deref()
                            .is_some_and(super::control::requires_session_id_clear)
                        {
                            match store::clear_session_agent_session_id(&s.app_session_id) {
                                Ok(_) => s.meta.agent_session_id = None,
                                Err(error) => {
                                    tracing::error!(
                                        session = %s.app_session_id,
                                        error = %error,
                                        "failed to clear agent session id after process exit"
                                    );
                                    self.queue_pending_soft_respawn(&s.app_session_id, "effort");
                                }
                            }
                        }
                        // Take the last coalesced stream batch before we drop
                        // the live slot — otherwise ~40ms / 600 chars vanish.
                        // Do not mark done: that would Ready the UI before
                        // fsm.crash / Disconnected (P1-10).
                        if let Some(p) = Self::take_pending_stream_emit(s) {
                            pending_emits.push(p);
                        }
                        let st = s.fsm.state();
                        // Busy includes pending plan / ask_user (not only Streaming FSM).
                        let was_busy = Self::live_session_is_busy(s)
                            || matches!(
                                st,
                                SessionState::Streaming | SessionState::AwaitingPermission
                            );
                        if was_busy {
                            if let Some(boundary) =
                                Self::prepare_journal_turn_cancelled(s, "agent_exit")
                            {
                                pending_persists
                                    .push(PendingSessionPersist::TurnBoundary(Box::new(boundary)));
                            }
                        } else if let Some(flush) = Self::prepare_stream_journal_flush(s, true) {
                            pending_persists
                                .push(PendingSessionPersist::StreamJournal(Box::new(flush)));
                        }
                        // Drop human gates so UI cannot Approve into a dead process.
                        if let Some(row) = Self::take_pending_gate_invalidation(s) {
                            crate::plan_chrome::mark_gate_stale(&s.app_session_id);
                            gate_invalidations.push(row);
                        }
                        // Connecting must leave too: a lost initialize waiter used
                        // to leave the pill on 连接中 until restart.
                        let has_err = s.fsm.last_error().is_some();
                        if process_exit_should_fail_fsm(st, has_err) {
                            let detail = match code {
                                Some(status) => format!("Agent process exited (code {status})"),
                                None => "Agent process exited (EOF/unknown status)".into(),
                            };
                            let _ = s.fsm.crash(detail);
                        }
                        s.acp = None;
                        s.open_tool_ids.clear();
                        s.terminal_tool_ids.clear();
                        s.open_tool_seen_at.clear();
                        s.deferred_prompt_complete = None;
                        s.streaming_message_id = None;
                        s.active_turn_id = None;
                        s.stream_message_id_locked = false;
                        s.prompt_in_flight = false;
                        crate::workflow_followup::disarm(&s.app_session_id);
                    }
                }
                Self::emit_stream_payloads(app, pending_emits);
                Self::commit_session_persists(Some(app), pending_persists);
                // Also drop any parked entry with this process id (defensive).
                self.parked.lock().retain(|_, p| p.process_id != process_id);
                Self::emit_gates_invalidated(app, "agent_exit", gate_invalidations);
                Self::emit_state(app, &self.snapshot());
            }
            AcpEvent::State {
                backend,
                agent_session_id,
                model_id,
            } => {
                {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        s.backend = backend;
                        if let Some(id) = agent_session_id {
                            s.meta.agent_session_id = Some(id);
                        }
                        if model_id.is_some() {
                            s.model_id = model_id;
                        }
                    }
                }
                Self::emit_state(app, &self.snapshot());
            }
            AcpEvent::Stderr { line } => {
                // Always land agent stderr in the diagnostic log (post-mortem).
                tracing::warn!(target: "acp_stderr", "{line}");
                // CLI MCP worker fatals with AuthRequired when OAuth is missing/
                // expired — suppress re-inject of that host on the next session open.
                crate::extensions::note_mcp_auth_required_from_stderr(&line);
                let _ = app.emit("session://stderr", serde_json::json!({ "line": line }));
            }
            AcpEvent::HookActivity {
                kind,
                event_name,
                tool_name,
                ok,
                detail,
                raw,
            } => {
                let app_sid = {
                    let guard = self.inner.lock();
                    guard
                        .as_ref()
                        .map(|s| s.app_session_id.clone())
                        .unwrap_or_default()
                };
                let _ = app.emit(
                    "session://hook",
                    serde_json::json!({
                        "sessionId": app_sid,
                        "kind": kind,
                        "eventName": event_name,
                        "toolName": tool_name,
                        "ok": ok,
                        "detail": detail,
                        "update": raw,
                    }),
                );
            }
            AcpEvent::GoalUpdated {
                goal_id,
                role,
                current_deliverable_title,
                completed_deliverables,
                total_deliverables,
                verifying_completion,
                last_classifier_verdict,
                raw,
            } => {
                let app_sid = {
                    let guard = self.inner.lock();
                    guard
                        .as_ref()
                        .map(|s| s.app_session_id.clone())
                        .unwrap_or_default()
                };
                let _ = app.emit(
                    "session://goal",
                    serde_json::json!({
                        "sessionId": app_sid,
                        "goalId": goal_id,
                        "currentSubagentRole": role,
                        "currentDeliverableTitle": current_deliverable_title,
                        "completedDeliverables": completed_deliverables,
                        "totalDeliverables": total_deliverables,
                        "verifyingCompletion": verifying_completion,
                        "lastClassifierVerdict": last_classifier_verdict,
                        "update": raw,
                    }),
                );
            }
            AcpEvent::Subagent(sub) => {
                let app_sid = {
                    let guard = self.inner.lock();
                    guard
                        .as_ref()
                        .map(|s| s.app_session_id.clone())
                        .unwrap_or_default()
                };
                if !app_sid.is_empty() {
                    self.record_child_route(process_id, &app_sid, &sub);
                    let _ = app.emit("session://subagent", sub.to_payload(&app_sid));
                }
            }
            AcpEvent::SubagentUserMessage => {}
            AcpEvent::WorkflowScoped { prompt_id, event } => {
                let app_sid = {
                    let guard = self.inner.lock();
                    guard
                        .as_ref()
                        .map(|s| s.app_session_id.clone())
                        .unwrap_or_default()
                };
                if app_sid.is_empty()
                    || crate::workflow_followup::workflow_output_dropped(&app_sid, &prompt_id)
                {
                    tracing::debug!(
                        session = %app_sid,
                        prompt = %prompt_id,
                        "workflow follow-up output dropped: prompt is not the armed turn"
                    );
                    return;
                }
                // The inner chunk is a plain stream or tool event. Box the
                // re-entry: an async fn cannot recurse into itself directly.
                Box::pin(self.handle_acp_event(app, process_id, session_id, *event)).await;
            }
            AcpEvent::WorkflowFollowup(wire) => {
                let app_sid = {
                    let guard = self.inner.lock();
                    guard
                        .as_ref()
                        .map(|s| s.app_session_id.clone())
                        .unwrap_or_default()
                };
                if !app_sid.is_empty() {
                    self.handle_workflow_followup(app, &app_sid, wire);
                }
            }
            AcpEvent::RetryState {
                attempt,
                max_retries,
                reason,
                status,
            } => {
                let cap = max_retries.clamp(1, HOST_PROVIDER_MAX_RETRIES);
                let abort = {
                    let mut guard = self.inner.lock();
                    if let Some(s) = guard.as_mut() {
                        Self::note_provider_retry(s, attempt, &reason);
                        // Reconnect / session/load residual retries (and shared-
                        // process noise while idle) must not fail the shell or
                        // append NETWORK_PROVIDER rows without a host-owned turn.
                        if !Self::should_apply_provider_retry_abort(s) {
                            tracing::debug!(
                                "acp retry_state ignored: no host turn (fsm={:?} pif={} attempt={attempt})",
                                s.fsm.state(),
                                s.prompt_in_flight
                            );
                            false
                        } else if s.provider_retry_aborted {
                            false
                        } else {
                            should_abort_provider_retry_ex(attempt, max_retries, &status, &reason)
                        }
                    } else {
                        false
                    }
                };

                // Match background emits: include sessionId so the UI can
                // ignore retries for a non-viewed chat.
                let live_sid = self.inner.lock().as_ref().map(|s| s.app_session_id.clone());
                let _ = app.emit(
                    "session://retry",
                    serde_json::json!({
                        "sessionId": live_sid,
                        "attempt": attempt,
                        "maxRetries": cap,
                        "reason": reason,
                        "status": status,
                        "aborting": abort,
                    }),
                );

                if abort {
                    let (acp, agent_sid, session_id, turn_id) = {
                        let mut guard = self.inner.lock();
                        if let Some(s) = guard.as_mut() {
                            if s.provider_retry_aborted {
                                (None, None, String::new(), None)
                            } else {
                                s.provider_retry_aborted = true;
                                (
                                    s.acp.clone(),
                                    s.meta.agent_session_id.clone(),
                                    s.app_session_id.clone(),
                                    s.active_turn_id.clone(),
                                )
                            }
                        } else {
                            (None, None, String::new(), None)
                        }
                    };
                    self.handle_acp_failure(
                        app.clone(),
                        &session_id,
                        turn_id,
                        &provider_retry_abort_error(attempt, cap, &reason),
                    );
                    if let Some(acp) = acp {
                        let abort_msg = provider_retry_abort_rpc_message(&reason);
                        acp.abort_pending_prompts(&abort_msg);
                        // Target the session explicitly (shared process safety).
                        let _ = match agent_sid {
                            Some(sid) => acp.cancel_for(&sid).await,
                            None => acp.cancel().await,
                        };
                    }
                    Self::emit_state(app, &self.snapshot());
                }
            }
            AcpEvent::ContextCompact {
                trigger,
                tokens_before,
                tokens_after,
                summary_preview,
                note,
            } => {
                let (app_sid, content) = {
                    let guard = self.inner.lock();
                    let Some(s) = guard.as_ref() else {
                        return;
                    };
                    // Compact markers during load/replay would spam the journal.
                    if Self::is_session_load_replay(s) {
                        tracing::debug!(
                            "acp context_compact dropped: no prompt in flight (replay)"
                        );
                        return;
                    }
                    let mut parts = Vec::new();
                    if trigger == "manual" {
                        parts.push("manual".to_string());
                    } else {
                        parts.push("auto".to_string());
                    }
                    if let (Some(b), Some(a)) = (tokens_before, tokens_after) {
                        parts.push(format!("tokens:{b}->{a}"));
                    } else if let Some(b) = tokens_before {
                        parts.push(format!("tokens_before:{b}"));
                    } else if let Some(a) = tokens_after {
                        parts.push(format!("tokens_after:{a}"));
                    }
                    if let Some(n) = note.as_ref().filter(|s| !s.is_empty()) {
                        parts.push(format!("note:{n}"));
                    }
                    // Machine-readable line for UI; human copy is i18n on frontend.
                    let mut content = format!("context_compact|{}", parts.join("|"));
                    if let Some(sum) = summary_preview
                        .as_ref()
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        content.push('\n');
                        content.push_str(sum);
                    }
                    (s.app_session_id.clone(), content)
                };
                let mid = Uuid::new_v4().to_string();
                if let Err(e) = store::append_message(
                    &app_sid,
                    ChatMessageStored {
                        id: mid.clone(),
                        role: "tool".into(),
                        content: content.clone(),
                        thought: None,
                        created_at: chrono::Utc::now(),
                        is_error: false,
                        attachments: None,
                        marker: Some("context_compact".into()),
                    },
                ) {
                    tracing::error!(session = %app_sid, "context compact journal append failed: {e}");
                }
                let _ = app.emit(
                    "session://context_compact",
                    serde_json::json!({
                        "sessionId": app_sid,
                        "messageId": mid,
                        "trigger": trigger,
                        "tokensBefore": tokens_before,
                        "tokensAfter": tokens_after,
                        "summaryPreview": summary_preview,
                        "note": note,
                        "content": content,
                    }),
                );
            }
            AcpEvent::UsageReported {
                total_tokens,
                input_tokens,
                output_tokens,
                system_tokens,
                tools_tokens,
                history_tokens,
                cached_read_tokens,
                cache_creation_tokens,
                reasoning_tokens,
                cost_usd_ticks,
                model_calls,
                api_duration_ms,
                cost_is_partial,
                usage_is_incomplete,
                context_window,
                percentage,
                source,
            } => {
                let app_sid = {
                    let guard = self.inner.lock();
                    let Some(s) = guard.as_ref() else {
                        return;
                    };
                    if Self::is_session_load_replay(s) {
                        return;
                    }
                    s.app_session_id.clone()
                };
                let _ = app.emit(
                    "session://usage",
                    serde_json::json!({
                        "sessionId": app_sid,
                        "totalTokens": total_tokens,
                        "inputTokens": input_tokens,
                        "outputTokens": output_tokens,
                        "systemTokens": system_tokens,
                        "toolsTokens": tools_tokens,
                        "historyTokens": history_tokens,
                        "cachedReadTokens": cached_read_tokens,
                        "cacheCreationTokens": cache_creation_tokens,
                        "reasoningTokens": reasoning_tokens,
                        "costUsdTicks": cost_usd_ticks,
                        "modelCalls": model_calls,
                        "apiDurationMs": api_duration_ms,
                        "costIsPartial": cost_is_partial,
                        "usageIsIncomplete": usage_is_incomplete,
                        "contextWindow": context_window,
                        "percentage": percentage,
                        "source": source,
                    }),
                );
            }
            AcpEvent::PromptRpcSettled { .. } => {
                // Every event pump applies settlements before routing so the
                // turn sees all earlier chunks; reaching here means a pump
                // bypassed that path and its prompt waiter would never settle.
                tracing::error!(
                    target: "session",
                    "prompt settlement reached event routing — pump must settle it in order"
                );
            }
        }
    }
}

#[cfg(test)]
mod child_session_route_tests {
    use super::*;

    #[test]
    fn child_route_requires_the_exact_process_and_lifecycle_session() {
        let manager = SessionManager::new();
        let update = crate::acp_client::SubagentUpdate {
            phase: crate::acp_client::SubagentPhase::Spawned,
            subagent_id: "child-row".into(),
            child_session_id: Some("agent-child-session".into()),
            subagent_type: None,
            description: None,
            model: None,
            agent_address: None,
            status: None,
            duration_ms: None,
            turn_count: None,
            tool_call_count: None,
            tokens_used: None,
            context_window_tokens: None,
            output: None,
        };

        manager.record_child_route("process-a", "app-parent", &update);

        let route = manager
            .child_route("process-a", "agent-child-session")
            .expect("associated child");
        assert_eq!(route.app_session_id, "app-parent");
        assert_eq!(route.subagent_id, "child-row");
        assert!(manager
            .child_route("process-b", "agent-child-session")
            .is_none());
        assert!(manager.child_route("process-a", "unknown-child").is_none());

        let thought = AcpEvent::Stream {
            kind: StreamKind::Thought,
            text: "child thought".into(),
            message_id: None,
            done: false,
        };
        assert_eq!(
            manager.child_activity_payload("process-a", "agent-child-session", &thought),
            Some(serde_json::json!({
                "sessionId": "app-parent",
                "childId": "child-row",
                "childSessionId": "agent-child-session",
                "kind": "thought",
                "text": "child thought",
                "truncated": false
            }))
        );
        assert!(manager
            .child_activity_payload("process-a", "unknown-child", &thought)
            .is_none());
        let identified = AcpEvent::Stream {
            kind: StreamKind::Assistant,
            text: "chunk".into(),
            message_id: Some("message-1".into()),
            done: false,
        };
        assert_eq!(
            manager
                .child_activity_payload("process-a", "agent-child-session", &identified)
                .expect("identified message")["messageId"],
            "message-1"
        );
        let tool = AcpEvent::ToolCall {
            tool_call_id: "tool-1".into(),
            title: "Run command".into(),
            kind: "execute".into(),
            status: "failed".into(),
            raw: serde_json::json!({ "rawInput": { "command": "echo" }, "rawOutput": "failed" }),
        };
        let tool_payload = manager
            .child_activity_payload("process-a", "agent-child-session", &tool)
            .expect("associated child tool activity");
        assert_eq!(tool_payload["kind"], "tool");
        assert_eq!(tool_payload["toolCallId"], "tool-1");
        assert_eq!(tool_payload["input"], "{\n  \"command\": \"echo\"\n}");
        assert_eq!(tool_payload["output"], "failed");
        let budgeted_tool = AcpEvent::ToolCall {
            tool_call_id: "tool-budget".into(),
            title: "Run command".into(),
            kind: "execute".into(),
            status: "completed".into(),
            raw: serde_json::json!({
                "rawInput": { "nested": ["界".repeat(200), { "command": "echo hello" }] },
                "rawOutput": { "stdout": "x".repeat(2_000) },
            }),
        };
        let budgeted_payload = manager
            .child_activity_payload("process-a", "agent-child-session", &budgeted_tool)
            .expect("bounded serialized tool activity");
        let rendered_tool_bytes = budgeted_payload["input"].as_str().unwrap().len()
            + budgeted_payload["output"].as_str().unwrap().len();
        assert!(rendered_tool_bytes <= CHILD_TOOL_JSON_TEXT_BUDGET);
        let mut nested_input = serde_json::json!("leaf");
        (0..20).for_each(|_| nested_input = serde_json::json!({ "nested": nested_input }));
        let huge_tool = AcpEvent::ToolCall {
            tool_call_id: "tool-large".into(),
            title: "t".repeat(10_000),
            kind: "execute".into(),
            status: "failed".into(),
            raw: serde_json::json!({
                "rawInput": { "outer": (0..500).map(|index| (index.to_string(), serde_json::json!("x".repeat(10_000)))).collect::<serde_json::Map<_, _>>(), "deep": nested_input },
                "rawOutput": "y".repeat(100_000),
            }),
        };
        let bounded_tool = manager
            .child_activity_payload("process-a", "agent-child-session", &huge_tool)
            .expect("bounded child tool activity");
        assert!(serde_json::to_vec(&bounded_tool).unwrap().len() < SUBAGENT_TEXT_MAX_BYTES);
        assert!(
            format!("{}{}", bounded_tool["input"], bounded_tool["output"]).contains("truncated")
        );
        assert!(bounded_tool["title"]
            .as_str()
            .unwrap()
            .contains("truncated"));
        for field in ["title", "status", "toolCallId"] {
            assert!(bounded_tool[field].as_str().unwrap().len() <= CHILD_TOOL_FIELD_MAX_BYTES);
        }
        let mut colliding_keys = serde_json::Map::new();
        colliding_keys.insert(
            format!("{}first", "x".repeat(24)),
            serde_json::json!("first"),
        );
        colliding_keys.insert(
            format!("{}second", "x".repeat(24)),
            serde_json::json!("second"),
        );
        let mut items = 0;
        let mut text_budget = CHILD_TOOL_JSON_TEXT_BUDGET;
        let bounded_keys = bounded_tool_value(
            &serde_json::Value::Object(colliding_keys),
            0,
            &mut items,
            &mut text_budget,
        );
        assert!(bounded_keys
            .as_object()
            .unwrap()
            .values()
            .any(|value| value == "keys omitted because truncated keys collided"));
        let nested_array = serde_json::json!((0..20)
            .map(|index| serde_json::json!({ "outer": { "inner": [index, index + 1, index + 2] } }))
            .collect::<Vec<_>>());
        let mut items = 0;
        let mut text_budget = CHILD_TOOL_JSON_TEXT_BUDGET;
        let bounded_array = bounded_tool_value(&nested_array, 0, &mut items, &mut text_budget);
        assert!(bounded_array
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "… [truncated]"));
        let task = AcpEvent::SubagentUserMessage;
        assert!(manager
            .child_activity_payload("process-a", "agent-child-session", &task)
            .is_none());
        let oversized = AcpEvent::Stream {
            kind: StreamKind::Assistant,
            text: "界".repeat(20_000),
            message_id: None,
            done: false,
        };
        let bounded = manager
            .child_activity_payload("process-a", "agent-child-session", &oversized)
            .expect("associated child output");
        let text = bounded["text"].as_str().expect("text payload");
        assert!(text.chars().count() <= SUBAGENT_TEXT_MAX_CHARS);
        assert!(text.len() <= SUBAGENT_TEXT_MAX_BYTES);
        assert_eq!(bounded["truncated"], true);
    }
}
