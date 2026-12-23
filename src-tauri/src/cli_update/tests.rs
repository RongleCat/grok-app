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
        assert_eq!(installer_fallback(true, Some(wrong), &opts), None);
        assert_eq!(installer_fallback(false, None, &opts), None);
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
        assert_eq!(installer_fallback(true, banner, &opts), None);
    }
    assert_eq!(
        installer_fallback(true, Some("grok 1.0.100"), &opts),
        Some(InstallerFallback::Legacy)
    );
    assert_eq!(
        installer_fallback(false, None, &opts),
        Some(InstallerFallback::Fresh)
    );
    let pin = CliUpdateInstallOpts {
        version: Some("1.0.100".into()),
        ..opts
    };
    assert_eq!(installer_fallback(true, Some("grok 1.0.100"), &pin), None);
    assert_eq!(installer_fallback(false, None, &pin), None);
}

const MISSING_CHANNEL: &str =
    r#"Error: Grok is not updating: config defines no custom channel with binary = "agent-host""#;

fn unused_home() -> PathBuf {
    std::env::temp_dir().join(format!("grok-update-{}", uuid::Uuid::new_v4()))
}

#[test]
fn manual_cli_update_never_follows_probe_to_another_installation() {
    let custom = unused_home().join("custom path").join("grok");
    let selected = custom.to_str();
    assert!(matches_manual_path(selected, selected));
    assert!(!matches_manual_path(selected, None));
    assert!(!matches_manual_path(selected, Some("another/grok")));
    assert!(matches_manual_path(None, Some("another/grok")));
    assert_eq!(
        matches_manual_path(selected, custom.with_extension("exe").to_str()),
        cfg!(windows)
    );
}

#[test]
fn default_installer_never_replaces_an_unrelated_cli() {
    let home = unused_home();
    let name = if cfg!(windows) { "grok.exe" } else { "grok" };
    let launcher = home.join("bin").join(name);
    let other = home.join("external").join(name);
    let default = Some(launcher.as_path());
    // Fresh installs and automatic recovery of the standard 1.x launcher.
    assert!(installer_targets_default(&home, None, None, None, false));
    assert!(installer_targets_default(
        &home,
        default,
        None,
        Some(&home),
        false
    ));
    assert!(!installer_targets_default(
        &home,
        Some(&other),
        None,
        None,
        false
    ));
    for path in [default, None] {
        assert!(!installer_targets_default(
            &home,
            path,
            other.to_str(),
            None,
            false
        ));
        assert!(!installer_targets_default(
            &home,
            path,
            None,
            Some(&other),
            false
        ));
        assert!(!installer_targets_default(&home, path, None, None, true));
    }
}

#[test]
fn configured_channels_disable_the_default_feed_including_windows_utf8_bom() {
    let home = unused_home();
    std::fs::create_dir(&home).unwrap();
    for name in ["config.toml", "managed_config.toml", "requirements.toml"] {
        let path = home.join(name);
        std::fs::write(&path, "\u{feff}[cli]\r\nchannel = 'alpha'\r\n").unwrap();
        assert!(!channel_unspecified(&home));
        std::fs::remove_file(path).unwrap();
    }
    assert!(channel_unspecified(&home));
    std::fs::remove_dir(home).unwrap();
}

#[test]
fn native_updater_refuses_the_active_windows_wsl_backend() {
    let mut settings = crate::store::AppSettings::default();
    assert!(ensure_native_cli_backend(&settings).is_ok());
    settings.cli_backend = "wsl".into();
    assert_eq!(ensure_native_cli_backend(&settings).is_err(), cfg!(windows));
}

#[tokio::test]
async fn direct_2_x_install_retries_exactly_once_and_returns_the_second_result() {
    let home = unused_home();
    for retry in [
        Ok("updated".to_string()),
        Err("download failed".to_string()),
        Err(MISSING_CHANNEL.to_string()),
    ] {
        let mut attempts = Vec::new();
        let result = with_update_channel(Some(UNIFIED_BANNER), None, false, home.clone(), |feed| {
            attempts.push(feed);
            std::future::ready(if feed.is_none() {
                Err(MISSING_CHANNEL.to_string())
            } else {
                retry.clone()
            })
        })
        .await;
        assert_eq!(attempts, [None, Some("unified")]);
        assert_eq!(result, retry);
    }
    assert!(!home.exists());
}

#[tokio::test]
async fn never_retries_channel_switches_env_pins_other_versions_or_unrelated_errors() {
    let v2 = Some(UNIFIED_BANNER);
    for (banner, channel, pinned, diagnostic) in [
        (v2, Some("stable"), false, MISSING_CHANNEL),
        (v2, Some("alpha"), false, MISSING_CHANNEL),
        (v2, Some("unified"), false, MISSING_CHANNEL),
        (v2, Some("legacy-stable"), false, MISSING_CHANNEL),
        (v2, None, true, MISSING_CHANNEL),
        (Some("grok 1.0.116 [unified]"), None, false, MISSING_CHANNEL),
        (Some("grok 3.0.0 [unified]"), None, false, MISSING_CHANNEL),
        (None, None, false, MISSING_CHANNEL),
        (v2, None, false, "unknown channel"),
        (v2, None, false, "timed out"),
    ] {
        let mut attempts = Vec::new();
        let result = with_update_channel(banner, channel, pinned, unused_home(), |feed| {
            attempts.push(feed);
            std::future::ready(Err(diagnostic.to_string()))
        })
        .await;
        assert_eq!(attempts, [None]);
        assert_eq!(result.unwrap_err(), diagnostic);
    }
}

#[tokio::test]
async fn update_preserves_a_configured_user_channel() {
    let home = unused_home();
    std::fs::create_dir(&home).unwrap();
    let config = home.join("config.toml");
    let contents = "[cli] # keep this\nchannel = 'enterprise'\n";
    std::fs::write(&config, contents).unwrap();
    let mut attempts = Vec::new();
    let result = with_update_channel(Some(UNIFIED_BANNER), None, false, home.clone(), |feed| {
        attempts.push(feed);
        std::future::ready(Err(MISSING_CHANNEL.to_string()))
    })
    .await;
    assert_eq!(attempts, [None]);
    assert_eq!(result.unwrap_err(), MISSING_CHANNEL);
    assert_eq!(std::fs::read_to_string(config).unwrap(), contents);
    std::fs::remove_dir_all(home).unwrap();
    assert!(config_selects_channel("cli.channel = 'alpha'"));
    assert!(config_selects_channel("cli = {channel = 'stable'}"));
    assert!(config_selects_channel("['cli']\n\"channel\" = 'stable'"));
    assert!(!config_selects_channel(
        "[cli]\n# channel = 'alpha'\n[other]\nchannel = 'x'"
    ));
}
