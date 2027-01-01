//! Support zip: Doctor snapshot + redacted logs for bug reports.
//! Excludes credential files and redacts known credentials from diagnostic data.

mod redaction;
mod tool_summary;
use redaction::Redactor;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use chrono::Utc;
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;
use zip::ZipWriter;

use crate::paths;
use crate::store;

/// Wall-clock budget for CLI probe during diagnostic export (must not block).
const EXPORT_CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Best-effort CLI probe with a hard wall-clock timeout so export never stalls
/// when `grok --version` hangs on a bad path.
fn soft_cli_probe_for_export(manual_path: Option<&str>) -> serde_json::Value {
    let manual = manual_path.map(|s| s.to_string());
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("export-cli-probe".into())
        .spawn(move || {
            let probe = crate::cli_probe::probe_cli(manual.as_deref());
            let _ = tx.send(serde_json::json!({
                "found": probe.found,
                "path": probe.path,
                "version": probe.version,
                "source": probe.source,
            }));
        });
    match rx.recv_timeout(EXPORT_CLI_PROBE_TIMEOUT) {
        Ok(v) => v,
        Err(_) => serde_json::json!({
            "found": null,
            "skipped": true,
            "reason": "cli_probe_timeout",
            "timeoutSecs": EXPORT_CLI_PROBE_TIMEOUT.as_secs(),
        }),
    }
}

const MAX_LOG_FILES: usize = 12;
const MAX_LOG_BYTES_EACH: u64 = 512 * 1024;

/// Max bytes accepted for an optional stall-timeline snapshot from the UI.
const MAX_STALL_TIMELINE_BYTES: usize = 256 * 1024;

// Own the temporary file until the central directory has been written. An
// incomplete zip, a timed-out task or a dismissed dialog drops it automatically.
struct Bundle {
    zip: ZipWriter<tempfile::NamedTempFile>,
    redactor: Redactor,
}

impl Bundle {
    fn new() -> Result<Self, String> {
        Self::with_redactor(Redactor::new())
    }

    fn with_redactor(redactor: Redactor) -> Result<Self, String> {
        let file = tempfile::Builder::new()
            .prefix("grok-export-")
            .suffix(".zip")
            .tempfile()
            .map_err(|e| format!("create zip: {e}"))?;
        Ok(Self {
            zip: ZipWriter::new(file),
            redactor,
        })
    }

    fn finish(self) -> Result<tempfile::TempPath, String> {
        self.zip
            .finish()
            .map(|file| file.into_temp_path())
            .map_err(|e| format!("finish zip: {e}"))
    }

    fn start(&mut self, name: &str) -> Result<(), String> {
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        self.zip
            .start_file(name, opts)
            .map_err(|e| format!("zip start {name}: {e}"))
    }

    fn write(&mut self, text: &str) -> Result<(), String> {
        self.zip
            .write_all(text.as_bytes())
            .map_err(|e| format!("write zip: {e}"))
    }

    fn json(&mut self, name: &str, mut value: serde_json::Value) -> Result<(), String> {
        self.start(name)?;
        self.redactor.scrub(&mut value);
        serde_json::to_writer_pretty(&mut self.zip, &value).map_err(|e| e.to_string())
    }

    fn json_file(&mut self, name: &str, path: &Path) -> Result<(), String> {
        if path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            if let Ok(raw) = fs::read_to_string(path) {
                self.start(name)?;
                self.write(&self.redactor.json(&raw))?;
            }
        }
        Ok(())
    }

    fn log(&mut self, name: &str, text: &str) -> Result<(), String> {
        let lower = name.to_ascii_lowercase();
        self.start(name)?;
        if lower.ends_with(".jsonl") {
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                self.write(&self.redactor.json(line))?;
                self.write("\n")?;
            }
            Ok(())
        } else if lower.ends_with(".json") {
            self.write(&self.redactor.json(text))
        } else {
            self.write(&self.redactor.text(text))
        }
    }

    fn timeline(&mut self, raw: &str) -> Result<(), String> {
        self.start("stall-timeline.json")?;
        let omitted =
            serde_json::json!({"kind":"stall_timeline","truncated":true,"originalBytes":raw.len()});
        // Limit parsing work for untrusted IPC input, and drop complete signals
        // from the end of the newest-first list until the encoded JSON fits.
        if raw.len() <= MAX_STALL_TIMELINE_BYTES * 4 {
            if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(raw) {
                self.redactor.scrub(&mut value);
                loop {
                    let encoded = value.to_string();
                    if encoded.len() <= MAX_STALL_TIMELINE_BYTES {
                        return self.write(&encoded);
                    }
                    let Some(rows) = value.get_mut("signals").and_then(|v| v.as_array_mut()) else {
                        break;
                    };
                    if rows.is_empty() {
                        break;
                    }
                    let keep = rows.len() / 2;
                    rows.truncate(keep);
                    value["count"] = keep.into();
                    value["truncated"] = true.into();
                }
            }
        }
        self.write(&omitted.to_string())
    }
}

