use super::*;
use crate::error::AgentErrorCode;
use crate::session_manager::ParkedAgent;
use serde_json::json;

fn ready(client: Arc<AcpClient>) -> SessionManager {
    let manager = SessionManager::new();
    let now = chrono::Utc::now();
    manager.parked.lock().insert(
        "chat".into(),
        ParkedAgent {
            process_id: "process".into(),
            app_session_id: "chat".into(),
            meta: serde_json::from_value(json!({
                "id":"chat", "title":"test", "createdAt":now, "updatedAt":now,
                "agentSessionId":"agent", "providerId":"official", "modelId":"m"
            }))
            .unwrap(),
            acp: client,
            last_activity: std::time::Instant::now(),
            model_id: Some("m".into()),
            effort: None,
            product_mode: None,
            project_path: None,
            policy: Default::default(),
            allow_cache: Default::default(),
            sandbox_profile: None,
            needs_history_bootstrap: false,
            backend: "grok_agent_stdio".into(),
            sent_prompt_this_visit: true,
        },
    );
    *manager.inner.lock() = manager.unpark_to_live("chat");
    manager
}

#[tokio::test]
async fn omitted_choice_resets_fast_even_after_stop_before_open() {
    for stopped in [false, true] {
        let (client, peer) = AcpClient::fast_test_peer(&[true, false]).await;
        let manager = ready(client);
        let sends = async {
            let choice = FastMode {
                model_id: "m".into(),
                enabled: true,
            };
            let mut fast = manager.reserve_fast_send(Some("chat"), choice).unwrap();
            fast.bind().unwrap();
            fast.apply().await.unwrap();
            if stopped {
                manager.cancel_fast_send("chat");
            }
            let result = manager
                .with_session_mut("chat", |s| fast.verify(s))
                .unwrap();
            if stopped {
                assert!(result.unwrap_err().starts_with("TURN_CANCELLED"));
            } else {
                result.unwrap();
            }
            drop(fast);

            let mut ordinary = manager.reserve_implicit_standard("chat").unwrap().unwrap();
            ordinary.bind().unwrap();
            assert!(!ordinary.standard_confirmed());
            ordinary.apply().await.unwrap();
            assert!(ordinary.standard_confirmed());
            manager
                .with_session_mut("chat", |s| ordinary.verify(s))
                .unwrap()
                .unwrap();
        };
        tokio::join!(sends, peer);
        assert!(manager.pending_fast_sends.lock().is_empty());
    }
}

#[tokio::test]
async fn omitted_choice_on_resume_needs_a_current_standard_receipt() {
    let (client, peer) = AcpClient::fast_test_peer(&[false, true]).await;
    let manager = ready(Arc::clone(&client));
    let send = async {
        let mut ordinary = manager.reserve_implicit_standard("chat").unwrap().unwrap();
        ordinary.bind().unwrap();
        assert!(!ordinary.standard_confirmed());
        ordinary.apply().await.unwrap();
        assert!(ordinary.standard_confirmed());

        // Simulate a different config change while the send reacquires focus.
        let changed = FastMode {
            model_id: "m".into(),
            enabled: true,
        };
        client.apply_fast_mode("agent", &changed).await.unwrap();
        let result = manager
            .with_session_mut("chat", |s| ordinary.verify(s))
            .unwrap();
        assert_eq!(result.unwrap_err(), CHANGED);
    };
    tokio::join!(send, peer);
    manager
        .with_session_mut("chat", |s| s.meta.provider_id = Some("relay".into()))
        .unwrap();
    assert!(manager.reserve_implicit_standard("chat").unwrap().is_none());
}

#[tokio::test]
async fn missing_route_after_rewind_still_requests_reconnect_1407() {
    let (client, _) = AcpClient::fast_test_peer(&[]).await;
    let manager = ready(client);
    manager
        .with_session_mut("chat", |s| s.meta.agent_session_id = None)
        .unwrap();
    for enabled in [true, false] {
        let choice = FastMode {
            model_id: "m".into(),
            enabled,
        };
        let mut send = manager.reserve_fast_send(Some("chat"), choice).unwrap();
        assert!(send
            .bind()
            .unwrap_err()
            .starts_with(AgentErrorCode::ConnectFailed.as_str()));
    }
    let mut send = manager.reserve_implicit_standard("chat").unwrap().unwrap();
    assert!(send
        .bind()
        .unwrap_err()
        .starts_with(AgentErrorCode::ConnectFailed.as_str()));
}
