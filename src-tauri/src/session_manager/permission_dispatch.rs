//! A reverse RPC always needs a response on its originating ACP transport.
//! Parked parents may have live children even after the prompt has ended.

use std::path::Path;
use std::sync::Arc;

use tauri::{AppHandle, Emitter};

use super::{
    LiveSession, PendingSessionPersist, SessionManager, SessionState, StreamEmitPayload,
    TurnEventRoute, UiPermissionRequest,
};
use crate::acp_client::{AcpClient, AcpEvent, PermissionOutcome};
use crate::permission::{
    coerce_wire_option_id_for_tool, extract_shell_command, may_auto_allow, may_auto_deny,
    permission_path_target, permission_preview_text, resolve_reject_option_id, scope_key,
};

pub(super) enum PermissionDispatch {
    Cancel,
    AlreadyPending,
    Automatic {
        session_id: String,
        project_path: Option<String>,
        allow: bool,
    },
    Ask(Box<UiPermissionRequest>),
}

impl SessionManager {
    pub(super) fn prepare_permission(
        &self,
        source: &Arc<AcpClient>,
        process_id: &str,
        agent: Option<&str>,
        event: &AcpEvent,
    ) -> PermissionDispatch {
        use PermissionDispatch::*;
        let AcpEvent::PermissionRequest {
            rpc_id,
            requesting_session_id,
            tool_call_id,
            tool_name,
            title,
            options,
            raw,
        } = event
        else {
            return Cancel;
        };
        let path = permission_path_target(raw, tool_name);
        let scope = scope_key(tool_name, if path.is_empty() { title } else { &path });
        let command = extract_shell_command(raw);
        let _handoff = self.focus_handoff.write();
        // A child may have finished while the pump was busy. Another
        // sibling's activity must not authorize that stale request.
        let requester = requesting_session_id.as_deref().or_else(|| {
            raw.get("sessionId")
                .or_else(|| raw.get("session_id"))
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
        });
        let child = requester.filter(|id| Some(*id) != agent);
        // When the CLI explicitly identifies the parent itself, an unrelated
        // active child cannot qualify the parent for a detached permission.
        let child_active = (child.is_some() || requesting_session_id.is_none())
            && agent.is_some_and(|agent| source.has_active_child_for(agent, child));
        if child.is_some() && !child_active {
            return Cancel;
        }
        let owner = if let Some(agent) = agent {
            self.task_owner(process_id, agent)
        } else {
            // Legacy unstamped requests can only target a running prompt.
            match self.event_target(process_id, None, event).0 {
                TurnEventRoute::Live => {
                    self.inner.lock().as_ref().map(|s| s.app_session_id.clone())
                }
                TurnEventRoute::Background(id) => Some(id),
                TurnEventRoute::Drop => None,
            }
        };
        let Some(owner) = owner else { return Cancel };
        if agent.is_none() && self.has_other_process_tenant(process_id, &owner) {
            // A busy background tenant is a useful stream heuristic but
            // cannot establish authority to grant a permission.
            return Cancel;
        }
        if child_active
            && self
                .parked
                .lock()
                .get(&owner)
                .is_some_and(|p| p.process_id == process_id && Arc::ptr_eq(source, &p.acp))
        {
            self.requeue_parked_as_background_locked(&owner);
        }
        self.with_session_mut(&owner, |s| {
            if s.process_id != process_id
                || !s.acp.as_ref().is_some_and(|acp| Arc::ptr_eq(acp, source))
                || !source.is_alive()
                || agent.is_some_and(|id| s.meta.agent_session_id.as_deref() != Some(id))
                || matches!(
                    s.fsm.state(),
                    SessionState::Connecting | SessionState::Disconnected | SessionState::Idle
                )
            {
                return Cancel;
            }
            // This UI has a single outstanding permission card per chat.
            // Never overwrite it and leave the first child blocked.
            if let Some(pending) = s.pending_permission_rpc_id {
                return if pending == *rpc_id {
                    AlreadyPending
                } else {
                    Cancel
                };
            }
            let detached = Self::is_session_load_replay(s);
            if detached && !(child_active && s.sent_prompt_this_visit) {
                return Cancel;
            }
            Self::touch_activity_locked(s);
            let allow = may_auto_allow(
                s.policy,
                &s.allow_cache,
                &scope,
                s.project_path.as_deref().map(Path::new),
                &path,
                tool_name,
                &command,
            );
            if allow || may_auto_deny(s.policy) {
                return Automatic {
                    session_id: owner.clone(),
                    project_path: s.project_path.clone(),
                    allow,
                };
            }
            if detached && s.fsm.state() == SessionState::Ready {
                // No new user row, turn id or lease. The pending RPC alone
                // holds the session until its answer restores Ready.
                let _ = s.fsm.begin_stream();
            }
            let _ = s.fsm.await_permission();
            let req = UiPermissionRequest {
                rpc_id: *rpc_id,
                child_agent_id: child.map(str::to_owned),
                reply: Default::default(),
                session_id: owner.clone(),
                tool_call_id: tool_call_id.clone(),
                tool_name: tool_name.clone(),
                title: title.clone(),
                preview: permission_preview_text(raw, title)
                    .chars()
                    .take(2000)
                    .collect(),
                scope_key: scope,
                options: options.clone(),
            };
            s.pending_permission_rpc_id = Some(*rpc_id);
            s.pending_permission_options = Some(options.clone());
            s.pending_permission_tool_name = Some(tool_name.clone());
            s.pending_permission_ui = Some(req.clone());
            if !detached {
                crate::turn_lease::update_active(
                    &owner,
                    "permission_prompt",
                    true,
                    Some(crate::turn_lease::PendingTool {
                        tool_call_id: tool_call_id.clone(),
                        tool_name: tool_name.clone(),
                        title: title.clone(),
                        command: super::extract_tool_input(raw).unwrap_or_default(),
                    }),
                );
            }
            Ask(Box::new(req))
        })
        .unwrap_or(Cancel)
    }