pub fn write_support_bundle(
    doctor_json: &str,
    stall_timeline_json: Option<&str>,
) -> Result<tempfile::TempPath, String> {
    let mut bundle = Bundle::new()?;
    bundle.start("doctor.json")?;
    bundle.write(&bundle.redactor.json(doctor_json))?;
    bundle.json_file("settings.json", &paths::settings_file())?;
    // 3) Environment / versions (no home path expansion of secrets)
    // Soft CLI probe: app + CLI version for community bug reports; never blocks.
    let settings = store::load_settings();
    let cli = soft_cli_probe_for_export(settings.manual_cli_path.as_deref());
    let meta = serde_json::json!({
        "appVersion": env!("CARGO_PKG_VERSION"),
        "generatedAt": Utc::now().to_rfc3339(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "dataRootExists": paths::app_data_root().is_dir(),
        "sessionCount": store::load_sessions_index().len(),
        "projectCount": store::load_projects().len(),
        "hasStallTimeline": stall_timeline_json
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        "cli": cli,
    });
    bundle.json("meta.json", meta)?;
    if let Some(raw) = stall_timeline_json.map(str::trim).filter(|s| !s.is_empty()) {
        bundle.timeline(raw)?;
    }
    append_app_logs(&mut bundle)?;

    // README for the recipient
    let readme = "Grok App support bundle\n\
\n\
Contents:\n\
- doctor.json — health checks (paths only, no keys)\n\
- settings.json — app settings with secrets redacted\n\
- meta.json — app/OS/CLI versions and counts (CLI probe may be skipped on timeout)\n\
- stall-timeline.json — optional Reliability-center stall snapshot (redacted)\n\
- logs/ — recent log files (redacted, size-capped)\n\
\n\
This archive never includes secrets.json or account auth snapshots.\n\
Full chat journals use session → Export diagnostic package (separate zip).\n\
";
    bundle.start("README.txt")?;
    bundle.write(readme)?;
    bundle.finish()
}

// Only include complete recent lines. Dropping the partial first record also
// avoids exporting the tail of a credential without its identifying prefix.
fn read_capped_text(path: &Path, max_bytes: u64) -> Result<String, String> {
    use std::io::{Seek, SeekFrom};
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let skip = len.saturating_sub(max_bytes);
    if skip > 0
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Ok(serde_json::json!({"truncated":true,"originalBytes":len}).to_string());
    }
    // Peek at the byte before the cap to retain a line that fits exactly.
    let start = skip.saturating_sub(1);
    file.seek(SeekFrom::Start(start))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(len - start)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let mut out = String::new();
    let mut tail = bytes.as_slice();
    if skip > 0 {
        let offset = bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| i + 1);
        tail = &bytes[offset..];
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
        {
            out.push_str("{\"truncated\":true}\n");
        } else {
            out.push_str(&format!("[…truncated {} bytes…]\n", start + offset as u64));
        }
    }
    out.push_str(&String::from_utf8_lossy(tail));
    Ok(out)
}

const MAX_AGENT_FILES: usize = 24;
const MAX_AGENT_FILE_BYTES: u64 = 768 * 1024;
const MAX_AGENT_TOTAL_BYTES: u64 = 6 * 1024 * 1024;

fn single_component(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

// The CLI layout is sessions/<encoded cwd>/<id>. Validate both levels before
// reading any files, including when lookup used a historical cwd.
fn agent_trail_dir(id: &str, cwd: Option<&str>, mode: &str) -> Option<PathBuf> {
    if !single_component(id) {
        return None;
    }
    let root = paths::resolve_agent_grok_home(mode).join("sessions");
    if !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let candidate = paths::find_agent_session_dir(id, cwd, mode)?;
    let group = candidate.parent()?;
    if !group.symlink_metadata().ok()?.is_dir() || !candidate.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let real = candidate.canonicalize().ok()?;
    let rel = real.strip_prefix(&root).ok()?;
    (rel.components().count() == 2 && rel.file_name()? == id).then_some(real)
}

// Reading a diagnostic snapshot must not quarantine a damaged journal.
fn journal_snapshot(file: &Path) -> (Vec<store::ChatMessageStored>, &'static str) {
    match fs::read(file) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(rows) => (rows, "ok"),
            Err(_) => (Vec::new(), "invalid"),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), "missing"),
        Err(_) => (Vec::new(), "unreadable"),
    }
}

