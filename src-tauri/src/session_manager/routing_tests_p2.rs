
#[test]
fn journal_assistant_after_last_user_detects_answered_turn() {
    let _lock = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp =
        std::env::temp_dir().join(format!("grok-app-replay-gate-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::create_dir_all(&tmp);
    std::env::set_var("GROK_APP_HOME", &tmp);
    let _ = crate::paths::ensure_app_dirs();
    let sid = "replay-gate-test-session";
    let _ = store::append_message(
        sid,
        ChatMessageStored {
            id: "u1".into(),
            role: "user".into(),
            content: "hello".into(),
            thought: None,
            created_at: chrono::Utc::now(),
            is_error: false,
            attachments: None,
            marker: None,
        },
    );
    assert!(!SessionManager::journal_has_assistant_after_last_user(sid));
    let _ = store::append_message(
        sid,
        ChatMessageStored {
            id: "a1".into(),
            role: "assistant".into(),
            content: "world".into(),
            thought: None,
            created_at: chrono::Utc::now(),
            is_error: false,
            attachments: None,
            marker: None,
        },
    );
    assert!(SessionManager::journal_has_assistant_after_last_user(sid));
    std::env::remove_var("GROK_APP_HOME");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn interjection_starts_host_owned_stream_segment() {
    // Minimal LiveSession-shaped fields via a throwaway session on the manager.
    // We only need stream id lock semantics — use begin_post_interjection_stream.
    // Build through connect path is heavy; construct via unpark-style fields by
    // reusing ensure_stream_message_id after begin_post_interjection_stream on a
    // hand-built session inside the lock.
    let mgr = SessionManager::new();
    // Use a mock live session from existing patterns if any — otherwise skip build.
    // Direct unit: call ensure after setting locked on an empty shell via private API
    // through begin_post_interjection_stream requiring &mut LiveSession.
    // We'll assemble a minimal session matching LiveSession fields by sending
    // through the manager's public surface is hard; use sample via FSM.
    let mut fsm = SessionFsm::new();
    let _ = fsm.start_connect();
    let _ = fsm.handshake_ok();
    let _ = fsm.begin_stream();
    let now = Instant::now();
    let mut session = LiveSession {
        app_session_id: "session-1".into(),
        process_id: "process-1".into(),
        meta: SessionMeta {
            id: "session-1".into(),
            project_id: None,
            title: "Test".into(),
            agent_session_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            model_id: None,
            archived: false,
            pinned: false,
            effort: None,
            mode: None,
            permission_policy: None,
            json_schema: None,
            scheduled: false,
            worktree_path: None,
            worktree_branch: None,
            is_worktree_session: false,
            plugin_dirs: Vec::new(),
            extra_rules: None,
            max_agent_turns: None,
            system_prompt_override: None,
            fork_agent_session: false,
            fork_rewind_prompt_index: None,
            no_ask_user: None,
            workspace_id: None,
            workspace_root_snapshot: None,
            workspace_capability: None,
            provider_id: None,
            source: None,
},
        fsm,
        backend: "mock_acp".into(),
        acp: None,
        mock_stream: None,
        streaming_message_id: Some("agent-message-1".into()),
        active_turn_id: Some("turn-1".into()),
        stream_message_id_locked: false,
        stream_buf: "before".into(),
        stream_thought: String::new(),
        stream_last_was_assistant: true,
        stream_attachments: Vec::new(),
        model_id: None,
        effort: None,
        product_mode: None,
        project_path: None,
        allow_cache: SessionAllowCache::default(),
        policy: PermissionPolicy::default(),
        provider_retry_attempt: 0,
        provider_retry_aborted: false,
        last_provider_retry: None,
        needs_history_bootstrap: false,
        pending_plan_rpc_id: None,
        pending_permission_rpc_id: None,
        pending_permission_options: None,
        pending_permission_tool_name: None,
        pending_permission_ui: None,
        pending_ask_user_rpc_id: None,
        pending_ask_user_ui: None,
        last_activity: now,
        last_stream_progress: now,
        last_stall_emit: None,
        stall_soft_emits: 0,
        journal_throttle: JournalWriteThrottle::with_default_interval(),
        open_tool_ids: HashSet::new(),
        open_tool_seen_at: HashMap::new(),
        terminal_tool_ids: HashSet::new(),
        tool_identities: HashMap::new(),
        deferred_prompt_complete: None,
        tools_this_turn: 0,
        saw_model_output: false,
        prompt_in_flight: true,
        sent_prompt_this_visit: false,
        pending_stream_emit: None,
        stream_emit_flush_gen: 0,
        last_tool_heartbeat_emit: None,
    };

    SessionManager::begin_post_interjection_stream(&mut session);
    let post_id = session
        .streaming_message_id
        .clone()
        .expect("post-interjection message id");
    assert_ne!(post_id, "agent-message-1");
    assert!(session.stream_message_id_locked);
    assert!(session.stream_buf.is_empty());

    SessionManager::ensure_stream_message_id(
        &mut session,
        StreamKind::Assistant,
        Some("agent-message-1".into()),
    );
    assert_eq!(
        session.streaming_message_id.as_deref(),
        Some(post_id.as_str())
    );

    assert!(SessionManager::is_interjection_turn_active(
        &session,
        "session-1",
        "turn-1",
    ));
    assert!(!SessionManager::is_interjection_turn_active(
        &session,
        "session-2",
        "turn-1",
    ));
    session.prompt_in_flight = false;
    session.fsm.end_stream().unwrap();
    session.active_turn_id = None;
    assert!(!SessionManager::is_interjection_turn_active(
        &session,
        "session-1",
        "turn-1",
    ));
    let _ = mgr; // keep manager constructed for parity with other tests
}

#[test]
fn pick_interjection_target_rejects_non_streaming_session() {
    let mgr = SessionManager::new();
    let mut fsm = SessionFsm::new();
    let _ = fsm.start_connect();
    let _ = fsm.handshake_ok();
    // Ready, not streaming
    let now = Instant::now();
    *mgr.inner.lock() = Some(LiveSession {
        app_session_id: "session-1".into(),
        process_id: "process-1".into(),
        meta: SessionMeta {
            id: "session-1".into(),
            project_id: None,
            title: "Test".into(),
            agent_session_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            model_id: None,
            archived: false,
            pinned: false,
            effort: None,
            mode: None,
            permission_policy: None,
            json_schema: None,
            scheduled: false,
            worktree_path: None,
            worktree_branch: None,
            is_worktree_session: false,
            plugin_dirs: Vec::new(),
            extra_rules: None,
            max_agent_turns: None,
            system_prompt_override: None,
            fork_agent_session: false,
            fork_rewind_prompt_index: None,
            no_ask_user: None,
            workspace_id: None,
            workspace_root_snapshot: None,
            workspace_capability: None,
            provider_id: None,
            source: None,
},
        fsm,
        backend: "mock_acp".into(),
        acp: None,
        mock_stream: None,
        streaming_message_id: None,
        active_turn_id: None,
        stream_message_id_locked: false,
        stream_buf: String::new(),
        stream_thought: String::new(),
        stream_last_was_assistant: false,
        stream_attachments: Vec::new(),
        model_id: None,
        effort: None,
        product_mode: None,
        project_path: None,
        allow_cache: SessionAllowCache::default(),
        policy: PermissionPolicy::default(),
        provider_retry_attempt: 0,
        provider_retry_aborted: false,
        last_provider_retry: None,
        needs_history_bootstrap: false,
        pending_plan_rpc_id: None,
        pending_permission_rpc_id: None,
        pending_permission_options: None,
        pending_permission_tool_name: None,
        pending_permission_ui: None,
        pending_ask_user_rpc_id: None,
        pending_ask_user_ui: None,
        last_activity: now,
        last_stream_progress: now,
        last_stall_emit: None,
        stall_soft_emits: 0,
        journal_throttle: JournalWriteThrottle::with_default_interval(),
        open_tool_ids: HashSet::new(),
        open_tool_seen_at: HashMap::new(),
        terminal_tool_ids: HashSet::new(),
        tool_identities: HashMap::new(),
        deferred_prompt_complete: None,
        tools_this_turn: 0,
        saw_model_output: false,
        prompt_in_flight: false,
        sent_prompt_this_visit: false,
        pending_stream_emit: None,
        stream_emit_flush_gen: 0,
        last_tool_heartbeat_emit: None,
    });
    // Same validation `interject_message` runs first, without AppHandle.
    // `tauri::test::mock_app()` needs the `test` feature and crashes the
    // Windows test binary (STATUS_ENTRYPOINT_NOT_FOUND, tauri #14580).
    let guard = mgr.inner.lock();
    match SessionManager::pick_interjection_target(guard.as_ref().expect("live session set")) {
        Ok(_) => panic!("ready session must reject interjection"),
        Err(err) => assert_eq!(err, "interjection requires a streaming turn"),
    }
}

/// Minimal Ready session (no ACP child) for lock-ordering tests.
fn bare_live_session(id: &str, process_id: &str) -> LiveSession {
    let mut fsm = SessionFsm::new();
    let _ = fsm.start_connect();
    let _ = fsm.handshake_ok();
    let now = Instant::now();
    LiveSession {
        app_session_id: id.into(),
        process_id: process_id.into(),
        meta: SessionMeta {
            id: id.into(),
            project_id: None,
            title: "Lock test".into(),
            agent_session_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            model_id: None,
            archived: false,
            pinned: false,
            effort: None,
            mode: None,
            permission_policy: None,
            json_schema: None,
            scheduled: false,
            worktree_path: None,
            worktree_branch: None,
            is_worktree_session: false,
            plugin_dirs: Vec::new(),
            extra_rules: None,
            max_agent_turns: None,
            system_prompt_override: None,
            fork_agent_session: false,
            fork_rewind_prompt_index: None,
            no_ask_user: None,
            workspace_id: None,
            workspace_root_snapshot: None,
            workspace_capability: None,
            provider_id: None,
            source: None,
},
        fsm,
        backend: "mock_acp".into(),
        acp: None,
        mock_stream: None,
        streaming_message_id: None,
        active_turn_id: None,
        stream_message_id_locked: false,
        stream_buf: String::new(),
        stream_thought: String::new(),
        stream_last_was_assistant: false,
        stream_attachments: Vec::new(),
        model_id: None,
        effort: None,
        product_mode: None,
        project_path: None,
        allow_cache: SessionAllowCache::default(),
        policy: PermissionPolicy::default(),
        provider_retry_attempt: 0,
        provider_retry_aborted: false,
        last_provider_retry: None,
        needs_history_bootstrap: false,
        pending_plan_rpc_id: None,
        pending_permission_rpc_id: None,
        pending_permission_options: None,
        pending_permission_tool_name: None,
        pending_permission_ui: None,
        pending_ask_user_rpc_id: None,
        pending_ask_user_ui: None,
        last_activity: now,
        last_stream_progress: now,
        last_stall_emit: None,
        stall_soft_emits: 0,
        journal_throttle: JournalWriteThrottle::with_default_interval(),
        open_tool_ids: HashSet::new(),
        open_tool_seen_at: HashMap::new(),
        terminal_tool_ids: HashSet::new(),
        tool_identities: HashMap::new(),
        deferred_prompt_complete: None,
        tools_this_turn: 0,
        saw_model_output: false,
        prompt_in_flight: false,
        sent_prompt_this_visit: false,
        pending_stream_emit: None,
        stream_emit_flush_gen: 0,
        last_tool_heartbeat_emit: None,
    }
}

/// Regression: the background→live promote used to hold the `background`
/// guard through its body (edition-2021 if-let temporaries) while locking
/// `inner` — the reverse of `try_park_live`'s inner→background order. Two
/// concurrent threads deadlocked permanently: streaming froze on 「思考中」
/// and every session command (export diagnostics, stop, get_state) hung
/// until force-quit.
#[test]
fn promote_background_to_live_survives_inner_then_background_contention() {
    use std::sync::{mpsc, Barrier};
    use std::time::Duration;

    let mgr = Arc::new(SessionManager::new());
    mgr.background
        .lock()
        .insert("bg-1".into(), bare_live_session("bg-1", "p-1"));

    let barrier = Arc::new(Barrier::new(2));

    // Adversary thread mimics try_park_live: hold `inner`, then take
    // `background` while the promote runs on the other thread.
    let mgr_adv = Arc::clone(&mgr);
    let barrier_adv = Arc::clone(&barrier);
    let adversary = std::thread::spawn(move || {
        let inner = mgr_adv.inner.lock();
        barrier_adv.wait();
        // Give the promote thread time to enter its background critical section.
        std::thread::sleep(Duration::from_millis(150));
        let bg = mgr_adv.background.lock();
        drop(bg);
        drop(inner);
    });

    let (tx, rx) = mpsc::channel();
    let mgr_promote = Arc::clone(&mgr);
    let barrier_promote = Arc::clone(&barrier);
    std::thread::spawn(move || {
        barrier_promote.wait();
        let promoted = mgr_promote.promote_background_to_live("bg-1");
        let _ = tx.send(promoted);
    });

    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(promoted) => assert!(promoted, "seeded background session must promote"),
        Err(_) => {
            panic!("ABBA deadlock regression: promote held `background` while waiting on `inner`")
        }
    }
    adversary.join().expect("adversary thread");
    assert!(mgr.is_live_session("bg-1"));
    assert!(mgr.background.lock().is_empty());
}

/// Regression: `has_other_process_tenant` chained `background.lock() ||
/// parked.lock()` in one expression, holding background while waiting for
/// parked — the reverse of `try_park_live`'s parked→background order.
#[test]
fn process_tenant_check_survives_parked_then_background_contention() {
    use std::sync::{mpsc, Barrier};
    use std::time::Duration;

    let mgr = Arc::new(SessionManager::new());
    let barrier = Arc::new(Barrier::new(2));

    // Adversary mimics try_park_live's detach branch: hold `parked`, then
    // take `background`.
    let mgr_adv = Arc::clone(&mgr);
    let barrier_adv = Arc::clone(&barrier);
    let adversary = std::thread::spawn(move || {
        let parked = mgr_adv.parked.lock();
        barrier_adv.wait();
        std::thread::sleep(Duration::from_millis(150));
        let bg = mgr_adv.background.lock();
        drop(bg);
        drop(parked);
    });

    let (tx, rx) = mpsc::channel();
    let mgr_check = Arc::clone(&mgr);
    let barrier_check = Arc::clone(&barrier);
    std::thread::spawn(move || {
        barrier_check.wait();
        let tenant = mgr_check.has_other_process_tenant("p-x", "s-x");
        let _ = tx.send(tenant);
    });

    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(tenant) => assert!(!tenant, "empty maps have no co-tenant"),
        Err(_) => panic!(
            "ABBA deadlock regression: tenant check held `background` while waiting on `parked`"
        ),
    }
    adversary.join().expect("adversary thread");
}

/// The diagnostic export is what users reach for when the app is wedged —
/// it must return a lock-busy placeholder instead of hanging behind the
/// very lock it is trying to diagnose.
#[test]
fn diagnostic_runtime_reports_lock_busy_instead_of_hanging() {
    use std::sync::mpsc;
    use std::time::Duration;

    let mgr = Arc::new(SessionManager::new());
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mgr_hold = Arc::clone(&mgr);
    let (held_tx, held_rx) = mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _inner = mgr_hold.inner.lock();
        let _ = held_tx.send(());
        // Hold `inner` until the probe finished (simulated wedged holder).
        let _ = release_rx.recv();
    });
    held_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("holder thread must take the lock");

    let started = Instant::now();
    let rt = mgr.diagnostic_runtime_for("any-session");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "diagnostic snapshot must respect its lock budget"
    );
    let v = rt.expect("lock-busy must still yield a diagnostic payload");
    assert_eq!(v["state"], "LockBusy");
    assert_eq!(v["lockBusy"], "inner");

    let _ = release_tx.send(());
    holder.join().expect("holder thread");
}

