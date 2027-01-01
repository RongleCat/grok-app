//! Unlike 1.x, unified advertises the signed-in catalog through ACP and may
//! leave a complete but obsolete 1.x models_cache.json behind.
use super::{
    parse_context_windows, parse_reasoning_efforts, AvailableModel, AvailableModelsResult,
};
use crate::{acp_client, cli_probe, cli_unified, process_util, store};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

struct Snapshot {
    binary: PathBuf,
    home: PathBuf,
    version: String,
    generation: u64,
    fetched: Instant,
    catalog: AvailableModelsResult,
}

static LATEST: std::sync::RwLock<Option<Snapshot>> = std::sync::RwLock::new(None);
static REFRESH: Mutex<()> = Mutex::const_new(());

/// The same snapshot drives draft validation and live window switches.
/// Synchronous callers never launch a second process or wait for ACP.
fn cached<T>(read: impl FnOnce(&Snapshot) -> T) -> Option<T> {
    let guard = LATEST.read().ok()?;
    let current = guard
        .as_ref()
        .filter(|s| s.generation == GENERATION.load(Ordering::Acquire))?;
    Some(read(current))
}

pub(super) fn current_catalog() -> Option<AvailableModelsResult> {
    cached(|s| s.catalog.clone())
}

fn auto_only() -> AvailableModelsResult {
    AvailableModelsResult {
        models: vec![AvailableModel {
            id: "default".into(),
            label: "Auto".into(),
            is_default: true,
            source: "official".into(),
            supports_fast: None,
            reasoning_efforts: vec![],
            context_window: None,
            context_windows: vec![],
        }],
        default_model_id: "default".into(),
        origin: Some("unified-fallback".into()),
        fetched_at: None,
    }
}
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn invalidate_unified() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

fn parse_state(result: &Value) -> Option<AvailableModelsResult> {
    let state = result.pointer("/_meta/modelState")?;
    let rows = state.get("availableModels")?.as_array()?;
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let Some(id) = row["modelId"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let meta = &row["_meta"];
        if meta["hidden"] == true || row["hidden"] == true || !seen.insert(id) {
            continue;
        }
        let body = json!({"info": meta});
        models.push(AvailableModel {
            id: id.into(),
            label: row["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .into(),
            is_default: false,
            source: "official".into(),
            supports_fast: acp_client::supports_fast_model(row).then_some(true),
            reasoning_efforts: parse_reasoning_efforts(&body),
            context_window: meta["totalContextTokens"].as_u64().filter(|n| *n > 0),
            context_windows: parse_context_windows(&body),
        });
    }
    if models.is_empty()
        && !rows.is_empty()
        && rows
            .iter()
            .all(|row| row["_meta"]["hidden"] == true || row["hidden"] == true)
    {
        return Some(AvailableModelsResult {
            models,
            default_model_id: String::new(),
            origin: Some("unified-acp".into()),
            fetched_at: Some(chrono::Utc::now().to_rfc3339()),
        });
    }
    let default_id = state["currentModelId"]
        .as_str()
        .filter(|id| seen.contains(*id))
        .unwrap_or(&models.first()?.id)
        .to_owned();
    for row in &mut models {
        row.is_default = row.id == default_id;
    }
    Some(AvailableModelsResult {
        models,
        default_model_id: default_id,
        origin: Some("unified-acp".into()),
        fetched_at: Some(chrono::Utc::now().to_rfc3339()),
    })
}

/// Only initialize. Never create a session or issue a billable prompt, and
/// never pin --model (otherwise signed-out builds echo the requested ID).
async fn initialize(binary: &Path, home: &Path) -> Option<AvailableModelsResult> {
    let mut cmd = process_util::tokio_command(binary);
    process_util::apply_cli_env_tokio(&mut cmd);
    crate::proxy::apply_to_tokio_command(&mut cmd);
    let mut child = cmd
        .args(["--no-auto-update", "agent", "--no-leader", "stdio"])
        .current_dir(process_util::user_home())
        .env("GROK_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":acp_client::wire_initialize_params()});
    child
        .stdin
        .as_mut()?
        .write_all(format!("{request}\n").as_bytes())
        .await
        .ok()?;
    let mut lines = BufReader::new(child.stdout.take()?.take(4 * 1024 * 1024)).lines();
    while let Some(line) = lines.next_line().await.ok()? {
        let Ok(reply) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if reply["id"] == 1 && reply.get("method").is_none() {
            let result = parse_state(&reply["result"]);
            let _ = child.kill().await;
            return result;
        }
    }
    None
}