/// Full session diagnostic zip for bug reports (messages, meta, logs, agent trail).
/// Contains private conversation data. Review before sharing.
///
/// `runtime_json` is optional live/parked process snapshot from SessionManager.
pub fn write_session_bundle(
    session_id: &str,
    runtime_json: Option<serde_json::Value>,
) -> Result<tempfile::TempPath, String> {
    let session_id = session_id.trim();
    if !single_component(session_id) {
        return Err("invalid session id".into());
    }

    let meta = store::load_sessions_index()
        .into_iter()
        .find(|s| s.id == session_id)
        .ok_or_else(|| format!("session not found: {session_id}"))?;

    let dir = paths::session_dir(session_id);
    for path in [
        paths::app_data_root().join("sessions"),
        dir.clone(),
        dir.join("messages.json"),
    ] {
        if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return Err("cannot export a linked session journal".into());
        }
    }
    let (mut messages, journal_status) = journal_snapshot(&dir.join("messages.json"));
    let settings = store::load_settings();
    let projects = store::load_projects();
    let project = meta
        .project_id
        .as_ref()
        .and_then(|pid| projects.iter().find(|p| &p.id == pid).cloned());
    let project_path = project.as_ref().map(|p| p.path.clone());

    let agent_dir = meta
        .agent_session_id
        .as_ref()
        .and_then(|aid| agent_trail_dir(aid, project_path.as_deref(), &settings.session_data_mode));

    let mut bundle = Bundle::new()?;
    // ── meta.json ──────────────────────────────────────────────────────────
    let export_meta = serde_json::json!({
        "kind": "session_diagnostic_bundle",
        "appVersion": env!("CARGO_PKG_VERSION"),
        "generatedAt": Utc::now().to_rfc3339(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "sessionId": session_id,
        "sessionTitle": meta.title,
        "agentSessionId": meta.agent_session_id,
        "projectId": meta.project_id,
        "projectName": project.as_ref().map(|p| p.name.clone()),
        "projectPath": project_path,
        "sessionDataMode": settings.session_data_mode,
        "agentDirFound": agent_dir.is_some(),
        "journalStatus": journal_status,
        "messageCount": messages.len(),
        "hasRuntimeSnapshot": runtime_json.is_some(),
    });
    bundle.json("meta.json", export_meta)?;
    bundle.json(
        "host/session_meta.json",
        serde_json::to_value(&meta).map_err(|e| e.to_string())?,
    )?;

    let prefs = store::resolve_composer_prefs(meta.project_id.as_deref(), Some(session_id));
    bundle.json(
        "host/tool_summary.json",
        tool_summary::last_turn(&messages, &prefs.permission_policy),
    )?;

    // Keep the extra allocation bounded by the largest message. Reuse the
    // scrubbed journal for Markdown, without creating a second full transcript.
    bundle.start("host/messages.json")?;
    bundle.write("[\n")?;
    for (index, m) in messages.iter_mut().enumerate() {
        if index > 0 {
            bundle.write(",\n")?;
        }
        bundle.redactor.message(m);
        serde_json::to_writer(&mut bundle.zip, &m).map_err(|e| e.to_string())?;
    }
    bundle.write("\n]\n")?;
    bundle.start("host/transcript.md")?;
    let header = markdown_header(
        &meta.title,
        project.as_ref().map(|p| p.name.as_str()),
        project_path.as_deref(),
        session_id,
    );
    bundle.write(&bundle.redactor.text(&header))?;
    for m in &messages {
        bundle.write(&markdown_message(m))?;
    }
    bundle.json_file("host/settings.json", &paths::settings_file())?;
    if let Some(rt) = runtime_json {
        bundle.json("host/runtime.json", rt)?;
    }
    bundle.json_file(
        "host/turn_lease.json",
        &crate::turn_lease::lease_path(session_id),
    )?;
    if let Some(p) = project.as_ref() {
        bundle.json(
            "host/project.json",
            serde_json::json!({
                "id": p.id, "name": p.name, "path": p.path,
                "trusted": p.trusted, "permissionPolicy": p.permission_policy,
            }),
        )?;
    }
    bundle.json(
        "host/cli_probe.json",
        soft_cli_probe_for_export(settings.manual_cli_path.as_deref()),
    )?;
    append_app_logs(&mut bundle)?;
    let resolved = if let Some(dir) = agent_dir.as_ref() {
        append_agent_session_files(&mut bundle, dir)?;
        serde_json::json!({"pathExists":true,"resolvedPath":dir.display().to_string()})
    } else {
        serde_json::json!({"pathExists":false,"reason":"agent session directory not found (orphan, recycled, or never connected)"})
    };
    bundle.json("agent/resolved.json", resolved)?;

    let readme = format!(
        "Grok App session diagnostic bundle\n\
\n\
Session: {session_id}\n\
Title: {}\n\
Generated: {}\n\
\n\
Contents:\n\
- meta.json — export metadata (app/OS versions)\n\
- host/session_meta.json — App session index row\n\
- host/tool_summary.json — current permission setting and last-turn tool counts only\n\
- host/messages.json — full chat journal (redacted)\n\
- host/transcript.md — human-readable transcript\n\
- host/settings.json — app settings (secrets redacted)\n\
- host/runtime.json — live/parked process snapshot (if attached)\n\
- host/project.json — bound project (if any)\n\
- host/cli_probe.json — Grok Build CLI discovery\n\
- logs/ — recent App log files (if present)\n\
- agent/ — Grok Build session trail (events, history, terminal logs)\n\
\n\
Known credentials are redacted. Review private chat, code and paths before sharing.\n\
Share only the relevant files with trusted recipients.\n\
",
        meta.title,
        Utc::now().to_rfc3339()
    );
    bundle.start("README.txt")?;
    bundle.write(&bundle.redactor.text(&readme))?;
    bundle.finish()
}