/// Lock-vs-disk split for the streaming journal: `prepare_stream_journal_flush`
/// does the throttle bookkeeping and payload snapshot under the session lock
/// with no disk IO, so hot-path callers can commit after dropping
/// `inner` / `background` (a contended store file lock stalled every session
/// command for seconds while thinking).
#[test]
fn stream_journal_prepare_snapshots_and_throttles_without_disk_io() {
    let mut s = bare_live_session("journal-1", "p-journal");
    assert!(
        SessionManager::prepare_stream_journal_flush(&mut s, false, false).is_none(),
        "empty buffers must not produce a flush payload"
    );

    s.stream_buf.push_str("hello");
    let pending = SessionManager::prepare_stream_journal_flush(&mut s, false, false)
        .expect("first chunk flushes immediately");
    assert_eq!(pending.session_id, "journal-1");
    assert_eq!(pending.message.content, "hello");
    let mid = s.streaming_message_id.clone().expect("message id assigned");
    assert_eq!(pending.message.id, mid);

    // The throttle advances at prepare time (optimistically): an immediate
    // follow-up chunk must not produce a second payload.
    s.stream_buf.push_str(" world");
    assert!(
        SessionManager::prepare_stream_journal_flush(&mut s, false, false).is_none(),
        "mid-stream flushes are throttled"
    );

    // Force (turn end) bypasses the throttle and carries the full cumulative
    // buffer under the same stable row id with a newer `created_at` revision —
    // this is what makes a lost or late mid-stream commit self-healing.
    let final_pending = SessionManager::prepare_stream_journal_flush(&mut s, true, false)
        .expect("force flush bypasses throttle");
    assert_eq!(final_pending.message.id, mid);
    assert_eq!(final_pending.message.content, "hello world");
    assert!(final_pending.message.created_at >= pending.message.created_at);
    assert!(final_pending.meta.updated_at >= pending.meta.updated_at);
}

