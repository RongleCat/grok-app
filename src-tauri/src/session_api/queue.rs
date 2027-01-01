//! Durable external prompt FIFO. A successful enqueue must survive restart.
//! Read failures and capacity pressure must never evict acknowledged prompts.
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{app_data_root, auth_failure, TurnResult};
use crate::store_lock::with_exclusive_lock;

const QUEUE_CAP: usize = 200;

// drain_lock serializes dispatch, but GET remains available throughout.
// Bridge the interval after removal from disk and before a live turn owns it.
// Keep the session ID only. Dropping a cancelled drain clears the marker.
static HANDOFF: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

pub(super) struct QueueHandoff;

impl QueueHandoff {
    pub(super) fn start(session_id: &str) -> Self {
        *HANDOFF.lock() = Some(session_id.to_owned());
        Self
    }

    pub(super) fn active(session_id: &str) -> bool {
        HANDOFF.lock().as_deref() == Some(session_id)
    }
}

impl Drop for QueueHandoff {
    fn drop(&mut self) {
        *HANDOFF.lock() = None;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(super) struct PersistedQueue {
    #[serde(default)]
    pub(super) items: Vec<PersistedQueueItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PersistedQueueItem {
    pub(super) session_id: String,
    pub(super) item_id: String,
    pub(super) prompt: String,
    pub(super) created_at: i64,
    // Focus can move to another chat and retire the failed slot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) auth_paused: bool,
}

pub(super) fn queue_path() -> PathBuf {
    app_data_root().join("session-api-queue.json")
}

fn read_queue(path: &Path) -> Result<PersistedQueue, String> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
            Ok(PersistedQueue::default())
        }
        Err(e) => Err(e.to_string()),
    }
}

pub(super) fn load_persisted_queue() -> PersistedQueue {
    // A snapshot is only used to project status or skip a drain cycle. Every
    // write re-reads under the store lock and propagates failures.
    read_queue(&queue_path()).unwrap_or_default()
}

fn save_queue(path: &Path, store: &PersistedQueue) -> Result<(), String> {
    let body = serde_json::to_vec(store).map_err(|e| e.to_string())?;
    super::private_file::replace(path, &body)
}

fn update_queue<T>(
    edit: impl FnOnce(&mut Vec<PersistedQueueItem>) -> Result<(T, bool), String>,
) -> Result<T, String> {
    let path = queue_path();
    with_exclusive_lock(&path, || {
        let mut store = read_queue(&path)?;
        let (result, changed) = edit(&mut store.items)?;
        if changed {
            save_queue(&path, &store)?;
        }
        Ok(result)
    })
}

pub(super) fn persist_queue_item(item: PersistedQueueItem) -> Result<(), String> {
    update_queue(|items| {
        items.retain(|e| e.item_id != item.item_id);
        if items.len() >= QUEUE_CAP {
            return Err("queue full".to_owned());
        }
        items.push(item);
        Ok(((), true))
    })
}

pub(super) fn take_persisted_head(
    session_id: &str,
    pause_auth: bool,
) -> Option<PersistedQueueItem> {
    let result = update_queue(|items| {
        let Some(idx) = items.iter().position(|e| e.session_id == session_id) else {
            return Ok((None, false));
        };
        if pause_auth {
            let changed = !items[idx].auth_paused;
            items[idx].auth_paused = true;
            return Ok((None, changed));
        }
        let mut item = items.remove(idx);
        item.auth_paused = false;
        Ok((Some(item), true))
    });
    if pause_auth {
        // dispatch_turn re-arms this item only when the connection is ready.
        crate::injected_prompts::disarm(session_id);
    }
    result.unwrap_or_else(|_| {
        tracing::warn!("session API could not update the queue head");
        None
    })
}

pub(super) fn requeue_persisted_front(mut item: PersistedQueueItem, failure: &TurnResult) {
    item.auth_paused = auth_failure(failure);
    if update_queue(|items| {
        items.retain(|e| e.item_id != item.item_id);
        items.insert(0, item);
        Ok(((), true))
    })
    .is_err()
    {
        tracing::warn!("session API could not restore a queued prompt");
    }
}

/// Remove queued prompts only on explicit deletion. Losing the session slot
/// or failing to read the session index is not evidence of a deletion.
pub(crate) fn forget_external_queue(session_id: &str) {
    if !queue_path().is_file() {
        return;
    }
    if update_queue(|items| {
        let before = items.len();
        items.retain(|e| e.session_id != session_id);
        Ok(((), before != items.len()))
    })
    .is_err()
    {
        tracing::warn!("session API could not clear a deleted chat's queue");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(index: usize) -> PersistedQueueItem {
        PersistedQueueItem {
            session_id: format!("chat-{index}"),
            item_id: format!("q-{index}"),
            prompt: "test".to_owned(),
            created_at: index as i64,
            auth_paused: index == 0,
        }
    }

    #[test]
    fn backlog_and_invalid_files_cannot_evict_acknowledged_prompts() {
        let _lock = crate::paths::APP_HOME_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _home = super::super::tests::Home::enter();
        let path = queue_path();
        update_queue(|items| {
            items.extend((0..QUEUE_CAP).map(fixture));
            Ok(((), true))
        })
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        let raw = fs::read(&path).unwrap();
        assert!(persist_queue_item(fixture(QUEUE_CAP)).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
        forget_external_queue("chat-1");
        persist_queue_item(fixture(QUEUE_CAP)).unwrap();
        let queue = load_persisted_queue();
        assert!(queue.items[0].auth_paused);
        assert_eq!(queue.items[1].session_id, "chat-2");
        assert_eq!(queue.items.len(), QUEUE_CAP);
        fs::write(&path, b"truncated").unwrap();
        assert!(persist_queue_item(fixture(1)).is_err());
        assert!(take_persisted_head("chat-0", false).is_none());
        assert_eq!(fs::read(&path).unwrap(), b"truncated");
    }
}
