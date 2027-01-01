#[test]
fn detached_child_permission_follows_its_parent_and_never_overwrites_a_pending_card() {
    use super::permission_dispatch::PermissionDispatch::*;
    use crate::acp_client::{decode_permission_request, parse_subagent_update, AcpClient};
    use serde_json::json;
    let mgr = SessionManager::new();
    let source = AcpClient::test_stub(true);
    let mut parent = bare_live_session("parent", "process");
    parent.sent_prompt_this_visit = true;
    parent.meta.agent_session_id = Some("wire".into());
    parent.acp = Some(Arc::clone(&source));
    parent.policy = PermissionPolicy::AlwaysApprove;
    *mgr.inner.lock() = Some(parent);
    let gate = |id| {
        decode_permission_request(
            id,
            &json!({
                "sessionId": "child", "toolCall": {"toolCallId":"read", "name":"Read"}
            }),
        )
    };
    let deliver = |id| mgr.prepare_permission(&source, "process", Some("wire"), &gate(id));
    // No current turn, no known child: never auto-allow even under bypass.
    assert!(matches!(deliver(1), Cancel));
    let note = |kind| {
        let Some(AcpEvent::Subagent(sub)) =
            parse_subagent_update(kind, &json!({"subagent_id":"child"}))
        else {
            panic!("subagent frame")
        };
        source.note_subagent("wire", &sub);
    };
    note("subagent_spawned");
    assert!(matches!(deliver(2), Automatic { allow: true, .. }));
    mgr.inner.lock().as_mut().unwrap().policy = PermissionPolicy::Deny;
    assert!(matches!(deliver(3), Automatic { allow: false, .. }));
    mgr.inner.lock().as_mut().unwrap().policy = PermissionPolicy::Ask;
    mgr.try_park_live().unwrap();
    *mgr.inner.lock() = Some(bare_live_session("other", "other-process"));
    assert!(matches!(
        mgr.prepare_permission(&source, "other-process", Some("wire"), &gate(4)),
        Cancel
    ));
    assert!(matches!(
        mgr.prepare_permission(
            &AcpClient::test_stub(true),
            "process",
            Some("wire"),
            &gate(4)
        ),
        Cancel
    ));
    assert!(mgr.parked.lock().contains_key("parent"));
    let Ask(card) = deliver(4) else {
        panic!("expected parked child approval")
    };
    assert_eq!(card.session_id, "parent");
    assert_eq!(card.rpc_id, 4);
    assert!(mgr.is_live_session("other"));
    assert!(matches!(deliver(4), AlreadyPending));
    assert!(matches!(deliver(5), Cancel));
    mgr.promote_background_ready_to_parked("parent");
    let pending = mgr.pending_permission(Some("parent".into())).unwrap();
    assert_eq!(pending.rpc_id, 4);
    assert!(mgr.pending_permission(Some("other".into())).is_none());
    note("subagent_finished");
    let finish = |child| {
        mgr.take_finished_child_permission(
            "process",
            "wire",
            child,
            &mut Vec::new(),
            &mut Vec::new(),
        )
    };
    assert!(finish("sibling").is_none());
    mgr.with_session_mut("parent", |s| {
        assert_eq!(s.fsm.state(), SessionState::AwaitingPermission);
        assert!(!s.prompt_in_flight);
        assert!(s.active_turn_id.is_none());
    })
    .unwrap();
    let (closed, reply_to) = finish("child").expect("matching card");
    assert_eq!(closed.rpc_id, 4);
    assert!(Arc::ptr_eq(&source, &reply_to.unwrap()));
    assert!(finish("child").is_none());
    assert!(mgr.pending_permission(Some("parent".into())).is_none());
    mgr.with_session_mut("parent", |s| {
        assert_eq!(s.fsm.state(), SessionState::Ready);
    })
    .unwrap();
    mgr.promote_background_ready_to_parked("parent");
    assert!(mgr.parked.lock().contains_key("parent"));
    note("subagent_spawned");
    let Some(AcpEvent::Subagent(sibling)) =
        parse_subagent_update("subagent_spawned", &json!({"subagent_id":"sibling"}))
    else {
        panic!("sibling frame")
    };
    source.note_subagent("wire", &sibling);
    assert!(matches!(deliver(6), Cancel));
    assert!(mgr.parked.lock().contains_key("parent"));
}

