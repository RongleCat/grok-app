use super::*;

fn reconcile_test_message(id: &str, role: &str, content: &str) -> ChatMessageStored {
    ChatMessageStored {
        id: id.into(),
        role: role.into(),
        content: content.into(),
        thought: None,
        created_at: Utc::now(),
        is_error: false,
        attachments: None,
        marker: None,
    }
}

fn reconcile_test_rows(rows: &[(&str, &str)]) -> Vec<HistoryRow> {
    rows.iter()
        .map(|(role, body)| HistoryRow {
            role: role.to_string(),
            content: body.to_string(),
            ..Default::default()
        })
        .collect()
}

#[test]
fn pending_rewind_cannot_overwrite_concurrent_append_edit_or_deletion() {
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    let prev = std::env::var_os("GROK_APP_HOME");
    std::env::set_var("GROK_APP_HOME", home.path());
    crate::paths::ensure_app_dirs().unwrap();
    let old = vec![
        reconcile_test_message("u1", "user", "keep"),
        reconcile_test_message("a1", "assistant", "before"),
        reconcile_test_message("u2", "user", "cut"),
    ];
    for change in ["append", "edit", "delete"] {
        let id = store::create_session(None, None, false).unwrap().id;
        let dir = crate::paths::session_dir(&id);
        let path = dir.join("messages.json");
        store::replace_messages(&id, &old).unwrap();
        let snapshot = rewind_fence::RewindJournal::read(&id).unwrap();
        let fence = rewind_fence::RewindFence::capture(&snapshot, 1);
        // Model a second process writing during the native rewind RPC.
        match change {
            "append" => {
                store::append_message(&id, reconcile_test_message("u3", "user", "new")).unwrap()
            }
            "edit" => {
                let mut update = old[1].clone();
                update.content = "edited".into();
                let len = fs::metadata(&path).unwrap().len();
                store::append_message(&id, update).unwrap();
                assert_eq!(fs::metadata(&path).unwrap().len(), len);
            }
            _ => fs::remove_file(&path).unwrap(),
        }
        let before = fs::read(&path).ok();
        let result = fence.replace_journal(&snapshot, 2);
        assert_eq!(
            result,
            Err("journal changed during rewind".into()),
            "{change}"
        );
        assert_eq!(fs::read(&path).ok(), before);
        assert!(!dir.join("rewind_reconcile_fence.json").exists());
    }
    match prev {
        Some(value) => std::env::set_var("GROK_APP_HOME", value),
        None => std::env::remove_var("GROK_APP_HOME"),
    }
}

#[test]
fn reconcile_disk_history_after_rewind_preserves_new_answer() {
    reconcile_disk_rewind_scenario(false, false);
}

#[test]
fn reconcile_disk_rewind_same_prompt_blocks_old_answer_and_tools_after_restart() {
    reconcile_disk_rewind_scenario(true, false);
}

#[test]
fn reconcile_disk_rewind_corrupt_history_fails_closed() {
    reconcile_disk_rewind_scenario(true, true);
}