fn markdown_header(
    title: &str,
    project_name: Option<&str>,
    project_path: Option<&str>,
    session_id: &str,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let t = title.trim();
    lines.push(format!("# {}", if t.is_empty() { "Untitled" } else { t }));
    lines.push(String::new());
    let mut meta_lines = Vec::new();
    if let Some(n) = project_name.filter(|s| !s.is_empty()) {
        meta_lines.push(format!("- Project: {n}"));
    }
    if let Some(p) = project_path.filter(|s| !s.is_empty()) {
        meta_lines.push(format!("- Path: {p}"));
    }
    meta_lines.push(format!("- Session: {session_id}"));
    meta_lines.push(format!("- Exported: {}", Utc::now().to_rfc3339()));
    lines.extend(meta_lines);
    lines.push(String::new());
    lines.push("---".into());
    lines.push(String::new());

    lines.join("\n") + "\n"
}

fn markdown_message(m: &store::ChatMessageStored) -> String {
    let mut lines: Vec<String> = Vec::new();
    let body = m.content.trim();
    let thought = m.thought.as_deref().unwrap_or("").trim();
    if body.is_empty() && thought.is_empty() {
        return String::new();
    }
    if m.role == "tool" && body.is_empty() {
        return String::new();
    }
    let heading = match m.role.as_str() {
        "user" => "User",
        "assistant" => "Assistant",
        "tool" => "Tool",
        other => other,
    };
    lines.push(format!("## {heading}"));
    lines.push(format!("*{}*", m.created_at.to_rfc3339()));
    lines.push(String::new());
    if !thought.is_empty() {
        lines.push("<details>".into());
        lines.push("<summary>Thinking</summary>".into());
        lines.push(String::new());
        lines.push(thought.into());
        lines.push(String::new());
        lines.push("</details>".into());
        lines.push(String::new());
    }
    if !body.is_empty() {
        lines.push(body.into());
        lines.push(String::new());
    }
    if m.is_error {
        lines.push("_error marker_".into());
        lines.push(String::new());
    }
    if let Some(marker) = m.marker.as_ref() {
        lines.push(format!("_marker: {marker}_"));
        lines.push(String::new());
    }
    lines.join("\n") + "\n"
}

fn safe_component(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    single_component(name)
        && ![
            "secret",
            "auth",
            "token",
            "credential",
            "password",
            ".env",
            "api_key",
        ]
        .iter()
        .any(|x| lower.contains(x))
}

fn append_app_logs(bundle: &mut Bundle) -> Result<(), String> {
    let dir = paths::app_data_root().join("logs");
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    let Ok(dir) = fs::read_dir(dir) else {
        return Ok(());
    };
    let mut entries: Vec<_> = dir
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !entry.file_type().ok()?.is_file()
                || !safe_component(&name)
                || bundle.redactor.text(&name) != name
            {
                return None;
            }
            Some((entry.metadata().ok()?.modified().ok()?, entry.path(), name))
        })
        .collect();
    entries.sort_by_key(|b| std::cmp::Reverse(b.0));
    for (_, path, name) in entries.into_iter().take(MAX_LOG_FILES) {
        if let Ok(text) = read_capped_text(&path, MAX_LOG_BYTES_EACH) {
            bundle.log(&format!("logs/{name}"), &text)?;
        }
    }
    Ok(())
}

