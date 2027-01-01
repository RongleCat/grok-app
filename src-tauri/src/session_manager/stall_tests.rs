//! Stall heal and tool identity tests.
#![cfg(test)]

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::journal_throttle::JournalWriteThrottle;
use crate::permission::{PermissionPolicy, SessionAllowCache};
use crate::session_fsm::{SessionFsm, SessionState};
use crate::store::{self, ChatMessageStored, SessionMeta};

use super::*;

use serde_json::json;

/// Isolate store writes (`force_end` → journal/meta) from the real app home.
/// Without this, stall heal tests once rewrote production `sessions_index.json`.
fn with_temp_app_home<R>(f: impl FnOnce() -> R) -> R {
    let _lock = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!(
        "grok-app-stall-test-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("tmp home");
    std::env::set_var("GROK_APP_HOME", &tmp);
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::env::remove_var("GROK_APP_HOME");
    let _ = std::fs::remove_dir_all(&tmp);
    match out {
        Ok(v) => v,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn streaming_session(now: Instant, mut patch: impl FnMut(&mut LiveSession)) -> LiveSession {
    let mut fsm = SessionFsm::new();
    let _ = fsm.start_connect();
    let _ = fsm.handshake_ok();
    let _ = fsm.begin_stream();
    let mut s = LiveSession {
        app_session_id: "stall-session".into(),
        process_id: "process-stall".into(),
        meta: SessionMeta {
            id: "stall-session".into(),
            project_id: None,
            title: "Stall".into(),
            agent_session_id: Some("agent-1".into()),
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
        backend: "grok_agent_stdio".into(),
        acp: None,
        mock_stream: None,
        streaming_message_id: Some("msg-1".into()),
        active_turn_id: Some("turn-1".into()),
        stream_message_id_locked: false,
        stream_buf: String::new(),
        stream_thought: String::new(),
        stream_last_was_assistant: false,
        stream_attachments: Vec::new(),
        model_id: None,
        effort: None,
        product_mode: None,
        project_path: Some("/tmp".into()),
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
    patch(&mut s);
    s
}

fn journal_prompt(id: &str, marker: Option<&str>) -> ChatMessageStored {
    ChatMessageStored {
        id: id.into(),
        role: "user".into(),
        content: id.into(),
        thought: None,
        created_at: chrono::Utc::now(),
        is_error: false,
        attachments: None,
        marker: marker.map(str::to_owned),
    }
}

#[test]
fn queued_stream_and_terminal_rows_cannot_restore_a_rewound_turn() {
    use crate::error::{AgentError, AgentErrorCode};
    with_temp_app_home(|| {
        let mut s = streaming_session(Instant::now(), |s| s.stream_buf = "partial".into());
        let id = s.app_session_id.clone();
        store::replace_messages(&id, &[journal_prompt("turn-1", None)]).unwrap();
        let flush = SessionManager::prepare_stream_journal_flush(&mut s, true, false).unwrap();
        let cancelled =
            SessionManager::prepare_journal_turn_cancelled(&mut s, "user_stop").unwrap();
        // A provider can also fail before its first chunk. Capture this
        // owner before prepare_turn_error releases the live turn markers.
        s.stream_buf.clear();
        let error = SessionManager::prepare_turn_error(
            &mut s,
            &AgentError::new(AgentErrorCode::NetworkProvider, "offline"),
            &mut Vec::new(),
        );
        assert!(error.stream_flush.is_none() && s.active_turn_id.is_none());

        // Simulate a rewind between prepare and commit, including a retry
        // using the same prompt text under a new id.
        store::replace_messages(&id, &[]).unwrap();
        SessionManager::commit_stream_journal_flush(flush);
        assert!(store::load_messages(&id).is_empty());
        let mut retry = journal_prompt("retry", None);
        retry.content = "turn-1".into();
        store::append_message(&id, retry).unwrap();
        SessionManager::commit_turn_boundary_persist(None, cancelled);
        SessionManager::commit_turn_boundary_persist(None, error);
        let rows = store::load_messages(&id);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "retry");
    });
}

#[test]
fn queued_stream_stays_inside_its_prompt_across_interjections_and_later_turns() {
    with_temp_app_home(|| {
        let mut s = streaming_session(Instant::now(), |s| s.stream_buf = "partial".into());
        let id = s.app_session_id.clone();
        store::replace_messages(
            &id,
            &[
                journal_prompt("turn-1", Some("auto_wake")),
                journal_prompt("steer", Some("interjection")),
            ],
        )
        .unwrap();
        let partial = SessionManager::prepare_stream_journal_flush(&mut s, true, false).unwrap();
        s.stream_buf = "complete".into();
        let mut complete =
            SessionManager::prepare_stream_journal_flush(&mut s, true, false).unwrap();
        complete.message.created_at = partial.message.created_at + chrono::Duration::seconds(1);
        store::append_message(&id, journal_prompt("turn-2", None)).unwrap();
        SessionManager::commit_stream_journal_flush(complete);
        SessionManager::commit_stream_journal_flush(partial);

        // A reused message id in a different turn cannot overwrite its prior owner.
        s.active_turn_id = Some("turn-2".into());
        s.stream_buf = "wrong turn".into();
        let mut collision =
            SessionManager::prepare_stream_journal_flush(&mut s, true, false).unwrap();
        collision.message.created_at += chrono::Duration::seconds(5);
        SessionManager::commit_stream_journal_flush(collision);
        let rows = store::load_messages(&id);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["turn-1", "steer", "msg-1", "turn-2"]
        );
        assert_eq!(rows[2].content, "complete");

        // Repair the old turn on disk, but never signal the live UI to
        // clear approvals for turn-2 with turn-1's error.
        let terminal =
            SessionManager::turn_error_row("old-error".into(), "NETWORK_PROVIDER", "offline");
        assert!(!store::append_turn_message(&id, Some("turn-1"), terminal).unwrap());
        let rows = store::load_messages(&id);
        assert_eq!(rows[3].id, "old-error");
        assert_eq!(rows[4].id, "turn-2");
    });
}

#[test]
fn stream_without_an_owner_preserves_legacy_upserts_without_a_prompt() {
    with_temp_app_home(|| {
        let mut s = streaming_session(Instant::now(), |s| {
            s.active_turn_id = None;
            s.stream_buf = "partial".into();
        });
        SessionManager::maybe_flush_stream_journal(&mut s, true, false);
        s.stream_buf = "complete".into();
        let boundary = SessionManager::prepare_journal_turn_cancelled(&mut s, "user_stop").unwrap();
        SessionManager::commit_turn_boundary_persist(None, boundary);
        let rows = store::load_messages(&s.app_session_id);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].content, "complete");
        assert_eq!(rows[1].marker.as_deref(), Some("turn_cancelled"));
    });
}

#[test]
fn new_turn_pre_token_uses_short_window_and_this_turn_tier() {
    // Grok 4.x high-effort first token is often 40–70s with an empty
    // thinking placeholder. Soft stall must stay pre_first_token (not
    // post_output from a prior answer) and must not fire at 45s.
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.prompt_in_flight = true;
            s.last_stream_progress = t0;
        });
        let at_45 = t0 + Duration::from_secs(45);
        assert!(
            SessionManager::tick_stream_stall_on_session(&mut s, None, None, 600, at_45).is_none(),
            "45s is inside the 150s pre-token window"
        );
        let at_90 = t0 + Duration::from_secs(90);
        assert!(
            SessionManager::tick_stream_stall_on_session(&mut s, None, None, 600, at_90).is_none(),
            "90s is still inside the 150s pre-token window"
        );
        let at_150 = t0 + Duration::from_secs(150);
        match SessionManager::tick_stream_stall_on_session(&mut s, None, None, 600, at_150) {
            Some(StallTickAction::SoftStall {
                tier: crate::stream_stall::StallTier::PreFirstToken,
                stall_seconds: 150,
                saw_model_output: false,
                saw_tool_activity: false,
                ..
            }) => {}
            other => panic!("expected pre_first_token @ 150s, got {other:?}"),
        }
        assert_eq!(s.fsm.state(), SessionState::Streaming);
        assert!(s.prompt_in_flight);
    });
}