    pub(super) fn continue_after_permission(s: &mut LiveSession) {
        if s.fsm.state() != SessionState::AwaitingPermission {
            return;
        }
        if s.active_turn_id.is_none() && Self::is_session_load_replay(s) {
            let _ = s.fsm.end_stream();
        } else {
            let _ = s.fsm.permission_resolved_continue();
        }
    }

    /// Resolve both preflight and post-write state against one stable shell.
    /// Release this guard before the asynchronous ACP reply or re-parking.
    pub(super) fn with_permission_session_mut<R>(
        &self,
        session: &str,
        apply: impl FnOnce(&mut LiveSession) -> R,
    ) -> Option<R> {
        let _handoff = self.focus_handoff.read();
        self.with_session_mut(session, apply)
    }

    /// Cancel only a card explicitly stamped with the finished child id.
    /// Parent-stamped gates can belong to another tool or another child.
    pub(super) fn take_finished_child_permission(
        &self,
        process: &str,
        agent: &str,
        child: &str,
        emits: &mut Vec<StreamEmitPayload>,
        persists: &mut Vec<PendingSessionPersist>,
    ) -> Option<(UiPermissionRequest, Option<Arc<AcpClient>>)> {
        let _handoff = self.focus_handoff.read();
        let owner = self.task_owner(process, agent)?;
        self.with_session_mut(&owner, |s| {
            let card = s.pending_permission_ui.as_ref()?;
            if card.child_agent_id.as_deref() != Some(child)
                || s.pending_permission_rpc_id != Some(card.rpc_id)
            {
                return None;
            }
            let card = s.pending_permission_ui.take()?;
            s.pending_permission_rpc_id = None;
            s.pending_permission_options = None;
            s.pending_permission_tool_name = None;
            Self::continue_after_permission(s);
            Self::try_finish_deferred_prompt_complete(s, Some(emits), Some(persists));
            // A manual reply that owns the card is already being written.
            // No new claim can start after removal from the locked session.
            let cancel = card
                .reply
                .try_lock()
                .is_ok()
                .then(|| s.acp.clone())
                .flatten();
            Some((card, cancel))
        })
        .flatten()
    }

    pub(super) async fn finish_child_permission(
        &self,
        app: &AppHandle,
        process: &str,
        agent: &str,
        child: &str,
    ) {
        let mut emits = Vec::new();
        let mut persists = Vec::new();
        let Some((card, cancel)) =
            self.take_finished_child_permission(process, agent, child, &mut emits, &mut persists)
        else {
            return;
        };
        Self::emit_stream_payloads(app, emits);
        Self::commit_session_persists(Some(app), persists);
        Self::emit_gates_invalidated(
            app,
            "subagent_finished",
            vec![serde_json::json!({
                "sessionId":card.session_id, "permissionRpcId":card.rpc_id,
            })],
        );
        self.emit_for_session(app, &card.session_id);
        self.promote_background_ready_to_parked(&card.session_id);
        if let Some(acp) = cancel {
            if let Err(error) = acp
                .respond_permission(card.rpc_id, PermissionOutcome::Cancelled)
                .await
            {
                tracing::warn!(%error, "could not cancel a finished child permission");
            }
        }
    }

    pub(super) async fn dispatch_permission(
        &self,
        app: &AppHandle,
        source: &Arc<AcpClient>,
        process_id: &str,
        agent: Option<&str>,
        event: &AcpEvent,
    ) {
        let AcpEvent::PermissionRequest {
            rpc_id,
            tool_name,
            title,
            options,
            ..
        } = event
        else {
            return;
        };
        match self.prepare_permission(source, process_id, agent, event) {
            PermissionDispatch::Cancel => {
                let _ = source
                    .respond_permission(*rpc_id, PermissionOutcome::Cancelled)
                    .await;
            }
            PermissionDispatch::AlreadyPending => {}
            PermissionDispatch::Automatic {
                session_id,
                project_path,
                allow,
            } => {
                let option_id = if allow {
                    coerce_wire_option_id_for_tool("allow_once", None, options, tool_name)
                } else {
                    resolve_reject_option_id(options)
                };
                let _ = source
                    .respond_permission(*rpc_id, PermissionOutcome::Selected { option_id })
                    .await;
                crate::audit_ledger::record_permission(
                    Some(&session_id),
                    project_path.as_deref(),
                    tool_name,
                    if allow { "auto_allow" } else { "auto_deny" },
                    Some(title),
                );
                self.promote_background_ready_to_parked(&session_id);
            }
            PermissionDispatch::Ask(req) => {
                crate::audit_ledger::remember_permission(
                    &req.session_id,
                    *rpc_id,
                    tool_name,
                    Some(title),
                );
                crate::mirror::fanout_event(app, "session://permission", req.as_ref());
                if !self.is_live_session(&req.session_id) {
                    let _ = app.emit(
                        "session://background_permission",
                        serde_json::json!({
                            "sessionId": req.session_id,
                        }),
                    );
                }
                self.emit_for_session(app, &req.session_id);
            }
        }
    }
}