#[test]
fn unstamped_permission_never_guesses_between_live_and_background_tenants() {
    use super::permission_dispatch::PermissionDispatch::*;
    use crate::acp_client::{decode_permission_request, AcpClient};
    let mgr = SessionManager::new();
    let source = AcpClient::test_stub(true);
    let tenant = |id: &str| {
        let mut s = bare_live_session(id, "shared");
        s.acp = Some(Arc::clone(&source));
        s.meta.agent_session_id = Some(id.into());
        s.policy = PermissionPolicy::AlwaysApprove;
        s.fsm.begin_stream().unwrap();
        s.prompt_in_flight = true;
        s
    };
    *mgr.inner.lock() = Some(tenant("live"));
    mgr.background.lock().insert("bg".into(), tenant("bg"));
    let gate = decode_permission_request(0, &serde_json::json!({}));
    assert!(matches!(
        mgr.prepare_permission(&source, "shared", None, &gate),
        Cancel
    ));
    assert!(matches!(
        mgr.prepare_permission(&source, "shared", Some("bg"), &gate),
        Automatic { allow: true, .. }
    ));
}

#[test]
fn session_grant_survives_warm_handoffs_but_never_moves_to_a_new_binding() {
    use crate::acp_client::AcpClient;
    let mgr = SessionManager::new();
    let mut parent = bare_live_session("parent", "process");
    parent.acp = Some(AcpClient::test_stub(true));
    parent.sent_prompt_this_visit = true;
    parent.allow_cache.allow("Read:local".into());
    *mgr.inner.lock() = Some(parent);
    mgr.try_park_live().unwrap();
    assert!(mgr.requeue_parked_as_background("parent"));
    mgr.promote_background_ready_to_parked("parent");
    assert!(mgr.requeue_parked_as_background("parent"));
    assert!(mgr.promote_background_to_live("parent"));
    assert_eq!(
        mgr.with_permission_session_mut("parent", |s| s.allow_cache.is_allowed("Read:local")),
        Some(true)
    );
    let mut other = bare_live_session("other", "process");
    other.acp = mgr.inner.lock().as_ref().unwrap().acp.clone();
    assert!(!other.allow_cache.is_allowed("Read:local"));
    *mgr.inner.lock() = Some(bare_live_session("parent", "new-process"));
    assert_eq!(
        mgr.with_permission_session_mut("parent", |s| s.allow_cache.is_allowed("Read:local")),
        Some(false)
    );
}

#[test]
fn parent_enveloped_permission_keeps_the_actual_requester() {
    use super::permission_dispatch::PermissionDispatch::*;
    use crate::acp_client::{decode_permission_request, parse_subagent_update, AcpClient};
    use serde_json::json;
    let mgr = SessionManager::new();
    let source = AcpClient::test_stub(true);
    let mut parent = bare_live_session("chat", "process");
    parent.acp = Some(Arc::clone(&source));
    parent.meta.agent_session_id = Some("parent".into());
    parent.sent_prompt_this_visit = true;
    parent.policy = PermissionPolicy::Ask;
    *mgr.inner.lock() = Some(parent);
    let Some(AcpEvent::Subagent(spawned)) = parse_subagent_update(
        "subagent_spawned",
        &json!({"subagent_id":"child", "child_session_id":"child"}),
    ) else {
        panic!("spawn frame")
    };
    source.note_subagent("parent", &spawned);
    let request = |id, requester| {
        let gate = decode_permission_request(
            id,
            &json!({
                "sessionId":"parent",
                "toolCall": {
                    "toolCallId":"workerwrite3", "kind":"edit",
                    "_meta":{"x.ai/tool":{"name":"write"}, "x.ai/requestingSessionId":requester}
                }
            }),
        );
        mgr.prepare_permission(&source, "process", Some("parent"), &gate)
    };
    assert!(matches!(request(0, "parent"), Cancel));
    assert!(matches!(request(1, "unknown-child"), Cancel));
    let Ask(card) = request(2, "child") else {
        panic!("missing child card")
    };
    assert_eq!(card.child_agent_id.as_deref(), Some("child"));
    assert_eq!(card.session_id, "chat");
    assert_eq!(card.tool_call_id, "workerwrite3");
    assert!(mgr
        .take_finished_child_permission(
            "process",
            "parent",
            "child",
            &mut Vec::new(),
            &mut Vec::new()
        )
        .is_some());
    mgr.with_session_mut("chat", |s| {
        s.fsm.begin_stream().unwrap();
        s.prompt_in_flight = true;
    });
    let Ask(card) = request(3, "parent") else {
        panic!("missing parent card")
    };
    assert!(card.child_agent_id.is_none());
    assert!(mgr
        .take_finished_child_permission(
            "process",
            "parent",
            "child",
            &mut Vec::new(),
            &mut Vec::new()
        )
        .is_none());
}