#[test]
fn maybe_done_soft_silence_prompts_never_auto_ends() {
    // Tools finished + partial assistant text; model may still be hung with
    // prompt_in_flight=true. Soft silence must only banner — never force-end.
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.saw_model_output = true;
            s.stream_buf = "搜到了不少最新动态…".into();
            s.tools_this_turn = 4;
            s.prompt_in_flight = true;
            s.last_stream_progress = t0;
        });
        let now = t0 + Duration::from_secs(180);
        let action = SessionManager::tick_stream_stall_on_session(&mut s, None, None, 180, now);
        match action {
            Some(StallTickAction::SoftStall {
                tier: crate::stream_stall::StallTier::PostOutput,
                stall_seconds: 180,
                saw_model_output: true,
                stream_interrupted: false,
                ..
            }) => {}
            other => {
                panic!("expected post_output soft stall while prompt is in flight, got {other:?}")
            }
        }
        assert_eq!(s.fsm.state(), SessionState::Streaming);
        assert!(s.prompt_in_flight);
        assert!(s.streaming_message_id.is_some());
    });
}

#[test]
fn no_auto_end_without_this_turn_body() {
    // Prior tools only — wait for soft banner / hard window, don't assume done.
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.tools_this_turn = 2;
            s.prompt_in_flight = true;
            s.last_stream_progress = t0;
        });
        let now = t0 + Duration::from_secs(180);
        let action = SessionManager::tick_stream_stall_on_session(&mut s, None, None, 180, now);
        match action {
            Some(StallTickAction::SoftStall { .. }) => {}
            other => panic!("expected soft stall without body, got {other:?}"),
        }
        assert_eq!(s.fsm.state(), SessionState::Streaming);
        assert!(s.prompt_in_flight);
    });
}

