use super::*;
fn fixture(id: &str) -> Section {
    parse_model_sections(&format!("[models]\ndefault = \"{id}\"\n[model.{id}]\nmodel = \"grok-4.5\"\nbase_url = \"https://relay.example/v1\"\napi_key = \"test-key\"\napi_backend = \"responses\"\napp_models = '[{{\"id\":\"grok-4.5\",\"name\":\"My alias\"}}]'\n")).remove(0)
}

#[test]
fn completion_limit_retry_requires_an_explicit_parameter_error() {
    let error = br#"{"error":{"code":"unsupported_parameter","param":"max_tokens","message":"Use max_completion_tokens instead"}}"#;
    assert!(requires_completion_token_parameter(
        reqwest::StatusCode::BAD_REQUEST,
        error
    ));
    let message_only = br#"{"error":{"message":"Unsupported parameter: 'max_tokens'. Use 'max_completion_tokens' instead."}}"#;
    assert!(requires_completion_token_parameter(
        reqwest::StatusCode::BAD_REQUEST,
        message_only
    ));
    for status in [
        reqwest::StatusCode::UNAUTHORIZED,
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        reqwest::StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        assert!(!requires_completion_token_parameter(status, error));
    }
    for body in [
        br#"{"error":{"code":"model_not_found","message":"Unknown model"}}"#.as_slice(),
        br#"{"error":{"code":"unsupported_parameter","param":"temperature"}}"#,
        br#"{"error":{"message":"Invalid max_tokens value"}}"#,
        b"not JSON",
    ] {
        assert!(!requires_completion_token_parameter(
            reqwest::StatusCode::BAD_REQUEST,
            body
        ));
    }
}

#[tokio::test]
async fn catalog_reader_rejects_oversized_chunked_response() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let chunk = vec![b'x'; MAX_RESPONSE_BYTES / 4];
        for _ in 0..5 {
            if socket
                .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                .await
                .is_err()
                || socket.write_all(&chunk).await.is_err()
                || socket.write_all(b"\r\n").await.is_err()
            {
                return;
            }
        }
        let _ = socket.write_all(b"0\r\n\r\n").await;
    });
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .get(format!("http://{address}/models"))
        .send()
        .await
        .unwrap();
    assert!(bounded_response_body(response).await.is_none());
    server.await.unwrap();
    let mut body = vec![0; MAX_RESPONSE_BYTES - 1];
    assert!(!append_bounded_body(&mut body, b"xx"));
    assert_eq!(body.len(), MAX_RESPONSE_BYTES - 1);
    assert!(append_bounded_body(&mut body, b"x"));
}