#[test]
fn normal_permission_uses_the_current_turn_even_without_a_child() {
    use super::permission_dispatch::PermissionDispatch::*;
    use crate::acp_client::{decode_permission_request, AcpClient};
    let mgr = SessionManager::new();
    let source = AcpClient::test_stub(true);
    let mut s = bare_live_session("chat", "process");
    s.acp = Some(Arc::clone(&source));
    s.meta.agent_session_id = Some("wire".into());
    s.fsm.begin_stream().unwrap();
    s.prompt_in_flight = true;
    s.policy = PermissionPolicy::AlwaysApprove;
    *mgr.inner.lock() = Some(s);
    let event = decode_permission_request(20, &serde_json::json!({}));
    for wire in [None, Some("wire")] {
        assert!(matches!(
            mgr.prepare_permission(&source, "process", wire, &event),
            Automatic { allow: true, .. }
        ));
    }
    assert!(matches!(
        mgr.prepare_permission(&source, "process", Some("other"), &event),
        Cancel
    ));
    let mut guard = mgr.inner.lock();
    let session = guard.as_mut().unwrap();
    session.fsm.await_permission().unwrap();
    SessionManager::continue_after_permission(session);
    assert_eq!(session.fsm.state(), SessionState::Streaming);
}

#[test]
fn permission_reply_waits_for_the_moving_owner() {
    use std::sync::{mpsc, Barrier};
    use std::time::Duration;
    let mgr = Arc::new(SessionManager::new());
    let mut session = bare_live_session("chat", "process");
    session.fsm.begin_stream().unwrap();
    session.fsm.await_permission().unwrap();
    session.pending_permission_rpc_id = Some(0);
    mgr.background.lock().insert("chat".into(), session);

    let barrier = Arc::new(Barrier::new(2));
    let (tx, rx) = mpsc::channel();
    let moving = mgr.focus_handoff.write();
    let session = mgr.background.lock().remove("chat").unwrap();
    let responder = {
        let mgr = mgr.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            let cleared = mgr.with_permission_session_mut("chat", |s| {
                assert_eq!(s.pending_permission_rpc_id.take(), Some(0));
                SessionManager::continue_after_permission(s);
                s.fsm.state()
            });
            tx.send(cleared).unwrap();
        })
    };
    barrier.wait();
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    *mgr.inner.lock() = Some(session);
    drop(moving);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Some(SessionState::Ready)
    );
    responder.join().unwrap();
}

#[test]
fn permission_refresh_does_not_apply_yolo_to_an_untrusted_background_write() {
    use super::permission_dispatch::PermissionDispatch::*;
    use crate::acp_client::{decode_permission_request, parse_subagent_update, AcpClient};
    use serde_json::json;

    let mgr = SessionManager::new();
    let mut a = bare_live_session("a", "proc-a");
    a.acp = Some(AcpClient::test_stub(true));
    a.allow_cache.allow("Read:old".into());
    let mut b = bare_live_session("b", "proc-b");
    let client = AcpClient::test_stub(true);
    b.acp = Some(client.clone());
    b.meta.project_id = Some("untrusted".into());
    b.meta.agent_session_id = Some("wire-b".into());
    b.sent_prompt_this_visit = true;
    // A detached child uses the same host permission gate without writing
    // a parent turn lease to the developer's app home.
    let Some(AcpEvent::Subagent(sub)) =
        parse_subagent_update("subagent_spawned", &json!({"subagent_id":"child-b"}))
    else {
        panic!("child event")
    };
    client.note_subagent("wire-b", &sub);
    let mut c = parked_for(&bare_live_session("c", "proc-c"), true);
    c.allow_cache.allow("Read:kept".into());
    c.meta.permission_policy = Some("ask".into());
    let mut rows = vec![a.meta.clone(), b.meta.clone(), c.meta.clone()];
    rows[1].permission_policy = Some("always_approve".into());
    let untrusted = serde_json::from_value(json!({
        "id":"untrusted","name":"test","path":"test","trusted":false,
        "lastOpenedAt":"2024-01-01T00:00:00Z","pathOk":true
    }))
    .unwrap();
    *mgr.inner.lock() = Some(a);
    mgr.background.lock().insert("b".into(), b);
    mgr.parked.lock().insert("c".into(), c);
    let projects = [untrusted];
    assert_eq!(
        mgr.reconcile_permission_policies("always_approve", &projects, &rows),
        ["a"]
    );
    assert!(mgr
        .reconcile_permission_policies("always_approve", &projects, &rows)
        .is_empty());
    assert_eq!(mgr.pending_soft_respawn.lock().len(), 1);
    mgr.with_session_mut("a", |s| {
        assert_eq!(s.policy, PermissionPolicy::AlwaysApprove);
        assert!(s.meta.permission_policy.is_none());
        assert!(!s.allow_cache.is_allowed("Read:old"));
    })
    .unwrap();
    let gate = decode_permission_request(
        5,
        &json!({
            "sessionId":"child-b","toolCall":{"toolCallId":"w","name":"Write","rawInput":{"file_path":"test.txt"}}
        }),
    );
    assert!(matches!(
        mgr.prepare_permission(&client, "proc-b", Some("wire-b"), &gate),
        Ask(_)
    ));
    assert!(mgr.take_pending_respawn("a").is_some());
    assert!(mgr.background.lock()["b"].acp.is_some());
    assert!(mgr.parked.lock()["c"].allow_cache.is_allowed("Read:kept"));
}