#[test]
fn orphan_open_tools_pruned_then_post_output_soft_only() {
    // Leaked open tool ids age out (TOOL_ORPHAN_SECONDS); then a soft
    // post-output banner — still never auto-cancel while prompt_in_flight.
    // In-flight body is not maybe_done.
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.saw_model_output = true;
            s.open_tool_ids.insert("call_1".into());
            s.open_tool_seen_at.insert("call_1".into(), t0);
            s.tools_this_turn = 1;
            s.prompt_in_flight = true;
            s.last_stream_progress = t0;
        });
        let now = t0 + Duration::from_secs(180);
        let action = SessionManager::tick_stream_stall_on_session(&mut s, None, None, 180, now);
        match action {
            Some(StallTickAction::SoftStall {
                tier: crate::stream_stall::StallTier::PostOutput,
                stream_interrupted: false,
                ..
            }) => {}
            other => panic!("expected post_output soft after orphan prune, got {other:?}"),
        }
        assert!(s.open_tool_ids.is_empty());
        assert_eq!(s.fsm.state(), SessionState::Streaming);
        assert!(s.prompt_in_flight);
    });
}

const DECODE_REASON: &str = "reqwest error stream: Transport error: error decoding response body";

#[test]
fn decode_retry_sticks_through_later_tokens_and_marks_stall() {
    // A later token must not clear the decode memory, and must not reset
    // progress as a side effect of recording the retry.
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.saw_model_output = true;
            s.tools_this_turn = 4;
            s.prompt_in_flight = true;
            s.stream_buf = "partial".into();
        });
        let progress_before = s.last_stream_progress;
        SessionManager::note_provider_retry(&mut s, 1, DECODE_REASON);
        assert_eq!(s.last_stream_progress, progress_before);
        assert!(s.last_provider_retry.is_some());
        let t1 = t0 + Duration::from_secs(10);
        s.last_stream_progress = t1;
        s.last_activity = t1;
        assert!(SessionManager::stream_interrupted_this_turn(&s));
        let now = t1 + Duration::from_secs(180);
        let action = SessionManager::tick_stream_stall_on_session(&mut s, None, None, 180, now);
        match action {
            Some(StallTickAction::SoftStall {
                tier: crate::stream_stall::StallTier::PostOutput,
                stream_interrupted: true,
                ..
            }) => {}
            other => panic!("expected interrupted post_output stall, got {other:?}"),
        }
        assert_eq!(s.fsm.state(), SessionState::Streaming);
        assert!(s.prompt_in_flight);
    });
}

