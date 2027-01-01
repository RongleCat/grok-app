//! Rewind must only retire the exact CLI binding that diverged.

use super::*;
use crate::cli_sessions::rewind_fence::{RewindFence, RewindJournal, REWIND_CONFLICT};

#[test]
fn rewind_reset_detaches_only_its_live_or_parked_binding() {
    use crate::acp_client::AcpClient;
    let _lock = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!("grok-rewind-agent-{}", uuid::Uuid::new_v4()));
    let previous = std::env::var_os("GROK_APP_HOME");
    std::env::set_var("GROK_APP_HOME", &tmp);
    crate::paths::ensure_app_dirs().unwrap();
    let mgr = SessionManager::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let row = ChatMessageStored {
        id: "user".into(),
        role: "user".into(),
        content: "keep".into(),
        thought: None,
        created_at: chrono::Utc::now(),
        is_error: false,
        attachments: None,
        marker: None,
    };
    for parked in [false, true] {
        let mut meta = store::create_session(None, None, false).unwrap();
        let sid = meta.id.clone();
        meta.agent_session_id = Some("old-cli-id".into());
        store::update_session_meta(&meta).unwrap();
        store::replace_messages(&sid, &[row.clone(), row.clone()]).unwrap();
        let mut target = bare_live_session(&sid, "p-target");
        target.backend = "grok_agent_stdio".into();
        target.meta = meta;
        target.acp = Some(AcpClient::test_stub(true));
        let mut peer = bare_live_session("peer", "p-peer");
        peer.acp = Some(AcpClient::test_stub(true));
        let kept = if parked {
            mgr.parked
                .lock()
                .insert(sid.clone(), parked_for(&target, true));
            *mgr.inner.lock() = Some(peer);
            std::slice::from_ref(&row)
        } else {
            *mgr.inner.lock() = Some(target);
            mgr.parked
                .lock()
                .insert("peer".into(), parked_for(&peer, true));
            &[][..]
        };
        let journal = RewindJournal::read(&sid).unwrap();
        runtime
            .block_on(mgr.commit_rewind(&journal, RewindFence::default(), kept.len(), true, None))
            .unwrap();
        let stored = store::load_sessions_index()
            .into_iter()
            .find(|s| s.id == sid)
            .unwrap();
        assert!(stored.agent_session_id.is_none());
        assert_eq!(store::load_messages(&sid).len(), kept.len());
        assert!(!mgr.parked.lock().contains_key(&sid));
        if parked {
            assert!(mgr.is_live_session("peer"));
            assert!(mgr
                .inner
                .lock()
                .as_ref()
                .unwrap()
                .acp
                .as_ref()
                .unwrap()
                .is_alive());
        } else {
            let snap = mgr.snapshot();
            assert_eq!(snap.state, SessionState::Disconnected);
            assert!(snap.last_error.is_none());
            assert!(snap.agent_session_id.is_none());
            assert!(mgr.inner.lock().as_ref().unwrap().acp.is_none());
            assert!(mgr.parked.lock().remove("peer").unwrap().acp.is_alive());
        }
    }
    if let Some(home) = previous {
        std::env::set_var("GROK_APP_HOME", home);
    } else {
        std::env::remove_var("GROK_APP_HOME");
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn rewind_conflict_preserves_new_rows_and_retires_only_the_rewound_agent() {
    let _lock = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("GROK_APP_HOME");
    std::env::set_var("GROK_APP_HOME", tmp.path());
    crate::paths::ensure_app_dirs().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for (local, parked, current) in [
        (true, false, "original"),
        (false, false, "original"),
        (false, true, "original"),
        (false, false, "replacement"),
    ] {
        let mgr = SessionManager::new();
        let mut meta = store::create_session(None, None, false).unwrap();
        let id = meta.id.clone();
        let prompt = ChatMessageStored {
            id: "first".into(),
            role: "user".into(),
            content: "first".into(),
            thought: None,
            created_at: chrono::Utc::now(),
            is_error: false,
            attachments: None,
            marker: None,
        };
        store::append_message(&id, prompt.clone()).unwrap();
        let snapshot = RewindJournal::read(&id).unwrap();
        let second = ChatMessageStored {
            id: "updated".into(),
            ..prompt
        };
        store::append_message(&id, second).unwrap();
        meta.agent_session_id = Some(current.into());
        store::update_session_meta(&meta).unwrap();
        let mut target = bare_live_session(&id, "process");
        target.meta = meta;
        target.acp = Some(crate::acp_client::AcpClient::test_stub(true));
        if parked {
            mgr.parked
                .lock()
                .insert(id.clone(), parked_for(&target, true));
        } else {
            *mgr.inner.lock() = Some(target);
        }
        let result = runtime.block_on(mgr.commit_rewind(
            &snapshot,
            RewindFence::default(),
            0,
            local,
            (!local).then_some("original"),
        ));
        assert_eq!(result, Err(REWIND_CONFLICT.into()));
        assert_eq!(store::load_messages(&id)[1].id, "updated");
        let kept = local || current != "original";
        let stored = store::load_sessions_index()
            .into_iter()
            .find(|s| s.id == id)
            .unwrap();
        assert_eq!(stored.agent_session_id.as_deref(), kept.then_some(current));
        if parked {
            assert!(!mgr.parked.lock().contains_key(&id));
        } else {
            assert_eq!(mgr.inner.lock().as_ref().unwrap().acp.is_some(), kept);
        }
    }
    match previous {
        Some(home) => std::env::set_var("GROK_APP_HOME", home),
        None => std::env::remove_var("GROK_APP_HOME"),
    }
}
