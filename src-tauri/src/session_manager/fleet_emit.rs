//! Forward task telemetry to the owning chat even when it is parked.
//! Kept out of `events_bg` so that pump stays under the file-size gate.

use super::SessionManager;
use crate::acp_client::AcpEvent;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

impl SessionManager {
    /// Consume stamped telemetry here, including orphan frames. Ordinary
    /// events and legacy unstamped frames still need the normal turn route.
    pub(super) fn forward_task_update(
        &self,
        process_id: &str,
        agent: Option<&str>,
        event: &AcpEvent,
        emit: impl FnOnce(&'static str, Value),
    ) -> bool {
        let Some(agent) = agent else { return false };
        let owner = || {
            let _handoff = self.focus_handoff.read();
            self.task_owner(process_id, agent)
        };
        match event {
            AcpEvent::Subagent(sub) => {
                if let Some(owner) = owner() {
                    emit("session://subagent", sub.to_payload(&owner));
                }
            }
            AcpEvent::FleetUpdate { kind, body } => {
                if let Some(owner) = owner() {
                    emit("session://fleet", fleet_payload(&owner, kind, body));
                }
            }
            _ => return false,
        }
        true
    }
}

fn fleet_payload(session_id: &str, kind: &str, body: &Value) -> Value {
    json!({"sessionId": session_id, "kind": kind, "body": body})
}

pub(super) fn emit_fleet_update(
    app: &AppHandle,
    app_session_id: &str,
    kind: &str,
    body: &serde_json::Value,
) {
    let _ = app.emit("session://fleet", fleet_payload(app_session_id, kind, body));
}