#[test]
fn non_decode_retry_does_not_mark_stream_interrupted() {
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.prompt_in_flight = true;
        });
        SessionManager::note_provider_retry(&mut s, 1, "upstream quota exceeded");
        assert_eq!(s.provider_retry_attempt, 1);
        assert!(s.last_provider_retry.is_none());
        assert!(!SessionManager::stream_interrupted_this_turn(&s));
    });
}

#[test]
fn clear_provider_retry_memory_drops_decode_hint() {
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.prompt_in_flight = true;
            s.provider_retry_aborted = true;
        });
        SessionManager::note_provider_retry(&mut s, 2, DECODE_REASON);
        assert!(s.last_provider_retry.is_some());
        SessionManager::clear_provider_retry_memory(&mut s);
        assert!(s.last_provider_retry.is_none());
        assert_eq!(s.provider_retry_attempt, 0);
        assert!(!s.provider_retry_aborted);
        assert!(!SessionManager::stream_interrupted_this_turn(&s));
    });
}

#[test]
fn note_provider_retry_ignores_decode_when_turn_is_not_host_owned() {
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |_| {});
        let _ = s.fsm.end_stream();
        s.streaming_message_id = None;
        s.prompt_in_flight = false;
        s.open_tool_ids.clear();
        s.deferred_prompt_complete = None;
        SessionManager::note_provider_retry(&mut s, 1, DECODE_REASON);
        assert_eq!(s.provider_retry_attempt, 1);
        assert!(s.last_provider_retry.is_none());
    });
}

#[test]
fn hard_silence_never_force_ends_user_turn() {
    // 10+ minutes of pure silence used to force-end; must only soft-prompt.
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.prompt_in_flight = true;
            s.tools_this_turn = 1;
            s.last_stream_progress = t0;
        });
        let now = t0 + Duration::from_secs(600);
        let action = SessionManager::tick_stream_stall_on_session(&mut s, None, None, 180, now);
        match action {
            Some(StallTickAction::SoftStall { .. }) => {}
            other => panic!("expected soft stall at hard silence, got {other:?}"),
        }
        assert_eq!(s.fsm.state(), SessionState::Streaming);
        assert!(s.prompt_in_flight);
        assert!(s.streaming_message_id.is_some());
    });
}

/// P0-3: a recently-seen open tool after early prompt_complete must keep the
/// turn deferred — force-clearing dropped the rest of the answer as replay.
#[test]
fn deferred_prompt_complete_keeps_recent_open_tools() {
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.prompt_in_flight = false;
            s.deferred_prompt_complete = Some("end_turn".into());
            s.open_tool_ids.insert("live_silent_tool".into());
            s.open_tool_seen_at.insert("live_silent_tool".into(), t0);
            s.tools_this_turn = 1;
            s.saw_model_output = true;
        });
        let finished = SessionManager::try_finish_deferred_prompt_complete(&mut s, None, None);
        assert!(
            finished.is_none(),
            "recent open tools must keep deferred prompt_complete"
        );
        assert!(s.open_tool_ids.contains("live_silent_tool"));
        assert_eq!(s.deferred_prompt_complete.as_deref(), Some("end_turn"));
        assert_eq!(s.fsm.state(), SessionState::Streaming);
    });
}

