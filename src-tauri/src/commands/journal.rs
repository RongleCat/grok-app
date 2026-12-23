//! Conditional reads for the short post-turn journal repair window.
//! Disk writes atomically replace the whole file. Hash the exact snapshot we
//! parse so a same-size rewrite or coarse filesystem timestamp can't hide a
//! late edit. No host-side history cache or per-session revision table.

use crate::store::ChatMessageStored;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Serialize)]
#[serde(untagged)]
pub enum SessionMessages {
    /// Original array response for opening, exporting and older clients.
    Full(Vec<ChatMessageStored>),
    Poll {
        revision: String,
        messages: Option<Vec<ChatMessageStored>>,
    },
}

pub fn poll(id: &str, known_revision: &str) -> Result<SessionMessages, String> {
    let path = crate::paths::session_dir(id).join("messages.json");
    // A missing file can be a first-turn race. Never replace the UI's live
    // transcript or quarantine a file on a failed background poll.
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    snapshot(&bytes, known_revision)
}

fn snapshot(bytes: &[u8], known_revision: &str) -> Result<SessionMessages, String> {
    let revision = hex::encode(Sha256::digest(bytes));
    let messages = if revision == known_revision {
        None
    } else {
        Some(serde_json::from_slice(bytes).map_err(|e| e.to_string())?)
    };
    Ok(SessionMessages::Poll { revision, messages })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(content: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!([{
            "id": "a", "role": "assistant", "content": content,
            "createdAt": "2026-12-01T00:00:00Z"
        }]))
        .unwrap()
    }

    #[test]
    fn unchanged_retries_never_serialize_the_transcript_again() {
        let bytes = row(&"a".repeat(1024 * 1024));
        let first = serde_json::to_value(snapshot(&bytes, "").unwrap()).unwrap();
        assert_eq!(
            first["messages"][0]["content"].as_str().unwrap().len(),
            1024 * 1024
        );
        let revision = first["revision"].as_str().unwrap();
        let retry = serde_json::to_string(&snapshot(&bytes, revision).unwrap()).unwrap();
        assert_eq!(
            retry,
            format!(r#"{{"revision":"{revision}","messages":null}}"#)
        );
        assert!(retry.len() < 100);
    }

    #[test]
    fn equal_length_edits_and_empty_journals_are_distinct_from_unchanged() {
        let first = serde_json::to_value(snapshot(&row("abc"), "").unwrap()).unwrap();
        let revision = first["revision"].as_str().unwrap();
        let edited = serde_json::to_value(snapshot(&row("xyz"), revision).unwrap()).unwrap();
        assert_eq!(edited["messages"][0]["content"], "xyz");
        let empty = serde_json::to_value(snapshot(b"[]", revision).unwrap()).unwrap();
        assert_eq!(empty["messages"], serde_json::json!([]));
        assert!(snapshot(b"[", revision).is_err());
        assert_eq!(
            serde_json::to_string(&SessionMessages::Full(vec![])).unwrap(),
            "[]"
        );
    }
}