fn append_agent_session_files(bundle: &mut Bundle, agent_dir: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_agent_files(agent_dir, agent_dir, &mut files, 0)?;
    files.sort_by_key(|b| std::cmp::Reverse(b.0));
    let mut total = 0;
    let mut count = 0;
    for (_, path, rel) in files {
        if count >= MAX_AGENT_FILES || total >= MAX_AGENT_TOTAL_BYTES {
            break;
        }
        let lower = rel.to_ascii_lowercase();
        if lower == "resolved.json"
            || ![".json", ".jsonl", ".log", ".txt", ".md"]
                .iter()
                .any(|ext| lower.ends_with(ext))
            || bundle.redactor.text(&rel) != rel
        {
            continue;
        }
        let Ok(text) = read_capped_text(
            &path,
            MAX_AGENT_FILE_BYTES.min(MAX_AGENT_TOTAL_BYTES - total),
        ) else {
            continue;
        };
        total += text.len() as u64;
        count += 1;
        bundle.log(&format!("agent/{rel}"), &text)?;
    }
    Ok(())
}

fn collect_agent_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(SystemTime, PathBuf, String)>,
    depth: usize,
) -> Result<(), String> {
    if depth > 4 || !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !safe_component(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_agent_files(root, &path, out, depth + 1)?;
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let rel = relative.to_string_lossy().replace('\\', "/");
        let modified = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        out.push((modified, path, rel));
    }
    Ok(())
}

/// Wipe App-owned data under the data root. Does not touch ~/.grok (CLI home).
///
/// `keep_secrets`: when true, leave secrets.json, OS keychain app secrets, and accounts/ in place.
pub fn reset_app_data(keep_secrets: bool) -> Result<serde_json::Value, String> {
    let root = paths::app_data_root();
    if !root.exists() {
        let _ = paths::ensure_app_dirs();
        return Ok(serde_json::json!({
            "ok": true,
            "dataRoot": root.display().to_string(),
            "removed": [],
            "keptSecrets": keep_secrets,
        }));
    }

    let mut removed: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    // Directories that always go
    for name in [
        "sessions",
        "projects",
        "attachments",
        "logs",
        "agent-home",
        "skin-presets",
        "skin-catalog-cache",
    ] {
        let p = root.join(name);
        if p.exists() {
            match remove_dir_all_retry(&p) {
                Ok(()) => removed.push(name.into()),
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
    }

    if !keep_secrets {
        let accounts = root.join("accounts");
        if accounts.exists() {
            match fs::remove_dir_all(&accounts) {
                Ok(()) => removed.push("accounts".into()),
                Err(e) => errors.push(format!("accounts: {e}")),
            }
        }
    }

    // Index / config files
    let files = vec![
        "projects.json",
        "sessions_index.json",
        "automations.json",
        "settings.json",
        "extensions.json",
    ];
    if !keep_secrets {
        // Wipe OS keychain entries + secrets.json (no-op parts when missing).
        match crate::secrets::wipe_all_secrets() {
            Ok(()) => {
                removed.push("secrets.json".into());
                removed.push("keychain:app-secrets".into());
            }
            Err(e) => errors.push(format!("secrets wipe: {e}")),
        }
    }
    for name in files {
        let p = root.join(name);
        if p.is_file() {
            match fs::remove_file(&p) {
                Ok(()) => removed.push(name.into()),
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
    }

    // Recreate empty skeleton so the next boot works
    paths::ensure_app_dirs().map_err(|e| format!("recreate dirs: {e}"))?;

    if !errors.is_empty() {
        return Err(format!("Reset partially failed: {}", errors.join("; ")));
    }

    Ok(serde_json::json!({
        "ok": true,
        "dataRoot": root.display().to_string(),
        "removed": removed,
        "keptSecrets": keep_secrets,
    }))
}

/// `skin_presets_dir()` / `ensure_app_dirs()` eagerly `create_dir_all` staging.
/// Parallel tests can recreate the tree while reset is deleting it (Linux ENOTEMPTY).
fn remove_dir_all_retry(p: &std::path::Path) -> std::io::Result<()> {
    let mut last = None;
    for _ in 0..8 {
        match fs::remove_dir_all(p) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
    }
    Err(last.unwrap())
}

#[cfg(test)]
#[path = "support_bundle_tests.rs"]
mod tests;
