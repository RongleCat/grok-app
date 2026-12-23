//! CLI update check via `grok update --check --json`.
//!
//! The 2.x CLI omits channel from check JSON. Use its local version banner.
//! Plain updates preserve the current channel. The App's legacy installer
//! is a fallback only for a missing binary or a known legacy installation.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};

use crate::cli_install::{self, CliInstallResult};
use crate::cli_probe;
use crate::process_util;

const CHECK_TIMEOUT: Duration = Duration::from_secs(45);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(600);

/// Known Grok Build CLI release channels from `grok update --check --json`.
/// Do **not** invent extra channels — only map what the CLI documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliReleaseChannel {
    Stable,
    Alpha,
    Unified,
    LegacyStable,
    /// Missing, empty, or unrecognized — UI shows unknown; no switch flag.
    Unknown,
}

impl CliReleaseChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Alpha => "alpha",
            Self::Unified => "unified",
            Self::LegacyStable => "legacy-stable",
            Self::Unknown => "unknown",
        }
    }
}

/// Parse check JSON and explicit switch targets. Legacy stable is an explicit
/// downgrade, distinct from selecting stable on a 1.x installation.
pub fn parse_cli_channel(raw: Option<&str>) -> CliReleaseChannel {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return CliReleaseChannel::Unknown;
    };
    match s.to_ascii_lowercase().as_str() {
        "stable" => CliReleaseChannel::Stable,
        "alpha" => CliReleaseChannel::Alpha,
        "unified" => CliReleaseChannel::Unified,
        "legacy-stable" => CliReleaseChannel::LegacyStable,
        _ => CliReleaseChannel::Unknown,
    }
}

/// Absolute App floor for in-app CLI upgrades without acknowledge (#1009).
/// Historical: App 0.2.19 pulling CLI 1.0.x caused recovery / protocol gaps.
/// Bump only when documenting that older Apps must not pull newest CLI alone;
/// day-to-day “App behind” also comes from GitHub `app_check_update`.
pub const MIN_APP_VERSION_FOR_CLI_UPGRADE: (u64, u64, u64) = (0, 2, 20);

/// Prefix for structured soft-fail when App should be updated first (#1009).
pub const APP_BEHIND_ERROR_PREFIX: &str = "APP_BEHIND:";

/// Render [`MIN_APP_VERSION_FOR_CLI_UPGRADE`] as `x.y.z`.
pub fn min_app_version_for_cli_upgrade_str() -> String {
    let (a, b, c) = MIN_APP_VERSION_FOR_CLI_UPGRADE;
    format!("{a}.{b}.{c}")
}

/// True when App semver is below the absolute CLI-upgrade floor.
/// Unparseable versions fail-open (`false`).
pub fn app_version_below_cli_upgrade_floor(app_version: &str) -> bool {
    match crate::app_update::parse_semver(app_version) {
        Some(v) => v < MIN_APP_VERSION_FOR_CLI_UPGRADE,
        None => false,
    }
}

/// Options for `grok update` install / channel switch / version pin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliUpdateInstallOpts {
    /// Switch release channel. Mutually exclusive with pin.
    pub channel: Option<String>,
    /// Install a specific version (`--version`). Mutually exclusive with channel.
    pub version: Option<String>,
    /// Pass `--force-reinstall` when true.
    pub force: bool,
    /// User confirmed CLI install while App is behind (#1009).
    pub acknowledge_app_behind: bool,
}

/// Validate version pin text for `--version` (semver-ish; no flags/path tricks).
pub fn is_valid_cli_version_pin(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || t.len() > 64 {
        return false;
    }
    // Reject anything that looks like a CLI flag or path.
    if t.starts_with('-') || t.contains('/') || t.contains('\\') || t.contains(' ') {
        return false;
    }
    // Require at least one digit and only version-ish chars.
    let mut has_digit = false;
    for c in t.chars() {
        if c.is_ascii_digit() {
            has_digit = true;
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+' || c == '_' {
            continue;
        }
        return false;
    }
    has_digit
}