/// Regression: `rewind_to_prompt_index` read busy state from the live slot
/// only. A chat demoted to background mid-turn (the user switched away while
/// it streamed) therefore reported idle, and the rewind truncated its journal
/// underneath the running turn — the agent's memory no longer matched the
/// transcript, so the next send hung or showed a phantom 「思考中」.
#[test]
fn rewind_busy_check_sees_background_mid_turn_session() {
    let mgr = Arc::new(SessionManager::new());
    let mut demoted = bare_live_session("bg-rewind", "p-1");
    // Authoritative mid-turn marker: the prompt RPC has not resolved yet.
    demoted.prompt_in_flight = true;
    mgr.background.lock().insert("bg-rewind".into(), demoted);

    // Precondition that made the old check wrong: nothing holds the live slot,
    // so a live-slot-only read sees no session at all and answers "idle".
    assert!(
        mgr.inner.lock().is_none(),
        "fixture must leave the live slot empty"
    );

    assert!(
        mgr.rewind_blocked_by_running_turn("bg-rewind"),
        "a background session mid-turn must still block rewind"
    );
}

/// A demoted session that finished its turn must not keep rewind locked out.
#[test]
fn rewind_busy_check_allows_idle_background_session() {
    let mgr = Arc::new(SessionManager::new());
    mgr.background
        .lock()
        .insert("bg-idle".into(), bare_live_session("bg-idle", "p-1"));

    assert!(!mgr.rewind_blocked_by_running_turn("bg-idle"));
    assert!(
        !mgr.rewind_blocked_by_running_turn("never-seen"),
        "an unknown chat has no running turn to protect"
    );
}

