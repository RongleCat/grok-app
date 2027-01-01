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
        #[serde(rename = "appendedTo", skip_serializing_if = "Option::is_none")]
        appended_to: Option<String>,
    },
}

pub fn poll(
    id: &str,
    known_revision: &str,
    append_after: Option<&str>,
) -> Result<SessionMessages, String> {
    let path = crate::paths::session_dir(id).join("messages.json");
    // A missing file can be a first-turn race. Never replace the UI's live
    // transcript or quarantine a file on a failed background poll.
    let mut bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let result = snapshot(&mut bytes, known_revision, append_after)?;
    #[cfg(all(debug_assertions, feature = "desktop-viewport-test"))]
    record_transfer(&result);
    Ok(result)
}

// Only the disposable, opt-in desktop fixture consumes this file. Count
// transferred rows, never message contents, user identifiers or raw paths.
#[cfg(all(debug_assertions, feature = "desktop-viewport-test"))]
fn record_transfer(result: &SessionMessages) {
    use std::io::Write;
    if std::env::var("GROK_APP_TEST_JOURNAL").as_deref() != Ok("1")
        || std::env::var_os("GROK_APP_HOME").is_none()
    {
        return;
    }
    if let SessionMessages::Poll {
        messages: Some(messages),
        appended_to,
        ..
    } = result
    {
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .append(true)
            .open(crate::paths::app_data_root().join("journal-stats"))
        {
            let _ = writeln!(
                log,
                "{} {}",
                u8::from(appended_to.is_some()),
                messages.len()
            );
        }
    }
}

fn revision(len: usize, hash: Sha256) -> String {
    format!("{len}:{}", hex::encode(hash.finalize()))
}

/// Only a caller holding the previous, fully decoded array opts into appends.
/// Verify that *every byte* up to its closing bracket still matches, even
/// across a same-size edit, rewind or tool result inserted into an old turn.
/// Hash the prefix once and fork the digest at the old array boundary.
fn snapshot(
    bytes: &mut [u8],
    known_revision: &str,
    append_after: Option<&str>,
) -> Result<SessionMessages, String> {
    let boundary = append_after
        .and_then(|r| r.split_once(':'))
        .and_then(|(size, _)| size.parse::<usize>().ok())
        .and_then(|size| size.checked_sub(1))
        .filter(|&end| end > 1 && bytes.get(end) == Some(&b',') && bytes[end - 1] == b'}');
    let mut hash = Sha256::new();
    let mut start = 0;
    if let Some(end) = boundary {
        hash.update(&bytes[..end]);
        let previous = revision(end + 1, hash.clone().chain_update(b"]"));
        if append_after == Some(&previous) {
            start = end;
        }
    }
    hash.update(&bytes[boundary.unwrap_or(0)..]);
    let revision = revision(bytes.len(), hash);
    let mut appended_to = None;
    let messages = if known_revision == revision {
        None
    } else if append_after == Some(&revision) {
        // UI changed, disk did not. Replay the caller's snapshot locally.
        appended_to = Some(revision.clone());
        Some(vec![])
    } else {
        if start != 0 {
            // The first comma after the verified array becomes the opening
            // bracket of the tail. Only mutate our private read buffer.
            bytes[start] = b'[';
            appended_to = append_after.map(str::to_owned);
        }
        let rows: Vec<ChatMessageStored> =
            serde_json::from_slice(&bytes[start..]).map_err(|e| e.to_string())?;
        if start != 0 && rows.is_empty() {
            return Err("invalid trailing journal comma".into());
        }
        Some(rows)
    };
    Ok(SessionMessages::Poll {
        revision,
        messages,
        appended_to,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(bytes: &[u8], known: &str) -> Result<SessionMessages, String> {
        super::snapshot(&mut bytes.to_vec(), known, None)
    }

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
        assert!(retry.len() < 112);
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

    #[test]
    fn append_only_repair_sends_only_new_rows_and_handles_projection_changes() {
        let old = row(&"会话".repeat(180_000));
        let first = serde_json::to_value(snapshot(&old, "").unwrap()).unwrap();
        let base = first["revision"].as_str().unwrap();
        let mut journal = old[..old.len() - 1].to_vec();
        journal.push(b',');
        journal.extend_from_slice(&row("next")[1..]);
        let full = serde_json::to_value(snapshot(&journal, "").unwrap()).unwrap();
        let append = super::snapshot(&mut journal, "", Some(base)).unwrap();
        let wire = serde_json::to_vec(&append).unwrap();
        assert!(wire.len() < 512);
        let delta: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(delta["appendedTo"], base);
        assert_eq!(delta["revision"], full["revision"]);
        assert_eq!(delta["messages"], serde_json::json!([full["messages"][1]]));
        let replay = super::snapshot(&mut old.clone(), "", Some(base)).unwrap();
        let replay = serde_json::to_value(replay).unwrap();
        assert_eq!(replay["appendedTo"], base);
        assert_eq!(replay["messages"], serde_json::json!([]));
        let same = super::snapshot(&mut old.clone(), base, Some(base)).unwrap();
        let same = serde_json::to_value(same).unwrap();
        assert!(same.get("appendedTo").is_none() && same["messages"].is_null());
    }

    #[test]
    fn never_splice_after_an_edit_rewind_or_malformed_cursor() {
        let prev = serde_json::to_value(snapshot(&row("old"), "").unwrap()).unwrap();
        let base = prev["revision"].as_str().unwrap();
        let mut changed = row("new");
        changed.pop();
        changed.push(b',');
        changed.extend_from_slice(&row("more")[1..]);
        for bytes in [changed, row("new"), b"[]".to_vec(), row("a")] {
            for cursor in [base, "0:x", "1:x", "bad", "18446744073709551615:x"] {
                let got = super::snapshot(&mut bytes.clone(), "", Some(cursor)).unwrap();
                let full = snapshot(&bytes, "").unwrap();
                assert_eq!(
                    serde_json::to_string(&got).unwrap(),
                    serde_json::to_string(&full).unwrap()
                );
            }
        }
        let mut corrupt = row("old");
        corrupt.pop();
        corrupt.extend_from_slice(b",]");
        assert!(super::snapshot(&mut corrupt, "", Some(base)).is_err());
    }
}
