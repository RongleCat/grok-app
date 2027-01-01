//! Official models from Grok CLI caches (1.x) and ACP initialize (2.x).
//!
//! Providers / relays are **channels** managed on the Providers settings page —
//! they must never appear as selectable model chips.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::paths::resolve_agent_grok_home;
use crate::store;

mod unified;
pub use unified::{invalidate_unified, list_for_menu};

/// Live per-model context windows reported by the agent during `initialize`
/// (ClaudeCode `_meta.modelState.availableModels[].totalContextTokens`).
/// Merged on top of cache-derived windows at read time. Grok CLI does not
/// populate this yet (soft-fail → empty).
static LIVE_CONTEXT_WINDOWS: LazyLock<Mutex<BTreeMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Merge live context windows discovered during `initialize`.
/// Called from `acp_client` after the handshake. Idempotent; latest wins.
pub fn merge_live_context_windows(windows: HashMap<String, u64>) {
    let mut guard = LIVE_CONTEXT_WINDOWS
        .lock()
        .expect("LIVE_CONTEXT_WINDOWS poisoned");
    for (id, tokens) in windows {
        guard.insert(id, tokens);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningEffort {
    pub id: String,
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableModel {
    pub id: String,
    pub label: String,
    /// Always "official" for catalog entries (providers are not models).
    pub source: String,
    #[serde(default)]
    pub is_default: bool,
    /// Per-model reasoning efforts from CLI `info.reasoning_efforts` (may be empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<ReasoningEffort>,
    /// Only present for a visible, verified boolean Fast option from ACP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_fast: Option<bool>,
    /// Model context window in tokens (live-merged from `initialize` first,
    /// then cache `info.totalContextTokens` / `info.context_window`).
    /// This is the catalog default, not the only size the model accepts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Selectable windows from `info.context_windows` / `info.contextWindows`.
    /// Order is the catalog order. Empty when the CLI did not advertise a list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_windows: Vec<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableModelsResult {
    pub models: Vec<AvailableModel>,
    pub default_model_id: String,
    pub origin: Option<String>,
    pub fetched_at: Option<String>,
}

struct ParsedCacheModel {
    label: String,
    reasoning_efforts: Vec<ReasoningEffort>,
    context_window: Option<u64>,
    context_windows: Vec<u64>,
}

/// New official chats start here when the model advertises it.
/// The CLI catalog field `context_window` stays 256k.
pub const APP_DEFAULT_CONTEXT_WINDOW: u64 = 500_000;

/// 500k when this model lists it, otherwise no app override.
pub fn app_default_context_window(model: &AvailableModel) -> Option<u64> {
    if model_supports_context_window(model, APP_DEFAULT_CONTEXT_WINDOW) {
        Some(APP_DEFAULT_CONTEXT_WINDOW)
    } else {
        None
    }
}

/// Catalog default or an entry in `context_windows`. Matches the CLI agent.
pub fn model_supports_context_window(model: &AvailableModel, window: u64) -> bool {
    if window == 0 {
        return false;
    }
    if model.context_window == Some(window) {
        return true;
    }
    model.context_windows.contains(&window)
}

/// Positive integers from `info.context_windows` or `info.contextWindows`.
/// Non-arrays, empties, and non-positive values yield an empty list. Order kept.
fn parse_context_windows(body: &serde_json::Value) -> Vec<u64> {
    let raw = body
        .pointer("/info/context_windows")
        .or_else(|| body.pointer("/info/contextWindows"));
    let Some(arr) = raw.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for value in arr {
        let Some(n) = value.as_u64().filter(|n| *n > 0) else {
            continue;
        };
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn user_grok_home() -> PathBuf {
    crate::process_util::user_home().join(".grok")
}

/// Static fallback matches the live CLI cache: default 256k, also 500k.
const OFFICIAL_FALLBACK_CONTEXT_WINDOW: u64 = 256_000;
const OFFICIAL_FALLBACK_CONTEXT_WINDOWS: [u64; 2] = [256_000, 500_000];

/// Newest official catalog id used as the empty-cache / preferred default.
pub const OFFICIAL_FALLBACK_MODEL_ID: &str = "grok-4.7";
const OFFICIAL_FALLBACK_MODEL_LABEL: &str = "Grok 4.7";
const OFFICIAL_FAST_MODEL_ID: &str = "grok-4.7-build-fast";
const OFFICIAL_FAST_MODEL_LABEL: &str = "Grok 4.7 Fast";
/// Prefer standard 4.7 over Fast (2× price, not in the free tier), then older ids.
const OFFICIAL_PREFERRED_IDS: &[&str] =
    &["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"];

fn grok_45_fallback_efforts() -> Vec<ReasoningEffort> {
    vec![
        ReasoningEffort {
            id: "low".into(),
            value: "low".into(),
            label: "Low Effort".into(),
            description: "Quick, fast implementations".into(),
            is_default: false,
        },
        ReasoningEffort {
            id: "medium".into(),
            value: "medium".into(),
            label: "Medium Effort".into(),
            description: "Balanced effort with standard implementation and testing".into(),
            is_default: false,
        },
        ReasoningEffort {
            id: "high".into(),
            value: "high".into(),
            label: "High Effort".into(),
            description: "Higher implementation quality with extensive reasoning".into(),
            is_default: true,
        },
    ]
}

fn insert_fallback_model(
    by_id: &mut BTreeMap<String, AvailableModel>,
    id: &str,
    label: &str,
    efforts: Vec<ReasoningEffort>,
) {
    by_id.insert(
        id.into(),
        AvailableModel {
            id: id.into(),
            label: label.into(),
            source: "official".into(),
            supports_fast: None,
            is_default: false,
            reasoning_efforts: efforts,
            context_window: Some(OFFICIAL_FALLBACK_CONTEXT_WINDOW),
            context_windows: OFFICIAL_FALLBACK_CONTEXT_WINDOWS.to_vec(),
        },
    );
}

fn insert_static_fallback(by_id: &mut BTreeMap<String, AvailableModel>) {
    insert_fallback_model(
        by_id,
        OFFICIAL_FALLBACK_MODEL_ID,
        OFFICIAL_FALLBACK_MODEL_LABEL,
        official_fallback_efforts(),
    );
    insert_fallback_model(
        by_id,
        OFFICIAL_FAST_MODEL_ID,
        OFFICIAL_FAST_MODEL_LABEL,
        official_fallback_efforts(),
    );
    insert_fallback_model(by_id, "grok-4.6", "Grok 4.6", official_fallback_efforts());
    insert_fallback_model(by_id, "grok-4.5", "Grok 4.5", grok_45_fallback_efforts());
}

/// True when a models cache file lists `model_id` and it is not hidden.
pub fn cache_file_has_model(path: &Path, model_id: &str) -> bool {
    let id = model_id.trim();
    if id.is_empty() {
        return false;
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(body) = v.get("models").and_then(|m| m.get(id)) else {
        return false;
    };
    let hidden = body
        .pointer("/info/hidden")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    !hidden
}

/// True when the agent home for this session mode, or `~/.grok`, lists `model_id`.
/// Does not call [`crate::store::load_settings`] (that migration calls this).
pub fn official_caches_have_model(session_data_mode: &str, model_id: &str) -> bool {
    let agent_cache =
        crate::paths::resolve_agent_grok_home(session_data_mode).join("models_cache.json");
    if cache_file_has_model(&agent_cache, model_id) {
        return true;
    }
    cache_file_has_model(&user_grok_home().join("models_cache.json"), model_id)
}

fn official_fallback_efforts() -> Vec<ReasoningEffort> {
    vec![
        ReasoningEffort {
            id: "low".into(),
            value: "low".into(),
            label: "Low Effort".into(),
            description: "Quick, fast implementations".into(),
            is_default: false,
        },
        ReasoningEffort {
            id: "medium".into(),
            value: "medium".into(),
            label: "Medium Effort".into(),
            description: "Balanced effort with standard implementation and testing".into(),
            is_default: false,
        },
        ReasoningEffort {
            id: "high".into(),
            value: "high".into(),
            label: "High Effort".into(),
            description: "Higher implementation quality with extensive reasoning".into(),
            is_default: false,
        },
        ReasoningEffort {
            id: "xhigh".into(),
            value: "xhigh".into(),
            label: "Extra High Effort".into(),
            description: "Highest effort and reasoning level".into(),
            is_default: true,
        },
    ]
}

/// CLI grok-4.6 cache marks both `xhigh` and `high` as default. Product
/// default on 4.6 is **xhigh**.
fn normalize_effort_defaults(efforts: &mut [ReasoningEffort]) {
    let default_count = efforts.iter().filter(|e| e.is_default).count();
    if default_count <= 1 {
        return;
    }
    if efforts.iter().any(|e| e.id.eq_ignore_ascii_case("xhigh")) {
        for e in efforts.iter_mut() {
            e.is_default = e.id.eq_ignore_ascii_case("xhigh");
        }
        return;
    }
    if !efforts.iter().any(|e| e.id.eq_ignore_ascii_case("high")) {
        return;
    }
    for e in efforts.iter_mut() {
        e.is_default = e.id.eq_ignore_ascii_case("high");
    }
}

fn preferred_official_model_id(
    by_id: &BTreeMap<String, AvailableModel>,
    settings_model: Option<&str>,
) -> String {
    if let Some(id) = settings_model.map(str::trim).filter(|s| !s.is_empty()) {
        // Official cache never contains custom provider route ids.
        if by_id.contains_key(id) {
            return id.to_string();
        }
    }
    for id in OFFICIAL_PREFERRED_IDS {
        if by_id.contains_key(*id) {
            return (*id).to_string();
        }
    }
    by_id
        .keys()
        .next()
        .cloned()
        .unwrap_or_else(|| OFFICIAL_FALLBACK_MODEL_ID.into())
}

/// Parse `/info/reasoning_efforts` from a models_cache entry body.
fn parse_reasoning_efforts(body: &serde_json::Value) -> Vec<ReasoningEffort> {
    let Some(arr) = body
        .pointer("/info/reasoning_efforts")
        .or_else(|| body.pointer("/info/reasoningEfforts"))
        .and_then(|x| x.as_array())
    else {
        return Vec::new();
    };
    let mut efforts: Vec<ReasoningEffort> = arr
        .iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let value = item
                .get("value")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            let label = item
                .get("label")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            let description = item
                .get("description")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            // CLI cache uses `"default": true`; host API exposes `isDefault`.
            let is_default = item
                .get("default")
                .and_then(|x| x.as_bool())
                .or_else(|| item.get("isDefault").and_then(|x| x.as_bool()))
                .or_else(|| item.get("is_default").and_then(|x| x.as_bool()))
                .unwrap_or(false);
            Some(ReasoningEffort {
                id: id.to_string(),
                value,
                label,
                description,
                is_default,
            })
        })
        .collect();
    normalize_effort_defaults(&mut efforts);
    efforts
}

struct ParsedModelsCache {
    models: BTreeMap<String, ParsedCacheModel>,
    origin: Option<String>,
    fetched_at: Option<String>,
}

fn read_models_cache(path: &Path) -> Option<ParsedModelsCache> {
    let raw = fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let models_obj = v.get("models")?.as_object()?;
    let mut map = BTreeMap::new();
    let mut has_valid_entry = false;
    for (id, body) in models_obj {
        // Keep the existing ID-only fallback for object bodies without `info`.
        // Scalar bodies / malformed `info` are corrupt entries, not selectable
        // model IDs, and cannot make a newer snapshot authoritative.
        if id.trim().is_empty()
            || !body.is_object()
            || body.get("info").is_some_and(|info| !info.is_object())
        {
            continue;
        }
        has_valid_entry = true;
        let hidden = body
            .pointer("/info/hidden")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        if hidden {
            continue;
        }
        // Skip entries that look like provider routes (have a custom base_url override
        // without being the official chat-proxy catalog shape). Official cache entries
        // expose info.model / info.name from cli-chat-proxy.
        let label = body
            .pointer("/info/name")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let reasoning_efforts = parse_reasoning_efforts(body);
        let context_window = body
            .pointer("/info/totalContextTokens")
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0)
            .or_else(|| {
                body.pointer("/info/context_window")
                    .and_then(|v| v.as_u64())
                    .filter(|n| *n > 0)
            });
        let context_windows = parse_context_windows(body);
        map.insert(
            id.clone(),
            ParsedCacheModel {
                label,
                reasoning_efforts,
                context_window,
                context_windows,
            },
        );
    }
    // No usable entries means this snapshot cannot mask another home. Valid
    // hidden entries still count, so an all-hidden latest snapshot stays empty.
    if !has_valid_entry {
        return None;
    }
    let origin = v
        .get("origin")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let fetched_at = v
        .get("fetched_at")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    Some(ParsedModelsCache {
        models: map,
        origin,
        fetched_at,
    })
}

/// Models the user can select in the composer.
///
/// **Only** official Grok Build catalog IDs from `models_cache.json`.
/// Custom providers (`[model.*]` in config.toml) are channels — switch them under
/// Settings → Account → Providers, not here.
pub fn list_available_models() -> AvailableModelsResult {
    unified::current_catalog().unwrap_or_else(legacy_models)
}

fn legacy_models() -> AvailableModelsResult {
    let settings = store::load_settings();
    let agent_home = resolve_agent_grok_home(&settings.session_data_mode);

    list_available_models_from_caches(
        &[
            agent_home.join("models_cache.json"),
            user_grok_home().join("models_cache.json"),
        ],
        settings.model_id.as_deref(),
    )
}

/// Select one complete snapshot, never a union: newer hidden / removed entries
/// must not be resurrected from an older home. Valid RFC3339 timestamps win over
/// missing / invalid timestamps. Ties keep the first path (the configured home).
fn newest_models_cache(paths: &[PathBuf]) -> Option<ParsedModelsCache> {
    let mut selected = None;
    let mut newest_time = None;
    for path in paths {
        let Some(cache) = read_models_cache(path) else {
            continue;
        };
        let time = cache
            .fetched_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
        if selected.is_none() || time > newest_time {
            newest_time = time;
            selected = Some(cache);
        }
    }
    selected
}

fn list_available_models_from_caches(
    paths: &[PathBuf],
    settings_model: Option<&str>,
) -> AvailableModelsResult {
    let mut by_id = BTreeMap::new();
    let mut origin = None;
    let mut fetched_at = None;
    if let Some(cache) = newest_models_cache(paths) {
        origin = cache.origin;
        fetched_at = cache.fetched_at;
        for (id, parsed) in cache.models {
            by_id.insert(
                id.clone(),
                AvailableModel {
                    id,
                    label: parsed.label,
                    source: "official".into(),
                    supports_fast: None,
                    is_default: false,
                    reasoning_efforts: parsed.reasoning_efforts,
                    context_window: parsed.context_window,
                    context_windows: parsed.context_windows,
                },
            );
        }
    } else {
        // Only no usable snapshot permits the offline fallback. In particular,
        // do not restore known IDs hidden by an authoritative live catalog.
        insert_static_fallback(&mut by_id);
    }

    // Overlay live windows discovered during `initialize` (ClaudeCode).
    // Live values win over cache-derived windows; absent entries stay as-is.
    {
        let live = LIVE_CONTEXT_WINDOWS
            .lock()
            .expect("LIVE_CONTEXT_WINDOWS poisoned");
        for (id, tokens) in live.iter() {
            if let Some(m) = by_id.get_mut(id) {
                m.context_window = Some(*tokens);
            }
        }
    }

    // Prefer a saved official catalog id; ignore stale provider route ids
    // (e.g. "yunyi"). Otherwise prefer the newest official present.
    let preferred = preferred_official_model_id(&by_id, settings_model);

    let mut models: Vec<AvailableModel> = by_id.into_values().collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    for m in &mut models {
        m.is_default = m.id == preferred;
    }

    AvailableModelsResult {
        models,
        default_model_id: preferred,
        origin,
        fetched_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_cache_parses_official_entry() {
        let dir = std::env::temp_dir().join(format!("grok-app-models-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("models_cache.json");
        fs::write(
            &path,
            r#"{
              "fetched_at": "2026-07-23T00:00:00Z",
              "origin": "https://cli-chat-proxy.grok.com/v1/models",
              "models": {
                "grok-4.5": {
                  "info": { "id": "grok-4.5", "name": "Grok 4.5", "hidden": false }
                }
              }
            }"#,
        )
        .unwrap();
        let ParsedModelsCache {
            models: map,
            origin,
            ..
        } = read_models_cache(&path).expect("cache");
        assert_eq!(
            map.get("grok-4.5").map(|m| m.label.as_str()),
            Some("Grok 4.5")
        );
        assert!(map
            .get("grok-4.5")
            .map(|m| m.reasoning_efforts.is_empty())
            .unwrap_or(false));
        assert!(origin.unwrap().contains("cli-chat-proxy"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_reasoning_efforts_from_cache_pointer() {
        let body: serde_json::Value = serde_json::from_str(
            r#"{
              "info": {
                "reasoning_efforts": [
                  {
                    "id": "high",
                    "value": "high",
                    "label": "High Effort",
                    "description": "Highest quality",
                    "default": true
                  },
                  {
                    "id": "medium",
                    "value": "medium",
                    "label": "Medium Effort",
                    "description": "Balanced",
                    "default": false
                  },
                  {
                    "id": "low",
                    "value": "low",
                    "label": "Low Effort",
                    "description": "Quick",
                    "default": false
                  }
                ]
              }
            }"#,
        )
        .unwrap();
        let efforts = parse_reasoning_efforts(&body);
        assert_eq!(efforts.len(), 3);
        assert_eq!(efforts[0].id, "high");
        assert_eq!(efforts[0].value, "high");
        assert_eq!(efforts[0].label, "High Effort");
        assert_eq!(efforts[0].description, "Highest quality");
        assert!(efforts[0].is_default);
        assert!(!efforts[1].is_default);
        assert_eq!(efforts[2].id, "low");
    }

    #[test]
    fn parse_reasoning_efforts_collapses_dual_default_to_xhigh() {
        let body: serde_json::Value = serde_json::from_str(
            r#"{
              "info": {
                "reasoning_efforts": [
                  {
                    "id": "xhigh",
                    "value": "xhigh",
                    "label": "Extra High Effort",
                    "default": true
                  },
                  {
                    "id": "high",
                    "value": "high",
                    "label": "High Effort",
                    "default": true
                  },
                  {
                    "id": "medium",
                    "value": "medium",
                    "label": "Medium Effort",
                    "default": false
                  }
                ]
              }
            }"#,
        )
        .unwrap();
        let efforts = parse_reasoning_efforts(&body);
        assert_eq!(efforts.len(), 3);
        assert_eq!(efforts[0].id, "xhigh");
        assert!(efforts[0].is_default);
        assert_eq!(efforts[1].id, "high");
        assert!(!efforts[1].is_default);
        assert!(!efforts[2].is_default);
    }

    #[test]
    fn parse_reasoning_efforts_skips_empty_id() {
        let body: serde_json::Value = serde_json::from_str(
            r#"{
              "info": {
                "reasoning_efforts": [
                  { "id": "", "value": "x", "label": "X" },
                  { "id": "medium", "label": "Med" }
                ]
              }
            }"#,
        )
        .unwrap();
        let efforts = parse_reasoning_efforts(&body);
        assert_eq!(efforts.len(), 1);
        assert_eq!(efforts[0].id, "medium");
        assert_eq!(efforts[0].value, "medium");
        assert_eq!(efforts[0].label, "Med");
    }

    #[test]
    fn read_cache_includes_reasoning_efforts() {
        let dir =
            std::env::temp_dir().join(format!("grok-app-models-efforts-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("models_cache.json");
        fs::write(
            &path,
            r#"{
              "fetched_at": "2026-07-25T00:00:00Z",
              "origin": "https://cli-chat-proxy.grok.com/v1/models",
              "models": {
                "grok-4.5": {
                  "info": {
                    "id": "grok-4.5",
                    "name": "Grok 4.5",
                    "hidden": false,
                    "reasoning_efforts": [
                      {
                        "id": "high",
                        "value": "high",
                        "label": "High Effort",
                        "description": "Deep",
                        "default": true
                      }
                    ]
                  }
                }
              }
            }"#,
        )
        .unwrap();
        let ParsedModelsCache { models: map, .. } = read_models_cache(&path).expect("cache");
        let m = map.get("grok-4.5").expect("model");
        assert_eq!(m.reasoning_efforts.len(), 1);
        assert_eq!(m.reasoning_efforts[0].id, "high");
        assert!(m.reasoning_efforts[0].is_default);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_cache_parses_context_window_total_tokens() {
        let dir = std::env::temp_dir().join(format!(
            "grok-app-models-cw-total-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("models_cache.json");
        fs::write(
            &path,
            r#"{
              "models": {
                "grok-4.5": {
                  "info": { "name": "Grok 4.5", "totalContextTokens": 256000 }
                },
                "grok-4": {
                  "info": { "name": "Grok 4", "context_window": 128000 }
                },
                "grok-mini": {
                  "info": { "name": "Grok Mini" }
                }
              }
            }"#,
        )
        .unwrap();
        let ParsedModelsCache { models: map, .. } = read_models_cache(&path).expect("cache");
        assert_eq!(
            map.get("grok-4.5").and_then(|m| m.context_window),
            Some(256000)
        );
        assert_eq!(
            map.get("grok-4").and_then(|m| m.context_window),
            Some(128000)
        );
        assert_eq!(map.get("grok-mini").and_then(|m| m.context_window), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_cache_parses_context_windows_list() {
        let dir = std::env::temp_dir().join(format!(
            "grok-app-models-cw-list-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("models_cache.json");
        fs::write(
            &path,
            r#"{
              "models": {
                "grok-4.7": {
                  "info": {
                    "name": "Grok 4.7",
                    "context_window": 256000,
                    "context_windows": [256000, 500000, 0, "nope", 256000]
                  }
                },
                "grok-camel": {
                  "info": { "name": "Camel", "contextWindows": [128000, 256000] }
                },
                "grok-empty": {
                  "info": { "name": "Empty", "context_windows": [] }
                }
              }
            }"#,
        )
        .unwrap();
        let ParsedModelsCache { models: map, .. } = read_models_cache(&path).expect("cache");
        let grok = map.get("grok-4.7").expect("4.7");
        assert_eq!(grok.context_window, Some(256000));
        assert_eq!(grok.context_windows, vec![256000, 500000]);
        let supported = AvailableModel {
            id: "grok-4.7".into(),
            label: "Grok 4.7".into(),
            source: "official".into(),
            supports_fast: None,
            is_default: false,
            reasoning_efforts: Vec::new(),
            context_window: grok.context_window,
            context_windows: grok.context_windows.clone(),
        };
        assert!(model_supports_context_window(&supported, 256000));
        assert!(model_supports_context_window(&supported, 500000));
        assert!(!model_supports_context_window(&supported, 128000));
        assert!(!model_supports_context_window(&supported, 0));
        assert_eq!(app_default_context_window(&supported), Some(500_000));
        let camel_only = AvailableModel {
            id: "grok-camel".into(),
            label: "Camel".into(),
            source: "official".into(),
            supports_fast: None,
            is_default: false,
            reasoning_efforts: Vec::new(),
            context_window: Some(256_000),
            context_windows: vec![128_000, 256_000],
        };
        assert_eq!(app_default_context_window(&camel_only), None);
        assert_eq!(
            map.get("grok-camel").map(|m| m.context_windows.clone()),
            Some(vec![128000, 256000])
        );
        assert_eq!(
            map.get("grok-empty").map(|m| m.context_windows.len()),
            Some(0)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_live_context_windows_inserts_without_panic() {
        // Use a unique id to avoid interfering with other tests / list_available_models.
        let unique = format!(
            "test-merge-live-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let mut windows = HashMap::new();
        windows.insert(unique.clone(), 999999);
        merge_live_context_windows(windows);

        let guard = LIVE_CONTEXT_WINDOWS.lock().expect("not poisoned");
        assert_eq!(guard.get(&unique), Some(&999999));
    }

    fn stub_model(id: &str) -> AvailableModel {
        AvailableModel {
            id: id.into(),
            label: id.into(),
            source: "official".into(),
            supports_fast: None,
            is_default: false,
            reasoning_efforts: Vec::new(),
            context_window: Some(500_000),
            context_windows: Vec::new(),
        }
    }

    #[test]
    fn preferred_official_picks_47_before_fast() {
        let mut by_id = BTreeMap::new();
        for id in ["grok-4.5", "grok-4.6", "grok-4.7", "grok-4.7-build-fast"] {
            by_id.insert(id.to_string(), stub_model(id));
        }
        assert_eq!(preferred_official_model_id(&by_id, None), "grok-4.7");
        assert_eq!(
            preferred_official_model_id(&by_id, Some("grok-4.7-build-fast")),
            "grok-4.7-build-fast"
        );
        assert_eq!(
            preferred_official_model_id(&by_id, Some("grok-4.6")),
            "grok-4.6"
        );
        assert_eq!(
            preferred_official_model_id(&by_id, Some("not-in-cache")),
            "grok-4.7"
        );
    }

    #[test]
    fn cache_file_has_model_skips_hidden() {
        let dir = std::env::temp_dir().join(format!(
            "grok-app-models-has-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("models_cache.json");
        fs::write(
            &path,
            r#"{
              "models": {
                "grok-4.7": { "info": { "hidden": false } },
                "grok-4.7-build-fast": { "info": { "hidden": true } }
              }
            }"#,
        )
        .unwrap();
        assert!(cache_file_has_model(&path, "grok-4.7"));
        assert!(!cache_file_has_model(&path, "grok-4.7-build-fast"));
        assert!(!cache_file_has_model(&path, "grok-4.6"));
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "models_catalog_cache_tests.rs"]
mod cache_tests;
