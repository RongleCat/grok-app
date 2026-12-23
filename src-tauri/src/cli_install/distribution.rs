//! The public and unified installers have different artifact names, feeds,
//! trust requirements and update layouts. Never mutate shared config.toml.
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Distribution {
    Legacy,
    Unified,
}

/// Outside of CLI probe candidates, including while an install is cancelled.
pub(super) struct StagedBinary(pub PathBuf);

impl StagedBinary {
    pub(super) fn new(dir: &Path) -> Self {
        Self(dir.join(format!(
            ".install-{}.part{}",
            uuid::Uuid::new_v4(),
            if cfg!(windows) { ".exe" } else { "" }
        )))
    }
}

impl Drop for StagedBinary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Distribution {
    pub(super) fn pointer(self) -> &'static str {
        match self {
            Self::Legacy => "stable",
            Self::Unified if cfg!(windows) => "unified/latest-windows",
            Self::Unified => "unified/latest",
        }
    }

    pub(super) fn base(self, mirror: &str) -> String {
        match self {
            Self::Legacy => mirror.into(),
            Self::Unified => format!("{mirror}/unified"),
        }
    }

    pub(super) fn artifact(self, version: &str, platform: &str) -> String {
        let name = if self == Self::Unified {
            "agent-host"
        } else {
            "grok"
        };
        let suffix = if platform.starts_with("windows-") {
            ".exe"
        } else {
            ""
        };
        format!("{name}-{version}-{platform}{suffix}")
    }

    pub(super) fn valid_version(self, version: &str) -> bool {
        // The stable pointer becomes a file name. No path, suffix or URL syntax.
        let parts: Vec<_> = version.split('.').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|s| !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()))
            && match self {
                Self::Unified => parts[0] == "2",
                Self::Legacy => matches!(parts[0], "0" | "1"),
            }
    }

    pub(super) fn verify_digest(
        self,
        name: &str,
        published: Option<&str>,
        digest: &str,
        legacy_missing_allowed: bool,
    ) -> Result<bool, String> {
        match published {
            Some(expected) if expected == digest => Ok(true),
            Some(expected) => Err(format!(
                "SHA-256 mismatch for {name}: got {digest}, expected {expected}"
            )),
            None if self == Self::Legacy && legacy_missing_allowed => Ok(false),
            None => Err(format!(
                "No published SHA-256 for {name}. Refusing install."
            )),
        }
    }

    pub(super) fn link(
        self,
        grok_home: &Path,
        staged: &Path,
        name: &str,
        version: &str,
    ) -> Result<PathBuf, String> {
        let downloads = grok_home.join("downloads");
        let bin = grok_home.join("bin");
        // Windows resolves an existing grok.exe before our forwarding .cmd.
        // Installing beside it would report success until the next probe.
        if cfg!(windows) && self == Self::Unified && bin.join("grok.exe").exists() {
            return Err(
                "Existing grok.exe takes precedence. Switch channels using the installed CLI."
                    .into(),
            );
        }
        fs::create_dir_all(&bin).map_err(|e| format!("create CLI bin: {e}"))?;
        let artifact = downloads.join(name);
        // The staging file is in this directory. A failed replace leaves
        // the old executable in place (e.g. a running Windows process).
        fs::rename(staged, &artifact).map_err(|e| format!("place CLI: {e}"))?;
        self.install_bin(&bin, &artifact, version)
            .map_err(|e| format!("link CLI: {e}"))
    }

    #[cfg(unix)]
    fn install_bin(self, bin: &Path, artifact: &Path, _version: &str) -> std::io::Result<PathBuf> {
        use std::os::unix::fs::symlink;
        let replace = |target: &Path, alias: &str| {
            let temp = StagedBinary::new(bin);
            symlink(target, &temp.0)?;
            fs::rename(&temp.0, bin.join(alias))
        };
        let dest = Path::new("../downloads").join(artifact.file_name().unwrap());
        let target = if self == Self::Unified {
            replace(&dest, "agent-host")?;
            Path::new("agent-host")
        } else {
            &dest
        };
        replace(target, "agent")?;
        replace(target, "grok")?;
        Ok(bin.join("grok"))
    }

    #[cfg(windows)]
    fn install_bin(self, bin: &Path, artifact: &Path, version: &str) -> std::io::Result<PathBuf> {
        let replace = |alias: &str, data: Option<&[u8]>| {
            let temp = StagedBinary::new(bin);
            if let Some(bytes) = data {
                fs::write(&temp.0, bytes)?;
            } else {
                fs::copy(artifact, &temp.0)?;
            }
            fs::rename(&temp.0, bin.join(alias))
        };
        if self == Self::Legacy {
            replace("agent.exe", None)?;
            replace("grok.exe", None)?;
            return Ok(bin.join("grok.exe"));
        }
        // Without a selected shared channel the vendor updater only replaces
        // agent-host.exe. Run that file directly. The terminal aliases must
        // not become separate, stale executable copies after an update.
        replace("agent-host.exe", None)?;
        replace(
            "agent-host.version",
            Some(format!("{version}\n").as_bytes()),
        )?;
        for alias in ["grok", "agent"] {
            if !["exe", "cmd", "bat"]
                .iter()
                .any(|ext| bin.join(format!("{alias}.{ext}")).exists())
            {
                replace(
                    &format!("{alias}.cmd"),
                    Some(b"@\"%~dp0agent-host.exe\" %*\r\n"),
                )?;
            }
        }
        Ok(bin.join("agent-host.exe"))
    }
}

