//! A relay can reuse the same ACP call ID for each prompt. Keep the raw ID
//! for RPCs, permissions and turn accounting. Only transcript IDs are scoped.

use std::collections::HashSet;
use std::ops::Range;

use crate::store::{self, ChatMessageStored};
use crate::stream_stall::journal_tool_is_terminal;

use super::types::{merge_tool_journal, PendingCompletedToolJournal};

pub(crate) fn transcript_tool_id(call_id: &str, turn_id: Option<&str>) -> String {
    match turn_id {
        Some(turn) if !call_id.is_empty() => format!("{call_id}::turn:{turn}"),
        _ => call_id.to_owned(),
    }
}

/// The prompt is written before dispatch. A late disk writer must never
/// append a removed turn to a rewound chat or after a newer user prompt.
fn tool_window(journal: &[ChatMessageStored], turn_id: Option<&str>) -> Option<Range<usize>> {
    let start = match turn_id {
        Some(id) => {
            journal
                .iter()
                .rposition(|m| m.id == id && store::is_user_prompt_message(m))?
                + 1
        }
        None => journal
            .iter()
            .rposition(store::is_user_prompt_message)
            .map_or(0, |i| i + 1),
    };
    let end = journal[start..]
        .iter()
        .position(store::is_user_prompt_message)
        .map_or(journal.len(), |offset| start + offset);
    Some(start..end)
}

/// Only terminal records belonging to this prompt can close its open tools.
pub(super) fn terminal_tool_ids(
    messages: &[ChatMessageStored],
    turn: Option<&str>,
) -> HashSet<String> {
    let Some(window) = tool_window(messages, turn) else {
        return HashSet::new();
    };
    let suffix = turn.map(|id| format!("::turn:{id}"));
    messages[window]
        .iter()
        .filter_map(|m| {
            if m.role != "tool" || !journal_tool_is_terminal(&m.content) {
                return None;
            }
            let id = m.id.strip_prefix("tool-")?;
            Some(
                suffix
                    .as_deref()
                    .and_then(|s| id.strip_suffix(s))
                    .unwrap_or(id)
                    .to_owned(),
            )
        })
        .collect()
}

pub(super) fn tool_failed(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "failed" | "error" | "rejected" | "denied"
    )
}

fn unsuccessful(content: &str, is_error: bool) -> bool {
    is_error
        || content
            .strip_prefix("tool_step|")
            .and_then(|s| s.split('|').next())
            .is_some_and(|s| tool_failed(s) || matches!(s, "cancelled" | "canceled"))
}

/// Sparse terminal events can arrive out of order with journal recovery.
/// A longer tool_result alone cannot override a rejected or cancelled call.
pub(crate) fn merge_tool_result(
    row: &mut ChatMessageStored,
    content: String,
    is_error: bool,
) -> bool {
    let old_failed = unsuccessful(&row.content, row.is_error);
    let new_failed = unsuccessful(&content, is_error);
    if old_failed && !new_failed {
        return false;
    }
    if !old_failed && new_failed {
        row.content = content;
    } else if !merge_tool_journal(&mut row.content, content) && (row.is_error || !is_error) {
        return false;
    }
    row.is_error |= is_error;
    row.marker = Some("tool_step".into());
    true
}