fn parked_for(live: &LiveSession, sent_prompt_this_visit: bool) -> ParkedAgent {
    ParkedAgent {
        process_id: live.process_id.clone(),
        app_session_id: live.app_session_id.clone(),
        meta: live.meta.clone(),
        acp: crate::acp_client::AcpClient::test_stub(true),
        last_activity: live.last_activity,
        model_id: live.model_id.clone(),
        effort: live.effort.clone(),
        product_mode: live.product_mode.clone(),
        project_path: live.project_path.clone(),
        policy: live.policy,
        allow_cache: SessionAllowCache::default(),
        sandbox_profile: None,
        needs_history_bootstrap: live.needs_history_bootstrap,
        backend: live.backend.clone(),
        sent_prompt_this_visit,
    }
}

/// Switching away and back must keep the bit that lets a workflow result open.
/// Both park sites (live Ready, and background that finished) save it.
#[test]
fn parking_keeps_sent_prompt_this_visit_for_the_followup() {
    let mgr = SessionManager::new();
    let mut live = bare_live_session("park-visit", "proc-park");
    live.sent_prompt_this_visit = true;
    live.acp = Some(crate::acp_client::AcpClient::test_stub(true));
    *mgr.inner.lock() = Some(live);
    mgr.try_park_live().expect("park");
    assert_eq!(
        mgr.parked
            .lock()
            .get("park-visit")
            .map(|p| p.sent_prompt_this_visit),
        Some(true)
    );
    let restored = mgr.unpark_to_live("park-visit").expect("unpark");
    assert!(restored.sent_prompt_this_visit);

    let mut bg = bare_live_session("bg-visit", "proc-bg");
    bg.sent_prompt_this_visit = true;
    bg.acp = Some(crate::acp_client::AcpClient::test_stub(true));
    mgr.background.lock().insert("bg-visit".into(), bg);
    mgr.promote_background_ready_to_parked("bg-visit");
    assert_eq!(
        mgr.parked
            .lock()
            .get("bg-visit")
            .map(|p| p.sent_prompt_this_visit),
        Some(true)
    );
    let restored = mgr.unpark_to_live("bg-visit").expect("unpark background");
    assert!(restored.sent_prompt_this_visit);
}

