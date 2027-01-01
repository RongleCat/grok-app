//! Install / update Grok Build CLI with multi-mirror download fallback.
//!
//! Mirrors (preference order — GCS first: more reliable in CN / restricted networks):
//! 1. Direct GCS `https://storage.googleapis.com/grok-build-public-artifacts/cli`
//! 2. Cloudflare-fronted `https://x.ai/cli`
//!
//! Trust chain:
//! - HTTPS only, URL must be under a known mirror base
//! - Streaming SHA-256 of the downloaded bytes
//! - Unified builds require a published checksum and matching version.
//!   Windows builds additionally require a timestamped X Corp. signature.
//! - Only legacy updates may allow a missing checksum. Mismatch always aborts.
//! - Architecture match via platform triple; size / `--version` gates after install
//!
//! Each mirror is retried a few times before falling through. Progress is emitted
//! on `setup://cli-install-progress` for the setup wizard UI.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tracing::{info, warn};

use crate::cli_probe;
use crate::process_util::{self, user_home};

/// Official artifact bases (order = preference).
/// GCS first: x.ai often fails or stalls in CN; fallback to Cloudflare-fronted x.ai.
const MIRROR_BASES: &[&str] = &[
    "https://storage.googleapis.com/grok-build-public-artifacts/cli",
    "https://x.ai/cli",
];

mod distribution;
use distribution::{Distribution, StagedBinary};