impl PendingCompletedToolJournal {
    pub(super) fn apply(self, journal: &mut Vec<ChatMessageStored>) -> u32 {
        let Some(window) = tool_window(journal, self.turn_id.as_deref()) else {
            return 0;
        };
        let id = format!(
            "tool-{}",
            transcript_tool_id(&self.tool_call_id, self.turn_id.as_deref())
        );
        if let Some(slot) = journal[window.clone()].iter_mut().find(|m| m.id == id) {
            return u32::from(merge_tool_result(slot, self.content, self.is_error));
        }
        journal.insert(
            window.end,
            ChatMessageStored {
                id,
                role: "tool".into(),
                content: self.content,
                thought: None,
                created_at: chrono::Utc::now(),
                is_error: self.is_error,
                attachments: None,
                marker: Some("tool_step".into()),
            },
        );
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(id: &str) -> ChatMessageStored {
        ChatMessageStored {
            id: id.into(),
            role: "user".into(),
            content: id.into(),
            thought: None,
            created_at: chrono::Utc::now(),
            is_error: false,
            attachments: None,
            marker: None,
        }
    }

    fn job(turn: &str, status: &str, path: &str) -> PendingCompletedToolJournal {
        PendingCompletedToolJournal {
            app_sid: "same-chat".into(),
            tool_call_id: "call_3".into(),
            turn_id: Some(turn.into()),
            content: format!("tool_step|{status}|write|Write\ninput:{path}"),
            is_error: tool_failed(status),
        }
    }

    #[test]
    fn late_host_vision_result_stays_in_its_turn_and_cannot_restore_rewound_history() {
        let mut rows = vec![prompt("first"), prompt("second")];
        let job = PendingCompletedToolJournal::host_vision(
            "chat",
            "first",
            "host-vision-id".into(),
            "Recognizing image",
            &"图".repeat(6002),
            false,
        );
        assert_eq!(job.clone().apply(&mut rows), 1);
        assert_eq!(rows[1].id, "tool-host-vision-id::turn:first");
        assert_eq!(
            rows[1].content.lines().nth(1).unwrap().chars().count(),
            6000
        );
        assert!(rows[1].is_error);
        assert_eq!(rows[2].id, "second");
        assert_eq!(job.clone().apply(&mut rows), 0);
        rows.drain(..2);
        assert_eq!(job.apply(&mut rows), 0);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn delayed_write_and_same_id_in_next_turn_keep_their_own_results() {
        let mut journal = vec![prompt("first"), prompt("second")];
        let old = job("first", "failed", "原文件.md");
        let new = job("second", "completed", "另一个文件.md");
        // The first journal worker finishes after the second.
        assert_eq!(new.clone().apply(&mut journal), 1);
        assert_eq!(old.clone().apply(&mut journal), 1);
        assert_eq!(old.clone().apply(&mut journal), 0);
        assert_eq!(new.clone().apply(&mut journal), 0);
        assert_eq!(journal.len(), 4);
        assert_eq!(journal[1].id, "tool-call_3::turn:first");
        assert_eq!(journal[1].content, old.content);
        assert!(journal[1].is_error);
        assert_eq!(journal[3].id, "tool-call_3::turn:second");
        assert_eq!(journal[3].content, new.content);
        assert!(!journal[3].is_error);
        // A delayed completion cannot resurrect its turn after rewind.
        journal.truncate(2);
        assert_eq!(new.apply(&mut journal), 0);
        assert_eq!(journal.len(), 2);
    }

    #[test]
    fn unsuccessful_terminal_beats_optimistic_history_in_both_orders() {
        for status in [
            "failed",
            "error",
            "denied",
            "rejected",
            "cancelled",
            "canceled",
        ] {
            let mut journal = vec![prompt("turn")];
            let long = job("turn", "completed", "a long successful tool_result");
            let short = job("turn", status, "a");
            assert_eq!(long.clone().apply(&mut journal), 1);
            assert_eq!(short.clone().apply(&mut journal), 1);
            assert_eq!(long.apply(&mut journal), 0);
            assert_eq!(journal[1].content, short.content);
            assert_eq!(journal[1].is_error, short.is_error);
            assert!(journal_tool_is_terminal(&journal[1].content));
        }
    }

    #[test]
    fn stall_watchdog_only_sees_current_turn_even_after_interjection() {
        let mut journal = vec![prompt("old")];
        job("old", "completed", "a").apply(&mut journal);
        journal.push(prompt("new"));
        assert!(terminal_tool_ids(&journal, Some("new")).is_empty());
        assert!(terminal_tool_ids(&journal, Some("removed")).is_empty());
        let mut aside = prompt("aside");
        aside.marker = Some("interjection".into());
        journal.push(aside);
        let mut update = job("new", "completed", "b");
        assert_eq!(update.clone().apply(&mut journal), 1);
        update.content.push_str("\nadditional details");
        assert_eq!(update.clone().apply(&mut journal), 1);
        assert_eq!(journal.len(), 5);
        assert_eq!(journal[4].content, update.content);
        assert_eq!(
            terminal_tool_ids(&journal, Some("new")),
            HashSet::from(["call_3".into()])
        );
    }
}
