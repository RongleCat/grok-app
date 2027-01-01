use super::*;

#[test]
fn reset_keeps_secrets_when_requested() {
    let _g = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!(
        "grok-app-reset-test-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("sessions")).unwrap();
    fs::write(tmp.join("sessions_index.json"), "[]").unwrap();
    fs::write(tmp.join("secrets.json"), r#"{"officialApiKey":"sk-test"}"#).unwrap();
    fs::write(tmp.join("settings.json"), "{}").unwrap();

    std::env::set_var("GROK_APP_HOME", &tmp);
    let result = reset_app_data(true).expect("reset");
    assert!(result["ok"].as_bool().unwrap());
    assert!(tmp.join("secrets.json").is_file());
    assert!(!tmp.join("sessions_index.json").is_file());
    assert!(tmp.join("sessions").is_dir()); // recreated empty
    std::env::remove_var("GROK_APP_HOME");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn reset_removes_skin_dirs_keeps_wallpaper_library() {
    let _g = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!(
        "grok-app-reset-skin-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("skin-presets").join("abc")).unwrap();
    fs::create_dir_all(tmp.join("skin-catalog-cache").join("official")).unwrap();
    fs::create_dir_all(tmp.join("wallpapers").join("library")).unwrap();
    fs::write(
        tmp.join("wallpapers").join("library").join("keep.jpg"),
        b"x",
    )
    .unwrap();
    std::env::set_var("GROK_APP_HOME", &tmp);
    let result = reset_app_data(true).expect("reset");
    assert!(result["ok"].as_bool().unwrap());
    assert!(!tmp.join("skin-presets").join("abc").exists());
    assert!(!tmp.join("skin-catalog-cache").join("official").exists());
    assert!(tmp
        .join("wallpapers")
        .join("library")
        .join("keep.jpg")
        .is_file());
    std::env::remove_var("GROK_APP_HOME");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn support_bundle_creates_zip_without_secrets() {
    let _g = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!("grok-app-bundle-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("logs")).unwrap();
    fs::write(
        tmp.join("logs").join("app.log"),
        "hello sk-thisisalongfaketoken123456 and ok",
    )
    .unwrap();
    fs::write(tmp.join("settings.json"), r#"{"locale":"en"}"#).unwrap();
    fs::write(
        tmp.join("secrets.json"),
        r#"{"officialApiKey":"sk-secret"}"#,
    )
    .unwrap();

    std::env::set_var("GROK_APP_HOME", &tmp);
    let zip_path = write_support_bundle(r#"{"summary":{"ok":1}}"#, None).expect("bundle");
    assert!(zip_path.is_file());
    let bytes = fs::read(&zip_path).unwrap();
    // secrets.json must not appear as a zip entry name / content
    let as_str = String::from_utf8_lossy(&bytes);
    assert!(!as_str.contains("secrets.json"));
    assert!(!as_str.contains("sk-secret"));
    assert!(!as_str.contains("stall-timeline.json"));

    // meta.json always present with appVersion + cli probe object (honest empty ok).
    let file = fs::File::open(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).expect("open zip");
    let mut meta_entry = archive.by_name("meta.json").expect("meta.json entry");
    let mut meta_body = String::new();
    meta_entry
        .read_to_string(&mut meta_body)
        .expect("read meta");
    assert!(
        meta_body.contains("appVersion"),
        "meta must include appVersion"
    );
    assert!(
        meta_body.contains("\"cli\""),
        "meta must include cli probe object: {meta_body}"
    );
    assert!(!meta_body.contains("sk-secret"));

    let _ = fs::remove_file(&zip_path);
    std::env::remove_var("GROK_APP_HOME");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn redact_text_scrubs_api_keys_from_doctor_payload() {
    // Prove support-bundle redaction path for doctor JSON (no secrets leak).
    let raw = r#"{"msg":"token sk-doctor-secret-value-long","ok":true}"#;
    let scrubbed = store::redact_text(raw);
    assert!(
        !scrubbed.contains("sk-doctor-secret-value-long"),
        "api key must be redacted: {scrubbed}"
    );
    assert!(scrubbed.contains("[REDACTED]") || !scrubbed.contains("sk-doctor"));
}

#[test]
fn support_bundle_includes_redacted_stall_timeline() {
    let _g = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!("grok-app-bundle-stall-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    fs::write(tmp.join("settings.json"), r#"{"locale":"en"}"#).unwrap();
    // Present so redact_text can scrub known key material if it leaks into the snapshot.
    fs::write(
        tmp.join("secrets.json"),
        r#"{"officialApiKey":"sk-stall-secret-key-value"}"#,
    )
    .unwrap();

    std::env::set_var("GROK_APP_HOME", &tmp);
    let timeline = r#"{
  "kind": "stall_timeline",
  "source": "reliability_center",
  "count": 1,
  "signals": [{
"id": "evt:hard_end:s1:1",
"sessionId": "s1",
"title": "Long run",
"kind": "hard_end",
"stallSeconds": 90,
"tier": "hard",
"reason": "stall sk-stall-secret-key-value",
"at": 1
  }]
}"#;
    let zip_path = write_support_bundle(r#"{"summary":{"ok":1}}"#, Some(timeline)).expect("bundle");
    assert!(zip_path.is_file());
    let bytes = fs::read(&zip_path).unwrap();
    let as_str = String::from_utf8_lossy(&bytes);
    // Entry name lives in the central directory (uncompressed).
    assert!(as_str.contains("stall-timeline.json"));
    assert!(!as_str.contains("secrets.json"));

    // Deflated payload: open the archive and read the entry.
    let file = fs::File::open(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).expect("open zip");
    let mut entry = archive
        .by_name("stall-timeline.json")
        .expect("stall-timeline entry");
    let mut body = String::new();
    entry.read_to_string(&mut body).expect("read timeline");
    assert!(body.contains("stall_timeline") || body.contains("hard_end"));
    assert!(body.contains("Long run"));
    assert!(
        !body.contains("sk-stall-secret-key-value"),
        "secret must be redacted from stall timeline: {body}"
    );
    assert!(body.contains("[REDACTED]") || !body.contains("sk-stall"));

    let _ = fs::remove_file(&zip_path);
    std::env::remove_var("GROK_APP_HOME");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn session_bundle_includes_messages_without_secrets() {
    let _g = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!(
        "grok-app-session-bundle-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("sessions")).unwrap();
    fs::create_dir_all(tmp.join("logs")).unwrap();
    fs::write(
        tmp.join("settings.json"),
        r#"{"locale":"en","sessionDataMode":"independent"}"#,
    )
    .unwrap();
    fs::write(
        tmp.join("secrets.json"),
        r#"{"officialApiKey":"sk-session-secret-value"}"#,
    )
    .unwrap();
    fs::write(
        tmp.join("logs").join("app.log"),
        "log sk-session-secret-value end",
    )
    .unwrap();

    std::env::set_var("GROK_APP_HOME", &tmp);
    let session =
        store::create_session(None, Some("Export test".into()), false).expect("create session");
    store::append_message(
        &session.id,
        store::ChatMessageStored {
            id: "m1".into(),
            role: "user".into(),
            content: "hello with sk-session-secret-value".into(),
            thought: None,
            created_at: chrono::Utc::now(),
            is_error: false,
            attachments: None,
            marker: None,
        },
    )
    .expect("append");

    crate::turn_lease::begin_active(&session.id, Some("agent-1"), Some("turn-1"));
    fs::write(
        tmp.join("logs").join("host_runtime.json"),
        r#"{"schema":1,"pid":1,"startedAt":"t","heartbeatAt":"t","shutdown":false,"appVersion":"0","os":"test"}"#,
    )
    .unwrap();
    fs::write(tmp.join("logs").join("last_crash.txt"), "code=0xC0000005\n").unwrap();

    let zip_path = write_session_bundle(
        &session.id,
        Some(serde_json::json!({ "slot": "live", "state": "Ready" })),
    )
    .expect("session bundle");
    assert!(zip_path.is_file());
    let bytes = fs::read(&zip_path).unwrap();
    let as_str = String::from_utf8_lossy(&bytes);
    assert!(!as_str.contains("sk-session-secret-value"));
    assert!(!as_str.contains("secrets.json"));
    // Zip central directory should list expected entries
    assert!(as_str.contains("host/messages.json") || as_str.contains("messages.json"));
    assert!(as_str.contains("README.txt") || as_str.contains("meta.json"));
    assert!(
        as_str.contains("host/turn_lease.json"),
        "bundle must include turn lease"
    );
    assert!(
        as_str.contains("host_runtime.json") || as_str.contains("last_crash.txt"),
        "bundle must include host forensic logs"
    );
    let _ = fs::remove_file(&zip_path);
    std::env::remove_var("GROK_APP_HOME");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn support_log_tail_can_start_inside_a_multibyte_character() {
    let path = std::env::temp_dir().join(format!("grok-app-tail-{}.log", uuid::Uuid::new_v4()));
    let text = "旧的记录\n最近一条\n";
    fs::write(&path, text).unwrap();
    let tail = read_capped_text(&path, text.len() as u64 - 1);
    fs::remove_file(path).unwrap();
    let tail = tail.unwrap();
    assert!(tail.ends_with("最近一条\n"));
    assert!(!tail.contains('�'));
}

#[test]
fn support_zip_keeps_valid_json_and_redacts_the_decoded_payload() {
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("grok-app-bundle-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("logs")).unwrap();
    fs::write(
        root.join("settings.json"),
        r#"{"sessionDataMode":"independent","proxyUrl":"http://user:samplePW@proxy.test"}"#,
    )
    .unwrap();
    fs::write(
        root.join("logs/app.log"),
        "标记\nAuthorization: Bearer sampleBearer.token.123\n记录  完毕\n",
    )
    .unwrap();
    let previous = std::env::var_os("GROK_APP_HOME");
    std::env::set_var("GROK_APP_HOME", &root);
    let written = write_support_bundle(
        r#"{"checks":[{"apiKey":"sampleKey","message":"two  spaces","nested":"sk-proj-sample-000111222333444555"}]}"#,
        None,
    );
    match previous {
        Some(value) => std::env::set_var("GROK_APP_HOME", value),
        None => std::env::remove_var("GROK_APP_HOME"),
    }
    fs::remove_dir_all(root).unwrap();
    let path = written.unwrap();
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let mut ar = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    for index in 0..ar.len() {
        let mut entry = ar.by_index(index).unwrap();
        let mut raw = String::new();
        entry.read_to_string(&mut raw).unwrap();
        for private in [
            "sampleKey",
            "samplePW",
            "sampleBearer",
            "000111222333444555",
        ] {
            assert!(!raw.contains(private), "credential in {}", entry.name());
        }
        if entry.name().ends_with(".json") {
            let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if entry.name() == "doctor.json" {
                assert_eq!(data["checks"][0]["message"], "two  spaces");
            }
        }
        if entry.name() == "logs/app.log" {
            assert!(raw.starts_with("标记\n"));
            assert!(raw.ends_with("记录  完毕\n"));
        }
    }
}

#[test]
fn oversized_unicode_timeline_keeps_whole_signals_and_cleans_tempfiles() {
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut bundle = Bundle::with_redactor(Redactor::default()).unwrap();
    let other = Bundle::with_redactor(Redactor::default())
        .unwrap()
        .finish()
        .unwrap();
    let abandoned = other.to_path_buf();
    let row = serde_json::json!({"kind":"timeout","title":"超时".repeat(4000)});
    let mut input = serde_json::json!({"kind":"stall_timeline","signals":vec![row;18]}).to_string();
    while input.is_char_boundary(MAX_STALL_TIMELINE_BYTES) {
        input.insert(0, ' ');
    }
    bundle.timeline(&input).unwrap();
    let path = bundle.finish().unwrap();
    let saved = path.to_path_buf();
    assert_ne!(abandoned, saved);
    drop(other);
    assert!(!abandoned.exists());
    {
        let mut ar = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
        let entry = ar.by_name("stall-timeline.json").unwrap();
        assert!(entry.size() as usize <= MAX_STALL_TIMELINE_BYTES);
        let result: serde_json::Value = serde_json::from_reader(entry).unwrap();
        assert_eq!(result["truncated"], true);
        let kept = result["signals"].as_array().unwrap().len();
        assert!((1..18).contains(&kept));
        assert_eq!(result["count"], kept);
    }
    drop(path);
    assert!(!saved.exists());
}

#[test]
fn agent_trail_skips_links_and_masks_complete_jsonl_records() {
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("trail");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("token.txt"), "private").unwrap();
    fs::write(
        dir.join("events.jsonl"),
        "{\"n\":1,\"access_token\":\"private\"}\n{\"n\":2}\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path(), dir.join("linked")).unwrap();
        std::os::unix::fs::symlink(dir.join("token.txt"), dir.join("other.log")).unwrap();
        fs::write(dir.join("..\\outside.txt"), "private").unwrap();
    }
    let mut bundle = Bundle::with_redactor(Redactor::default()).unwrap();
    append_agent_session_files(&mut bundle, &dir).unwrap();
    let path = bundle.finish().unwrap();
    let mut ar = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
    assert_eq!(ar.len(), 1);
    let mut raw = String::new();
    ar.by_name("agent/events.jsonl")
        .unwrap()
        .read_to_string(&mut raw)
        .unwrap();
    assert!(!raw.contains("private"));
    let rows: Vec<serde_json::Value> = raw
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows[0]["n"], 1);
    assert_eq!(rows[1]["n"], 2);
}

#[test]
fn only_current_turn_tool_outcomes_enter_the_content_free_summary() {
    let entry = |role: &str, body: &str| store::ChatMessageStored {
        id: "private_id".into(),
        role: role.into(),
        content: body.into(),
        created_at: chrono::Utc::now(),
        thought: None,
        is_error: false,
        attachments: None,
        marker: (role == "tool").then(|| "tool_step".to_string()),
    };
    let messages = [
        entry("user", "old private prompt"),
        entry("tool", "tool_step|completed|Write|private.txt"),
        entry("user", "private prompt"),
        entry("assistant", "tool_step|completed|Write|private.txt"),
        entry("tool", "tool_step|completed|Read|private/edit.ts"),
        entry("tool", "tool_step|rejected|Write|private.txt"),
        entry("tool", "tool_step|failed|Edit|private.txt"),
        entry("tool", "tool_step|canceled|apply_patch|private.txt"),
        entry("tool", "tool_step|pending|Write|private.txt"),
        entry("tool", "tool_step|private|private|private.txt"),
    ];
    let summary = tool_summary::last_turn(&messages, "private");
    assert!(!summary.to_string().contains("private"));
    assert_eq!(summary["recordedToolSteps"], 6);
    assert_eq!(
        summary["recordedEditSteps"],
        serde_json::json!({
            "completed":0,"denied":1,"failed":1,"cancelled":1,"unconfirmed":1
        })
    );
}

#[test]
fn corrupt_journal_snapshot_preserves_the_original_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("messages.json");
    assert_eq!(journal_snapshot(&path).1, "missing");
    fs::write(&path, b"\xff[unfinished").unwrap();
    assert_eq!(journal_snapshot(&path).1, "invalid");
    assert_eq!(fs::read(&path).unwrap(), b"\xff[unfinished");
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn session_trail_stays_below_the_selected_home() {
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("GROK_APP_HOME");
    std::env::set_var("GROK_APP_HOME", temp.path());
    let root = paths::resolve_agent_grok_home("independent").join("sessions");
    let good = root.join("working").join("valid-id");
    fs::create_dir_all(&good).unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir_all(outside.join("private-id")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
    let lookup = |id: &str| agent_trail_dir(id, None, "independent");
    let valid = lookup("valid-id");
    let invalid = [
        "private-id",
        "..",
        r"..\outside",
        "../outside",
        outside.to_str().unwrap(),
    ]
    .iter()
    .any(|id| lookup(id).is_some());
    match previous {
        Some(value) => std::env::set_var("GROK_APP_HOME", value),
        None => std::env::remove_var("GROK_APP_HOME"),
    }
    assert_eq!(valid, Some(good.canonicalize().unwrap()));
    assert!(!invalid);
}