/// Build argv after the binary for `grok update …` (without the program name).
/// Pure helper — soft-fails with Err when opts are invalid or invent a channel.
pub fn build_update_args(opts: &CliUpdateInstallOpts) -> Result<Vec<String>, String> {
    let channel_raw = opts
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let version_raw = opts
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if channel_raw.is_some() && version_raw.is_some() {
        return Err("channel switch and version pin are mutually exclusive".into());
    }

    let mut args: Vec<String> = vec!["update".into()];

    if let Some(ch) = channel_raw {
        match parse_cli_channel(Some(ch)) {
            CliReleaseChannel::Stable => args.push("--stable".into()),
            CliReleaseChannel::Alpha => args.push("--alpha".into()),
            CliReleaseChannel::Unified => args.extend(["--channel".into(), "unified".into()]),
            CliReleaseChannel::LegacyStable => args.push("--legacy-stable".into()),
            CliReleaseChannel::Unknown => return Err(format!("unknown CLI channel `{ch}`")),
        }
    } else if let Some(ver) = version_raw {
        if !is_valid_cli_version_pin(ver) {
            return Err(format!("invalid CLI version pin: {ver}"));
        }
        args.push("--version".into());
        args.push(ver.to_string());
    }

    if opts.force {
        args.push("--force-reinstall".into());
    }

    Ok(args)
}

/// Parsed `grok update --check --json` payload (camelCase).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CliUpdateCheck {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    /// Channel from CLI JSON or the installed unified CLI banner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_update: Option<bool>,
    /// CLI-reported error string when present (null in healthy responses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Resolved binary path used for the check (App-side, not from JSON).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_path: Option<String>,
    /// Running App version (`CARGO_PKG_VERSION`) — App-side enrichment (#1009).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// Absolute App floor for CLI upgrades without acknowledge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_app_version: Option<String>,
    /// Latest App on GitHub when the check could reach releases (#1009).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_app_version: Option<String>,
    /// True when GitHub reports a newer App than this binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_update_available: Option<bool>,
    /// Soft gate: App below floor and/or newer App available — warn before CLI install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_behind: Option<bool>,
}

/// Parse stdout from `grok update --check --json` into a typed DTO.
/// Tolerant of extra fields; requires current/latest version strings.
pub fn parse_update_check_json(raw: &str) -> Result<CliUpdateCheck, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty update --check output".into());
    }
    // Some builds may print log lines before JSON — take the last JSON object line.
    let json_slice = extract_json_object(trimmed)
        .ok_or_else(|| "update --check output is not JSON".to_string())?;
    let v: Value =
        serde_json::from_str(json_slice).map_err(|e| format!("update --check parse: {e}"))?;
    parse_update_check_value(&v)
}

fn extract_json_object(s: &str) -> Option<&str> {
    let s = s.trim();
    if s.starts_with('{') {
        return Some(s);
    }
    // Walk lines; prefer the last line that looks like a JSON object.
    s.lines()
        .map(str::trim)
        .rfind(|l| l.starts_with('{') && l.ends_with('}'))
        .or_else(|| {
            let start = s.find('{')?;
            let end = s.rfind('}')?;
            if end >= start {
                Some(&s[start..=end])
            } else {
                None
            }
        })
}

