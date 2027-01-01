//! Each commit still publishes one complete compact JSON array under the
//! journal lock. Most stream updates only need to encode the last row.

use super::{is_user_prompt_message, read_with_source, session_dir, ChatMessageStored};
use crate::store_lock;
use std::io::{BufWriter, Write};
use std::path::Path;

fn write_journal(
    path: &Path,
    encode: impl FnOnce(&mut BufWriter<&mut std::fs::File>) -> std::io::Result<()>,
) -> Result<(), String> {
    store_lock::write_replace(path, |file| {
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        encode(&mut writer)?;
        writer.flush()
    })
}

pub(crate) fn write_messages_locked(
    path: &Path,
    messages: &[ChatMessageStored],
) -> Result<(), String> {
    write_journal(path, |writer| {
        serde_json::to_writer(writer, messages)?;
        Ok(())
    })
}

// 'source' was successfully decoded as a complete array in this transaction.
// Never guess an object boundary from punctuation in a message body. When
// replacing the last row require its entire encoding, including the comma.
fn reusable_prefix<'a>(source: &'a [u8], replaced: Option<&ChatMessageStored>) -> Option<&'a [u8]> {
    if !source.starts_with(br#"[{"id":"#) {
        return None;
    }
    let mut prefix = source.strip_suffix(b"]")?;
    if let Some(old) = replaced {
        // A single enormous row is cheaper to stream directly to disk.
        if old.content.len() + old.thought.as_ref().map_or(0, String::len) > 1024 * 1024 {
            return None;
        }
        let encoded = serde_json::to_vec(old).ok()?;
        prefix = prefix
            .strip_suffix(encoded.as_slice())?
            .strip_suffix(b",")?;
    }
    prefix.ends_with(b"}").then_some(prefix)
}

pub fn append_message(session_id: &str, msg: ChatMessageStored) -> Result<(), String> {
    append_turn_message(session_id, None, msg).map(|_| ())
}

/// A queued stream flush may arrive after rewind or after the next prompt.
/// Check ownership against the same locked snapshot we write. Legacy callers
/// without a prompt id still upsert by message id across the whole journal.
/// True only when the current turn was updated. A historical repair must
/// not bump recency or emit a terminal event that clears a newer turn's gates.
pub(crate) fn append_turn_message(
    session_id: &str,
    turn_id: Option<&str>,
    msg: ChatMessageStored,
) -> Result<bool, String> {
    let path = session_dir(session_id).join("messages.json");
    store_lock::with_exclusive_lock(&path, || {
        let (mut rows, source) = read_with_source::<Vec<ChatMessageStored>>(&path)?;
        let found = rows.iter().position(|row| row.id == msg.id);
        let insert_at = if let Some(owner) = turn_id {
            let Some(prompt) = rows
                .iter()
                .rposition(|row| row.id == owner && is_user_prompt_message(row))
            else {
                return Ok(false); // The owning prompt was removed.
            };
            // Mid-turn interjections do not end the original prompt.
            let end = (prompt + 1..rows.len())
                .find(|&i| is_user_prompt_message(&rows[i]))
                .unwrap_or(rows.len());
            if found.is_some_and(|i| i <= prompt || i >= end || rows[i].role != msg.role) {
                return Ok(false); // Never overwrite a different turn's row.
            }
            end
        } else {
            rows.len()
        };
        // Equal timestamps are intentional updates. A delayed flush must
        // never roll a newer row back, including when it is still the tail.
        if found.is_some_and(|i| msg.created_at < rows[i].created_at) {
            return Ok(false);
        }
        let current_turn = insert_at == rows.len();
        if current_turn && found.is_none_or(|i| i + 1 == rows.len()) {
            if let Some(prefix) = reusable_prefix(source.as_bytes(), found.map(|i| &rows[i])) {
                drop(rows);
                write_journal(&path, |writer| {
                    writer.write_all(prefix)?;
                    writer.write_all(b",")?;
                    serde_json::to_writer(&mut *writer, &msg)?;
                    writer.write_all(b"]")
                })?;
                return Ok(true);
            }
        }
        drop(source);
        if let Some(i) = found {
            rows[i] = msg;
        } else {
            rows.insert(insert_at, msg);
        }
        write_messages_locked(&path, &rows)?;
        Ok(current_turn)
    })
}
