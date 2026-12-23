//! CLI update check via `grok update --check --json`.
//!
//! The 2.x CLI omits channel from check JSON. Use its local version banner.
//! Plain updates preserve the current channel. Missing binaries use the
//! current installer. Only known legacy installations use the old installer.

use std::path::{Path, PathBuf};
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
const CHANNEL_ENV: &str = "GROK_UPDATE_CHANNEL";
const NO_AGENT_HOST_CHANNEL: &str =
    r#"config defines no custom channel with binary = "agent-host""#;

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

#[derive(Debug, PartialEq, Eq)]
enum InstallerFallback {
    Fresh,
    Legacy,
}

/// Both direct installers write ~/.grok/bin. A failed command against a
/// separate CLI (manual, package manager, another home) must not change it.
fn installer_targets_default(
    home: &Path,
    path: Option<&Path>,
    manual: Option<&str>,
    env_home: Option<&Path>,
    env_channel: bool,
) -> bool {
    if !home.is_absolute()
        || env_channel
        || manual.is_some_and(|p| !p.trim().is_empty())
        || env_home.is_some_and(|p| !p.as_os_str().is_empty() && p != home)
    {
        return false;
    }
    // Compare the launcher, not its canonicalized target: the official Unix
    // launcher is a symlink to a versioned executable in downloads/.
    let name = if cfg!(windows) { "grok.exe" } else { "grok" };
    path.is_none_or(|p| p == home.join("bin").join(name))
}

fn installer_fallback(
    found: bool,
    banner: Option<&str>,
    opts: &CliUpdateInstallOpts,
) -> Option<InstallerFallback> {
    if opts.channel.is_some() || opts.version.is_some() {
        None
    } else if !found {
        Some(InstallerFallback::Fresh)
    } else if banner.map(cli_generation) == Some(CliGeneration::Legacy) {
        Some(InstallerFallback::Legacy)
    } else {
        None
    }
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

pub(crate) fn ensure_native_cli_backend(
    settings: &crate::store::AppSettings,
) -> Result<(), String> {
    if crate::wsl_backend::wsl_backend_active(settings) {
        return Err(
            "WSL backend is active — manage Grok Build inside WSL or switch CLI backend to native"
                .into(),
        );
    }
    Ok(())
}

fn matches_manual_path(manual: Option<&str>, found: Option<&str>) -> bool {
    let Some(manual) = manual.filter(|p| !p.trim().is_empty()) else {
        return true;
    };
    let expected = cli_probe::expand_user_path(manual);
    found.map(Path::new).is_some_and(|path| {
        path == expected
            || (cfg!(windows)
                && expected.extension().is_none()
                && path == expected.with_extension("exe"))
    })
}

async fn probe_for_update(
    manual_path: Option<String>,
) -> Result<cli_probe::CliProbeResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let probe = cli_probe::probe_cli(manual_path.as_deref());
        // General detection can fall through to another installation. An update
        // must operate on the configured binary, including its post-update check.
        if !matches_manual_path(manual_path.as_deref(), probe.path.as_deref()) {
            return Err("Grok Build CLI not found — install or set the path under Runtime".into());
        }
        Ok(probe)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Resolve CLI binary and run `update --check --json`.
pub async fn check_cli_update(manual_path: Option<String>) -> Result<CliUpdateCheck, String> {
    #[cfg(windows)]
    ensure_native_cli_backend(&crate::store::load_settings_async().await)?;
    let probe = probe_for_update(manual_path).await?;
    let path = probe.path.filter(|_| probe.found).ok_or_else(|| {
        "Grok Build CLI not found — install or set the path under Runtime".to_string()
    })?;
    let output = run_cli_with_timeout(
        Path::new(&path),
        &["update", "--check", "--json"],
        CHECK_TIMEOUT,
        probe.version.as_deref(),
        None,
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
    let settings = crate::store::load_settings_async().await;
    ensure_native_cli_backend(&settings)?;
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

    let manual = settings.manual_cli_path;
    let args = build_update_args(&opts)?;
    let probe = probe_for_update(manual.clone()).await?;
    let args_label = args.join(" ");

    let failure = if let Some(path) = probe.path.as_deref().filter(|_| probe.found) {
        info!("cli_update_install: running `{path} {args_label}`");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match run_cli_with_timeout(
            Path::new(path),
            &arg_refs,
            UPDATE_TIMEOUT,
            probe.version.as_deref(),
            opts.channel.as_deref(),
        )
        .await
        {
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
                    path: after.path.or_else(|| Some(path.to_owned())),
                    version,
                    mirror_used: Some("grok-update".into()),
                    message: format!("Updated via `grok {args_label}`"),
                    sha256: None,
                    checksum_verified: None,
                });
            }
            Err(e) => format!("grok {args_label} failed: {e}"),
        }
    } else {
        "Grok Build CLI not found — install or set the path under Runtime".to_string()
    };

    let Some(fallback) = installer_fallback(probe.found, probe.version.as_deref(), &opts) else {
        return Err(failure);
    };
    let home = process_util::user_home().join(".grok");
    if !installer_targets_default(
        &home,
        probe.path.as_deref().map(Path::new),
        manual.as_deref(),
        std::env::var_os("GROK_HOME").as_deref().map(Path::new),
        std::env::var_os(CHANNEL_ENV).is_some(),
    ) || !tokio::task::spawn_blocking(move || channel_unspecified(&home))
        .await
        .unwrap_or(false)
    {
        return Err(failure);
    }
    info!("cli_update_install: using cli_install trust-chain ({fallback:?})");
    let result = match fallback {
        InstallerFallback::Fresh => cli_install::install_cli_latest(app).await?,
        InstallerFallback::Legacy => cli_install::install_legacy_cli(app).await?,
    };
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