fn parse_update_check_value(v: &Value) -> Result<CliUpdateCheck, String> {
    let error = string_field(v, &["error"]).filter(|s| !s.is_empty());
    // Accept camelCase / snake_case / short aliases. Some CLI builds or
    // failure payloads omit latestVersion while still reporting currentVersion.
    let current = string_field(
        v,
        &[
            "currentVersion",
            "current_version",
            "current",
            "installedVersion",
            "version",
        ],
    );
    let latest = string_field(v, &["latestVersion", "latest_version", "latest"]);

    let (current, latest, update_available, error) = match (current, latest) {
        (Some(c), Some(l)) => {
            let available = bool_field(v, &["updateAvailable", "update_available"])
                .unwrap_or_else(|| versions_differ(&c, &l));
            (c, l, available, error)
        }
        (Some(c), None) => {
            // Remote check incomplete: keep UI usable with current. Preserve CLI
            // `error` when present so Settings can surface the real cause.
            (c.clone(), c, false, error)
        }
        (None, Some(l)) => (l.clone(), l, false, error),
        (None, None) => {
            return Err(error.unwrap_or_else(|| {
                "missing currentVersion/latestVersion in update --check JSON".into()
            }));
        }
    };

    // Keep only recognized channel labels from CLI JSON — never invent.
    let channel = string_field(v, &["channel"]).and_then(|c| match parse_cli_channel(Some(&c)) {
        CliReleaseChannel::Unknown => None,
        known => Some(known.as_str().to_string()),
    });
    let installer = string_field(v, &["installer"]);
    let auto_update = bool_field(v, &["autoUpdate", "auto_update"]);

    Ok(CliUpdateCheck {
        current_version: current,
        latest_version: latest,
        update_available,
        channel,
        installer,
        auto_update,
        error,
        cli_path: None,
        app_version: None,
        min_app_version: None,
        latest_app_version: None,
        app_update_available: None,
        app_behind: None,
    })
}

/// Attach App-side compatibility fields for CLI upgrade UX (#1009).
///
/// `latest_app` / `app_update_available` come from a best-effort App update
/// check (may be `None` when GitHub is unreachable). Floor always applies.
pub fn enrich_cli_update_check_app_compat(
    dto: &mut CliUpdateCheck,
    app_version: &str,
    latest_app: Option<&str>,
    app_update_available: Option<bool>,
) {
    dto.app_version = Some(app_version.trim().to_string());
    dto.min_app_version = Some(min_app_version_for_cli_upgrade_str());
    dto.latest_app_version = latest_app
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    dto.app_update_available = app_update_available;
    let floor_hit = app_version_below_cli_upgrade_floor(app_version);
    let remote_behind = app_update_available == Some(true);
    dto.app_behind = Some(floor_hit || remote_behind);
}

/// Build the structured soft-fail used when CLI install is gated (#1009).
pub fn app_behind_install_error(app_version: &str, latest_app: Option<&str>) -> String {
    let min = min_app_version_for_cli_upgrade_str();
    match latest_app.map(str::trim).filter(|s| !s.is_empty()) {
        Some(latest) => format!(
            "{APP_BEHIND_ERROR_PREFIX}App {app_version} → {latest} available (min {min}). Update the App before upgrading CLI, or acknowledge to continue."
        ),
        None => format!(
            "{APP_BEHIND_ERROR_PREFIX}App {app_version} is below min {min} for CLI upgrades. Update the App first, or acknowledge to continue."
        ),
    }
}

fn string_field(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        let Some(x) = v.get(*k) else { continue };
        if let Some(s) = x.as_str() {
            let t = s.trim();
            if !t.is_empty() && t != "null" {
                return Some(t.to_string());
            }
            continue;
        }
        // Rare: numeric version tokens (coerce so parse does not hard-fail).
        if let Some(n) = x.as_u64() {
            return Some(n.to_string());
        }
        if let Some(n) = x.as_i64() {
            return Some(n.to_string());
        }
    }
    None
}

fn bool_field(v: &Value, keys: &[&str]) -> Option<bool> {
    for k in keys {
        if let Some(b) = v.get(*k).and_then(|x| x.as_bool()) {
            return Some(b);
        }
    }
    None
}

fn versions_differ(a: &str, b: &str) -> bool {
    normalize_ver(a) != normalize_ver(b)
}

