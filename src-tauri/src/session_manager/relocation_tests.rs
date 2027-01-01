// Included in control::recycle_tests to use its ready-session fixture.
fn with_relocation_project(test: impl FnOnce(&SessionManager, store::Project, String)) {
    let _scope = crate::path_scope::TEST_LOCK.blocking_lock();
    let _guard = crate::paths::APP_HOME_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("grok-project-relocate-{}", uuid::Uuid::new_v4()));
    let old = dir.join("old");
    let target = dir.join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let previous = std::env::var_os("GROK_APP_HOME");
    std::env::set_var("GROK_APP_HOME", dir.join("app"));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let project = store::add_project(old.to_string_lossy().into_owned(), true).unwrap();
        test(
            &SessionManager::new(),
            project,
            target.to_string_lossy().into_owned(),
        );
    }));
    if let Some(home) = previous {
        std::env::set_var("GROK_APP_HOME", home);
    } else {
        std::env::remove_var("GROK_APP_HOME");
    }
    let _ = std::fs::remove_dir_all(dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn relocation_chat(id: &str, project: &store::Project) -> LiveSession {
    let mut s = ready_session(id, id, id, "official");
    s.meta.project_id = Some(project.id.clone());
    s.project_path = Some(project.path.clone());
    s.acp = Some(AcpClient::test_stub(true));
    s.backend = "grok_agent_stdio".into();
    s
}

#[test]
fn restoring_a_fork_keeps_its_route_but_never_writes_in_the_source_checkout() {
    with_relocation_project(|mgr, old, target| {
        let new = store::add_project(target.clone(), true).unwrap();
        let mut parent = relocation_chat("parent", &old).meta;
        parent.provider_id = Some("custom-grok".into());
        parent.worktree_path = Some(old.path.clone());
        parent.worktree_branch = Some("old-branch".into());
        parent.is_worktree_session = true;
        parent.workspace_id = Some("old-roots".into());
        parent.workspace_root_snapshot = Some(old.path.clone());
        parent.workspace_capability = Some("extra_write_active".into());
        store::save_sessions_index(&[parent]).unwrap();
        let fork = store::fork_session("parent", None, None, true).unwrap();
        assert_eq!(fork.worktree_path.as_ref(), Some(&old.path));
        assert_eq!(fork.workspace_id.as_deref(), Some("old-roots"));
        let bind = |pid| {
            tauri::async_runtime::block_on(mgr.rebind_session_project(
                None,
                &fork.id,
                Some(pid),
                true,
            ))
            .unwrap()
        };
        let same = bind(old.id.clone());
        assert!(same.is_worktree_session);
        let moved = bind(new.id.clone());
        assert_eq!(moved.provider_id.as_deref(), Some("custom-grok"));
        assert_eq!(moved.agent_session_id.as_deref(), Some("parent"));
        assert!(moved.fork_agent_session);
        assert!(!moved.is_worktree_session);
        assert!(moved.worktree_path.is_none() && moved.worktree_branch.is_none());
        assert!(moved.workspace_id.is_none() && moved.workspace_root_snapshot.is_none());
        assert!(moved.workspace_capability.is_none());
        let cwd = crate::session_manager::connect::session_cwd(
            Some(&new),
            moved.worktree_path.as_deref(),
            Some(&old.path),
        )
        .unwrap();
        std::fs::write(std::path::Path::new(cwd).join("edited.txt"), "ok").unwrap();
        assert!(std::path::Path::new(&target).join("edited.txt").is_file());
        assert!(!std::path::Path::new(&old.path).join("edited.txt").exists());
        let original = store::load_sessions_index()
            .into_iter()
            .find(|s| s.id == "parent")
            .unwrap();
        assert_eq!(original.worktree_path, Some(old.path));
        assert_eq!(original.workspace_id.as_deref(), Some("old-roots"));
    });
}

#[test]
fn moving_a_live_chat_detaches_old_approvals_and_survives_a_late_stream_flush() {
    with_relocation_project(|mgr, old, target| {
        let new = store::add_project(target.clone(), true).unwrap();
        let mut live = relocation_chat("live", &old);
        live.allow_cache.allow("write".into());
        live.meta.workspace_id = Some(crate::workspace_store::UNBOUND_WORKSPACE_ID.into());
        live.meta.fork_rewind_prompt_index = Some(3);
        store::save_sessions_index(&[live.meta.clone()]).unwrap();
        let mut previous = relocation_chat("live", &old);
        previous.stream_buf.push_str("last answer");
        let pending =
            SessionManager::prepare_stream_journal_flush(&mut previous, true, false).unwrap();
        *mgr.inner.lock() = Some(live);
        let moved = tauri::async_runtime::block_on(mgr.rebind_session_project(
            None,
            "live",
            Some(new.id.clone()),
            false,
        ))
        .unwrap();
        assert_eq!(mgr.snapshot().project_path, Some(target));
        {
            let slot = mgr.inner.lock();
            let shell = slot.as_ref().unwrap();
            assert!(shell.acp.is_none());
            assert!(!shell.allow_cache.is_allowed("write"));
        }
        SessionManager::commit_stream_journal_flush(pending);
        assert_eq!(store::load_messages("live")[0].content, "last answer");
        let persisted = store::load_sessions_index().remove(0);
        assert_eq!(persisted.project_id, Some(new.id));
        assert_eq!(
            persisted.workspace_id.as_deref(),
            Some(crate::workspace_store::UNBOUND_WORKSPACE_ID)
        );
        assert!(persisted.agent_session_id.is_none());
        assert!(persisted.fork_rewind_prompt_index.is_none());
        assert_eq!(persisted.updated_at, moved.updated_at);
    });
}

#[test]
fn restoring_a_parked_chat_waits_for_children_and_invalidates_only_its_process() {
    use crate::acp_client::{parse_subagent_update, AcpEvent};
    with_relocation_project(|mgr, old, target| {
        let new = store::add_project(target, true).unwrap();
        let parked = relocation_chat("parked", &old);
        let acp = parked.acp.as_ref().unwrap().clone();
        let note = |kind| {
            let Some(AcpEvent::Subagent(update)) =
                parse_subagent_update(kind, &serde_json::json!({"subagent_id":"child"}))
            else {
                panic!("subagent update");
            };
            acp.note_subagent("parked", &update);
        };
        store::save_sessions_index(std::slice::from_ref(&parked.meta)).unwrap();
        *mgr.inner.lock() = Some(parked);
        mgr.try_park_live().unwrap();
        *mgr.inner.lock() = Some(relocation_chat("other", &old));
        let restore = || {
            tauri::async_runtime::block_on(mgr.rebind_session_project(
                None,
                "parked",
                Some(new.id.clone()),
                true,
            ))
        };
        note("subagent_spawned");
        assert_eq!(restore().unwrap_err(), "session_move_busy");
        assert!(mgr.parked.lock().contains_key("parked"));
        assert_eq!(
            store::load_sessions_index()[0].project_id.as_ref(),
            Some(&old.id)
        );
        note("subagent_finished");
        restore().unwrap();
        assert!(mgr.unpark_to_live("parked").is_none());
        assert_eq!(mgr.snapshot().session_id.as_deref(), Some("other"));
        assert!(mgr
            .inner
            .lock()
            .as_ref()
            .unwrap()
            .acp
            .as_ref()
            .unwrap()
            .is_alive());
    });
}

#[test]
fn move_rechecks_background_turns_under_the_connect_guard_before_changing_folders() {
    with_relocation_project(|mgr, old, target| {
        let new = store::add_project(target, true).unwrap();
        let background = relocation_chat("bg", &old);
        store::save_sessions_index(std::slice::from_ref(&background.meta)).unwrap();
        mgr.background.lock().insert("bg".into(), background);
        tauri::async_runtime::block_on(async {
            let guard = mgr.connect_lock.lock().await;
            let bind = |id| mgr.rebind_session_project(None, "bg", Some(id), false);
            let mut moving = Box::pin(bind(new.id.clone()));
            tokio::select! {
                biased;
                _ = &mut moving => panic!("move passed a concurrent turn open"),
                _ = tokio::task::yield_now() => {}
            }
            mgr.background
                .lock()
                .get_mut("bg")
                .unwrap()
                .prompt_in_flight = true;
            drop(guard);
            assert_eq!(moving.await.unwrap_err(), "session_move_busy");
            assert!(bind(old.id.clone()).await.is_ok());
            mgr.background
                .lock()
                .get_mut("bg")
                .unwrap()
                .prompt_in_flight = false;
            mgr.pending_fast_sends.lock().insert("bg".into(), false);
            assert_eq!(bind(new.id).await.unwrap_err(), "session_move_busy");
            mgr.pending_fast_sends.lock().clear();
            assert!(bind("missing-project".into()).await.is_err());
        });
        assert_eq!(
            store::load_sessions_index()[0].project_id.as_ref(),
            Some(&old.id)
        );
        assert!(mgr.background.lock()["bg"].acp.as_ref().unwrap().is_alive());
    });
}

#[test]
fn relocation_detaches_warm_and_live_and_rejects_a_stale_connect_hint() {
    with_relocation_project(|mgr, old, target| {
        let parked = relocation_chat("parked", &old);
        let mut live = relocation_chat("live", &old);
        live.meta.worktree_path = Some(old.path.clone());
        live.meta.worktree_branch = Some("old-branch".into());
        live.meta.is_worktree_session = true;
        let mut cold = relocation_chat("cold", &old).meta;
        cold.fork_agent_session = true;
        cold.fork_rewind_prompt_index = Some(3);
        let mut other = relocation_chat("other", &old);
        other.meta.project_id = None;
        other.prompt_in_flight = true;
        store::save_sessions_index(&[
            parked.meta.clone(),
            live.meta.clone(),
            cold,
            other.meta.clone(),
        ])
        .unwrap();
        *mgr.inner.lock() = Some(parked);
        mgr.try_park_live().unwrap();
        assert!(mgr.parked.lock().contains_key("parked"));
        *mgr.inner.lock() = Some(live);
        mgr.background.lock().insert("other".into(), other);

        let updated =
            tauri::async_runtime::block_on(mgr.relocate_project(None, &old.id, target.clone()))
                .unwrap();
        assert!(mgr.unpark_to_live("parked").is_none());
        assert!(mgr.inner.lock().as_ref().unwrap().acp.is_none());
        assert!(mgr
            .inner
            .lock()
            .as_ref()
            .unwrap()
            .meta
            .worktree_path
            .is_none());
        assert_eq!(
            mgr.snapshot().project_path.as_deref(),
            Some(target.as_str())
        );
        assert!(mgr.session_is_busy("other"));
        let rows = store::load_sessions_index();
        assert_eq!(rows.len(), 4);
        for row in rows {
            if row.id == "other" {
                assert_eq!(row.agent_session_id.as_deref(), Some("other"));
                continue;
            }
            assert!(row.agent_session_id.is_none());
            assert!(!row.fork_agent_session && row.fork_rewind_prompt_index.is_none());
            assert!(
                row.worktree_path.is_none()
                    && row.worktree_branch.is_none()
                    && !row.is_worktree_session
            );
            assert_eq!(
                crate::session_manager::connect::session_cwd(
                    Some(&updated),
                    row.worktree_path.as_deref(),
                    Some(&old.path)
                ),
                Some(target.as_str())
            );
        }
    });
}

#[test]
fn relocation_index_write_failure_restores_even_a_missing_project_directory() {
    with_relocation_project(|mgr, old, target| {
        let s = relocation_chat("live", &old);
        store::save_sessions_index(std::slice::from_ref(&s.meta)).unwrap();
        *mgr.inner.lock() = Some(s);
        std::fs::remove_dir(&old.path).unwrap();
        // Fail opening the sidecar without relying on OS permission bits.
        let lock = crate::store_lock::lock_path_for(&crate::paths::sessions_index_file());
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        let result = tauri::async_runtime::block_on(mgr.relocate_project(None, &old.id, target));
        assert!(result.is_err());
        assert_eq!(store::load_projects()[0].path, old.path);
        assert_eq!(
            store::load_sessions_index()[0].agent_session_id.as_deref(),
            Some("live")
        );
        assert!(mgr
            .inner
            .lock()
            .as_ref()
            .unwrap()
            .acp
            .as_ref()
            .unwrap()
            .is_alive());
    });
}

#[test]
fn relocation_waits_for_the_turn_open_guard_before_checking_busy() {
    with_relocation_project(|mgr, old, target| {
        *mgr.inner.lock() = Some(relocation_chat("live", &old));
        tauri::async_runtime::block_on(async {
            let guard = mgr.connect_lock.lock().await;
            let mut relocation = Box::pin(mgr.relocate_project(None, &old.id, target));
            tokio::select! {
                biased;
                _ = &mut relocation => panic!("relocation passed an in-flight turn open"),
                _ = tokio::task::yield_now() => {}
            }
            mgr.inner.lock().as_mut().unwrap().prompt_in_flight = true;
            drop(guard);
            assert_eq!(relocation.await.unwrap_err(), "agent_busy");
        });
        assert_eq!(store::load_projects()[0].path, old.path);
    });
}

#[test]
fn relocation_busy_failure_and_same_path_keep_the_old_process_and_resume_id() {
    with_relocation_project(|mgr, old, target| {
        let mut bg = relocation_chat("bg", &old);
        bg.open_tool_ids.insert("running".into());
        store::save_sessions_index(&[bg.meta.clone()]).unwrap();
        mgr.background.lock().insert("bg".into(), bg);
        let relocate =
            |path| tauri::async_runtime::block_on(mgr.relocate_project(None, &old.id, path));
        assert_eq!(relocate(target.clone()).unwrap_err(), "agent_busy");
        assert!(relocate(old.path.clone()).is_ok());
        mgr.background
            .lock()
            .get_mut("bg")
            .unwrap()
            .open_tool_ids
            .clear();
        mgr.pending_fast_sends.lock().insert("bg".into(), false);
        assert_eq!(relocate(target.clone()).unwrap_err(), "agent_busy");
        mgr.pending_fast_sends.lock().clear();
        assert!(relocate(format!("{target}/missing")).is_err());
        store::add_project(target.clone(), true).unwrap();
        assert!(relocate(target).is_err());
        assert_eq!(
            store::load_projects()
                .iter()
                .find(|p| p.id == old.id)
                .unwrap()
                .path,
            old.path
        );
        assert_eq!(
            store::load_sessions_index()[0].agent_session_id.as_deref(),
            Some("bg")
        );
        assert!(mgr.background.lock()["bg"].acp.as_ref().unwrap().is_alive());
    });
}

#[test]
fn relocation_keeps_an_independent_worktree_and_unbound_connect_hint() {
    with_relocation_project(|mgr, old, target| {
        let mut row = relocation_chat("linked", &old).meta;
        let linked = std::path::Path::new(&old.path).with_file_name("linked");
        std::fs::create_dir_all(&linked).unwrap();
        row.worktree_path = Some(linked.to_string_lossy().into_owned());
        row.worktree_branch = Some("feature".into());
        row.is_worktree_session = true;
        store::save_sessions_index(&[row.clone()]).unwrap();
        let updated =
            tauri::async_runtime::block_on(mgr.relocate_project(None, &old.id, target)).unwrap();
        let saved = store::load_sessions_index().pop().unwrap();
        assert_eq!(saved.worktree_path, row.worktree_path);
        assert!(saved.is_worktree_session);
        assert_eq!(
            crate::session_manager::connect::session_cwd(
                Some(&updated),
                saved.worktree_path.as_deref(),
                Some(&old.path)
            ),
            row.worktree_path.as_deref()
        );
        assert_eq!(
            crate::session_manager::connect::session_cwd(None, None, Some(&old.path)),
            Some(old.path.as_str())
        );
    });
}

#[test]
fn relocation_waits_for_a_parked_parents_last_child() {
    use crate::acp_client::{parse_subagent_update, AcpEvent};
    with_relocation_project(|mgr, old, target| {
        let s = relocation_chat("parent", &old);
        let acp = s.acp.clone().unwrap();
        let note = |kind| {
            let Some(AcpEvent::Subagent(sub)) =
                parse_subagent_update(kind, &serde_json::json!({"subagent_id":"worker"}))
            else {
                panic!("missing child event")
            };
            acp.note_subagent("parent", &sub);
        };
        *mgr.inner.lock() = Some(s);
        note("subagent_spawned");
        mgr.try_park_live().unwrap();
        let relocate =
            || tauri::async_runtime::block_on(mgr.relocate_project(None, &old.id, target.clone()));
        assert_eq!(relocate().unwrap_err(), "agent_busy");
        assert_eq!(store::load_projects()[0].path, old.path);
        assert!(mgr.parked.lock().contains_key("parent"));
        note("subagent_finished");
        assert_eq!(relocate().unwrap().path, target);
    });
}
