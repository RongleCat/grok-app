//! Durable receipts shared by create and continue requests. A retry must not
//! dispatch again or resurrect a queue row already taken by the host.
use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use super::{
    app_data_root, ensure_app_dirs, non_empty, TurnResult, TurnStatus, CREATE_IDEMPOTENCY_PREFIX,
    IDEMPOTENCY_CAP, IDEMPOTENCY_FILE,
};
use crate::store_lock::{with_exclusive_lock, write_bytes_replace};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct IdempotencyStore {
    #[serde(default)]
    entries: Vec<IdempotencyEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdempotencyEntry {
    key: String,
    result: TurnResult,
}

fn idempotency_path() -> PathBuf {
    app_data_root().join(IDEMPOTENCY_FILE)
}

fn read_store(path: &std::path::Path) -> Result<IdempotencyStore, String> {
    match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(IdempotencyStore::default()),
        Err(e) => Err(e.to_string()),
    }
}

// Pre-namespace continue keys could be identical to a create storage key.
// Match the public receipt key as well before replaying either kind.
pub(super) fn recall_create(key: &str) -> Option<TurnResult> {
    let requested = key.strip_prefix(CREATE_IDEMPOTENCY_PREFIX)?;
    read_store(&idempotency_path())
        .ok()?
        .entries
        .into_iter()
        .find(|e| e.key == key && e.result.idempotency_key.as_deref() == Some(requested))
        .map(|e| e.result)
}

pub(super) fn remember_idempotency(key: &str, result: &TurnResult) {
    let _ = ensure_app_dirs();
    let path = idempotency_path();
    let saved = with_exclusive_lock(&path, || {
        let mut store = read_store(&path)?;
        store.entries.retain(|e| e.key != key);
        store.entries.push(IdempotencyEntry {
            key: key.to_string(),
            result: result.clone(),
        });
        let excess = store.entries.len().saturating_sub(IDEMPOTENCY_CAP);
        store.entries.drain(..excess);
        let bytes = serde_json::to_vec(&store).map_err(|e| e.to_string())?;
        write_bytes_replace(&path, &bytes)
    });
    if saved.is_err() {
        tracing::warn!("session API could not persist a dispatch receipt");
    }
}

pub(super) async fn continue_once<F, Fut>(
    session: &str,
    key: Option<&str>,
    dispatch: F,
) -> TurnResult
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = TurnResult>,
{
    let Some(key) = non_empty(key) else {
        return dispatch().await;
    };
    let session = session.trim();
    let storage_key = format!("session-turn:{}:{session}:{key}", session.len());
    let _guard = claim_idempotency(&storage_key).await;
    if let Ok(store) = read_store(&idempotency_path()) {
        if let Some(prev) = store.entries.into_iter().rev().find(|e| {
            (e.key == storage_key || e.key == key)
                && e.result.session_id == session
                && e.result.idempotency_key.as_deref() == Some(key)
        }) {
            return prev.result;
        }
    }
    let mut result = dispatch().await;
    result.idempotency_key = Some(key.to_owned());
    if result.status != TurnStatus::RetryLater {
        remember_idempotency(&storage_key, &result);
    }
    result
}

static IN_FLIGHT: LazyLock<std::sync::Mutex<HashSet<String>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

pub(super) struct InFlight {
    key: String,
}

fn in_flight_lock() -> std::sync::MutexGuard<'static, HashSet<String>> {
    IN_FLIGHT.lock().unwrap_or_else(|err| err.into_inner())
}

impl Drop for InFlight {
    fn drop(&mut self) {
        in_flight_lock().remove(&self.key);
    }
}

pub(super) async fn claim_idempotency(key: &str) -> InFlight {
    loop {
        {
            let mut guard = in_flight_lock();
            if guard.insert(key.to_string()) {
                return InFlight {
                    key: key.to_string(),
                };
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
