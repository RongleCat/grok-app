//! Workflow run snapshots from Grok's live updates and older session directories.
//!
//! Older runs use `workflows/<run_id>/state.json`. Agents carry the phase name
//! the script assigned, so a later agent joins the phase that is already there.
//! This module copies those fields and drops prompts.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

use serde::Serialize;
use serde_json::Value;

use crate::paths;
use crate::store;

mod live;
pub(crate) use live::live_update;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPhaseDto {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowAgentDto {
    pub agent_id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub state: String,
    pub running: bool,
    /// Resolved model for this child. Absent when the sub-agent record has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Unix millis from the sub-agent `started_at`. Absent until that file exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunDto {
    pub run_id: String,
    pub name: String,
    pub status: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_budget: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    pub phases: Vec<WorkflowPhaseDto>,
    pub agents: Vec<WorkflowAgentDto>,
}

fn one_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for ch in raw.chars() {
        if ch == '\n' || ch == '\r' {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            } else {
                continue;
            }
        } else {
            out.push(ch);
        }
        count += 1;
        if count >= max_chars {
            break;
        }
    }
    out.trim().to_string()
}

fn opt_u64(obj: &Value, key: &str) -> Option<u64> {
    let value = obj.get(key)?;
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    value.as_i64().filter(|n| *n >= 0).map(|n| n as u64)
}

fn non_empty(obj: &Value, key: &str) -> Option<String> {
    let text = obj.get(key)?.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn run_is_open(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "running" | "active" | "pending" | "paused" | "in_progress"
    )
}

fn agent_is_open(state: &str) -> bool {
    matches!(
        state.trim().to_ascii_lowercase().as_str(),
        "running" | "active" | "pending" | "in_progress"
    )
}