fn normalize_ver(s: &str) -> String {
    s.trim().trim_start_matches(['v', 'V']).to_ascii_lowercase()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliGeneration {
    Legacy,
    Unified,
    Unknown,
}

fn cli_generation(banner: &str) -> CliGeneration {
    if banner
        .split_whitespace()
        .any(|t| t.eq_ignore_ascii_case("[unified]"))
    {
        return CliGeneration::Unified;
    }
    // "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]" contains
    // two semvers. Only the first describes the active CLI.
    let token = cli_probe::extract_version_token(banner);
    match token.as_deref().and_then(|v| v.split('.').next()) {
        Some("0" | "1") => CliGeneration::Legacy,
        Some("2") => CliGeneration::Unified,
        _ => CliGeneration::Unknown,
    }
}

fn merge_cli_banner(dto: &mut CliUpdateCheck, banner: Option<&str>) {
    let current = banner.unwrap_or(&dto.current_version);
    if cli_generation(current) == CliGeneration::Unified {
        dto.channel = Some("unified".into());
    }
    if let Some(version) = banner.and_then(cli_probe::extract_version_token) {
        dto.current_version = version;
    }
}

fn allow_legacy_installer(found: bool, banner: Option<&str>, opts: &CliUpdateInstallOpts) -> bool {
    opts.channel.is_none()
        && opts.version.is_none()
        && (!found || banner.map(cli_generation) == Some(CliGeneration::Legacy))
}

fn verify_switch(channel: Option<&str>, banner: Option<&str>) -> Result<(), String> {
    let expected = match parse_cli_channel(channel) {
        CliReleaseChannel::Unified => CliGeneration::Unified,
        CliReleaseChannel::LegacyStable => CliGeneration::Legacy,
        _ => return Ok(()),
    };
    if banner.map(cli_generation) == Some(expected) {
        return Ok(());
    }
    Err(format!(
        "Could not verify CLI channel {} after update (grok --version: {})",
        parse_cli_channel(channel).as_str(),
        banner.unwrap_or("unknown")
    ))
}

async fn probe_for_update(
    manual_path: Option<String>,
) -> Result<cli_probe::CliProbeResult, String> {
    tauri::async_runtime::spawn_blocking(move || cli_probe::probe_cli(manual_path.as_deref()))
        .await
        .map_err(|e| e.to_string())
}

/// Resolve CLI binary and run `update --check --json`.
pub async fn check_cli_update(manual_path: Option<String>) -> Result<CliUpdateCheck, String> {
    let probe = probe_for_update(manual_path).await?;
    let path = probe.path.filter(|_| probe.found).ok_or_else(|| {
        "Grok Build CLI not found — install or set the path under Runtime".to_string()
    })?;
    let output = run_cli_with_timeout(
        Path::new(&path),
        &["update", "--check", "--json"],
        CHECK_TIMEOUT,
    )
    .await?;
    let mut dto = parse_update_check_json(&output)?;
    dto.cli_path = Some(path);
    merge_cli_banner(&mut dto, probe.version.as_deref());
    Ok(dto)
}

/// Install or switch via the CLI. Explicit channel changes and pins never
/// fall back to the legacy installer.
///
/// When the running App is behind (absolute floor and/or newer App on GitHub),
/// refuse unless `acknowledge_app_behind` (#1009). Network failure on the App
/// check fails open (only the absolute floor still applies).
pub async fn install_cli_update(
    app: tauri::AppHandle,
    opts: CliUpdateInstallOpts,
) -> Result<CliInstallResult, String> {
    let app_ver = env!("CARGO_PKG_VERSION");
    if !opts.acknowledge_app_behind {
        let mut behind = app_version_below_cli_upgrade_floor(app_ver);
        let mut latest_app: Option<String> = None;
        match crate::app_update::check_app_update().await {
            Ok(check) => {
                latest_app = Some(check.latest_version.clone());
                if check.update_available {
                    behind = true;
                }
            }
            Err(e) => {
                warn!("cli_update_install: app update check soft-failed ({e}); floor-only gate");
            }
        }
        if behind {
            return Err(app_behind_install_error(app_ver, latest_app.as_deref()));
        }
    }

    let manual = crate::store::load_settings().manual_cli_path;
    let args = build_update_args(&opts)?;
    let probe = probe_for_update(manual.clone()).await?;
    let fallback = allow_legacy_installer(probe.found, probe.version.as_deref(), &opts);
    let args_label = args.join(" ");

    if let Some(path) = probe.path.filter(|_| probe.found) {
        info!("cli_update_install: running `{path} {args_label}`");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match run_cli_with_timeout(Path::new(&path), &arg_refs, UPDATE_TIMEOUT).await {
            Ok(stdout) => {
                crate::models_catalog::invalidate_unified();
                let after = probe_for_update(manual).await?;
                verify_switch(opts.channel.as_deref(), after.version.as_deref())?;
                let version = after
                    .version
                    .as_deref()
                    .and_then(cli_probe::extract_version_token)
                    .or_else(|| extract_version_hint(&stdout));
                return Ok(CliInstallResult {
                    ok: true,
                    path: after.path.or(Some(path)),
                    version,
                    mirror_used: Some("grok-update".into()),
                    message: format!("Updated via `grok {args_label}`"),
                    sha256: None,
                    checksum_verified: None,
                });
            }
            Err(e) if !fallback => return Err(format!("grok {args_label} failed: {e}")),
            Err(e) => warn!("cli_update_install: legacy update failed ({e}), using installer"),
        }
    } else if !fallback {
        return Err("Grok Build CLI not found — install or set the path under Runtime".into());
    }

    info!("cli_update_install: using cli_install trust-chain");
    let allow = crate::store::load_settings().allow_unverified_cli_install;
    let result = cli_install::install_cli_latest(app, allow).await?;
    let mut s = crate::store::load_settings();
    s.last_cli_checksum_verified = result.checksum_verified;
    let _ = crate::store::save_settings(&s);
    Ok(result)
}

fn extract_version_hint(stdout: &str) -> Option<String> {
    // Best-effort: look for a semver-looking token after update output.
    for line in stdout.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        for token in l.split_whitespace() {
            let t =
                token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
            if t.chars().filter(|c| *c == '.').count() >= 1
                && t.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                return Some(t.to_string());
            }
        }
    }
    None
}

