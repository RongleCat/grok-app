//! A separable, content-free record for diagnosing a reported write. The
//! journal records tool outcomes, never proof of the resulting file contents.
use crate::permission::{is_edit_tool, PermissionPolicy};
use crate::store::{is_user_prompt_message, ChatMessageStored};

#[derive(Default, serde::Serialize)]
struct EditOutcomes {
    completed: usize,
    failed: usize,
    denied: usize,
    cancelled: usize,
    unconfirmed: usize,
}

pub(super) fn last_turn(messages: &[ChatMessageStored], policy: &str) -> serde_json::Value {
    let last_prompt = messages.iter().rposition(is_user_prompt_message);
    let mut tools = 0;
    let mut edits = EditOutcomes::default();
    if let Some(start) = last_prompt {
        for row in &messages[start + 1..] {
            if row.role != "tool" || row.marker.as_deref() != Some("tool_step") {
                continue;
            }
            tools += 1;
            let Some(header) = row
                .content
                .lines()
                .next()
                .and_then(|s| s.strip_prefix("tool_step|"))
            else {
                continue;
            };
            let mut fields = header.split('|');
            let status = fields
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if !fields.next().is_some_and(is_edit_tool) {
                continue;
            }
            let outcome = match status.as_str() {
                "denied" | "rejected" => &mut edits.denied,
                "cancelled" | "canceled" => &mut edits.cancelled,
                "failed" | "error" => &mut edits.failed,
                _ if row.is_error => &mut edits.failed,
                "completed" | "complete" => &mut edits.completed,
                _ => &mut edits.unconfirmed,
            };
            *outcome += 1;
        }
    }
    serde_json::json!({
        "currentPermissionPolicy": PermissionPolicy::parse(policy).as_str(),
        "hasUserTurn":last_prompt.is_some(),
        "recordedToolSteps": tools,
        "recordedEditSteps": edits,
    })
}