/// Parse a `state.json` body. Accepts the on-disk wrapper `{ "state": { ... } }`
/// or the inner object. Returns nothing when the run has no name.
pub fn parse_workflow_state(raw: &Value, fallback_run_id: &str) -> Option<WorkflowRunDto> {
    let inner = raw
        .get("state")
        .filter(|value| value.is_object())
        .unwrap_or(raw);
    let name = non_empty(inner, "name")?;
    let run_id = non_empty(inner, "run_id").unwrap_or_else(|| fallback_run_id.trim().to_string());
    if run_id.is_empty() {
        return None;
    }
    let status = non_empty(inner, "status").unwrap_or_default();
    let phases = inner
        .get("phases")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let title = non_empty(item, "title")?;
                    let detail = non_empty(item, "detail").map(|text| one_line(&text, 160));
                    Some(WorkflowPhaseDto {
                        title,
                        detail,
                        state: non_empty(item, "state"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let agents = inner
        .get("agents")
        .and_then(|value| value.as_array())
        .map(|items| items.iter().filter_map(parse_agent).collect())
        .unwrap_or_default();
    let objective = non_empty(inner, "objective").map(|text| one_line(&text, 240));
    let elapsed_ms = opt_u64(inner, "elapsed_ms_floor").filter(|n| *n > 0);
    Some(WorkflowRunDto {
        run_id,
        name,
        running: run_is_open(&status),
        status,
        current_phase: non_empty(inner, "current_phase"),
        agent_budget: opt_u64(inner, "agent_budget"),
        agents_used: opt_u64(inner, "agents_used"),
        elapsed_ms,
        objective,
        phases,
        agents,
    })
}

fn agent_id_ok(id: &str) -> bool {
    !id.is_empty()
        && !id.contains("..")
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn json_string_at(value: &Value, path: &[&str]) -> Option<String> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    let text = current.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// A writer can replace or grow a file between stat and read. Bound the
/// actual read as well and skip partial JSON until the next poll.
fn read_json(path: &Path, limit: u64) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn read_model_at(path: &Path, keys: &[&str]) -> Option<String> {
    let value = read_json(path, MAX_AGENT_META_BYTES)?;
    json_string_at(&value, keys).map(|model| one_line(&model, 256))
}

#[derive(Default)]
struct AgentSideMeta {
    model: Option<String>,
    started_at_ms: Option<i64>,
}

/// The workflow state has no model or start clock. The sub-agent meta does.
fn side_meta_for_agent(session_dir: &Path, agent_id: &str) -> AgentSideMeta {
    let meta_path = session_dir
        .join("subagents")
        .join(agent_id)
        .join("meta.json");
    let from_meta = read_agent_meta(&meta_path);
    if from_meta.model.is_some() {
        return from_meta;
    }
    let Some(parent) = session_dir.parent() else {
        return from_meta;
    };
    let child = parent.join(agent_id);
    let model = read_model_at(&child.join("summary.json"), &["current_model_id"])
        .or_else(|| read_model_at(&child.join("usage.json"), &["session", "primaryModelId"]));
    AgentSideMeta {
        model,
        started_at_ms: from_meta.started_at_ms,
    }
}

fn read_agent_meta(path: &Path) -> AgentSideMeta {
    let Some(value) = read_json(path, MAX_AGENT_META_BYTES) else {
        return AgentSideMeta::default();
    };
    AgentSideMeta {
        model: json_string_at(&value, &["effective_model_id"]).map(|model| one_line(&model, 256)),
        started_at_ms: json_string_at(&value, &["started_at"])
            .and_then(|text| parse_unix_ms(&text)),
    }
}

/// RFC3339, including the nanosecond form Grok writes (`...18.353802560Z`).
fn parse_unix_ms(raw: &str) -> Option<i64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(ms) = rfc3339_ms(text) {
        return Some(ms);
    }
    let shortened = shorten_fraction_to_millis(text);
    if shortened != text {
        return rfc3339_ms(&shortened);
    }
    None
}

fn rfc3339_ms(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn shorten_fraction_to_millis(text: &str) -> String {
    let Some(dot) = text.find('.') else {
        return text.to_string();
    };
    let digits = text[dot + 1..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .count();
    if digits <= 3 {
        return text.to_string();
    }
    let mut out = String::new();
    out.push_str(&text[..=dot]);
    out.push_str(&text[dot + 1..dot + 1 + 3]);
    out.push_str(&text[dot + 1 + digits..]);
    out
}

/// Bound side-file probes per sample, including misses. Prioritize live
/// children, reuse ids across runs and keep every row even without metadata.
fn attach_agent_meta(session_dir: &Path, runs: &mut [WorkflowRunDto]) {
    let mut seen = HashMap::new();
    for live in [true, false] {
        for run in runs.iter_mut() {
            for agent in &mut run.agents {
                if (run.running && agent.running) != live || !agent_id_ok(&agent.agent_id) {
                    continue;
                }
                let side = if let Some(side) = seen.get(&agent.agent_id) {
                    side
                } else if seen.len() < MAX_AGENT_PROBES {
                    seen.entry(agent.agent_id.clone())
                        .or_insert_with(|| side_meta_for_agent(session_dir, &agent.agent_id))
                } else {
                    continue;
                };
                if agent.model.is_none() {
                    agent.model.clone_from(&side.model);
                }
                agent.started_at_ms = agent.started_at_ms.or(side.started_at_ms);
            }
        }
    }
}

fn parse_agent(item: &Value) -> Option<WorkflowAgentDto> {
    let agent_id = non_empty(item, "agent_id")?;
    let state = non_empty(item, "state").unwrap_or_default();
    let label = non_empty(item, "label").unwrap_or_else(|| agent_id.clone());
    Some(WorkflowAgentDto {
        agent_id,
        label,
        phase: non_empty(item, "phase"),
        running: agent_is_open(&state),
        state,
        model: non_empty(item, "model")
            .or_else(|| non_empty(item, "model_id"))
            .or_else(|| non_empty(item, "effective_model_id")),
        tokens_used: opt_u64(item, "tokens_used").filter(|n| *n > 0),
        duration_ms: opt_u64(item, "duration_ms").filter(|n| *n > 0),
        started_at_ms: None,
    })
}

/// Directory enumeration is unordered. Keep only the newest candidates
/// while walking, rather than collecting and sorting every directory.
const MAX_DIRS_VISITED: usize = 256;
const MAX_RUNS_RETURNED: usize = 32;
const MAX_STATE_BYTES: u64 = 256 * 1024;
const MAX_AGENT_META_BYTES: u64 = 128 * 1024;
const MAX_AGENT_PROBES: usize = 128;

pub fn read_runs_in_session_dir(dir: &Path) -> Vec<WorkflowRunDto> {
    let workflows = dir.join("workflows");
    let Ok(entries) = fs::read_dir(&workflows) else {
        return Vec::new();
    };
    let mut newest = BinaryHeap::with_capacity(MAX_DIRS_VISITED + 1);
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ty| ty.is_dir()) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path().join("state.json")) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        newest.push(Reverse((modified, Reverse(entry.file_name()))));
        if newest.len() > MAX_DIRS_VISITED {
            newest.pop();
        }
    }

    let mut out = Vec::new();
    let mut history = Vec::new();
    for Reverse((_, Reverse(folder))) in newest.into_sorted_vec() {
        let path = workflows.join(&folder).join("state.json");
        let Some(value) = read_json(&path, MAX_STATE_BYTES) else {
            continue;
        };
        // Older live workflows outrank newer history. Skip building agent
        // lists for completed snapshots once there is enough history.
        if history.len() >= MAX_RUNS_RETURNED {
            let status = value
                .pointer("/state/status")
                .or_else(|| value.get("status"));
            if !status.and_then(Value::as_str).is_some_and(run_is_open) {
                continue;
            }
        }
        if let Some(run) = parse_workflow_state(&value, &folder.to_string_lossy()) {
            if run.running {
                out.push(run);
            } else {
                history.push(run);
            }
        }
    }
    history.truncate(MAX_RUNS_RETURNED.saturating_sub(out.len()));
    out.extend(history);
    attach_agent_meta(dir, &mut out);
    out.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then(b.elapsed_ms.unwrap_or(0).cmp(&a.elapsed_ms.unwrap_or(0)))
            .then(a.name.cmp(&b.name))
    });
    out
}