/// #453 residual: aged orphan tool ids (TOOL_ORPHAN_SECONDS) prune, then
/// deferred complete may finish without a human gate.
#[test]
fn deferred_prompt_complete_finishes_after_orphan_prune() {
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let aged = t0 - Duration::from_secs(crate::stream_stall::TOOL_ORPHAN_SECONDS as u64 + 5);
        let mut s = streaming_session(t0, |s| {
            s.prompt_in_flight = false;
            s.deferred_prompt_complete = Some("end_turn".into());
            s.open_tool_ids.insert("ghost_bg_tool".into());
            s.open_tool_seen_at.insert("ghost_bg_tool".into(), aged);
            s.last_stream_progress = aged;
            s.tools_this_turn = 1;
            s.saw_model_output = true;
        });
        let finished = SessionManager::try_finish_deferred_prompt_complete(&mut s, None, None);
        assert!(
            finished.is_some(),
            "expected deferred finish after orphan prune"
        );
        assert!(s.open_tool_ids.is_empty());
        assert!(s.deferred_prompt_complete.is_none());
        assert!(!s.prompt_in_flight);
        assert_eq!(s.fsm.state(), SessionState::Ready);
        assert!(s.streaming_message_id.is_none());
    });
}

/// #754: session/prompt RPC Ok already finished the turn. A trailing
/// prompt_complete notification must not re-arm deferred finish.
#[test]
fn prompt_complete_does_not_rearm_after_turn_is_ready() {
    with_temp_app_home(|| {
        let t0 = Instant::now();
        let mut s = streaming_session(t0, |s| {
            s.prompt_in_flight = false;
            s.deferred_prompt_complete = Some("end_turn".into());
            s.saw_model_output = true;
        });
        let first = SessionManager::try_finish_deferred_prompt_complete(&mut s, None, None);
        assert!(first.is_some(), "first finish should complete the turn");
        assert_eq!(s.fsm.state(), SessionState::Ready);
        assert!(s.active_turn_id.is_none());
        assert!(!SessionManager::should_rearm_deferred_prompt_complete(&s));

        s.deferred_prompt_complete = Some("end_turn".into());
        let second = SessionManager::try_finish_deferred_prompt_complete(&mut s, None, None);
        assert!(
            second.is_none(),
            "duplicate prompt_complete must not finish again"
        );
        assert!(s.deferred_prompt_complete.is_none());
        assert_eq!(s.fsm.state(), SessionState::Ready);
    });
}

#[test]
fn prompt_complete_still_rearms_while_rpc_in_flight() {
    let t0 = Instant::now();
    let s = streaming_session(t0, |s| {
        s.prompt_in_flight = true;
        s.deferred_prompt_complete = None;
    });
    assert!(SessionManager::should_rearm_deferred_prompt_complete(&s));
}

#[test]
fn enrich_recovers_mcp_tool_name_from_sparse_completed() {
    let raw = json!({
        "status": "completed",
        "rawOutput": {
            "type": "MCP",
            "tool_name": "x_keyword_search",
            "server_name": "official-aux",
        },
        "rawInput": {
            "variant": "UseTool",
            "tool_name": "official-aux__x_keyword_search",
        },
        "_meta": {
            "x.ai/tool": { "name": "use_tool", "kind": "use_tool" }
        }
    });
    let (kind, title) = enrich_tool_identity_from_raw(&raw, "", "");
    assert!(
        title.contains("x_keyword_search") || title.contains("official-aux"),
        "title={title}"
    );
    assert_ne!(kind, "");
    assert_ne!(title.to_ascii_lowercase(), "tool");
}