#[cfg(windows)]
pub(super) async fn verify_windows_signature(path: &Path) -> Result<(), String> {
    use std::time::Duration;
    // The official Windows installer requires all five X Corp. identity
    // fields, a trusted chain and timestamp. Pass the path as data only.
    let script = r#"
$ErrorActionPreference = 'Stop'
$s = Get-AuthenticodeSignature -LiteralPath $env:GROK_INSTALL_STAGE
if ($s.Status -ne 'Valid' -or !$s.TimeStamperCertificate) { exit 1 }
$rdns = ($s.SignerCertificate.Subject -split ',\s*') -creplace '^S=', 'ST='
if ($rdns.Count -ne 5) { exit 1 }
foreach ($rdn in 'C=US','ST=Texas','L=Bastrop','O=X Corp.','CN=X Corp.') {
    if ($rdns -cnotcontains $rdn) { exit 1 }
}
exit 0"#;
    // Launching from pwsh 7 can leave PSModulePath pointing to incompatible
    // modules. Use only the inbox modules matching this PowerShell process.
    let ps_home =
        PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing Windows system root")?)
            .join(r"System32\WindowsPowerShell\v1.0");
    let mut cmd = tokio::process::Command::new(ps_home.join("powershell.exe"));
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("PSModulePath", ps_home.join("Modules"))
        .env("GROK_INSTALL_STAGE", path)
        .kill_on_drop(true);
    crate::process_util::apply_no_window_tokio(&mut cmd);
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| "CLI Authenticode check timed out")?
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("CLI Authenticode signature verification failed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Distribution::{Legacy, Unified};
    use super::*;

    #[test]
    fn official_feeds_and_names_cannot_mix_generations() {
        assert_eq!(Legacy.pointer(), "stable");
        assert_eq!(
            Unified.pointer(),
            if cfg!(windows) {
                "unified/latest-windows"
            } else {
                "unified/latest"
            }
        );
        assert_eq!(
            Unified.artifact("2.0.25", "windows-x86_64"),
            "agent-host-2.0.25-windows-x86_64.exe"
        );
        assert_eq!(
            Unified.artifact("2.0.25", "macos-aarch64"),
            "agent-host-2.0.25-macos-aarch64"
        );
        assert_eq!(
            Legacy.artifact("1.0.116", "linux-x86_64"),
            "grok-1.0.116-linux-x86_64"
        );
        assert!(Unified.valid_version("2.0.25"));
        assert!(Legacy.valid_version("1.0.116"));
        assert!(!Legacy.valid_version("2.0.25"));
        for bad in [
            "1.0.116",
            "2",
            "2.0.25/alias",
            "2.0.25?foo",
            "2..25",
            "2.0.alpha",
            "2.0.25-alpha",
        ] {
            assert!(!Unified.valid_version(bad));
        }
    }

    #[test]
    fn unified_refuses_missing_or_mismatched_sidecars_even_with_legacy_override() {
        for allow in [true, false] {
            assert!(Unified.verify_digest("a", None, "a", allow).is_err());
            assert!(Unified.verify_digest("a", Some("b"), "a", allow).is_err());
            assert!(Legacy.verify_digest("a", Some("b"), "a", allow).is_err());
            assert_eq!(Unified.verify_digest("a", Some("a"), "a", allow), Ok(true));
        }
        assert_eq!(Legacy.verify_digest("a", None, "a", true), Ok(false));
    }

    #[test]
    fn updated_launcher_tracks_the_current_artifact_without_touching_shared_config() {
        let home = std::env::temp_dir().join(format!("Grok CLI 测试 {}", uuid::Uuid::new_v4()));
        let downloads = home.join("downloads");
        fs::create_dir_all(&downloads).unwrap();
        let config = home.join("config.toml");
        fs::write(&config, "# preserved").unwrap();
        for version in ["2.0.24", "2.0.25"] {
            let temp = StagedBinary::new(&downloads);
            fs::write(&temp.0, version).unwrap();
            let binary = Unified
                .link(&home, &temp.0, &format!("agent-host-{version}"), version)
                .unwrap();
            assert_eq!(fs::read_to_string(binary).unwrap(), version);
            assert_eq!(fs::read_to_string(&config).unwrap(), "# preserved");
            #[cfg(unix)]
            assert_eq!(
                fs::read_link(home.join("bin/grok")).unwrap(),
                Path::new("agent-host")
            );
            #[cfg(windows)]
            assert_eq!(
                fs::read_to_string(home.join("bin/agent-host.version"))
                    .unwrap()
                    .trim(),
                version
            );
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn unified_does_not_claim_to_activate_over_an_existing_exe() {
        let home = std::env::temp_dir().join(format!("Grok CLI {}", uuid::Uuid::new_v4()));
        let bin = home.join("bin");
        let downloads = home.join("downloads");
        fs::create_dir_all(&downloads).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("grok.exe"), "prior").unwrap();
        let temp = StagedBinary::new(&downloads);
        fs::write(&temp.0, "new").unwrap();
        assert!(Unified
            .link(&home, &temp.0, "agent-host-2.0.25.exe", "2.0.25")
            .is_err());
        assert_eq!(fs::read_to_string(bin.join("grok.exe")).unwrap(), "prior");
        assert!(!bin.join("agent-host.exe").exists());
        fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    #[ignore = "downloads and verifies the official unified CLI in a temporary home"]
    async fn real_unified_install() {
        let home = std::env::temp_dir().join(format!("Grok CLI 验收 {}", uuid::Uuid::new_v4()));
        let result = super::super::install(None, Unified, &home).await.unwrap();
        assert!(result.ok && result.checksum_verified == Some(true));
        let line = super::super::verify_binary(Path::new(result.path.as_ref().unwrap()))
            .await
            .unwrap();
        assert_eq!(result.version.as_deref(), Some(line.as_str()));
        assert!(!home.join("config.toml").exists());
        println!("Verified {line}");
        fs::remove_dir_all(home).unwrap();
    }
}