fn reconcile_disk_rewind_scenario(same_prompt: bool, corrupt_history: bool) {
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_home = std::env::temp_dir().join(format!("grok-rewind-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&app_home).unwrap();
    std::env::set_var("GROK_APP_HOME", &app_home);
    crate::paths::ensure_app_dirs().unwrap();
    let agent_id = "rewind-reconcile-disk";
    let dir = crate::paths::agent_home_dir()
        .join("sessions")
        .join("rewind-fixture")
        .join(agent_id);
    fs::create_dir_all(&dir).unwrap();
    let mut session = store::create_session(None, Some("rewind regression".into()), false).unwrap();
    session.agent_session_id = Some(agent_id.into());
    store::update_session_meta(&session).unwrap();
    let mut settings = store::load_settings();
    settings.session_data_mode = "independent".into();
    store::save_settings(&settings).unwrap();
    let old = vec![
        reconcile_test_message("u1", "user", "keep"),
        reconcile_test_message("a1", "assistant", "kept answer"),
        reconcile_test_message("u2", "user", "removed"),
        reconcile_test_message("a2", "assistant", "obsolete answer"),
    ];
    let stale_history = old.iter()
        .map(|m| serde_json::json!({"type":m.role,"content":m.content}).to_string())
        .chain(std::iter::once(serde_json::json!({"type":"tool_result","content":"old tool output","tool_call_id":"old-tool"}).to_string()))
        .collect::<Vec<_>>().join("\n");
    fs::write(
        dir.join("chat_history.jsonl"),
        if corrupt_history {
            "invalid json"
        } else {
            &stale_history
        },
    )
    .unwrap();
    store::replace_messages(&session.id, &old).unwrap();
    let kept = store::truncate_through_user_prompt(&old, 0).unwrap();
    let snapshot = rewind_fence::RewindJournal::read(&session.id).unwrap();
    let fence = rewind_fence::RewindFence::capture(&snapshot, 1);
    fence.replace_journal(&snapshot, kept.len()).unwrap();
    // Repeated rewind unions the same exclusions and remains idempotent.
    let snapshot = rewind_fence::RewindJournal::read(&session.id).unwrap();
    rewind_fence::RewindFence::capture(&snapshot, 1)
        .replace_journal(&snapshot, kept.len())
        .unwrap();
    store::append_message(
        &session.id,
        reconcile_test_message(
            "new-u",
            "user",
            if same_prompt {
                "removed"
            } else {
                "replacement"
            },
        ),
    )
    .unwrap();
    store::append_message(
        &session.id,
        reconcile_test_message("new-a", "assistant", "fresh answer"),
    )
    .unwrap();
    // Disk flush becomes valid again after capture; fence is loaded fresh
    // from disk by reconcile, as it would be after an App restart.
    fs::write(dir.join("chat_history.jsonl"), stale_history).unwrap();
    assert_eq!(
        reconcile_journal_from_chat_history(&session.id, agent_id, None, "independent").unwrap(),
        0
    );
    let after = store::load_messages(&session.id);
    assert_eq!(after.len(), 4);
    assert_eq!(after[3].content, "fresh answer");
    if !same_prompt && !corrupt_history {
        // A genuinely new branch still gets missing-answer recovery.
        store::replace_messages(&session.id, &after[..3]).unwrap();
        fs::write(dir.join("chat_history.jsonl"),
            "{\"type\":\"user\",\"content\":\"keep\"}\n{\"type\":\"assistant\",\"content\":\"kept answer\"}\n{\"type\":\"user\",\"content\":\"replacement\"}\n{\"type\":\"assistant\",\"content\":\"recovered fresh answer\"}\n"
        ).unwrap();
        assert_eq!(
            reconcile_journal_from_chat_history(&session.id, agent_id, None, "independent")
                .unwrap(),
            1
        );
        assert_eq!(
            store::load_messages(&session.id)[3].content,
            "recovered fresh answer"
        );
    }
    std::env::remove_var("GROK_APP_HOME");
    fs::remove_dir_all(&app_home).unwrap();
}

#[test]
fn reconcile_rejects_cut_turn_even_after_new_prompt_restores_user_count() {
    let mut journal = vec![
        reconcile_test_message("u1", "user", "keep"),
        reconcile_test_message("a1", "assistant", "kept answer"),
        reconcile_test_message("u-new", "user", "replacement"),
        reconcile_test_message("a-new", "assistant", "new answer"),
    ];
    let rows = reconcile_test_rows(&[
        ("user", "keep"),
        ("assistant", "kept answer"),
        ("user", "removed"),
        ("assistant", "obsolete answer"),
    ]);
    assert_eq!(
        reconcile_history_rows(
            &mut journal,
            &rows,
            &HashMap::new(),
            &rewind_fence::RewindFence::default()
        ),
        0
    );
    assert_eq!(journal.len(), 4);
    assert_eq!(journal[3].content, "new answer");
}

#[test]
fn reconcile_does_not_match_old_prompt_as_prefix_of_replacement() {
    let mut journal = vec![reconcile_test_message("new", "user", "do more")];
    let rows = reconcile_test_rows(&[("user", "do"), ("assistant", "obsolete")]);
    assert_eq!(
        reconcile_history_rows(
            &mut journal,
            &rows,
            &HashMap::new(),
            &rewind_fence::RewindFence::default()
        ),
        0
    );
    assert_eq!(journal.len(), 1);
}

#[test]
fn reconcile_inserts_answer_in_its_turn_and_does_not_extend_another_turn() {
    let mut journal = vec![
        reconcile_test_message("u1", "user", "first"),
        reconcile_test_message("a1", "assistant", "same"),
        reconcile_test_message("u2", "user", "second"),
        reconcile_test_message("u3", "user", "third"),
    ];
    let rows = reconcile_test_rows(&[
        ("user", "first"),
        ("assistant", "same"),
        ("user", "second"),
        ("assistant", "same extended"),
        ("user", "third"),
        ("assistant", "same"),
    ]);
    assert_eq!(
        reconcile_history_rows(
            &mut journal,
            &rows,
            &HashMap::new(),
            &rewind_fence::RewindFence::default()
        ),
        2
    );
    assert_eq!(
        journal
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        vec!["first", "same", "second", "same extended", "third", "same"]
    );
    assert_eq!(
        reconcile_history_rows(
            &mut journal,
            &rows,
            &HashMap::new(),
            &rewind_fence::RewindFence::default()
        ),
        0
    );
}

#[test]
fn reconcile_accepts_bootstrapped_suffix_and_skips_stale_branch_tools() {
    let mut journal = vec![
        reconcile_test_message("u1", "user", "older bootstrap context"),
        reconcile_test_message("u2", "user", "current"),
    ];
    let mut rows = reconcile_test_rows(&[("user", "removed"), ("assistant", "stale")]);
    rows.push(HistoryRow {
        role: "tool".into(),
        content: "stale output".into(),
        tool_call_id: Some("stale-call".into()),
        ..Default::default()
    });
    rows.extend(reconcile_test_rows(&[
        ("user", "current"),
        ("assistant", "fresh"),
    ]));
    assert_eq!(
        reconcile_history_rows(
            &mut journal,
            &rows,
            &HashMap::new(),
            &rewind_fence::RewindFence::default()
        ),
        1
    );
    assert_eq!(journal.len(), 3);
    assert_eq!(journal[2].content, "fresh");
}

#[test]
fn reused_tool_ids_match_their_prompt_inputs_and_failures_on_reload() {
    let dir = std::env::temp_dir().join(format!("grok-tool-ids-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let history = dir.join("chat_history.jsonl");
    let updates = dir.join("updates.jsonl");
    fs::write(
        &history,
        r#"{"type":"user","content":"gone"}
{"type":"tool_result","tool_call_id":"call_3","content":"stale result"}
{"type":"user","content":"first"}
{"type":"tool_result","tool_call_id":"call_3","content":"permission denied"}
{"type":"user","content":"second"}
{"type":"tool_result","tool_call_id":"call_3","content":"file contains the text permission denied"}
{"type":"tool_result","tool_call_id":"call_4","content":"error","is_error":true}
"#,
    )
    .unwrap();
    fs::write(&updates, r#"{"params":{"update":{"sessionUpdate":"tool_call","toolCallId":"call_3","title":"write","rawInput":{"path":"gone.txt"}}}}
{"params":{"update":{"sessionUpdate":"tool_call","toolCallId":"call_3","title":"write","rawInput":{"path":"first.txt"}}}}
{"params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"call_3","status":"failed","_meta":{"toolNotRun":"rejected"}}}}
{"params":{"update":{"sessionUpdate":"tool_call","toolCallId":"call_3","title":"write","rawInput":{"path":"second.txt"}}}}
{"params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"call_3","status":"completed"}}}
{"params":{"update":{"sessionUpdate":"tool_call","toolCallId":"call_4","title":"write","rawInput":{"path":"third.txt"}}}}
"#).unwrap();
    let rows = parse_chat_history_rows(&history).unwrap();
    let tools = load_tool_calls_from_updates(&updates, &dir.join("events.jsonl"));
    fs::remove_dir_all(&dir).unwrap();
    let mut journal = vec![
        reconcile_test_message("first-id", "user", "first"),
        reconcile_test_message("tool-call_3", "tool", "tool_step|completed|tool|tool"),
        reconcile_test_message("second-id", "user", "second"),
    ];
    let fence = rewind_fence::RewindFence::default();
    assert_eq!(
        reconcile_history_rows(&mut journal, &rows, &tools, &fence),
        3
    );
    assert_eq!(
        reconcile_history_rows(&mut journal, &rows, &tools, &fence),
        0
    );
    assert_eq!(journal.len(), 5);
    assert_eq!(journal[1].id, "tool-call_3");
    assert!(journal[1].is_error);
    assert!(journal[1]
        .content
        .starts_with("tool_step|failed|write|write\ninput:first.txt"));
    assert_eq!(journal[3].id, "tool-call_3::turn:second-id");
    assert!(!journal[3].is_error);
    assert!(journal[3]
        .content
        .starts_with("tool_step|completed|write|write\ninput:second.txt"));
    assert!(journal[4].is_error);
    assert!(journal[4]
        .content
        .starts_with("tool_step|failed|write|write\ninput:third.txt"));
    assert!(journal.iter().all(|m| !m.content.contains("gone.txt")));

    // A truncated update log must not attach another occurrence's path.
    let mut truncated = tools;
    truncated.get_mut("call_3").unwrap().pop();
    let mut empty = vec![reconcile_test_message("second-id", "user", "second")];
    reconcile_history_rows(&mut empty, &rows, &truncated, &fence);
    assert!(!empty[1].content.contains("input:"));
}

#[test]
fn reconcile_restores_attachments_to_the_matching_prompt_occurrence() {
    let mut journal = vec![
        reconcile_test_message("u0", "user", "show"),
        reconcile_test_message("u1", "user", "show this"),
        reconcile_test_message("u2", "user", "show this"),
        reconcile_test_message("u3", "user", "last"),
    ];
    let rows = reconcile_test_rows(&[
        ("user", "show this"),
        ("assistant", "first"),
        ("user", "show this\n\n@/tmp/photo.png"),
        ("assistant", "second"),
        ("user", "last"),
        ("assistant", "third"),
    ]);
    let fence = rewind_fence::RewindFence::default();
    assert_eq!(
        reconcile_history_rows(&mut journal, &rows, &HashMap::new(), &fence),
        4
    );
    assert!(
        journal[0].attachments.is_none(),
        "partial text is not a match"
    );
    assert!(
        journal[1].attachments.is_none(),
        "earlier duplicate has no file"
    );
    assert_eq!(journal[2].content, "first");
    assert_eq!(journal[3].id, "u2");
    assert_eq!(
        journal[3].attachments.as_ref().unwrap()[0].path,
        "/tmp/photo.png"
    );
    assert_eq!(journal[4].content, "second");
    assert_eq!(journal[5].id, "u3");
    assert_eq!(journal[6].content, "third");
    assert_eq!(
        reconcile_history_rows(&mut journal, &rows, &HashMap::new(), &fence),
        0
    );
}

#[test]
fn history_reader_handles_large_lines_partial_json_and_invalid_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat_history.jsonl");
    let reply = "多行内容\n".repeat(12_000);
    let line = serde_json::json!({"type":"assistant","content":reply}).to_string();
    fs::write(&path, format!("\r\n{line}\r\n{{\"type\":")).unwrap();
    let rows = parse_chat_history_rows(&path).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].content, reply.trim());
    let mut bytes = line.into_bytes();
    bytes.extend_from_slice(b"\n\xff");
    fs::write(&path, bytes).unwrap();
    assert!(parse_chat_history_rows(&path).is_err());
}

#[test]
fn incomplete_update_log_does_not_mix_partial_calls_with_event_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    let updates = dir.path().join("updates.jsonl");
    fs::write(
        &events,
        r#"{"type":"tool_started","tool_call_id":"old","tool_name":"read"}"#,
    )
    .unwrap();
    let mut bytes = br#"{"params":{"update":{"sessionUpdate":"tool_call","toolCallId":"live","title":"write"}}}"#.to_vec();
    bytes.extend_from_slice(b"\n\xff");
    fs::write(&updates, bytes).unwrap();
    let calls = load_tool_calls_from_updates(&updates, &events);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls["old"][0].name, "read");
}