#[test]
fn fresh_native_catalog_with_no_eligible_models_is_completed_empty() {
    let mut section = fixture("native");
    section.fields.insert(
        APP_PROVIDER_MODE_KEY.into(),
        PROVIDER_MODE_GROK_BUILD_PROXY.into(),
    );
    let models = candidate_models(&section, &[]);
    let now = Instant::now();
    let catalog = CachedCatalog {
        fetched_at: now,
        models: Some(vec![RemoteModel {
            id: "grok-4.5".into(),
            supports_backend_search: Some(false),
            ..Default::default()
        }]),
    };
    let probes = HashMap::new();
    assert_eq!(
        verification_with_catalog(&section, &models, Some(&catalog), &probes, now),
        (Some(vec![]), Some(vec![]))
    );
    assert_eq!(
        verification_with_catalog(&section, &models, None, &probes, now),
        (None, None)
    );
    assert_eq!(
        verification_with_catalog(
            &section,
            &models,
            Some(&catalog),
            &probes,
            now + SUCCESS_TTL,
        ),
        (None, None)
    );
    let failed = CachedCatalog {
        fetched_at: now,
        models: None,
    };
    assert_eq!(
        verification_with_catalog(&section, &models, Some(&failed), &probes, now),
        (None, None)
    );
}
#[test]
fn json_reply_requires_real_text_without_errors() {
    assert!(valid_json_reply(
        "chat_completions",
        &serde_json::json!({"choices":[{"message":{"content":"OK"}}]})
    ));
    assert!(valid_json_reply(
        "messages",
        &serde_json::json!({"content":[{"type":"text","text":"OK"}]})
    ));
    assert!(valid_json_reply(
        "responses",
        &serde_json::json!({"status":"completed","output_text":"OK"})
    ));
    for v in [
        serde_json::json!({}),
        serde_json::json!({"error":"bad","choices":[{"message":{"content":"OK"}}]}),
        serde_json::json!({"choices":[{"message":{"content":" "}}]}),
    ] {
        assert!(!valid_json_reply("chat_completions", &v));
    }
    assert!(!valid_json_reply(
        "responses",
        &serde_json::json!({"status":"incomplete","output_text":"OK"})
    ));
}
#[test]
fn responses_stream_requires_terminal_and_text() {
    let mut p = ResponseStream::default();
    p.feed("data: {\"type\":\"response.output_text.delta\",\"delta\":\"OK\"}\r\n\r\n");
    assert_eq!(p.terminal, None);
    p.feed("data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n");
    assert_eq!(p.terminal, Some(true));
    for data in [
        "{\"type\":\"response.failed\"}",
        "{\"type\":\"response.incomplete\"}",
        "{\"type\":\"response.completed\",\"response\":{}}",
        "{\"type\":\"error\"}",
    ] {
        let mut p = ResponseStream::default();
        p.feed(&format!("data: {data}\n\n"));
        assert_eq!(p.terminal, Some(false));
    }
    let mut p = ResponseStream::default();
    p.feed("data: [DONE]\n\n");
    assert_eq!(p.terminal, None);
}
#[test]
fn cache_is_provider_and_route_bound() {
    let a = fixture("a");
    let b = fixture("b");
    let models = candidate_models(&a, &[]);
    let t = target_for(&a, &models[0]).unwrap();
    let now = Instant::now();
    let cache = HashMap::from([(
        t.cache_key,
        CachedProbe {
            checked_at: now,
            ok: true,
        },
    )]);
    assert_eq!(
        verification_from_cache(&a, &models, &cache, now).1,
        Some(vec!["grok-4.5".into()])
    );
    assert_eq!(
        verification_from_cache(&b, &models, &cache, now),
        (None, None)
    );
    let mut changed = a.clone();
    changed.fields.insert("api_key".into(), "new-key".into());
    assert_eq!(
        verification_from_cache(&changed, &models, &cache, now),
        (None, None)
    );
}
#[test]
fn failed_is_checked_not_verified_and_expires() {
    let a = fixture("a");
    let models = candidate_models(&a, &[]);
    let t = target_for(&a, &models[0]).unwrap();
    let now = Instant::now();
    let cache = HashMap::from([(
        t.cache_key,
        CachedProbe {
            checked_at: now,
            ok: false,
        },
    )]);
    assert_eq!(
        verification_from_cache(&a, &models, &cache, now),
        (Some(vec!["grok-4.5".into()]), Some(vec![]))
    );
    assert_eq!(
        verification_from_cache(&a, &models, &cache, now + Duration::from_secs(61)),
        (None, None)
    );
}
#[test]
fn discovery_preserves_aliases_defaults_and_mappings() {
    let a = fixture("a");
    let models = candidate_models(
        &a,
        &[
            RemoteModel {
                id: "grok-4.7".into(),
                ..Default::default()
            },
            RemoteModel {
                id: "grok-imagine".into(),
                ..Default::default()
            },
        ],
    );
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].name, "My alias");
    let text="[model.a]\nmodel = \"grok-4.5\"\nbase_url = \"https://relay.example/v1\"\napi_key = \"test-key\"\n";
    let snap = parse_model_sections(text).remove(0);
    let next = apply_candidates(text, &snap, &models).unwrap();
    let saved = parse_model_sections(&next).remove(0);
    assert_eq!(saved.fields["model"], "grok-4.5");
    assert!(next.contains("grok-4.7"));
    assert!(next.contains("grok-4.5"));
    assert!(apply_candidates(&text.replace("test-key", "changed"), &snap, &models).is_none());
}
#[test]
fn selects_one_provider_and_filters_media() {
    let text="[models]\ndefault = \"a\"\n[model.a]\nbase_url = \"https://a.example/v1\"\n[model.b]\nbase_url = \"https://b.example/v1\"\n";
    assert_eq!(selected_section(text, None).unwrap().id, "a");
    assert_eq!(selected_section(text, Some("b")).unwrap().id, "b");
    assert!(selected_section(text, Some("unknown")).is_none());
    assert!(is_chat_model("deepseek-vision"));
    for id in [
        "grok-imagine",
        "imagen-4",
        "text-embedding-3",
        "grok-video",
        "tts-1",
    ] {
        assert!(!is_chat_model(id));
    }
}

#[test]
fn native_proxy_requires_advertised_backend_search_and_has_own_cache_key() {
    let generic = fixture("a");
    let models = candidate_models(&generic, &[]);
    let mut native = generic.clone();
    native.fields.insert(
        APP_PROVIDER_MODE_KEY.into(),
        PROVIDER_MODE_GROK_BUILD_PROXY.into(),
    );
    assert_ne!(
        target_for(&generic, &models[0]).unwrap().cache_key,
        target_for(&native, &models[0]).unwrap().cache_key
    );
    let mut remote = vec![RemoteModel {
        id: "grok-4.5".into(),
        ..Default::default()
    }];
    assert!(!native_model_supported(&remote, "grok-4.5"));
    remote[0].supports_backend_search = Some(false);
    assert!(!native_model_supported(&remote, "grok-4.5"));
    remote[0].supports_backend_search = Some(true);
    assert!(native_model_supported(&remote, "grok-4.5"));
}

#[test]
fn probe_uses_provider_endpoint_credentials_protocol_and_model_id() {
    let mut section = fixture("a");
    section
        .fields
        .insert("base_url".into(), "https://other.example/v1".into());
    section.fields.insert("api_key".into(), "other-key".into());
    section
        .fields
        .insert("api_backend".into(), "messages".into());
    let model = ProviderModelEntry::named("upstream-alias", "Local name");
    let target = target_for(&section, &model).unwrap();
    assert_eq!(target.base_url, "https://other.example/v1");
    assert_eq!(target.api_key, "other-key");
    assert_eq!(target.backend, "messages");
    assert_eq!(target.request_model, "upstream-alias");
    assert_ne!(target.cache_key, parent_target(&section).unwrap().cache_key);
}