pub async fn list_for_menu() -> Result<AvailableModelsResult, String> {
    let settings = store::load_settings_async().await;
    let manual = settings.manual_cli_path.clone();
    let local = !crate::wsl_backend::wsl_backend_active(&settings)
        && settings
            .acp_server_addr
            .as_deref()
            .is_none_or(|s| s.trim().is_empty());
    let binary = if local {
        tokio::task::spawn_blocking(move || {
            let path = cli_probe::candidate_paths(manual.as_deref())
                .into_iter()
                .find(|p| process_util::looks_runnable(p))?;
            let version = cli_probe::read_version_of(&path)?;
            cli_unified::is_unified(&version).then_some((path, version))
        })
        .await
        .map_err(|e| e.to_string())?
    } else {
        None
    };
    let Some((binary, version)) = binary else {
        // A local switch back to 1.x must also reset synchronous draft
        // validation and automation routing, including an in-flight 2.x read.
        invalidate_unified();
        return tokio::task::spawn_blocking(super::legacy_models)
            .await
            .map_err(|e| e.to_string());
    };
    // The app-owned independent home can pin a custom provider. Never
    // advertise its local model as part of the official account catalog.
    let home = super::user_grok_home();
    // Serialize concurrent menu refreshes. Both timeout and cancellation drop
    // the isolated child, so a hung CLI cannot accumulate probe processes.
    let _flight = REFRESH.lock().await;
    let generation = GENERATION.load(Ordering::Acquire);
    if let Some(catalog) = cached(|s| {
        let ttl = if s.catalog.fetched_at.is_some() {
            60
        } else {
            5
        };
        (s.binary == binary
            && s.home == home
            && s.version == version
            && s.fetched.elapsed() < Duration::from_secs(ttl))
        .then(|| s.catalog.clone())
    })
    .flatten()
    {
        return Ok(catalog);
    }
    let catalog = tokio::time::timeout(Duration::from_secs(8), initialize(&binary, &home))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(auto_only);
    if GENERATION.load(Ordering::Acquire) != generation {
        return Err("Grok Build account changed".into());
    }
    *LATEST.write().unwrap_or_else(|err| err.into_inner()) = Some(Snapshot {
        binary,
        home,
        version,
        generation,
        fetched: Instant::now(),
        catalog: catalog.clone(),
    });
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_auto_is_not_the_previous_grok_catalog() {
        let result = parse_state(
            &json!({"_meta":{"modelState":{"currentModelId":"default","availableModels":[
               {"modelId":"default","name":"Auto","_meta":{"agentType":"grok-build-plan"}}
            ]}}}),
        )
        .unwrap();
        assert_eq!(result.default_model_id, "default");
        assert_eq!(result.models.len(), 1);
        assert_eq!(result.models[0].label, "Auto");
        assert!(result.models[0].context_window.is_none());
        assert!(result.models[0].reasoning_efforts.is_empty());
    }

    #[test]
    fn only_live_boolean_fast_models_expose_the_wire_flag() {
        let result = parse_state(&json!({"_meta":{"modelState":{"availableModels":[
            {"modelId":"default"},{"modelId":"grok-4.7","_meta":{"modelOptions":[
                {"id":"fast","kind":"boolean","values":[{"value":"true"},{"value":"false"}]}
            ]}},{"modelId":"custom-name-fast"}
        ]}}}))
        .unwrap();
        let rows = json!(result.models);
        assert_eq!(rows[1]["supportsFast"], true);
        assert!(rows[0].get("supportsFast").is_none());
        assert!(rows[2].get("supportsFast").is_none());
    }

    #[test]
    fn live_choices_keep_ids_order_and_supported_sizes() {
        let result = parse_state(&json!({"_meta":{"modelState":{"currentModelId":"retired","availableModels":[
            {"modelId":"retired","_meta":{"hidden":true}},{"modelId":" "},
            {"modelId":"new","name":"Live","_meta":{"totalContextTokens":1000,
              "contextWindows":[1000,2000,1000,0],"reasoningEfforts":[{"id":"high","default":true}]}},
            {"modelId":"new"},{"modelId":"another"}
        ]}}})).unwrap();
        assert_eq!(result.default_model_id, "new");
        assert_eq!(result.models.len(), 2);
        assert_eq!(result.models[0].context_windows, [1000, 2000]);
        assert!(result.models[0].reasoning_efforts[0].is_default);
        assert!(parse_state(&json!({})).is_none());
        let hidden = parse_state(&json!({"_meta":{"modelState":{"availableModels":[
            {"modelId":"old", "hidden": true}
        ]}}}))
        .unwrap();
        assert!(hidden.models.is_empty());
    }

    #[tokio::test]
    #[ignore = "local smoke against the installed official CLI, initialize only"]
    async fn installed_catalog_probe() {
        let probe = crate::cli_probe::probe_cli(None);
        let catalog = tokio::time::timeout(
            Duration::from_secs(10),
            initialize(
                Path::new(&probe.path.unwrap()),
                &process_util::user_home().join(".grok"),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!catalog.models.is_empty());
        assert_eq!(catalog.models.iter().filter(|m| m.is_default).count(), 1);
    }
}