// A config pin such as [cli] channel = "alpha" can produce the same
// diagnostic as an empty home. An environment override would outrank it.
fn config_selects_channel(text: &str) -> bool {
    use crate::agent_home_config::{assignment_key, parse_table_header};
    let mut section = None;
    for line in text.trim_start_matches('\u{feff}').lines() {
        if let Some((_, name)) = parse_table_header(line) {
            section = Some(name.trim_matches(['"', '\'']));
        } else if let Some(key) = assignment_key(line) {
            let key = key.replace([' ', '\t', '"', '\''], "");
            match (section, key.as_str()) {
                (Some("cli"), "channel") | (None, "cli.channel") => return true,
                // Keep inline CLI tables under the CLI's control.
                (None, "cli") => return true,
                _ => {}
            }
        }
    }
    false
}

fn channel_unspecified(home: &Path) -> bool {
    ["config.toml", "managed_config.toml", "requirements.toml"]
        .iter()
        .all(|name| {
            let path = home.join(name);
            match std::fs::metadata(&path) {
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                Ok(meta)
                    if meta.is_file()
                        && meta.len() <= crate::agent_config_view::MAX_CONFIG_TOML_BYTES =>
                {
                    std::fs::read_to_string(path).is_ok_and(|text| !config_selects_channel(&text))
                }
                _ => false,
            }
        })
}

// A directly installed 2.x agent-host can lack an updater channel. Retry
// once with the built-in feed only for that precise error, leaving the
// command line, shared config and parent process environment untouched.
async fn with_update_channel<F: std::future::Future<Output = Result<String, String>>>(
    banner: Option<&str>,
    requested_channel: Option<&str>,
    env_pinned: bool,
    home: PathBuf,
    mut run: impl FnMut(Option<&'static str>) -> F,
) -> Result<String, String> {
    let result = run(None).await;
    if requested_channel.is_none()
        && !env_pinned
        && matches!(&result, Err(error) if error.contains(NO_AGENT_HOST_CHANNEL))
        && banner
            .and_then(cli_probe::extract_version_token)
            .is_some_and(|v| v.starts_with("2."))
        && tokio::task::spawn_blocking(move || channel_unspecified(&home))
            .await
            .unwrap_or(false)
    {
        return run(Some("unified")).await;
    }
    result
}

async fn run_cli_with_timeout(
    bin: &Path,
    args: &[&str],
    timeout: Duration,
    banner: Option<&str>,
    channel: Option<&str>,
) -> Result<String, String> {
    let env_pinned = std::env::var_os(CHANNEL_ENV).is_some();
    let home = std::env::var_os("GROK_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| process_util::user_home().join(".grok"));
    with_update_channel(banner, channel, env_pinned, home, |fallback| {
        run_cli_once(bin, args, timeout, fallback)
    })
    .await
}

async fn run_cli_once(
    bin: &Path,
    args: &[&str],
    timeout: Duration,
    fallback: Option<&str>,
) -> Result<String, String> {
    let args_label = args.join(" ");
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    process_util::apply_cli_env_tokio(&mut cmd);
    crate::proxy::apply_to_tokio_command(&mut cmd);
    if let Some(channel) = fallback {
        cmd.env(CHANNEL_ENV, channel);
    }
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
mod tests;