/// Requeue must not invent a visit. A viewed-only park stays closed.
#[test]
fn requeue_keeps_the_parked_visit_bit() {
    let mgr = SessionManager::new();
    let looked = bare_live_session("rq-false", "proc-rq");
    mgr.parked
        .lock()
        .insert("rq-false".into(), parked_for(&looked, false));
    assert!(mgr.requeue_parked_as_background("rq-false"));
    assert_eq!(
        mgr.background
            .lock()
            .get("rq-false")
            .map(|s| s.sent_prompt_this_visit),
        Some(false)
    );

    let sent = bare_live_session("rq-true", "proc-rq-2");
    mgr.parked
        .lock()
        .insert("rq-true".into(), parked_for(&sent, true));
    assert!(mgr.requeue_parked_as_background("rq-true"));
    assert_eq!(
        mgr.background
            .lock()
            .get("rq-true")
            .map(|s| s.sent_prompt_this_visit),
        Some(true)
    );
}

/// The restored visit bit is what `prepare` reads. A busy user turn does not arm.
#[test]
fn followup_opens_only_when_this_visit_already_sent() {
    let id = "workflow-completed-wf_visit_open-1";
    let mut sent = bare_live_session("visit-open", "p-open");
    sent.sent_prompt_this_visit = true;
    crate::workflow_followup::disarm("visit-open");
    SessionManager::prepare_workflow_followup(
        &mut sent,
        &crate::workflow_followup::Wire::Start {
            prompt_id: id.into(),
        },
    );
    assert!(sent.prompt_in_flight);
    assert_eq!(
        crate::workflow_followup::armed_prompt("visit-open").as_deref(),
        Some(id)
    );
    crate::workflow_followup::disarm("visit-open");

    let mut idle = bare_live_session("visit-idle", "p-idle");
    SessionManager::prepare_workflow_followup(
        &mut idle,
        &crate::workflow_followup::Wire::Start {
            prompt_id: "workflow-completed-wf_visit_idle-1".into(),
        },
    );
    assert!(!idle.prompt_in_flight);

    let busy_id = "workflow-completed-wf_visit_busy-1";
    let mut busy = bare_live_session("visit-busy", "p-busy");
    busy.sent_prompt_this_visit = true;
    busy.prompt_in_flight = true;
    crate::workflow_followup::disarm("visit-busy");
    SessionManager::prepare_workflow_followup(
        &mut busy,
        &crate::workflow_followup::Wire::Start {
            prompt_id: busy_id.into(),
        },
    );
    assert!(crate::workflow_followup::workflow_output_dropped(
        "visit-busy", busy_id
    ));
}