#[test]
fn enrich_recovers_subagent_identity_from_unified_other_update() {
    let raw = json!({
        "sessionUpdate": "tool_call_update",
        "kind": "other",
        "rawInput": { "variant": "Task", "run_in_background": false },
        "_meta": { "x.ai/tool": { "name": "spawn_subagent", "kind": "task" } }
    });
    let (kind, title) = enrich_tool_identity_from_raw(&raw, "Review files", "other");
    assert_eq!(kind, "spawn_subagent");
    assert_eq!(title, "Review files");
    assert_eq!(
        enrich_tool_identity_from_raw(&raw, "Review files", "read").0,
        "read"
    );
}

#[test]
fn enrich_recovers_search_tool_from_variant() {
    let raw = json!({
        "status": "completed",
        "rawInput": { "variant": "SearchTool", "query": "twitter x search posts" },
        "_meta": { "x.ai/tool": { "name": "search_tool" } }
    });
    let (kind, title) = enrich_tool_identity_from_raw(&raw, "", "other");
    assert_eq!(kind, "search_tool");
    assert!(
        title.contains("search") || title.contains("twitter"),
        "title={title}"
    );
}

/// Regression for diag 5bda6b52: unanswered `ask_user_question` kept the session
/// busy after host stop markers were cleared (pending reverse-RPC not taken).
/// Stop must take `pending_ask_user_rpc_id` so `live_session_is_busy` returns false.
#[test]
fn clearing_pending_ask_user_releases_busy_after_stream_markers_drop() {
    let t0 = Instant::now();
    let mut s = streaming_session(t0, |s| {
        s.pending_ask_user_rpc_id = Some(0);
        s.prompt_in_flight = true;
    });
    assert!(
        SessionManager::live_session_is_busy(&s),
        "pending ask_user alone (with stream) must be busy"
    );

    // Mirror stop()'s marker release: take reverse-RPC ids + drop turn flags.
    let pending_ask = s.pending_ask_user_rpc_id.take();
    let pending_plan = s.pending_plan_rpc_id.take();
    assert_eq!(pending_ask, Some(0));
    assert!(pending_plan.is_none());
    s.streaming_message_id = None;
    s.active_turn_id = None;
    s.stream_message_id_locked = false;
    s.stream_buf.clear();
    s.open_tool_ids.clear();
    s.deferred_prompt_complete = None;
    s.prompt_in_flight = false;
    let _ = s.fsm.end_stream();

    assert!(
        !SessionManager::live_session_is_busy(&s),
        "after stop-style clear, pending ask_user must not leave the session busy"
    );
}

#[test]
fn closed_turns_release_tool_arguments_even_when_the_chat_stays_open() {
    with_temp_app_home(|| {
        let mgr = SessionManager::new();
        let command = "文🦀".repeat(32 * 1024);
        let raw = json!({"rawInput":{"command":command}});
        assert_eq!(extract_tool_input(&raw).as_deref(), Some(command.as_str()));
        let mut cached_bytes = 0;
        for i in 0..96 {
            let sid = format!("temporary-{i}");
            let mut s = streaming_session(Instant::now(), |s| {
                s.app_session_id = sid.clone();
                s.meta.id = sid.clone();
                s.tools_this_turn = 1;
            });
            s.observe_tool("c", "Run", "execute", &raw);
            let (_, _, _, input) = s.observe_tool("c", "", "", &json!({"status":"completed"}));
            let input = input.unwrap();
            assert_eq!(input.chars().count(), TOOL_OUTPUT_MAX);
            assert!(input.ends_with('…'));
            s.prompt_in_flight = false;
            s.deferred_prompt_complete = Some("end_turn".into());
            assert!(
                SessionManager::try_finish_deferred_prompt_complete(&mut s, None, None).is_some()
            );
            assert!(!s.accepts_tool_event("process-stall", Some("agent-1")));
            cached_bytes += s
                .tool_identities
                .values()
                .filter_map(|v| v.input.as_deref())
                .map(str::len)
                .sum::<usize>();
            assert!(s.tool_identities.is_empty());
            mgr.forget_deleted_session(&sid);
        }
        assert_eq!(cached_bytes, 0);
    });
}

