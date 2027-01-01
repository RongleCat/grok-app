//! Conditional reads for the short post-turn journal repair window.
//! Disk writes atomically replace the whole file. Hash the exact snapshot we
//! parse so a same-size rewrite or coarse filesystem timestamp can't hide a
//! late edit. No host-side history cache or per-session revision table.

use crate::store::ChatMessageStored;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{self, Read, Seek, SeekFrom};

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
    #[cfg(all(debug_assertions, feature = "desktop-viewport-test"))]
    let started = std::time::Instant::now();
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let (result, _boundary) = read_snapshot(file, known_revision, append_after)?;
    #[cfg(all(debug_assertions, feature = "desktop-viewport-test"))]
    record_transfer(
        &result,
        !known_revision.is_empty(),
        append_after.is_some(),
        _boundary,
        started.elapsed().as_millis(),
    );
    Ok(result)
}

// Only the disposable, opt-in desktop fixture consumes this file. Count
// rows and cursor flags, never message contents, identities or revisions.
#[cfg(all(debug_assertions, feature = "desktop-viewport-test"))]
fn record_transfer(
    result: &SessionMessages,
    known: bool,
    requested: bool,
    boundary: bool,
    read_ms: u128,
) {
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
            // Emit each line in one append even when a new turn overlaps IPC.
            let line = format!(
                "{} {} {} {} {} {read_ms}\n",
                u8::from(appended_to.is_some()),
                messages.len(),
                u8::from(known),
                u8::from(requested),
                u8::from(boundary),
            );
            let _ = log.write_all(line.as_bytes());
        }
    }
}

fn revision(len: usize, hash: Sha256) -> String {
    format!("{len}:{}", hex::encode(hash.finalize()))
}

const SCAN_BYTES: usize = 64 * 1024;

struct Scan {
    revision: String,
    len: usize,
    // Keep the fixture's distinction between a possible boundary and a
    // verified prefix. Only the latter permits skipping bytes on decode.
    boundary: bool,
    append_from: usize,
}

/// Verify every byte, including same-size edits, with bounded scratch space.
/// The caller's offset is only a hint about where to fork the digest.
fn scan(reader: &mut impl Read, append_after: Option<&str>) -> io::Result<Scan> {
    let offset = append_after
        .and_then(|r| r.split_once(':'))
        .and_then(|(size, _)| size.parse::<usize>().ok())
        .and_then(|size| size.checked_sub(1))
        .filter(|&end| end > 1);
    let mut hash = Sha256::new();
    let mut len = 0usize;
    let mut previous = 0;
    let mut boundary = false;
    let mut append_from = 0;
    let mut buffer = vec![0; SCAN_BYTES];
    loop {
        let n = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let next = len
            .checked_add(n)
            .ok_or_else(|| io::Error::other("journal too large"))?;
        let chunk = &buffer[..n];
        if let Some(end) = offset.filter(|end| (len..next).contains(end)) {
            let (prefix, tail) = chunk.split_at(end - len);
            hash.update(prefix);
            // A short read can split the closing brace and the comma.
            boundary = prefix.last().copied().unwrap_or(previous) == b'}' && tail[0] == b',';
            if boundary {
                let old = revision(end + 1, hash.clone().chain_update(b"]"));
                if append_after == Some(&old) {
                    append_from = end;
                }
            }
            hash.update(tail);
        } else {
            hash.update(chunk);
        }
        previous = chunk[n - 1];
        len = next;
    }
    Ok(Scan {
        revision: revision(len, hash),
        len,
        boundary,
        append_from,
    })
}