/// Drop and a live-slot miss share this lookup. A cue does not name the chat.
#[test]
fn parked_followup_recovery_accepts_start_and_armed_end_only() {
    let mgr = SessionManager::new();
    let mut live = bare_live_session("chat-a", "proc-1");
    live.meta.agent_session_id = Some("agent-a".into());
    mgr.parked
        .lock()
        .insert("chat-a".into(), parked_for(&live, true));
    let start_id = "workflow-completed-wf_miss-1";
    let start = AcpEvent::WorkflowFollowup(crate::workflow_followup::Wire::Start {
        prompt_id: start_id.into(),
    });
    assert_eq!(
        mgr.parked_session_for_followup("proc-1", Some("agent-a"), &start)
            .as_deref(),
        Some("chat-a")
    );
    let cue = AcpEvent::WorkflowFollowup(crate::workflow_followup::Wire::Cue {
        text: "A background workflow stopped. Review it.".into(),
    });
    assert!(mgr
        .parked_session_for_followup("proc-1", Some("agent-a"), &cue)
        .is_none());
    let end = AcpEvent::WorkflowFollowup(crate::workflow_followup::Wire::End {
        prompt_id: start_id.into(),
        stop_reason: "end_turn".into(),
    });
    assert!(mgr
        .parked_session_for_followup("proc-1", Some("agent-a"), &end)
        .is_none());
    crate::workflow_followup::arm("chat-a", start_id);
    assert_eq!(
        mgr.parked_session_for_followup("proc-1", Some("agent-a"), &end)
            .as_deref(),
        Some("chat-a")
    );
    crate::workflow_followup::disarm("chat-a");
    let stream = AcpEvent::Stream {
        kind: StreamKind::Assistant,
        text: "result".into(),
        message_id: None,
        done: false,
    };
    assert!(mgr
        .parked_session_for_followup("proc-1", Some("agent-a"), &stream)
        .is_none());
}