#[test]
fn sparse_tool_completion_follows_focus_but_never_a_new_turn_or_agent() {
    let mgr = SessionManager::new();
    let first = streaming_session(Instant::now(), |s| {
        s.observe_tool(
            "shared-id",
            "Write",
            "edit",
            &json!({"rawInput":{"path":"a.txt"}}),
        );
    });
    *mgr.inner.lock() = Some(first);
    let apply = |process, agent, turn| {
        mgr.with_tool_turn_mut("stall-session", process, agent, Some(turn), |s| {
            s.observe_tool("shared-id", "", "", &json!({"status":"completed"}))
                .3
        })
    };
    let first = mgr.inner.lock().take().unwrap();
    mgr.background
        .lock()
        .insert(first.app_session_id.clone(), first);
    *mgr.inner.lock() = Some(streaming_session(Instant::now(), |s| {
        s.app_session_id = "second".into();
        s.observe_tool(
            "shared-id",
            "Read",
            "read",
            &json!({"rawInput":{"path":"b.txt"}}),
        );
    }));
    assert_eq!(
        apply("process-stall", Some("agent-1"), "turn-1"),
        Some(Some("a.txt".into()))
    );
    assert_eq!(
        mgr.inner.lock().as_ref().unwrap().tool_identities["shared-id"]
            .input
            .as_deref(),
        Some("b.txt")
    );
    let first = mgr.background.lock().remove("stall-session").unwrap();
    *mgr.inner.lock() = Some(first);
    assert_eq!(
        apply("process-stall", None, "turn-1"),
        Some(Some("a.txt".into()))
    );
    assert!(apply("another", Some("agent-1"), "turn-1").is_none());
    assert!(apply("process-stall", Some("other-agent"), "turn-1").is_none());
    assert!(apply("process-stall", Some("agent-1"), "turn-2").is_none());
    let mut guard = mgr.inner.lock();
    let s = guard.as_mut().unwrap();
    s.reset_turn_tools();
    assert!(s
        .observe_tool("shared-id", "Read", "read", &json!({}))
        .3
        .is_none());
}

#[test]
fn forced_turn_end_drops_open_tool_identities() {
    with_temp_app_home(|| {
        let mut s = streaming_session(Instant::now(), |_| {});
        s.observe_tool(
            "pending",
            "Read",
            "read",
            &json!({"rawInput":{"path":"a.txt"}}),
        );
        s.open_tool_ids.insert("pending".into());
        s.open_tool_seen_at.insert("pending".into(), Instant::now());
        SessionManager::force_end_streaming_turn(&mut s, None, "user");
        assert!(s.open_tool_ids.is_empty() && s.open_tool_seen_at.is_empty());
        assert!(s.tool_identities.is_empty());
    });
}