async fn run_cli_with_timeout(
    bin: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let args_label = args.join(" ");
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    process_util::apply_cli_env_tokio(&mut cmd);
    crate::proxy::apply_to_tokio_command(&mut cmd);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| format!("grok {args_label} timed out after {}s", timeout.as_secs()))?
        .map_err(|e| format!("failed to run grok {args_label}: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        // A failed check can still include a structured diagnostics payload.
        // A failed install must never be reported as successful.
        if args.contains(&"--check") && stdout.trim().starts_with('{') {
            return Ok(stdout);
        }
        let msg = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(if msg.is_empty() {
            format!("grok {args_label} exited with {}", output.status)
        } else {
            msg.chars().take(400).collect()
        });
    }
    if stdout.trim().is_empty() && !stderr.trim().is_empty() {
        return Ok(stderr.into_owned());
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_UP_TO_DATE: &str = r#"{
  "currentVersion": "0.2.111",
  "latestVersion": "0.2.111",
  "updateAvailable": false,
  "installer": "internal",
  "channel": "stable",
  "autoUpdate": true,
  "error": null
}"#;

    const SAMPLE_AVAILABLE: &str = r#"{"currentVersion":"0.2.100","latestVersion":"0.2.111","updateAvailable":true,"installer":"internal","channel":"stable","autoUpdate":true,"error":null}"#;

    #[test]
    fn parse_up_to_date_sample() {
        let d = parse_update_check_json(SAMPLE_UP_TO_DATE).unwrap();
        assert_eq!(d.current_version, "0.2.111");
        assert_eq!(d.latest_version, "0.2.111");
        assert!(!d.update_available);
        assert_eq!(d.channel.as_deref(), Some("stable"));
        assert_eq!(d.installer.as_deref(), Some("internal"));
        assert_eq!(d.auto_update, Some(true));
        assert!(d.error.is_none());
    }

    #[test]
    fn parse_update_available_sample() {
        let d = parse_update_check_json(SAMPLE_AVAILABLE).unwrap();
        assert!(d.update_available);
        assert_eq!(d.current_version, "0.2.100");
        assert_eq!(d.latest_version, "0.2.111");
    }

    #[test]
    fn parse_tolerates_log_prefix() {
        let raw = format!("checking…\n{SAMPLE_AVAILABLE}\n");
        let d = parse_update_check_json(&raw).unwrap();
        assert!(d.update_available);
    }

    #[test]
    fn parse_snake_case_keys() {
        let raw = r#"{"current_version":"1.0.0","latest_version":"1.1.0","update_available":true}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert!(d.update_available);
        assert_eq!(d.latest_version, "1.1.0");
    }

    #[test]
    fn parse_infers_available_when_flag_missing() {
        let raw = r#"{"currentVersion":"1.0.0","latestVersion":"1.0.1"}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert!(d.update_available);
    }

    #[test]
    fn parse_rejects_empty() {
        assert!(parse_update_check_json("  ").is_err());
        assert!(parse_update_check_json("not json").is_err());
    }

    #[test]
    fn parse_accepts_short_aliases_latest_and_current() {
        let raw = r#"{"current":"0.2.100","latest":"0.2.111","updateAvailable":true}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert_eq!(d.current_version, "0.2.100");
        assert_eq!(d.latest_version, "0.2.111");
        assert!(d.update_available);
    }

    #[test]
    fn parse_soft_fills_missing_latest_from_current() {
        // Incomplete payload without latestVersion still yields a usable DTO.
        let raw = r#"{"currentVersion":"0.2.117","updateAvailable":false}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert_eq!(d.current_version, "0.2.117");
        assert_eq!(d.latest_version, "0.2.117");
        assert!(!d.update_available);
        assert!(d.error.is_none());
    }

    #[test]
    fn parse_preserves_cli_error_when_latest_missing() {
        let raw = r#"{"currentVersion":"0.2.117","error":"fetch failed"}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert_eq!(d.latest_version, "0.2.117");
        assert_eq!(d.error.as_deref(), Some("fetch failed"));
    }

    #[test]
    fn parse_surfaces_cli_error_when_versions_absent() {
        let raw = r#"{"error":"hub error: neither $GROK_HOME nor $HOME is set"}"#;
        let err = parse_update_check_json(raw).unwrap_err();
        assert!(err.contains("neither $GROK_HOME nor $HOME is set"));
    }

    #[test]
    fn parse_coerces_numeric_version_tokens() {
        let raw = r#"{"currentVersion":1,"latestVersion":2,"updateAvailable":true}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert_eq!(d.current_version, "1");
        assert_eq!(d.latest_version, "2");
    }

    #[test]
    fn extract_json_object_from_mixed() {
        let s = "info: start\n{\"a\":1}\n";
        assert_eq!(extract_json_object(s), Some("{\"a\":1}"));
    }

    #[test]
    fn parse_cli_channel_known_and_unknown() {
        assert_eq!(parse_cli_channel(Some("stable")), CliReleaseChannel::Stable);
        assert_eq!(parse_cli_channel(Some("ALPHA")), CliReleaseChannel::Alpha);
        assert_eq!(
            parse_cli_channel(Some("  alpha  ")),
            CliReleaseChannel::Alpha
        );
        assert_eq!(parse_cli_channel(None), CliReleaseChannel::Unknown);
        assert_eq!(parse_cli_channel(Some("")), CliReleaseChannel::Unknown);
        assert_eq!(parse_cli_channel(Some("beta")), CliReleaseChannel::Unknown);
        assert_eq!(
            parse_cli_channel(Some("nightly")),
            CliReleaseChannel::Unknown
        );
    }

    #[test]
    fn parse_drops_unknown_channel_field() {
        let raw = r#"{"currentVersion":"0.2.117","latestVersion":"0.2.117","updateAvailable":false,"channel":"nightly"}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert!(d.channel.is_none());
    }

    #[test]
    fn parse_normalizes_alpha_channel() {
        let raw = r#"{"currentVersion":"0.2.117","latestVersion":"0.2.118-alpha.1","updateAvailable":true,"channel":"Alpha"}"#;
        let d = parse_update_check_json(raw).unwrap();
        assert_eq!(d.channel.as_deref(), Some("alpha"));
    }

    #[test]
    fn build_update_args_plain_and_force() {
        assert_eq!(
            build_update_args(&CliUpdateInstallOpts::default()).unwrap(),
            vec!["update"]
        );
        assert_eq!(
            build_update_args(&CliUpdateInstallOpts {
                force: true,
                ..Default::default()
            })
            .unwrap(),
            vec!["update", "--force-reinstall"]
        );
    }

    #[test]
    fn build_update_args_channel_switch() {
        assert_eq!(
            build_update_args(&CliUpdateInstallOpts {
                channel: Some("alpha".into()),
                ..Default::default()
            })
            .unwrap(),
            vec!["update", "--alpha"]
        );
        assert_eq!(
            build_update_args(&CliUpdateInstallOpts {
                channel: Some("STABLE".into()),
                force: true,
                ..Default::default()
            })
            .unwrap(),
            vec!["update", "--stable", "--force-reinstall"]
        );
        assert!(build_update_args(&CliUpdateInstallOpts {
            channel: Some("beta".into()),
            ..Default::default()
        })
        .is_err());
    }

    #[test]
    fn build_update_args_version_pin() {
        assert_eq!(
            build_update_args(&CliUpdateInstallOpts {
                version: Some("0.2.117".into()),
                ..Default::default()
            })
            .unwrap(),
            vec!["update", "--version", "0.2.117"]
        );
        assert_eq!(
            build_update_args(&CliUpdateInstallOpts {
                version: Some("0.1.151-alpha.2".into()),
                force: true,
                ..Default::default()
            })
            .unwrap(),
            vec![
                "update",
                "--version",
                "0.1.151-alpha.2",
                "--force-reinstall"
            ]
        );
        assert!(build_update_args(&CliUpdateInstallOpts {
            version: Some("--help".into()),
            ..Default::default()
        })
        .is_err());
        assert!(build_update_args(&CliUpdateInstallOpts {
            version: Some("../etc/passwd".into()),
            ..Default::default()
        })
        .is_err());
    }

    #[test]
    fn build_update_args_rejects_channel_and_version() {
        assert!(build_update_args(&CliUpdateInstallOpts {
            channel: Some("alpha".into()),
            version: Some("0.2.117".into()),
            ..Default::default()
        })
        .is_err());
    }

    #[test]
    fn is_valid_cli_version_pin_samples() {
        assert!(is_valid_cli_version_pin("0.2.117"));
        assert!(is_valid_cli_version_pin("0.1.151-alpha.2"));
        assert!(!is_valid_cli_version_pin(""));
        assert!(!is_valid_cli_version_pin("  "));
        assert!(!is_valid_cli_version_pin("-alpha"));
        assert!(!is_valid_cli_version_pin("a b"));
        assert!(!is_valid_cli_version_pin("no-digits"));
    }

    #[test]
    fn app_version_below_cli_upgrade_floor_samples() {
        assert!(app_version_below_cli_upgrade_floor("0.2.19"));
        assert!(app_version_below_cli_upgrade_floor("v0.2.19"));
        assert!(!app_version_below_cli_upgrade_floor("0.2.20"));
        assert!(!app_version_below_cli_upgrade_floor("0.2.30"));
        assert!(!app_version_below_cli_upgrade_floor("not-a-version"));
    }

    #[test]
    fn enrich_cli_update_check_marks_app_behind() {
        let mut dto = parse_update_check_json(SAMPLE_AVAILABLE).unwrap();
        enrich_cli_update_check_app_compat(&mut dto, "0.2.19", Some("0.2.30"), Some(true));
        assert_eq!(dto.app_version.as_deref(), Some("0.2.19"));
        assert_eq!(dto.latest_app_version.as_deref(), Some("0.2.30"));
        assert_eq!(dto.app_update_available, Some(true));
        assert_eq!(dto.app_behind, Some(true));
        assert_eq!(
            dto.min_app_version.as_deref(),
            Some(min_app_version_for_cli_upgrade_str().as_str())
        );

        let mut ok = parse_update_check_json(SAMPLE_AVAILABLE).unwrap();
        enrich_cli_update_check_app_compat(&mut ok, "0.2.30", Some("0.2.30"), Some(false));
        assert_eq!(ok.app_behind, Some(false));
    }

    #[test]
    fn app_behind_install_error_prefixed() {
        let err = app_behind_install_error("0.2.19", Some("0.2.30"));
        assert!(err.starts_with(APP_BEHIND_ERROR_PREFIX));
        assert!(err.contains("0.2.19"));
        assert!(err.contains("0.2.30"));
    }

    const UNIFIED_BANNER: &str = "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]";

    #[test]
    fn unified_check_with_no_channel_uses_local_banner() {
        let raw = r#"{"currentVersion":"2.0.25","installedVersion":"2.0.25","latestVersion":"2.0.25","updateAvailable":false}"#;
        let mut dto = parse_update_check_json(raw).unwrap();
        merge_cli_banner(&mut dto, Some(UNIFIED_BANNER));
        assert_eq!(dto.channel.as_deref(), Some("unified"));
        assert_eq!(dto.current_version, "2.0.25");
        assert_eq!(cli_generation("grok v2.0.3"), CliGeneration::Unified);
        assert_eq!(
            cli_generation("grok 1.0.0 [unified]"),
            CliGeneration::Unified
        );
        assert_eq!(
            cli_generation("grok 1.0.0 (public 2.0.1)"),
            CliGeneration::Legacy
        );
        assert_eq!(cli_generation("unrecognized"), CliGeneration::Unknown);
        let mut old = parse_update_check_json(r#"{"current":"1.0.0","latest":"2.0.25"}"#).unwrap();
        merge_cli_banner(&mut old, None);
        assert_eq!(old.channel, None);
    }

    #[test]
    fn switch_uses_correct_flags_and_verifies_new_binary() {
        for (channel, args, expected, wrong) in [
            (
                "unified",
                vec!["update", "--channel", "unified"],
                UNIFIED_BANNER,
                "grok 1.0.116",
            ),
            (
                "legacy-stable",
                vec!["update", "--legacy-stable"],
                "grok 1.0.116",
                UNIFIED_BANNER,
            ),
        ] {
            let opts = CliUpdateInstallOpts {
                channel: Some(channel.to_owned()),
                ..Default::default()
            };
            assert_eq!(build_update_args(&opts).unwrap(), args);
            assert!(verify_switch(Some(channel), Some(expected)).is_ok());
            assert!(verify_switch(Some(channel), Some(wrong)).is_err());
            assert!(verify_switch(Some(channel), None).is_err());
            assert!(!allow_legacy_installer(true, Some(wrong), &opts));
            assert!(!allow_legacy_installer(false, None, &opts));
        }
    }

    #[test]
    fn failed_update_never_downgrades_a_modern_or_unrecognized_binary() {
        let opts = CliUpdateInstallOpts::default();
        for banner in [
            Some(UNIFIED_BANNER),
            Some("grok 2.0.2"),
            Some("grok future"),
            None,
        ] {
            assert!(!allow_legacy_installer(true, banner, &opts));
        }
        assert!(allow_legacy_installer(true, Some("grok 1.0.100"), &opts));
        assert!(allow_legacy_installer(false, None, &opts));
        let pin = CliUpdateInstallOpts {
            version: Some("1.0.100".into()),
            ..opts
        };
        assert!(!allow_legacy_installer(true, Some("grok 1.0.100"), &pin));
    }
}
