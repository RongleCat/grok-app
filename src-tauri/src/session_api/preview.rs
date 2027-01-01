//! Bounded read for the local API's last-reply preview. Each request opens
//! its own snapshot so a replacement, rewind or same-size edit is visible.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use super::last_assistant_preview;
use crate::store::{self, ChatMessageStored};

const READ_LIMIT: usize = 256 * 1024;
const HEADER: &[u8] = br#"[{"id":""#;
const BOUNDARY: &[u8] = br#"},{"id":""#;

pub(super) fn for_session(id: &str) -> (Option<String>, bool) {
    File::open(crate::paths::session_dir(id).join("messages.json"))
        .ok()
        .and_then(|mut file| read_tail(&mut file))
        .unwrap_or_else(|| last_assistant_preview(&store::load_messages(id)))
}

fn read_tail(file: &mut (impl Read + Seek)) -> Option<(Option<String>, bool)> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    if len <= READ_LIMIT as u64 {
        return None;
    }
    file.rewind().ok()?;
    let mut header = [0; HEADER.len()];
    file.read_exact(&mut header).ok()?;
    if header.as_slice() != HEADER {
        return None;
    }
    let mut tail = vec![0; READ_LIMIT - HEADER.len()];
    file.seek(SeekFrom::Start(len - tail.len() as u64)).ok()?;
    file.read_exact(&mut tail).ok()?;
    if file.seek(SeekFrom::End(0)).ok()? != len {
        return None;
    }

    // Only splice after a plain message in store::write_messages_locked's
    // compact format. Text escapes quotes and attachment entries end with
    // isDir. Never search past a suspicious boundary for another candidate.
    let start = tail.windows(BOUNDARY.len()).position(|w| w == BOUNDARY)? + 1;
    let previous = &tail[..start];
    if !previous.ends_with(br#","isError":false}"#) && !previous.ends_with(br#","isError":true}"#) {
        return None;
    }
    // Serde must consume complete rows through the actual array terminator.
    // Canonical round-trip rejects foreign fields silently ignored by serde.
    tail[start] = b'[';
    let suffix = &tail[start..];
    let rows: Vec<ChatMessageStored> = serde_json::from_slice(suffix).ok()?;
    if serde_json::to_vec(&rows).ok()?.as_slice() != suffix {
        return None;
    }
    let preview = last_assistant_preview(&rows);
    // An empty error is decisive. Otherwise a usable row may be farther back.
    (preview.0.is_some() || preview.1).then_some(preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_api::{tests::Home, LAST_ASSISTANT_MAX_CHARS};
    use std::io::{self, Cursor};

    fn row(role: &str, content: &str) -> ChatMessageStored {
        ChatMessageStored {
            id: uuid::Uuid::new_v4().to_string(),
            role: role.into(),
            content: content.into(),
            thought: None,
            created_at: chrono::Utc::now(),
            is_error: false,
            attachments: None,
            marker: None,
        }
    }

    struct Counted<'a> {
        input: Cursor<&'a [u8]>,
        bytes: usize,
    }

    impl Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let count = self.input.read(buf)?;
            self.bytes += count;
            Ok(count)
        }
    }

    impl Seek for Counted<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.input.seek(pos)
        }
    }

    #[test]
    fn bounded_read_matches_full_preview_with_unicode_escapes_and_trailing_tools() {
        let mut marker = row("assistant", "not a reply");
        marker.marker = Some("context_compact".into());
        let rows = [
            row("user", &"旧消息".repeat(500_000)),
            row(
                "assistant",
                &format!(
                    "  正文\r\n}},{{\"id\":\"fake\"}}\\\n{}",
                    "好".repeat(34_000)
                ),
            ),
            marker,
            row("assistant", "  \n"),
            row("tool", "tool result"),
        ];
        let bytes = serde_json::to_vec(&rows).unwrap();
        let mut reader = Counted {
            input: Cursor::new(bytes.as_slice()),
            bytes: 0,
        };
        let preview = read_tail(&mut reader).unwrap();
        assert_eq!(preview, last_assistant_preview(&rows));
        assert!(reader.bytes <= READ_LIMIT && reader.bytes < bytes.len() / 10);
        let text = preview.0.unwrap();
        assert_eq!(text.chars().count(), LAST_ASSISTANT_MAX_CHARS);
        assert!(text.starts_with("正文\r\n") && text.ends_with('…'));
    }

    #[test]
    fn empty_error_stops_search_but_an_empty_reply_needs_the_earlier_history() {
        let mut rows = [
            row("assistant", "earlier"),
            row("user", &"a".repeat(READ_LIMIT)),
            row("assistant", ""),
        ];
        assert_eq!(
            read_tail(&mut Cursor::new(serde_json::to_vec(&rows).unwrap())),
            None
        );
        rows[2].is_error = true;
        assert_eq!(
            read_tail(&mut Cursor::new(serde_json::to_vec(&rows).unwrap())),
            Some((None, true))
        );
    }

    #[test]
    fn incomplete_or_nested_objects_do_not_supply_a_reply() {
        let mut rows = [
            row("user", &"x".repeat(READ_LIMIT)),
            row("assistant", "reply"),
        ];
        let mut bytes = serde_json::to_vec(&rows).unwrap();
        for _ in 0..3 {
            bytes.pop();
            assert!(read_tail(&mut Cursor::new(&bytes)).is_none());
        }
        // A nested object can contain message-like keys as well as file
        // fields. Neither its enclosing array nor a cut at its end qualifies.
        rows[0].attachments = Some(vec![store::MessageAttachmentStored {
            path: "/a".into(),
            name: "a".into(),
            is_dir: false,
        }]);
        let mut nested = serde_json::to_string(&rows[..1]).unwrap();
        nested.truncate(nested.len() - 3); // Remove ]}] after the first file.
        nested.push(',');
        nested.push_str(&serde_json::to_string(&rows[1]).unwrap());
        nested.pop();
        nested.push_str(r#","path":"/b","name":"b","isDir":false}]"#);
        assert!(read_tail(&mut Cursor::new(nested.as_bytes())).is_none());
        nested.push_str("}]");
        let full: Vec<ChatMessageStored> = serde_json::from_str(&nested).unwrap();
        assert_eq!(last_assistant_preview(&full), (None, false));
        assert!(read_tail(&mut Cursor::new(nested.as_bytes())).is_none());
    }

    #[test]
    fn detail_follows_same_length_edits_rewinds_and_oversize_fallbacks() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _home = Home::enter();
        let meta = store::create_session(None, None, false).unwrap();
        let mut rows = [
            row("assistant", "old"),
            row("user", &"x".repeat(READ_LIMIT)),
            row("assistant", "one"),
        ];
        let put = |slice: &[ChatMessageStored]| store::replace_messages(&meta.id, slice).unwrap();
        put(&rows);
        assert_eq!(for_session(&meta.id), (Some("one".into()), false));
        rows[2].content = "two".into();
        put(&rows);
        assert_eq!(for_session(&meta.id), (Some("two".into()), false));
        rows[2].content = "长".repeat(READ_LIMIT);
        put(&rows);
        assert!(read_tail(&mut Cursor::new(serde_json::to_vec(&rows).unwrap())).is_none());
        assert_eq!(for_session(&meta.id), last_assistant_preview(&rows));
        put(&rows[..1]);
        assert_eq!(for_session(&meta.id), (Some("old".into()), false));
    }
}