fn agent_dir_for_app_session(session_id: &str) -> Option<std::path::PathBuf> {
    let meta = store::load_sessions_index()
        .into_iter()
        .find(|session| session.id == session_id)?;
    let agent_id = meta
        .agent_session_id
        .as_deref()
        .filter(|id| !id.is_empty())?;
    let mode = store::load_settings().session_data_mode;
    let cwd_hint = meta.project_id.as_deref().and_then(|project_id| {
        store::load_projects()
            .into_iter()
            .find(|project| project.id == project_id)
            .map(|project| project.path)
    });
    let worktree = meta
        .worktree_path
        .as_deref()
        .filter(|path| !path.is_empty());
    paths::find_agent_session_dir(agent_id, worktree.or(cwd_hint.as_deref()), &mode)
}

/// Runs for the CLI session bound to this App chat. Missing sessions are empty.
pub fn runs_for_app_session(session_id: &str) -> Vec<WorkflowRunDto> {
    let Some(dir) = agent_dir_for_app_session(session_id.trim()) else {
        return Vec::new();
    };
    read_runs_in_session_dir(&dir)
}

#[tauri::command]
pub async fn workflow_runs_for_session(session_id: String) -> Vec<WorkflowRunDto> {
    tauri::async_runtime::spawn_blocking(move || runs_for_app_session(&session_id))
        .await
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!({
            "version": 1,
            "state": {
                "run_id": "wf_abc",
                "name": "review-changes-2",
                "status": "running",
                "current_phase": "Review",
                "agent_budget": 8,
                "agents_used": 2,
                "elapsed_ms_floor": 1500,
                "objective": "Check the contract\nand stop",
                "phases": [
                    { "title": "Implement", "detail": null },
                    { "title": "Review", "detail": "second pass" }
                ],
                "agents": [
                    {
                        "agent_id": "agent-1",
                        "label": "impl:L1",
                        "phase": "Implement",
                        "state": "completed",
                        "tokens_used": 120,
                        "duration_ms": 4000
                    },
                    {
                        "agent_id": "agent-2",
                        "label": "review:late",
                        "phase": "Review",
                        "state": "running",
                        "tokens_used": 0,
                        "duration_ms": 0
                    }
                ]
            }
        })
    }

    #[test]
    fn parse_groups_a_later_agent_by_phase_name() {
        let run = parse_workflow_state(&sample(), "folder").expect("run");
        assert_eq!(run.run_id, "wf_abc");
        assert_eq!(run.name, "review-changes-2");
        assert!(run.running);
        assert_eq!(run.current_phase.as_deref(), Some("Review"));
        assert_eq!(run.agent_budget, Some(8));
        assert_eq!(run.agents_used, Some(2));
        assert_eq!(run.elapsed_ms, Some(1500));
        assert_eq!(
            run.objective.as_deref(),
            Some("Check the contract and stop")
        );
        assert_eq!(run.phases.len(), 2);
        assert_eq!(run.agents[0].phase.as_deref(), Some("Implement"));
        assert_eq!(run.agents[0].tokens_used, Some(120));
        assert!(!run.agents[0].running);
        assert_eq!(run.agents[1].phase.as_deref(), Some("Review"));
        assert_eq!(run.agents[1].tokens_used, None);
        assert!(run.agents[1].running);
        assert!(!run.agents[1].label.contains("prompt"));
    }

    #[test]
    fn parse_skips_a_nameless_run_and_an_agent_without_id() {
        let raw = serde_json::json!({
            "state": {
                "status": "running",
                "agents": [{ "label": "orphan", "phase": "Review" }]
            }
        });
        assert!(parse_workflow_state(&raw, "wf_x").is_none());
    }

    #[test]
    fn read_runs_from_a_session_directory() {
        let root = std::env::temp_dir().join(format!("grok-workflow-runs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let run_dir = root.join("workflows").join("wf_disk");
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(
            run_dir.join("state.json"),
            serde_json::to_string(&sample()).unwrap(),
        )
        .unwrap();
        let meta_dir = root.join("subagents").join("agent-1");
        fs::create_dir_all(&meta_dir).unwrap();
        fs::write(
            meta_dir.join("meta.json"),
            r#"{"effective_model_id":"grok-4.7","started_at":"2026-10-16T20:59:18.353802560Z","prompt":"do not leak this prompt"}"#,
        )
        .unwrap();
        let runs = read_runs_in_session_dir(&root);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].name, "review-changes-2");
        assert_eq!(runs[0].agents[0].model.as_deref(), Some("grok-4.7"));
        assert_eq!(runs[0].agents[0].started_at_ms, Some(1_792_184_358_353));
        assert_eq!(runs[0].agents[1].model, None);
        assert_eq!(runs[0].agents[1].started_at_ms, None);
        let encoded = serde_json::to_string(&runs[0]).unwrap();
        assert!(!encoded.contains("do not leak"));
        let _ = fs::remove_dir_all(&root);
    }

    fn write_run(root: &std::path::Path, name: &str, modified: SystemTime) {
        let run_dir = root.join("workflows").join(name);
        fs::create_dir_all(&run_dir).unwrap();
        let path = run_dir.join("state.json");
        let body = serde_json::json!({
            "state": {
                "run_id": name,
                "name": name,
                "status": "complete"
            }
        });
        fs::write(&path, serde_json::to_string(&body).unwrap()).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn read_runs_parses_only_the_newest_history() {
        let root =
            std::env::temp_dir().join(format!("grok-workflow-cap-{}-newest", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let base = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let total = MAX_RUNS_RETURNED + 8;
        for i in 0..total {
            write_run(
                &root,
                &format!("run-{i:02}"),
                base + std::time::Duration::from_secs(i as u64),
            );
        }
        let runs = read_runs_in_session_dir(&root);
        assert_eq!(runs.len(), MAX_RUNS_RETURNED);
        let names: Vec<&str> = runs.iter().map(|run| run.name.as_str()).collect();
        let newest = format!("run-{:02}", total - 1);
        assert!(!names.contains(&"run-00"));
        assert!(names.contains(&newest.as_str()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_runs_skips_an_oversized_state_file() {
        let root =
            std::env::temp_dir().join(format!("grok-workflow-cap-{}-huge", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        write_run(
            &root,
            "small",
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        );
        let huge_dir = root.join("workflows").join("huge");
        fs::create_dir_all(&huge_dir).unwrap();
        let mut body = String::from(
            r#"{"state":{"run_id":"huge","name":"huge-run","status":"running","pad":""#,
        );
        body.push_str(&"x".repeat(MAX_STATE_BYTES as usize));
        body.push_str(r#""}}"#);
        let path = huge_dir.join("state.json");
        fs::write(&path, &body).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000))
            .unwrap();
        let runs = read_runs_in_session_dir(&root);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "small");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_runs_keeps_live_work_amid_large_history() {
        let root = std::env::temp_dir().join(format!("grok-workflow-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let base = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let total = MAX_DIRS_VISITED * 2;
        for i in 0..total {
            write_run(
                &root,
                &format!("run-{i}"),
                base + std::time::Duration::from_secs(i as u64),
            );
        }
        // Older than the visible history window, but still running.
        let live = root
            .join("workflows")
            .join(format!("run-{}", total - 100))
            .join("state.json");
        fs::write(&live, sample().to_string()).unwrap();
        fs::File::options()
            .write(true)
            .open(&live)
            .unwrap()
            .set_modified(base + std::time::Duration::from_secs((total - 100) as u64))
            .unwrap();
        let runs = read_runs_in_session_dir(&root);
        assert_eq!(runs.len(), MAX_RUNS_RETURNED);
        assert_eq!(runs[0].run_id, "wf_abc");
        assert!(runs
            .iter()
            .any(|r| r.run_id == format!("run-{}", total - 1)));
        assert!(!runs.iter().any(|r| r.run_id == "run-0"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workflow_metadata_is_bounded_and_prefers_running_children() {
        let root = std::env::temp_dir().join(format!("grok-workflow-meta-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut run = parse_workflow_state(&sample(), "test").unwrap();
        let live = run.agents.pop().unwrap();
        let finished = run.agents.pop().unwrap();
        let write_meta = |id: &str, body: &str| {
            let path = root.join("subagents").join(id);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("meta.json"), body).unwrap();
        };
        write_meta("oversize", &serde_json::json!({"effective_model_id":"skip","pad":"x".repeat(MAX_AGENT_META_BYTES as usize)}).to_string());
        write_meta("agent-2", r#"{"effective_model_id":"active-model"}"#);
        write_meta("late", r#"{"effective_model_id":"skipped"}"#);
        for i in 0..(MAX_AGENT_PROBES * 8) {
            let id = if i == 0 {
                "oversize".into()
            } else {
                format!("past-{i}")
            };
            run.agents.push(WorkflowAgentDto {
                agent_id: id,
                ..finished.clone()
            });
        }
        run.agents.push(WorkflowAgentDto {
            agent_id: "late".into(),
            ..finished.clone()
        });
        run.agents.push(live.clone());
        run.agents.push(WorkflowAgentDto {
            agent_id: live.agent_id,
            ..finished
        });
        attach_agent_meta(&root, std::slice::from_mut(&mut run));
        let n = run.agents.len();
        assert!(run.agents[0].model.is_none());
        assert!(run.agents[n - 3].model.is_none());
        assert_eq!(run.agents[n - 2].model.as_deref(), Some("active-model"));
        assert_eq!(run.agents[n - 1].model.as_deref(), Some("active-model"));
        let _ = fs::remove_dir_all(&root);
    }
}