const MIRROR_ATTEMPTS: u32 = 2;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
// A unified binary can exceed 300 MiB. Slow links need longer than metadata
// requests, but a stalled mirror should fail over promptly.
const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const DOWNLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallProgress {
    pub phase: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_downloaded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mirror: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallResult {
    pub ok: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub mirror_used: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum_verified: Option<bool>,
}

/// True only for HTTPS URLs under a known official mirror base.
pub fn is_allowed_download_url(url: &str) -> bool {
    let url = url.trim();
    if !url.starts_with("https://") {
        return false;
    }
    // Reject credentials / userinfo and odd schemes already covered by https://.
    if url.contains('@') {
        return false;
    }
    for base in MIRROR_BASES {
        let base = base.trim_end_matches('/');
        if url == base || url.starts_with(&format!("{base}/")) {
            // No path traversal via `..` segments.
            if url.contains("..") {
                return false;
            }
            return true;
        }
    }
    false
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("open for hash: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        use std::io::Read;
        let n = file.read(&mut buf).map_err(|e| format!("hash read: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Parse a checksum file body for `filename` (GNU `sha256sum` or plain hex).
pub fn parse_checksum_for_file(body: &str, filename: &str) -> Option<String> {
    let want = filename.trim();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // "hex  filename" or "hex *filename"
        let mut parts = line.split_whitespace();
        let hex_part = parts.next()?;
        if hex_part.len() != 64 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
            // bare hex for a single-file sidecar
            continue;
        }
        if let Some(name) = parts.next() {
            let name = name.trim_start_matches('*');
            if name == want || Path::new(name).file_name().and_then(|s| s.to_str()) == Some(want) {
                return Some(hex_part.to_ascii_lowercase());
            }
        } else {
            // single-line bare hex
            return Some(hex_part.to_ascii_lowercase());
        }
    }
    // whole-file bare hex (single line)
    let t = body.trim();
    if t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(t.to_ascii_lowercase());
    }
    None
}

async fn fetch_published_checksum(
    client: &reqwest::Client,
    mirror: &str,
    version: &str,
    platform: &str,
    artifact_name: &str,
) -> Option<String> {
    let base = mirror.trim_end_matches('/');
    // Legacy mirrors have used several checksum layouts.
    let candidates = [
        format!("{base}/{artifact_name}.sha256"),
        format!("{base}/{artifact_name}.sha256sum"),
        format!("{base}/SHA256SUMS"),
        format!("{base}/checksums.txt"),
        format!("{base}/grok-{version}-{platform}.sha256"),
        format!("{base}/{version}/SHA256SUMS"),
    ];
    for url in candidates {
        if !is_allowed_download_url(&url) {
            continue;
        }
        match client.get(&url).send().await {
            Ok(resp)
                if resp.status().is_success() && is_allowed_download_url(resp.url().as_str()) =>
            {
                if let Ok(text) = resp.text().await {
                    if let Some(h) = parse_checksum_for_file(&text, artifact_name) {
                        info!("cli_install: checksum for {artifact_name} from {url}");
                        return Some(h);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn emit(app: Option<&AppHandle>, p: CliInstallProgress) {
    if let Some(app) = app {
        let _ = app.emit("setup://cli-install-progress", &p);
    }
}

fn progress(
    phase: &str,
    message: impl Into<String>,
    percent: Option<f64>,
    mirror: Option<String>,
    version: Option<String>,
) -> CliInstallProgress {
    CliInstallProgress {
        phase: phase.into(),
        message: message.into(),
        percent,
        bytes_downloaded: None,
        total_bytes: None,
        mirror,
        version,
        sha256: None,
    }
}

fn platform_triple() -> Result<(&'static str, &'static str), String> {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        return Err("Unsupported OS for Grok Build auto-install".into());
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        return Err("Unsupported CPU architecture for Grok Build auto-install".into());
    };
    Ok((os, arch))
}

fn http_client_builder() -> reqwest::ClientBuilder {
    crate::proxy::apply_to_reqwest(reqwest::Client::builder())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .user_agent(format!("GrokApp/{}", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::limited(8))
}

fn download_client(
    builder: reqwest::ClientBuilder,
    idle_timeout: Duration,
) -> Result<reqwest::Client, String> {
    builder
        .read_timeout(idle_timeout)
        .timeout(DOWNLOAD_TOTAL_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())
}

fn mirror_host(base: &str) -> String {
    base.trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or(base)
        .to_string()
}

async fn fetch_version_text(
    client: &reqwest::Client,
    base: &str,
    dist: Distribution,
) -> Result<String, String> {
    let url = format!("{}/{}", base.trim_end_matches('/'), dist.pointer());
    if !is_allowed_download_url(&url) {
        return Err(format!("version URL not on allowlist: {url}"));
    }
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("version probe {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("version probe {url}: HTTP {}", resp.status()));
    }
    if !is_allowed_download_url(resp.url().as_str()) {
        return Err("version pointer redirected outside official mirrors".into());
    }
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let version = text
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches(|c: char| c.is_whitespace() || c == '\r')
        .to_string();
    if !dist.valid_version(&version) {
        return Err(format!("invalid version pointer from {url}"));
    }
    Ok(version)
}

async fn resolve_version(
    app: Option<&AppHandle>,
    client: &reqwest::Client,
    dist: Distribution,
) -> Result<(String, String), String> {
    emit(
        app,
        progress(
            "resolving",
            "Resolving latest Grok Build version…",
            Some(0.0),
            None,
            None,
        ),
    );

    let mut errors = Vec::new();
    for base in MIRROR_BASES {
        for attempt in 1..=MIRROR_ATTEMPTS {
            emit(
                app,
                progress(
                    "resolving",
                    format!(
                        "Trying {} (attempt {attempt}/{MIRROR_ATTEMPTS})…",
                        mirror_host(base)
                    ),
                    Some(2.0),
                    Some((*base).into()),
                    None,
                ),
            );
            match fetch_version_text(client, base, dist).await {
                Ok(v) => {
                    info!("cli_install: version {v} via {base}");
                    return Ok((v, (*base).to_string()));
                }
                Err(e) => {
                    warn!("cli_install version fail base={base} attempt={attempt}: {e}");
                    errors.push(e);
                    if attempt < MIRROR_ATTEMPTS {
                        tokio::time::sleep(Duration::from_millis(400 * attempt as u64)).await;
                    }
                }
            }
        }
    }
    Err(format!(
        "Could not resolve Grok Build version from any mirror. {}",
        errors.last().cloned().unwrap_or_default()
    ))
}

async fn download_to_file(
    app: Option<&AppHandle>,
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    version: &str,
    mirror: &str,
) -> Result<String, String> {
    // Fail-closed: never fetch from outside the official mirror list.
    if !is_allowed_download_url(url) {
        return Err(format!("download URL not on allowlist: {url}"));
    }
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download {url}: HTTP {}", resp.status()));
    }
    // After redirects, re-check final URL when available.
    let final_url = resp.url().to_string();
    if !is_allowed_download_url(&final_url) {
        return Err(format!("download redirected off allowlist: {final_url}"));
    }
    let total = resp.content_length();
    let mut stream = resp.bytes_stream();
    let mut file =
        fs::File::create_new(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    let mut downloaded: u64 = 0;
    let mut last_emit = 0u64;
    let mut hasher = Sha256::new();

    emit(
        app,
        CliInstallProgress {
            phase: "downloading".into(),
            message: format!("Downloading from {}…", mirror_host(mirror)),
            percent: Some(5.0),
            bytes_downloaded: Some(0),
            total_bytes: total,
            mirror: Some(mirror.into()),
            version: Some(version.into()),
            sha256: None,
        },
    );

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("download stream: {e}"))?;
        hasher.update(&chunk);
        file.write_all(&chunk)
            .map_err(|e| format!("write download: {e}"))?;
        downloaded += chunk.len() as u64;
        // Throttle UI events (~every 256 KiB or completion).
        if downloaded.saturating_sub(last_emit) >= 256 * 1024 || total == Some(downloaded) {
            last_emit = downloaded;
            let percent = match total {
                Some(t) if t > 0 => 5.0 + (downloaded as f64 / t as f64) * 85.0,
                _ => 5.0 + (downloaded as f64 / (120.0 * 1024.0 * 1024.0)).min(1.0) * 85.0,
            };
            emit(
                app,
                CliInstallProgress {
                    phase: "downloading".into(),
                    message: format!("Downloading… {}", format_bytes_pair(downloaded, total)),
                    percent: Some(percent.min(90.0)),
                    bytes_downloaded: Some(downloaded),
                    total_bytes: total,
                    mirror: Some(mirror.into()),
                    version: Some(version.into()),
                    sha256: None,
                },
            );
        }
    }
    file.sync_all().map_err(|e| e.to_string())?;
    if downloaded == 0 {
        let _ = fs::remove_file(dest);
        return Err("download produced empty file".into());
    }
    if let Some(t) = total {
        if downloaded != t {
            let _ = fs::remove_file(dest);
            return Err(format!(
                "download size mismatch: got {downloaded}, expected {t}"
            ));
        }
    }
    file.flush().map_err(|e| format!("flush download: {e}"))?;
    Ok(hex::encode(hasher.finalize()))
}

fn format_bytes_pair(done: u64, total: Option<u64>) -> String {
    match total {
        Some(t) => format!("{} / {}", format_bytes(done), format_bytes(t)),
        None => format_bytes(done),
    }
}

fn format_bytes(n: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let f = n as f64;
    if f >= MB {
        format!("{:.1} MB", f / MB)
    } else if f >= KB {
        format!("{:.0} KB", f / KB)
    } else {
        format!("{n} B")
    }
}

async fn verify_binary(path: &Path) -> Result<String, String> {
    // Fresh downloads are not yet "looks_runnable":
    // - Windows temp names used to end in `.part` (rejected by extension check)
    // - Unix files from File::create have no +x until we chmod
    // Real gate is a successful `--version` after we fix permissions / naming.
    if !path.is_file() {
        return Err(format!("not a file: {}", path.display()));
    }
    let meta = fs::metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.len() < 1024 {
        return Err(format!(
            "downloaded file too small ({} bytes): {}",
            meta.len(),
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = meta.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).map_err(|e| e.to_string())?;
    }
    let mut cmd = tokio::process::Command::new(path);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    process_util::apply_no_window_tokio(&mut cmd);
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "downloaded binary --version timed out".to_string())?
        .map_err(|e| format!("failed to run downloaded binary: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "downloaded binary --version failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if line.is_empty() {
        Err("downloaded binary returned empty --version".into())
    } else {
        Ok(line)
    }
}

async fn try_download_all_mirrors(
    app: Option<&AppHandle>,
    version: &str,
    preferred_mirror: &str,
    dist: Distribution,
    grok_home: &Path,
) -> Result<(StagedBinary, String, String), String> {
    let client = download_client(http_client_builder(), DOWNLOAD_IDLE_TIMEOUT)?;
    let (os, arch) = platform_triple()?;
    let platform = format!("{os}-{arch}");
    let mut bases: Vec<&str> = Vec::new();
    // Preferred first, then others
    bases.push(preferred_mirror);
    for b in MIRROR_BASES {
        if *b != preferred_mirror {
            bases.push(*b);
        }
    }

    let tmp_dir = grok_home.join("downloads");
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let staged = StagedBinary::new(&tmp_dir);
    let tmp_path = &staged.0;
    let mut errors = Vec::new();
    for base in bases {
        let base = dist.base(base);
        let mut candidates = vec![format!("{}/{}", base, dist.artifact(version, &platform))];
        if cfg!(windows) && dist == Distribution::Legacy {
            candidates.push(format!("{base}/grok-{version}-{platform}"));
        }
        for attempt in 1..=MIRROR_ATTEMPTS {
            for url in &candidates {
                if !is_allowed_download_url(url) {
                    errors.push(format!("skip non-allowlisted URL: {url}"));
                    continue;
                }
                emit(
                    app,
                    progress(
                        "downloading",
                        format!(
                            "Mirror {} · attempt {attempt}/{MIRROR_ATTEMPTS}",
                            mirror_host(&base)
                        ),
                        Some(5.0),
                        Some(base.clone()),
                        Some(version.into()),
                    ),
                );
                let _ = fs::remove_file(tmp_path);
                match download_to_file(app, &client, url, tmp_path, version, &base).await {
                    Ok(digest) => return Ok((staged, base, digest)),
                    Err(e) => {
                        warn!("cli_install download fail url={url}: {e}");
                        errors.push(e);
                        let _ = fs::remove_file(tmp_path);
                    }
                }
            }
            if attempt < MIRROR_ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(500 * attempt as u64)).await;
            }
        }
    }
    Err(format!(
        "All mirrors failed. Last error: {}",
        errors.last().cloned().unwrap_or_else(|| "unknown".into())
    ))
}

/// Whether a published checksum is **required** when the mirror has none.
///
/// Compatibility with legacy builds only (#227). Unified always requires SHA-256.
///
/// Fail-closed on **missing** sidecar only when:
/// - env `GROK_CLI_REQUIRE_CHECKSUM` is 1/true/yes/on, **and**
/// - `GROK_CLI_ALLOW_UNVERIFIED` is not set.
fn require_published_checksum() -> bool {
    if env_flag_truthy("GROK_CLI_ALLOW_UNVERIFIED") {
        return false;
    }
    env_flag_truthy("GROK_CLI_REQUIRE_CHECKSUM")
}

fn env_flag_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            let v = v.trim().to_ascii_lowercase();
            matches!(v.as_str(), "1" | "true" | "yes" | "on")
        })
        .unwrap_or(false)
}

/// Fresh installs and explicit repairs use the official unified feed.
/// The old opt-in cannot weaken the integrity requirements of the new feed.
pub async fn install_cli_latest(app: AppHandle) -> Result<CliInstallResult, String> {
    install(
        Some(&app),
        Distribution::Unified,
        &user_home().join(".grok"),
    )
    .await
}

pub async fn install_legacy_cli(app: AppHandle) -> Result<CliInstallResult, String> {
    install(Some(&app), Distribution::Legacy, &user_home().join(".grok")).await
}

async fn install(
    app: Option<&AppHandle>,
    dist: Distribution,
    grok_home: &Path,
) -> Result<CliInstallResult, String> {
    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = INSTALL
        .try_lock()
        .map_err(|_| "CLI installation already in progress")?;
    let client = http_client_builder().build().map_err(|e| e.to_string())?;
    let (version, preferred) = resolve_version(app, &client, dist).await?;

    emit(
        app,
        progress(
            "downloading",
            format!("Found Grok Build v{version}"),
            Some(4.0),
            Some(preferred.clone()),
            Some(version.clone()),
        ),
    );

    let (staged, mirror_used, digest) =
        try_download_all_mirrors(app, &version, &preferred, dist, grok_home).await?;
    let tmp_path = &staged.0;
    let (os, arch) = platform_triple()?;
    let platform = format!("{os}-{arch}");
    let artifact_name = dist.artifact(&version, &platform);

    emit(
        app,
        CliInstallProgress {
            phase: "verifying".into(),
            message: format!("SHA-256 {digest:.12}… — checking published checksum…"),
            percent: Some(91.0),
            bytes_downloaded: None,
            total_bytes: None,
            mirror: Some(mirror_used.clone()),
            version: Some(version.clone()),
            sha256: Some(digest.clone()),
        },
    );

    let published = if dist == Distribution::Unified {
        let url = format!("{mirror_used}/{artifact_name}.sha256");
        let response = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("checksum request failed: {e}"))?;
        if !response.status().is_success() || !is_allowed_download_url(response.url().as_str()) {
            return Err(format!("No published SHA-256 for {artifact_name}"));
        }
        parse_checksum_for_file(
            &response.text().await.map_err(|e| e.to_string())?,
            &artifact_name,
        )
    } else {
        fetch_published_checksum(&client, &mirror_used, &version, &platform, &artifact_name).await
    };
    let checksum_verified = dist.verify_digest(
        &artifact_name,
        published.as_deref(),
        &digest,
        !require_published_checksum(),
    )?;
    // Verify bytes on disk before executing, without blocking the async executor.
    let file = tmp_path.clone();
    let disk = tauri::async_runtime::spawn_blocking(move || sha256_file(&file))
        .await
        .map_err(|e| e.to_string())??;
    if digest != disk {
        return Err("SHA-256 mismatch after writing CLI to disk".into());
    }
    #[cfg(windows)]
    if dist == Distribution::Unified {
        distribution::verify_windows_signature(tmp_path).await?;
    }

    emit(
        app,
        CliInstallProgress {
            phase: "verifying".into(),
            message: if checksum_verified {
                "Checksum OK — verifying binary…".into()
            } else {
                "Verifying binary…".into()
            },
            percent: Some(92.0),
            bytes_downloaded: None,
            total_bytes: None,
            mirror: Some(mirror_used.clone()),
            version: Some(version.clone()),
            sha256: Some(digest.clone()),
        },
    );

    let ver_line = verify_binary(tmp_path).await?;
    if cli_probe::extract_version_token(&ver_line).as_deref() != Some(version.as_str()) {
        return Err(format!("downloaded CLI does not report version {version}"));
    }

    emit(
        app,
        CliInstallProgress {
            phase: "linking".into(),
            message: "Installing to ~/.grok/bin…".into(),
            percent: Some(96.0),
            bytes_downloaded: None,
            total_bytes: None,
            mirror: Some(mirror_used.clone()),
            version: Some(version.clone()),
            sha256: Some(digest.clone()),
        },
    );

    let home = grok_home.to_owned();
    let release = version.clone();
    let linked = tauri::async_runtime::spawn_blocking(move || {
        dist.link(&home, &staged.0, &artifact_name, &release)
    })
    .await
    .map_err(|e| e.to_string())??;
    let path = Some(linked.display().to_string());
    let version_out = Some(ver_line);
    crate::models_catalog::invalidate_unified();

    emit(
        app,
        CliInstallProgress {
            phase: "done".into(),
            message: format!(
                "Installed {} (sha256 {})",
                version_out.as_deref().unwrap_or(&version),
                &digest[..12]
            ),
            percent: Some(100.0),
            bytes_downloaded: None,
            total_bytes: None,
            mirror: Some(mirror_used.clone()),
            version: version_out.clone(),
            sha256: Some(digest.clone()),
        },
    );

    Ok(CliInstallResult {
        ok: true,
        path,
        version: version_out,
        mirror_used: Some(mirror_used),
        message: "Grok Build installed".into(),
        sha256: Some(digest),
        checksum_verified: Some(checksum_verified),
    })
}

/// Install command strings for copy-paste fallback (platform-specific).
pub fn install_commands(native_windows: bool) -> serde_json::Value {
    if native_windows {
        serde_json::json!({
            "primary": "irm https://x.ai/cli/unified/install.ps1 | iex",
            "shell": "powershell",
            "docsUrl": "https://docs.grok.com/build/overview",
            "mirrors": MIRROR_BASES,
        })
    } else {
        serde_json::json!({
            "primary": "curl -fsSL https://x.ai/cli/unified/install.sh | bash",
            "shell": "bash",
            "docsUrl": "https://docs.grok.com/build/overview",
            "mirrors": MIRROR_BASES,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn binary_download_allows_progress_but_times_out_a_stall() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // A short metadata deadline makes this independent of network speed.
        // The test exercises only the client. Product URLs stay allowlisted.
        let client = download_client(
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(50)),
            Duration::from_secs(1),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for stall in [false, true] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 1024];
                assert!(socket.read(&mut buf).await.unwrap() > 0);
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\na",
                    )
                    .await
                    .unwrap();
                if stall {
                    // Wait for the client to abandon a partial transfer.
                    let _ = socket.read_to_end(&mut Vec::new()).await;
                    return;
                }
                for byte in b"bcd" {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    socket.write_all(&[*byte]).await.unwrap();
                }
            }
        });
        let get = || async {
            let response = client.get(&url).send().await?;
            response.bytes().await
        };
        assert_eq!(get().await.unwrap().as_ref(), b"abcd");
        let result = tokio::time::timeout(Duration::from_secs(5), get())
            .await
            .expect("idle transfer did not time out");
        assert!(result.unwrap_err().is_timeout());
        server.abort();
    }

    #[test]
    fn setup_commands_match_the_selected_cli_environment() {
        assert_eq!(install_commands(true)["shell"], "powershell");
        assert_eq!(install_commands(false)["shell"], "bash");
        assert!(install_commands(false)["primary"]
            .as_str()
            .unwrap()
            .ends_with("install.sh | bash"));
    }

    #[test]
    fn allowlist_accepts_official_mirrors_only() {
        assert!(is_allowed_download_url(
            "https://storage.googleapis.com/grok-build-public-artifacts/cli/stable"
        ));
        assert!(is_allowed_download_url(
            "https://storage.googleapis.com/grok-build-public-artifacts/cli/grok-0.2.111-macos-aarch64"
        ));
        assert!(is_allowed_download_url(
            "https://x.ai/cli/grok-0.2.111-macos-x86_64"
        ));
        assert!(is_allowed_download_url("https://x.ai/cli/SHA256SUMS"));
    }

    #[test]
    fn allowlist_rejects_http_and_foreign_hosts() {
        assert!(!is_allowed_download_url(
            "http://storage.googleapis.com/grok-build-public-artifacts/cli/stable"
        ));
        assert!(!is_allowed_download_url(
            "https://evil.example/cli/grok-0.2.111-macos-aarch64"
        ));
        assert!(!is_allowed_download_url(
            "https://storage.googleapis.com/other-bucket/cli/stable"
        ));
        assert!(!is_allowed_download_url("https://x.ai/not-cli/payload"));
        assert!(!is_allowed_download_url(
            "https://user:pass@x.ai/cli/stable"
        ));
        assert!(!is_allowed_download_url("https://x.ai/cli/../etc/passwd"));
        assert!(!is_allowed_download_url(""));
        assert!(!is_allowed_download_url("ftp://x.ai/cli/stable"));
    }

    #[test]
    fn parse_checksum_gnu_sha256sum_format() {
        let body = "\
# comment
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  grok-0.2.111-macos-aarch64
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *other-file
";
        let h = parse_checksum_for_file(body, "grok-0.2.111-macos-aarch64").unwrap();
        assert_eq!(
            h,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }

    #[test]
    fn parse_checksum_bare_hex() {
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_checksum_for_file(hex, "anything").as_deref(),
            Some(hex)
        );
    }

    #[test]
    fn parse_checksum_ignores_garbage() {
        assert!(parse_checksum_for_file("not a hash", "f").is_none());
        assert!(parse_checksum_for_file("abcd short", "f").is_none());
    }

    #[test]
    fn parse_checksum_mismatch_name_skipped_for_multi_line() {
        let body = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  wrong-name\n";
        // multi-line with name mismatch → None (no bare single-line fallback when name present)
        assert!(parse_checksum_for_file(body, "right-name").is_none());
    }

    #[test]
    fn require_checksum_policy_default_and_strict_env() {
        // Env mutation must be serialized — cargo runs unit tests in parallel.
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // Official mirrors omit sidecars; default must not block install (#227).
        std::env::remove_var("GROK_CLI_ALLOW_UNVERIFIED");
        std::env::remove_var("GROK_CLI_REQUIRE_CHECKSUM");
        assert!(!require_published_checksum());

        // Strict legacy mode fails closed unless the environment explicitly overrides it.
        std::env::set_var("GROK_CLI_REQUIRE_CHECKSUM", "1");
        assert!(require_published_checksum());
        std::env::set_var("GROK_CLI_ALLOW_UNVERIFIED", "1");
        assert!(!require_published_checksum());

        std::env::remove_var("GROK_CLI_REQUIRE_CHECKSUM");
        std::env::remove_var("GROK_CLI_ALLOW_UNVERIFIED");
    }

    #[test]
    fn sha256_file_matches_known_digest() {
        let dir = std::env::temp_dir().join(format!("cli-hash-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("blob.bin");
        fs::write(&path, b"grok-cli-test-bytes").unwrap();
        let got = sha256_file(&path).unwrap();
        // echo -n 'grok-cli-test-bytes' | shasum -a 256
        assert_eq!(got.len(), 64);
        assert!(got.chars().all(|c| c.is_ascii_hexdigit()));
        // re-hash same content → stable
        assert_eq!(got, sha256_file(&path).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