#[test]
fn rewind_missing_binding_refuses_before_opening_a_turn() {
    let mut s = bare_live_session("chat-a", "p-a");
    s.backend = "grok_agent_stdio".into();
    s.acp = Some(crate::acp_client::AcpClient::test_stub(true));
    for id in [None, Some("  ".into())] {
        s.meta.agent_session_id = id;
        let error = SessionManager::prompt_binding(&s).err().unwrap();
        assert!(error.starts_with("CONNECT_FAILED:"));
        assert!(error.contains("no live agent process"));
        assert!(!s.prompt_in_flight);
        assert!(s.active_turn_id.is_none());
    }
    s.meta.agent_session_id = Some("bound".into());
    let (_, agent) = SessionManager::prompt_binding(&s).unwrap().unwrap();
    assert_eq!(agent, "bound");
    s.acp = Some(crate::acp_client::AcpClient::test_stub(false));
    assert!(SessionManager::prompt_binding(&s).is_err());
}

#[test]
fn rewind_reset_detaches_only_its_live_or_parked_binding() {
    use crate::acp_client::AcpClient;
    use crate::cli_sessions::rewind_fence::RewindFence;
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
            mgr.parked.lock().insert(sid.clone(), parked_for(&target, true));
            *mgr.inner.lock() = Some(peer);
            std::slice::from_ref(&row)
        } else {
            *mgr.inner.lock() = Some(target);
            mgr.parked.lock().insert("peer".into(), parked_for(&peer, true));
            &[][..]
        };
        runtime
            .block_on(mgr.commit_rewind(&sid, RewindFence::default(), kept, true))
            .unwrap();
        let stored = store::load_sessions_index().into_iter().find(|s| s.id == sid).unwrap();
        assert!(stored.agent_session_id.is_none());
        assert_eq!(store::load_messages(&sid).len(), kept.len());
        assert!(!mgr.parked.lock().contains_key(&sid));
        if parked {
            assert!(mgr.is_live_session("peer"));
            assert!(mgr.inner.lock().as_ref().unwrap().acp.as_ref().unwrap().is_alive());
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
fn subagent_owner_tracks_parked_parent_without_opening_a_turn_or_crossing_chats() {
    let mgr = SessionManager::new();
    let mut owner = bare_live_session("a", "shared");
    owner.meta.agent_session_id = Some("cli-a".into());
    let mut peer = bare_live_session("b", "shared");
    peer.meta.agent_session_id = Some("cli-b".into());
    peer.sent_prompt_this_visit = true;
    *mgr.inner.lock() = Some(peer);
    mgr.parked.lock().insert("a".into(), parked_for(&owner, false));
    assert!(mgr.task_owner("shared", "cli-a").is_none(), "load replay");
    mgr.parked.lock().get_mut("a").unwrap().sent_prompt_this_visit = true;
    assert_eq!(mgr.task_owner("shared", "cli-a").as_deref(), Some("a"));
    assert!(mgr.task_owner("old-process", "cli-a").is_none());
    assert!(mgr.task_owner("shared", "unknown").is_none());
    assert!(mgr.is_live_session("b"));
    assert!(mgr.parked.lock().contains_key("a"));
    assert!(!mgr.any_turn_busy());
    mgr.parked.lock().remove("a");
    owner.prompt_in_flight = true;
    mgr.background.lock().insert("a".into(), owner);
    assert_eq!(mgr.task_owner("shared", "cli-a").as_deref(), Some("a"));
}

#[test]
fn fleet_completion_goes_only_to_its_parked_owner_without_starting_a_turn() {
    let mgr = SessionManager::new();
    let mut owner = bare_live_session("a", "shared");
    owner.meta.agent_session_id = Some("cli-a".into());
    let mut peer = bare_live_session("b", "shared");
    peer.meta.agent_session_id = Some("cli-b".into());
    peer.sent_prompt_this_visit = true;
    *mgr.inner.lock() = Some(peer);
    mgr.parked.lock().insert("a".into(), parked_for(&owner, false));
    let params = serde_json::json!({"update":{
        "sessionUpdate":"task_completed",
        "taskSnapshot":{"ownerSessionId":"cli-a", "taskId":"task", "output":"done"}
    }});
    let wire = crate::acp_client::session_update_owner(&params);
    let events = crate::acp_client::decode_session_update(&params);
    let release = &events[0];
    let terminal = &events[1];
    let reject = |_, _| panic!("orphan event reached the focused chat");
    assert!(!mgr.forward_task_update("shared", wire.as_deref(), release, reject));
    assert!(!mgr.forward_task_update("shared", None, terminal, reject));
    assert!(mgr.forward_task_update("shared", wire.as_deref(), terminal, reject));
    mgr.parked.lock().get_mut("a").unwrap().sent_prompt_this_visit = true;
    assert!(mgr.forward_task_update("old", wire.as_deref(), terminal, reject));
    assert!(mgr.forward_task_update("shared", Some("unknown"), terminal, reject));
    let mut delivered = None;
    assert!(mgr.forward_task_update("shared", wire.as_deref(), terminal, |topic, payload| {
        assert_eq!(topic, "session://fleet");
        delivered = Some(payload);
    }));
    let payload = delivered.unwrap();
    assert_eq!(payload["sessionId"], "a");
    assert_eq!(payload["kind"], "task_completed");
    assert_eq!(payload["body"]["task_snapshot"]["output"], "done");
    assert!(mgr.is_live_session("b"));
    assert!(mgr.parked.lock().contains_key("a"));
    assert!(!mgr.any_turn_busy());
}

#[test]
fn rewind_lock_cache_prunes_idle_chats_without_splitting_current_owners() {
    let mgr = SessionManager::new();
    let first = mgr.post_turn_journal_lock("current");
    for i in 0..1_000 {
        drop(mgr.post_turn_journal_lock(&format!("old-{i}")));
    }
    assert!(Arc::ptr_eq(&first, &mgr.post_turn_journal_lock("current")));
    assert!(mgr.post_turn_journal_locks.lock().len() <= 64);
}
