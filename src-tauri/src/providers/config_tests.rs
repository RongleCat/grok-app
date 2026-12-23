//! Isolated agent-home startup and provider mutation regressions.
use super::*;
use std::sync::{mpsc, Barrier};
use std::time::Duration;

const FIXTURE: &str = r#"[models]
default = "localtest"
allowed_models = ["localtest"]
[model.localtest]
model = "local-test"
base_url = "http://127.0.0.1:12345/v1"
name = "本机测试"
api_backend = "chat_completions"
api_key = "test-only"
[compat.claude]
hooks = false
"#;

fn with_config(f: impl FnOnce(&Path)) {
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = std::env::temp_dir().join(format!("grok-providers-{}", uuid::Uuid::new_v4()));
    let prev = std::env::var_os("GROK_APP_HOME");
    std::env::set_var("GROK_APP_HOME", &home);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fs::create_dir_all(agent_home_dir()).unwrap();
        f(&agent_config_toml());
    }));
    match prev {
        Some(value) => std::env::set_var("GROK_APP_HOME", value),
        None => std::env::remove_var("GROK_APP_HOME"),
    }
    let _ = fs::remove_dir_all(&home);
    if let Err(err) = outcome {
        std::panic::resume_unwind(err);
    }
}

fn secondary() -> UpsertProviderInput {
    serde_json::from_value(serde_json::json!({
        "id": "other", "model": "other-model", "createOnly": true,
        "baseUrl": "http://127.0.0.1:12345/v1", "apiKey": "test-only"
    }))
    .unwrap()
}

#[test]
fn startup_migrations_route_reads_and_user_edits_wait_for_a_complete_config() {
    with_config(|path| {
        fs::write(path, FIXTURE).unwrap();
        let jobs: [fn() -> bool; 5] = [
            || ensure_models_retry_cap().is_ok(),
            || {
                list_custom_providers()
                    .is_ok_and(|list| list.active_provider_id.as_deref() == Some("localtest"))
            },
            || session_set_model_id_for("localtest", "local-test") == "localtest__local-test",
            || resolve_stored_base(Some("localtest")) == "http://127.0.0.1:12345/v1",
            || upsert_custom_provider(secondary()).is_ok(),
        ];
        let ready = Barrier::new(jobs.len() + 1);
        let (done, results) = mpsc::channel();
        std::thread::scope(|scope| {
            // Pause a preference writer exactly between truncate and write.
            let blocked = with_config_write_lock(|| {
                fs::write(path, []).unwrap();
                for job in jobs {
                    let (done, ready) = (done.clone(), &ready);
                    scope.spawn(move || {
                        ready.wait();
                        done.send(job()).unwrap();
                    });
                }
                ready.wait();
                let first = results.recv_timeout(Duration::from_millis(150));
                fs::write(path, format!("{FIXTURE}\n[ui]\nyolo = false\n")).unwrap();
                matches!(first, Err(mpsc::RecvTimeoutError::Timeout))
            });
            assert!(blocked, "a provider operation saw the truncated file");
            for _ in jobs {
                assert!(results.recv_timeout(Duration::from_secs(10)).unwrap());
            }
        });
        let saved = fs::read_to_string(path).unwrap();
        assert_eq!(get_models_default(&saved).as_deref(), Some("localtest"));
        assert_eq!(
            read_models_u32_field(&saved, "max_retries"),
            Some(PROVIDER_MAX_RETRIES)
        );
        assert!(saved.contains("[model.localtest]") && saved.contains("[model.other]"));
        assert!(saved.contains("yolo = false") && saved.contains("hooks = false"));
        assert!(saved.contains("[model.localtest__local-test]"));
        assert!(saved.contains("[model.other__other-model]"));
        assert_eq!(sync_generic_model_sections_in_text(&saved), saved);
    });
}

#[test]
fn read_errors_never_replace_providers_with_retry_defaults_or_new_edits() {
    with_config(|path| {
        let mut bytes = FIXTURE.as_bytes().to_vec();
        bytes.push(0xff);
        fs::write(path, &bytes).unwrap();
        assert!(ensure_models_retry_cap().is_err());
        assert!(list_custom_providers().is_err());
        assert!(ensure_custom_ids_in_allowed_models().is_err());
        assert!(repair_custom_base_urls().is_err());
        assert!(upsert_custom_provider(secondary()).is_err());
        assert!(set_default_model_id("localtest").is_err());
        assert!(remove_custom_provider("localtest").is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
    });
}

#[test]
fn read_only_handwritten_channel_still_resolves_without_creating_aliases() {
    with_config(|path| {
        fs::write(path, FIXTURE).unwrap();
        let original = fs::metadata(path).unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        fs::set_permissions(path, readonly).unwrap();
        let list = list_custom_providers();
        let model = session_set_model_id_for("localtest", "local-test");
        fs::set_permissions(path, original).unwrap();
        assert_eq!(
            list.unwrap().active_provider_id.as_deref(),
            Some("localtest")
        );
        assert_eq!(model, "localtest");
        assert_eq!(fs::read_to_string(path).unwrap(), FIXTURE);
    });
}

#[test]
fn stream_proxy_edits_use_only_the_prepared_port() {
    with_config(|path| {
        fs::write(path, FIXTURE).unwrap();
        let mut input = secondary();
        assert_eq!(prepare_sanitize_port(&input, false).unwrap(), None);
        input.base_url = "http://127.0.0.1:12345/zen/go".into();
        assert_eq!(prepare_sanitize_port(&input, true).unwrap(), None);
        let mut text = FIXTURE.to_string();
        assert!(upsert_in_text(&mut text, input.clone(), None).is_err());
        assert_eq!(text, FIXTURE);
        upsert_in_text(&mut text, input.clone(), Some(43210)).unwrap();
        assert!(text.contains("http://127.0.0.1:43210/r/other/v1"));
        input.provider_mode = Some(PROVIDER_MODE_GROK_BUILD_PROXY.into());
        assert_eq!(prepare_sanitize_port(&input, false).unwrap(), None);
        let mut text = FIXTURE.to_string();
        upsert_in_text(&mut text, input.clone(), None).unwrap();
        fs::write(path, text).unwrap();
        input.provider_mode = None;
        input.create_only = Some(false);
        assert_eq!(prepare_sanitize_port(&input, false).unwrap(), None);
    });
}