#[test]
fn permission_reload_waits_for_detached_child_and_follows_its_parent_across_focus() {
    use crate::acp_client::{parse_subagent_update, AcpClient};
    let mgr = SessionManager::new();
    let mut parent = bare_live_session("parent", "process");
    let client = AcpClient::test_stub(true);
    parent.acp = Some(client.clone());
    parent.meta.agent_session_id = Some("wire".into());
    parent.policy = PermissionPolicy::AlwaysApprove;
    let rows = [parent.meta.clone()];
    let note = |kind| {
        let Some(AcpEvent::Subagent(sub)) =
            parse_subagent_update(kind, &serde_json::json!({"subagent_id":"child"}))
        else {
            panic!("child event")
        };
        client.note_subagent("wire", &sub);
    };
    note("subagent_spawned");
    *mgr.inner.lock() = Some(parent);
    assert_eq!(
        mgr.reconcile_permission_policies("ask", &[], &rows),
        ["parent"]
    );
    assert!(mgr.take_pending_respawn("parent").is_none());
    mgr.try_park_live().unwrap();
    assert!(mgr.take_pending_respawn("parent").is_none());
    assert_eq!(mgr.parked.lock()["parent"].policy, PermissionPolicy::Ask);
    let mut other = bare_live_session("other", "other-process");
    other.acp = Some(AcpClient::test_stub(true));
    *mgr.inner.lock() = Some(other);
    assert!(mgr.requeue_parked_as_background("parent"));
    note("subagent_finished");
    mgr.with_session_mut("parent", |s| s.prompt_in_flight = true)
        .unwrap();
    assert!(mgr.take_pending_respawn("parent").is_none());
    mgr.with_session_mut("parent", |s| s.prompt_in_flight = false)
        .unwrap();
    assert!(mgr.take_pending_respawn("parent").is_some());
    assert!(mgr.pending_soft_respawn.lock().is_empty());
    assert!(mgr.background.lock().is_empty());
    assert!(mgr.inner.lock().as_ref().unwrap().acp.is_some());
}

#[test]
fn warm_resume_keeps_inherited_permission_eligible_for_project_changes() {
    let mgr = SessionManager::new();
    let prefs = store::ComposerPrefs {
        permission_policy: "accept_edits".into(),
        ..Default::default()
    };
    let mut chat = bare_live_session("chat", "proc");
    chat.meta.project_id = Some("trusted".into());
    chat.effort = Some(prefs.effort.clone());
    chat.policy = PermissionPolicy::AcceptEdits;
    let rows = [chat.meta.clone()];
    mgr.parked
        .lock()
        .insert("chat".into(), parked_for(&chat, true));
    let route = crate::providers::SESSION_PROVIDER_OFFICIAL;
    let pending = mgr.warm_resume("chat", &prefs, route, None).unwrap();
    assert!(mgr.finish_warm_resume("chat", &prefs, &pending).unwrap());
    assert!(mgr
        .inner
        .lock()
        .as_ref()
        .unwrap()
        .meta
        .permission_policy
        .is_none());
    mgr.try_park_live().unwrap();
    let project = serde_json::from_value(serde_json::json!({
        "id":"trusted", "name":"test", "path":"test", "trusted":true,
        "lastOpenedAt":"2024-01-01T00:00:00Z", "pathOk":true, "permissionPolicy":"ask"
    }))
    .unwrap();
    assert_eq!(
        mgr.reconcile_permission_policies("always_approve", &[project], &rows),
        ["chat"]
    );
    assert_eq!(mgr.parked.lock()["chat"].policy, PermissionPolicy::Ask);
    assert!(mgr.take_pending_respawn("chat").is_some());
    assert!(mgr.parked.lock().is_empty());
}