fn read_snapshot(
    mut reader: impl Read + Seek,
    known_revision: &str,
    append_after: Option<&str>,
) -> Result<(SessionMessages, bool), String> {
    let mut bytes = Vec::new();
    let first = known_revision.is_empty() && append_after.is_none();
    let Scan {
        revision,
        len,
        boundary,
        append_from,
    } = if first {
        // A cold read always needs all rows. Read once, hash once.
        reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        Scan {
            revision: revision(bytes.len(), Sha256::new().chain_update(&bytes)),
            len: bytes.len(),
            boundary: false,
            append_from: 0,
        }
    } else {
        scan(&mut reader, append_after).map_err(|e| e.to_string())?
    };
    let mut appended_to = None;
    let messages = if known_revision == revision {
        None
    } else if append_after == Some(&revision) {
        // UI changed, disk did not. Replay the caller's snapshot locally.
        appended_to = Some(revision.clone());
        Some(vec![])
    } else {
        if !first {
            // Writers replace files atomically. Rewind this handle, never
            // reopen the path, even when an edit requires all rows again.
            reader
                .seek(SeekFrom::Start(append_from as u64))
                .map_err(|e| e.to_string())?;
            bytes.resize(len - append_from, 0);
            reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        }
        if append_from != 0 {
            // The first comma after the verified array becomes the opening
            // bracket of the tail. Only mutate our private read buffer.
            bytes[0] = b'[';
            appended_to = append_after.map(str::to_owned);
        }
        let rows: Vec<ChatMessageStored> =
            serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if append_from != 0 && rows.is_empty() {
            return Err("invalid trailing journal comma".into());
        }
        Some(rows)
    };
    Ok((
        SessionMessages::Poll {
            revision,
            messages,
            appended_to,
        },
        boundary,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn poll_bytes(
        bytes: &[u8],
        known: &str,
        after: Option<&str>,
    ) -> Result<SessionMessages, String> {
        read_snapshot(Cursor::new(bytes), known, after).map(|(messages, _)| messages)
    }

    fn snapshot(bytes: &[u8], known: &str) -> Result<SessionMessages, String> {
        poll_bytes(bytes, known, None)
    }

    fn row(content: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!([{
            "id": "a", "role": "assistant", "content": content,
            "createdAt": "2026-12-01T00:00:00Z"
        }]))
        .unwrap()
    }

    struct Measured<'a> {
        reader: Cursor<&'a [u8]>,
        total: usize,
        largest: usize,
        seeks: Vec<SeekFrom>,
    }

    impl<'a> Measured<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                reader: Cursor::new(bytes),
                total: 0,
                largest: 0,
                seeks: vec![],
            }
        }
    }

    impl Read for Measured<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.largest = self.largest.max(buf.len());
            let n = self.reader.read(buf)?;
            self.total += n;
            Ok(n)
        }
    }

    impl Seek for Measured<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks.push(pos);
            self.reader.seek(pos)
        }
    }

    #[test]
    fn large_snapshot_reads_once_then_scans_bounded_blocks_and_only_decodes_the_tail() {
        // Place the comma at the very start of the following block.
        let offset = 8 * 1024 * 1024;
        let mut disk = row(&"a".repeat(offset + 1 - row("").len()));
        let mut first = Measured::new(&disk);
        let (SessionMessages::Poll { revision: base, .. }, false) =
            read_snapshot(&mut first, "", None).unwrap()
        else {
            panic!("missing initial history");
        };
        assert!(first.seeks.is_empty());
        assert_eq!(first.total, disk.len());
        assert_eq!(base, format!("{}:{:x}", disk.len(), Sha256::digest(&disk)));

        disk[offset] = b',';
        disk.extend_from_slice(&row("tail")[1..]);
        let mut delta = Measured::new(&disk);
        let (result, boundary) = read_snapshot(&mut delta, &base, Some(&base)).unwrap();
        assert!(boundary);
        assert_eq!(delta.seeks, [SeekFrom::Start(offset as u64)]);
        assert_eq!(delta.total, disk.len() + disk.len() - offset);
        assert!(delta.largest <= SCAN_BYTES);
        let result = serde_json::to_value(result).unwrap();
        assert_eq!(result["appendedTo"], base);
        assert_eq!(result["messages"].as_array().unwrap().len(), 1);
        assert_eq!(result["messages"][0]["content"], "tail");
        let current = result["revision"].as_str().unwrap();
        assert_eq!(
            current,
            format!("{}:{:x}", disk.len(), Sha256::digest(&disk))
        );

        let mut unchanged = Measured::new(&disk);
        let oversized = format!("{}:{}", usize::MAX, "0".repeat(64));
        let (result, boundary) = read_snapshot(&mut unchanged, current, Some(&oversized)).unwrap();
        assert!(!boundary);
        assert!(matches!(
            result,
            SessionMessages::Poll { messages: None, .. }
        ));
        assert!(unchanged.seeks.is_empty());
        assert_eq!(unchanged.total, disk.len());
        assert!(unchanged.largest <= SCAN_BYTES);
    }

    #[test]
    fn edited_prefix_rewinds_the_scanned_handle_when_the_path_changes() {
        struct Replaced {
            file: std::fs::File,
            path: std::path::PathBuf,
        }
        impl Read for Replaced {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.file.read(buf)
            }
        }
        impl Seek for Replaced {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                assert_eq!(pos, SeekFrom::Start(0));
                // Change the path between the digest and decode, leaving
                // the open handle on the previously scanned generation.
                std::fs::rename(&self.path, self.path.with_extension("old"))?;
                std::fs::write(&self.path, row("another generation"))?;
                self.file.seek(pos)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("messages.json");
        let old = row("old");
        let base = revision(old.len(), Sha256::new().chain_update(&old));
        let mut disk = row("new");
        *disk.last_mut().unwrap() = b',';
        disk.extend_from_slice(&row("more")[1..]);
        std::fs::write(&path, &disk).unwrap();
        let reader = Replaced {
            file: std::fs::File::open(&path).unwrap(),
            path: path.clone(),
        };
        let (result, boundary) = read_snapshot(reader, &base, Some(&base)).unwrap();
        assert!(boundary); // Valid shape alone must not authorize an append.
        assert_eq!(std::fs::read(path).unwrap(), row("another generation"));
        assert_eq!(
            serde_json::to_vec(&result).unwrap(),
            serde_json::to_vec(&snapshot(&disk, "").unwrap()).unwrap(),
        );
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
        let append = poll_bytes(&journal, "", Some(base)).unwrap();
        let wire = serde_json::to_vec(&append).unwrap();
        assert!(wire.len() < 512);
        let delta: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(delta["appendedTo"], base);
        assert_eq!(delta["revision"], full["revision"]);
        assert_eq!(delta["messages"], serde_json::json!([full["messages"][1]]));
        let replay = poll_bytes(&old, "", Some(base)).unwrap();
        let replay = serde_json::to_value(replay).unwrap();
        assert_eq!(replay["appendedTo"], base);
        assert_eq!(replay["messages"], serde_json::json!([]));
        let same = poll_bytes(&old, base, Some(base)).unwrap();
        let same = serde_json::to_value(same).unwrap();
        assert!(same.get("appendedTo").is_none() && same["messages"].is_null());
    }

    #[test]
    fn compact_fixture_keeps_its_byte_boundary_across_store_round_trips() {
        // Same field order and timestamp as the desktop history fixture.
        let seed = r#"[{"id":"a","role":"user","content":"早先的消息\r\n第二行","thought":null,"createdAt":"2026-12-01T00:00:00Z","isError":false}]"#.as_bytes();
        let SessionMessages::Poll {
            revision: base,
            messages: Some(mut rows),
            ..
        } = snapshot(seed, "").unwrap()
        else {
            panic!("missing initial history");
        };
        assert_eq!(serde_json::to_vec(&rows).unwrap(), seed);
        let mut next = rows[0].clone();
        next.id = "b".into();
        rows.push(next);
        let disk = serde_json::to_vec(&rows).unwrap();
        let probe = scan(&mut disk.as_slice(), Some(&base)).unwrap();
        assert!(probe.boundary);
        assert_eq!(probe.append_from, seed.len() - 1);
        let result = poll_bytes(&disk, "", Some(&base)).unwrap();
        let response = serde_json::to_value(result).unwrap();
        assert_eq!(response["appendedTo"], base);
        assert_eq!(response["messages"], serde_json::json!([rows[1]]));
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
                let got = poll_bytes(&bytes, "", Some(cursor)).unwrap();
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
        assert!(poll_bytes(&corrupt, "", Some(base)).is_err());
    }
}