#[test]
fn tool_release_targets_the_original_owner_across_both_focus_transitions() {
    use crate::acp_client::AcpEvent;
    let mgr = SessionManager::new();
    let owner = streaming_session(Instant::now(), |s| {
        s.open_tool_ids.insert("reused".into());
    });
    *mgr.inner.lock() = Some(owner);
    let release = AcpEvent::ToolOpenReleased {
        tool_call_id: "reused".into(),
    };
    let (route, target) = mgr.event_target("process-stall", Some("agent-1"), &release);
    assert_eq!(route, TurnEventRoute::Live);
    let target = target.unwrap();
    let next = streaming_session(Instant::now(), |s| {
        s.app_session_id = "new-focus".into();
        s.meta.agent_session_id = Some("agent-2".into());
        s.open_tool_ids.insert("reused".into());
    });
    let moved = mgr.inner.lock().replace(next).unwrap();
    mgr.background
        .lock()
        .insert(moved.app_session_id.clone(), moved);
    mgr.with_tool_turn_mut(
        &target.app_sid,
        "process-stall",
        Some("agent-1"),
        target.turn_id.as_deref(),
        |s| {
            SessionManager::release_tool_open_on_session(s, "reused");
        },
    )
    .unwrap();
    assert!(mgr.background.lock()["stall-session"]
        .open_tool_ids
        .is_empty());
    assert!(mgr
        .inner
        .lock()
        .take()
        .unwrap()
        .open_tool_ids
        .contains("reused"));
    let (route, target) = mgr.event_target("process-stall", Some("agent-1"), &release);
    assert_eq!(route, TurnEventRoute::Background("stall-session".into()));
    let target = target.unwrap();
    assert!(mgr.promote_background_to_live("stall-session"));
    let check = || {
        mgr.with_tool_turn_mut(
            &target.app_sid,
            "process-stall",
            Some("agent-1"),
            target.turn_id.as_deref(),
            |_| true,
        )
    };
    assert_eq!(check(), Some(true));
    mgr.inner.lock().as_mut().unwrap().active_turn_id = Some("turn-2".into());
    assert_eq!(check(), None);
}

#[test]
fn routing_cannot_see_the_temporary_gap_during_a_busy_handoff() {
    use crate::acp_client::AcpEvent;
    use std::sync::{mpsc, Barrier};
    let mgr = Arc::new(SessionManager::new());
    let live = streaming_session(Instant::now(), |_| {});
    let barrier = Arc::new(Barrier::new(2));
    let (tx, rx) = mpsc::channel();
    let moving = mgr.focus_handoff.write();
    let worker = {
        let mgr = mgr.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            let ev = AcpEvent::ToolCall {
                tool_call_id: "w".into(),
                title: String::new(),
                kind: String::new(),
                status: "completed".into(),
                raw: json!({"status": "completed"}),
            };
            barrier.wait();
            let (route, target) = mgr.event_target("process-stall", Some("agent-1"), &ev);
            tx.send((route, target.map(|t| t.app_sid))).unwrap();
        })
    };
    barrier.wait();
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    mgr.background
        .lock()
        .insert(live.app_session_id.clone(), live);
    drop(moving);
    let (route, owner) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(route, TurnEventRoute::Background("stall-session".into()));
    assert_eq!(owner.as_deref(), Some("stall-session"));
}

#[test]
fn mirrored_child_diff_does_not_open_a_parent_tool_in_live_or_background() {
    use crate::acp_client::AcpEvent;
    let mgr = SessionManager::new();
    let update = |status: &str| AcpEvent::ToolCall {
        tool_call_id: "workerwrite".into(),
        title: String::new(),
        kind: String::new(),
        status: status.into(),
        raw: json!({
            "sessionUpdate":"tool_call_update",
            "toolCallId":"workerwrite",
            "content":[{"type":"diff","path":"child.txt","oldText":null,"newText":"A"}]
        }),
    };
    let route = |ev: &AcpEvent| mgr.event_target("process-stall", Some("agent-1"), ev).0;
    *mgr.inner.lock() = Some(streaming_session(Instant::now(), |s| {
        s.open_tool_ids.insert("parent-task".into());
    }));
    assert_eq!(route(&update("")), TurnEventRoute::Drop);
    // Status-bearing frames are independently meaningful, even for a
    // sparse stream where a start was not observed.
    assert_eq!(route(&update("failed")), TurnEventRoute::Live);
    assert_eq!(route(&update("in_progress")), TurnEventRoute::Live);
    let parent = mgr.inner.lock().take().unwrap();
    let id = parent.app_session_id.clone();
    mgr.background.lock().insert(id.clone(), parent);
    assert_eq!(route(&update("")), TurnEventRoute::Drop);
    mgr.background
        .lock()
        .get_mut(&id)
        .unwrap()
        .open_tool_ids
        .insert("workerwrite".into());
    assert_eq!(route(&update("")), TurnEventRoute::Background(id));
}
