//! The CLI may send prompt_complete without a result, then later return
//! a provider error for the same request. Keep it with its original turn.
use super::{sanitize_error_detail, PendingSessionPersist, SessionManager, StreamEmitPayload};
use crate::acp_client::PromptTurn;
use crate::error::AgentError;
use crate::store::{self, ChatMessageStored};
use tauri::{AppHandle, Emitter};

impl SessionManager {
    /// A completed RPC can still have tools awaiting their terminal events.
    /// Only this exact deferred turn can legitimately fail a running shell.
    pub(super) fn fail_deferred_prompt(
        &self,
        process_id: &str,
        agent: Option<&str>,
        turn: &PromptTurn,
        error: &AgentError,
        emits: &mut Vec<StreamEmitPayload>,
        persists: &mut Vec<PendingSessionPersist>,
    ) -> bool {
        self.with_tool_turn_mut(
            &turn.app_session_id,
            process_id,
            agent,
            Some(&turn.id),
            |s| {
                if s.provider_retry_aborted {
                    Self::release_failed_turn_markers(s, Some(emits));
                } else {
                    persists.push(PendingSessionPersist::TurnBoundary(Box::new(
                        Self::prepare_turn_error(s, error, emits),
                    )));
                }
                let _ = s.fsm.fail_with(error.clone());
            },
        )
        .is_some()
    }

    pub(super) async fn record_late_prompt_error(
        &self,
        app: &AppHandle,
        process_id: &str,
        agent: Option<&str>,
        turn: PromptTurn,
        error: AgentError,
    ) {
        let mut emits = Vec::new();
        let mut persists = Vec::new();
        if self.fail_deferred_prompt(process_id, agent, &turn, &error, &mut emits, &mut persists) {
            Self::emit_stream_payloads(app, emits);
            Self::commit_session_persists(Some(app), persists);
            self.emit_for_session(app, &turn.app_session_id);
            return;
        }

        // There is no live turn left to end. A turn_error event would end a
        // *new* stream in the UI. Rehydrate the corrected journal instead.
        let session = turn.app_session_id;
        let sid = session.clone();
        let result = tokio::task::spawn_blocking(move || {
            if !crate::paths::session_dir(&sid)
                .join("messages.json")
                .is_file()
            {
                return Ok(0);
            }
            store::update_messages(&sid, |rows| insert_late_error(rows, &turn.id, &error))
        })
        .await;
        match result {
            Ok(Ok(0)) => {}
            Ok(Ok(changed)) => {
                let _ = app.emit(
                    "session://journal_reconciled",
                    serde_json::json!({"sessionId":session,"changed":changed}),
                );
            }
            Ok(Err(e)) => tracing::warn!(%session, "late prompt journal update failed: {e}"),
            Err(e) => tracing::warn!(%session, "late prompt journal task failed: {e}"),
        }
    }
}

fn insert_late_error(rows: &mut Vec<ChatMessageStored>, turn_id: &str, error: &AgentError) -> u32 {
    let Some(start) = rows
        .iter()
        .position(|row| row.id == turn_id && store::is_user_prompt_message(row))
    else {
        return 0; // The turn was rewound or the chat was deleted.
    };
    let end = (start + 1..rows.len())
        .find(|&index| store::is_user_prompt_message(&rows[index]))
        .unwrap_or(rows.len());
    let mut row = SessionManager::turn_error_row(
        format!("{turn_id}:late-error"),
        error.code.as_str(),
        &sanitize_error_detail(error.message.trim()),
    );
    if rows[start + 1..end].iter().any(|r| {
        r.id == row.id || (r.role == "assistant" && r.is_error && r.content == row.content)
    }) {
        return 0;
    }
    if end < rows.len() {
        row.created_at = rows[end - 1].created_at;
    }
    rows.insert(end, row);
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AgentErrorCode;

    fn message(id: &str, role: &str) -> ChatMessageStored {
        ChatMessageStored {
            id: id.into(),
            role: role.into(),
            content: id.into(),
            thought: None,
            created_at: chrono::Utc::now(),
            is_error: false,
            attachments: None,
            marker: None,
        }
    }

    #[test]
    fn late_prompt_error_belongs_after_its_partial_answer_and_before_the_next_prompt() {
        let mut aside = message("aside", "user");
        aside.marker = Some("interjection".into());
        let mut rows = vec![
            message("first", "user"),
            message("answer", "assistant"),
            aside,
            message("second", "user"),
            message("stream", "assistant"),
        ];
        let error = AgentError::new(AgentErrorCode::QuotaExceeded, "limit; stderr: noisy");
        assert_eq!(insert_late_error(&mut rows, "first", &error), 1);
        assert_eq!(insert_late_error(&mut rows, "first", &error), 0);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[1].content, "answer");
        assert_eq!(rows[2].id, "aside");
        assert_eq!(rows[3].content, "**QUOTA_EXCEEDED**\n\nlimit");
        assert!(rows[3].is_error);
        assert_eq!(rows[4].id, "second");
        assert_eq!(rows[5].content, "stream");

        rows.drain(..4);
        assert_eq!(insert_late_error(&mut rows, "first", &error), 0);
        assert_eq!(rows.len(), 2);
    }
}
