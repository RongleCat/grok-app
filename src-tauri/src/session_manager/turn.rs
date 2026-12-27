//! User turn: send, interject, stop.

use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};
use uuid::Uuid;

use crate::acp_client::{AcpClient, AskUserOutcome, PermissionOutcome};
use crate::error::{AgentError, AgentErrorCode};
use crate::mock_acp::{self, StreamChunk};
use crate::session_fsm::SessionState;
use crate::store::{self, ChatMessageStored, MessageAttachmentStored};

use super::continuity_gate;
use super::recovery::recovery_epoch_is_current;
use super::*;

/// 内部发送请求把隐藏续跑与恢复栅栏绑定，避免两者被错误地拆分传递。
struct SendMessageRequest<'a> {
    text: String,
    display_text: Option<String>,
    attachments: Option<Vec<MessageAttachmentStored>>,
    session_id: Option<String>,
    injected_origin: Option<&'a str>,
    recovery_fence: Option<(String, u64)>,
}

impl SessionManager {
    pub async fn send_message(
        self: &Arc<Self>,
        app: AppHandle,
        text: String,
        display_text: Option<String>,
        attachments: Option<Vec<MessageAttachmentStored>>,
        session_id: Option<String>,
    ) -> Result<SessionSnapshot, String> {
        self.send_message_inner(
            app,
            SendMessageRequest {
                text,
                display_text,
                attachments,
                session_id,
                injected_origin: None,
                recovery_fence: None,
            },
        )
        .await
    }

    /// Send a Host-injected turn (retry after error): the journal row is marked
    /// `auto_wake` so Grok App hides the prompt while the answer stays visible.
    pub async fn send_message_injected(
        self: &Arc<Self>,
        app: AppHandle,
        text: String,
        display_text: Option<String>,
        attachments: Option<Vec<MessageAttachmentStored>>,
        session_id: Option<String>,
        origin: &str,
    ) -> Result<SessionSnapshot, String> {
        self.send_message_inner(
            app,
            SendMessageRequest {
                text,
                display_text,
                attachments,
                session_id,
                injected_origin: Some(origin),
                recovery_fence: None,
            },
        )
        .await
    }

    pub(super) async fn send_message_recovery(
        self: &Arc<Self>,
        app: AppHandle,
        session_id: String,
        text: String,
        expected_turn_id: String,
        expected_epoch: u64,
    ) -> Result<SessionSnapshot, String> {
        self.send_message_inner(
            app,
            SendMessageRequest {
                text,
                display_text: Some("Continue from the interrupted turn.".into()),
                attachments: None,
                session_id: Some(session_id),
                injected_origin: Some("retry_continue"),
                recovery_fence: Some((expected_turn_id, expected_epoch)),
            },
        )
        .await
    }

    async fn send_message_inner(
        self: &Arc<Self>,
        app: AppHandle,
        request: SendMessageRequest<'_>,
    ) -> Result<SessionSnapshot, String> {
        let SendMessageRequest {
            text,
            display_text,
            attachments,
            session_id,
            injected_origin,
            recovery_fence,
        } = request;
        if let Some(target) = session_id.as_deref() {
            if injected_origin.is_none() {
                self.turn_recovery_counts.lock().remove(target);
            }
        }
        let text = text.trim().to_string();
        // Journal stores UI form when provided (skill / attached-chat tokens).
        // Do not wholesale-trim display: that drops leading/trailing blank lines the user
        // typed. Empty-check uses trim; payload keeps internal + intentional edge blanks.
        let mut journal_content = display_text
            .and_then(|s| {
                let s = s.replace("\r\n", "\n").replace('\r', "\n");
                if s.trim().is_empty() {
                    None
                } else {
                    Some(s)
                }
            })
            .unwrap_or_else(|| text.clone());
        let attached = crate::session_attach::extract_attached_chats(&journal_content);
        let stripped_text = crate::session_attach::strip_chat_tokens(&text);
        if stripped_text.is_empty() && attached.is_empty() {
            return Err("empty message".into());
        }
        // User file/image cards — structured field is primary for history cards.
        // Also dual-write `@/abs/path` sole-lines into content so reload can recover
        // cards even if an older reader ignores the attachments field (FE strips
        // those lines via parseAttachmentsFromContent for the bubble body).
        let journal_attachments = attachments.filter(|items| !items.is_empty());
        if let Some(ref atts) = journal_attachments {
            grant_journal_attachment_paths(atts);
            journal_content = append_journal_attachment_refs(journal_content, atts);
        }
        let journal_prompt_digest =
            crate::continuity::journal_prompt_digest(&journal_content, &journal_attachments);
        // Current-turn images go to the model as native ACP image blocks below.

        // Serialize against connect for the whole focus + turn-open window, so
        // the slot cannot move between the target check and `begin_stream`.
        let Some(_focus_guard) = self
            .try_lock_connect(Duration::from_secs(CONNECT_WALL_CLOCK_SECS))
            .await
        else {
            return Err(format!(
                "{}: {}",
                AgentErrorCode::ConnectFailed.as_str(),
                connect_gave_up_reason(false)
            ));
        };
        let recovery_target = session_id
            .clone()
            .or_else(|| self.inner.lock().as_ref().map(|s| s.app_session_id.clone()));
        if let Some((expected_turn_id, expected_epoch)) = recovery_fence.as_ref() {
            let target = recovery_target.as_deref().unwrap_or("");
            let current_epoch = self.turn_recovery_epoch.lock().get(target).copied();
            let valid = recovery_epoch_is_current(current_epoch, *expected_epoch)
                && self
                    .with_session_mut(target, |s| {
                        s.active_turn_id.as_deref() == Some(expected_turn_id.as_str())
                            && !s.prompt_in_flight
                    })
                    .unwrap_or(false);
            if !valid {
                return Err("TURN_CANCELLED: automatic recovery is stale".into());
            }
        }
        // Consume a respawn queued by an idle-state effort/policy switch
        // BEFORE the prompt lands on the stale ACP. Hot-switch is async by
        // design (never interrupts a running turn), but once the chat is
        // idle the queued respawn must take effect: flush detaches the old
        // process only when idle, and this send then cold-spawns with the
        // new flags (connect lock already held here).
        let flush_target = session_id
            .clone()
            .or_else(|| self.inner.lock().as_ref().map(|s| s.app_session_id.clone()));
        if let Some(target) = flush_target.as_deref() {
            self.flush_pending_soft_respawn_during_connect(&app, target)
                .await;
        }
        if let Some(target) = session_id.as_deref() {
            match self.ensure_promptable_session(&app, target) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(format!(
                        "{}: chat {target} has no live agent process — reconnect and retry",
                        AgentErrorCode::ConnectFailed.as_str()
                    ));
                }
                Err(e) => return Err(format!("{}: {}", e.code.as_str(), e.message)),
            }
        }

        // Open the turn on the target wherever it sits (live **or** background).
        // Multi-window: a secondary send must not require stealing the live focus
        // from a main-window mid-turn when the target already has a warm agent.
        let target_sid = recovery_target;
        let Some(app_sid) = target_sid else {
            return Err("no active session".into());
        };
        // The turn runner takes this arm while it writes the user row. Drop
        // clears it when the send fails before journaling, so a failed retry
        // cannot leak the marker onto the user's next turn.
        let _injected = injected_origin
            .map(str::trim)
            .filter(|o| !o.is_empty())
            .map(|origin| crate::injected_prompts::ArmedSend::hold(&app_sid, origin));

        // 所有模型请求都先经过同一连续性门核验或恢复 Agent 上下文。
        // 在 `connect_lock` 下执行，确保核验与 dispatch 之间 warm slot 不会切换。
        let continuity = continuity_gate::prepare_continuity_send(self, &app_sid).await?;
        let pending_prompt_id = continuity.pending_prompt_id;
        let bootstrap_body = continuity.bootstrap.map(|bundle| bundle.body);
        let has_bootstrap = bootstrap_body.is_some();
        // A task session reads what changed underneath it before this turn.
        let task_catch_up = crate::task_notices::turn_start_catch_up(&app_sid);

        // A delayed reconcile from the preceding turn performs a journal
        // read-modify-write. Keep this user append mutually exclusive with
        // each reconcile attempt so neither can overwrite the other's rows.
        // Capture this send's `/goal` before attach, history, or the lookup
        // hint are prepended. Those blocks can contain the same line.
        let (goal_cmd, request_text) = detach_current_goal_command(&stripped_text);
        // Build native image blocks from THIS turn's text + image attachments only.
        // Bootstrap history keeps its `@image` text refs untouched.
        let native_images = {
            let req = request_text.clone();
            let atts = journal_attachments.clone();
            tokio::task::spawn_blocking(move || {
                crate::models_aux::build_native_image_prompt(&req, atts.as_deref())
            })
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(target: "session", "native image read task failed: {e}");
                crate::models_aux::build_native_image_prompt(
                    &request_text,
                    journal_attachments.as_deref(),
                )
            })
        };
        if native_images.has_images() {
            tracing::info!(
                session = %app_sid,
                images = native_images.image_blocks.len(),
                "attaching native image blocks to session/prompt"
            );
        }
        let native_image_blocks = native_images.image_blocks.clone();
        let journal_lock = self.post_turn_journal_lock(&app_sid);
        let journal_guard = journal_lock.lock().await;
        let open = self.with_session_mut(&app_sid, |s| {
            if let Some((expected_turn_id, expected_epoch)) = recovery_fence.as_ref() {
                let current_epoch = self
                    .turn_recovery_epoch
                    .lock()
                    .get(&s.app_session_id)
                    .copied();
                if !recovery_epoch_is_current(current_epoch, *expected_epoch)
                    || s.active_turn_id.as_deref() != Some(expected_turn_id.as_str())
                    || s.prompt_in_flight
                {
                    return Err("TURN_CANCELLED: automatic recovery is stale".to_string());
                }
            }
            if let Some(target) = session_id.as_deref() {
                if s.app_session_id != target {
                    return Err(format!(
                        "{}: chat {target} lost focus before send — retry",
                        AgentErrorCode::ConnectFailed.as_str()
                    ));
                }
            }
            // One prompt per chat at a time. The FSM alone is not enough: an
            // early prompt_complete Readies it while the agent is still working,
            // and a second `session/prompt` would then be dispatched into a busy
            // agent (the CLI rejects it as `task_already_running`).
            if s.prompt_in_flight {
                return Err(format!(
                    "{}: chat {} is still running its previous turn",
                    AgentErrorCode::ConnectFailed.as_str(),
                    s.app_session_id
                ));
            }

            let mut agent_prompt = crate::session_attach::agent_prompt_after_attach(
                &native_images.text,
                &attached,
                &s.app_session_id,
                &crate::session_attach::StoreAttachJournal,
            )
            .map_err(|e| e.to_string())?;
            if !attached.is_empty() && agent_prompt.len() > stripped_text.len() {
                tracing::info!(
                    "attached chat context ({} chars, {} id(s)) for session {}",
                    agent_prompt.len().saturating_sub(stripped_text.len()),
                    attached.len(),
                    s.app_session_id
                );
            }

            s.fsm.begin_stream().map_err(|e| e.to_string())?;
            if recovery_fence.is_some() {
                self.turn_recoveries.lock().remove(&s.app_session_id);
            } else {
                self.cancel_turn_recovery(&app, &s.app_session_id);
                self.bump_turn_recovery_epoch(&s.app_session_id);
            }
            s.prompt_in_flight = true;
            s.sent_prompt_this_visit = true;
            // This send owns the turn. A late workflow `turn_completed` must
            // not finish it. The follow-up arm is a process-lifetime slot.
            crate::workflow_followup::disarm(&s.app_session_id);
            Self::touch_stream_progress_locked(s);
            let turn_id = Uuid::new_v4().to_string();
            s.active_turn_id = Some(turn_id.clone());
            crate::turn_lease::begin_active(
                &s.app_session_id,
                s.meta.agent_session_id.as_deref(),
                Some(turn_id.as_str()),
            );
            s.stream_message_id_locked = false;
            let mid = Uuid::new_v4().to_string();
            s.streaming_message_id = Some(mid.clone());
            s.stream_buf.clear();
            s.stream_thought.clear();
            s.stream_last_was_assistant = false;
            s.stream_attachments.clear();
            s.journal_throttle.reset();
            s.last_stall_emit = None;
            s.open_tool_ids.clear();
            s.open_tool_seen_at.clear();
            s.terminal_tool_ids.clear();
            s.deferred_prompt_complete = None;
            s.stall_soft_emits = 0;
            s.saw_model_output = false;
            Self::clear_provider_retry_memory(s);
            s.tools_this_turn = 0;

            if let Some(context) = bootstrap_body.as_deref() {
                agent_prompt = format!("{context}\n{agent_prompt}");
                tracing::info!(
                    "history bootstrap attached ({} chars) for session {}",
                    context.len(),
                    s.app_session_id
                );
            }
            // P2: steer session-by-UUID lookups to App/agent-home roots (avoid home-wide find).
            if let Some(hint) = session_lookup_host_hint(&stripped_text) {
                agent_prompt = format!("{hint}\n{agent_prompt}");
            }
            if let Some(catch_up) = task_catch_up.as_deref() {
                agent_prompt = format!("{catch_up}\n\n{agent_prompt}");
            }

            // Disk persistence is done below, outside this session-map lock:
            // `store::append_message` polls a cross-process file lock (up to
            // ~3s in shared GROK_HOME mode) and must not freeze event pumping.
            let user_row = ChatMessageStored {
                id: pending_prompt_id.clone(),
                role: "user".into(),
                content: journal_content.clone(),
                thought: None,
                created_at: chrono::Utc::now(),
                is_error: false,
                attachments: journal_attachments.clone(),
                // A prompt the Host injected (PR-monitor wake, external send) is
                // not the user speaking: `dispatch_turn` armed this chat just
                // before sending, and taking the arm is what marks the row.
                marker: crate::injected_prompts::take_armed_marker(&s.app_session_id),
            };
            // Sidebar recency: last activity, not last click. Pin stays organizational.
            s.meta.updated_at = user_row.created_at;
            Ok((
                s.backend.clone(),
                s.app_session_id.clone(),
                s.acp.clone(),
                s.meta.agent_session_id.clone(),
                agent_prompt,
                mid,
                turn_id,
                user_row,
                s.meta.clone(),
            ))
        });
        drop(journal_guard);
        let (
            backend,
            app_sid,
            acp,
            agent_sid,
            agent_prompt,
            message_id,
            turn_id,
            user_row,
            meta_for_disk,
        ) = match open {
            Some(Ok(v)) => v,
            Some(Err(e)) => {
                self.emit_for_session(&app, &app_sid);
                return Err(e);
            }
            None => {
                return Err(format!(
                    "{}: chat {app_sid} has no live agent process — reconnect and retry",
                    AgentErrorCode::ConnectFailed.as_str()
                ));
            }
        };
        // Persist the user-facing turn before dispatching the prompt, off the
        // session lock and off the async worker. A failed journal write must
        // not leave the runtime in Streaming with an unreconstructable prompt.
        let persist_result = {
            let sid = app_sid.clone();
            let row = user_row.clone();
            let meta = meta_for_disk.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                store::append_message(&sid, row)?;
                if let Err(e) = store::update_session_meta(&meta) {
                    tracing::warn!(
                        session = %sid,
                        "turn-start session metadata update failed after user journal: {e}"
                    );
                }
                Ok(())
            })
            .await
            .unwrap_or_else(|e| Err(format!("journal persist task failed: {e}")))
        };
        if let Err(e) = persist_result {
            self.with_session_mut(&app_sid, |s| {
                let _ = s.fsm.end_stream();
                s.prompt_in_flight = false;
                crate::turn_lease::clear_lease(&s.app_session_id);
                s.sent_prompt_this_visit = false;
                s.active_turn_id = None;
                s.streaming_message_id = None;
                s.stream_buf.clear();
                s.stream_thought.clear();
                s.stream_last_was_assistant = false;
                s.stream_attachments.clear();
                s.journal_throttle.reset();
                s.open_tool_ids.clear();
                s.open_tool_seen_at.clear();
                s.terminal_tool_ids.clear();
                s.deferred_prompt_complete = None;
                s.saw_model_output = false;
            });
            self.emit_for_session(&app, &app_sid);
            return Err(format!("JOURNAL_WRITE_FAILED: {e}"));
        }
        // The session slot is now in `Streaming` and owns its ACP client. Do
        // not hold the global connect/park lock across prompt dispatch or
        // side-channel work, so other chats can connect and send concurrently.
        drop(_focus_guard);
        self.emit_for_session(&app, &app_sid);
        // Mirror / other windows did not run local optimistic UI — publish the
        // journal user row (+ stream shell id) so every client can paint it (#1001).
        crate::mirror::fanout_event(
            &app,
            "session://user_message",
            serde_json::json!({
                "sessionId": app_sid,
                "message": user_row,
                "streamMessageId": message_id,
            }),
        );
        crate::mirror::notify_sessions_changed(Some(&app), "turn", &app_sid);

        // Images are passed straight to the main model as native ACP image blocks
        // (no Host vision pre-run, no pixel stripping). CLI slash commands run
        // only at byte 0 of the leading text block.
        let agent_prompt_text = match goal_cmd {
            Some(cmd) => prefix_goal_command(&cmd, &agent_prompt),
            None => agent_prompt,
        };
        let native_digest = if native_image_blocks.is_empty() {
            None
        } else {
            crate::cli_sessions::continuity_coverage::agent_native_prompt_digest_for_turn(
                &agent_prompt_text,
                &native_image_blocks,
            )
        };
        let prompt_blocks =
            crate::models_aux::build_prompt_blocks(&agent_prompt_text, native_image_blocks);
        // Emit runtime for background targets; state for live focus.
        self.emit_for_session(&app, &app_sid);

        // If the user hit Stop (or stall/force-end cleared this turn) before
        // dispatch, do **not**
        // spawn session/prompt — otherwise the agent runs with streams dropped
        // as load-replay and the next send may see task_already_running.
        let still_this_turn = self
            .with_session_mut(&app_sid, |s| {
                s.prompt_in_flight
                    && s.active_turn_id.as_deref() == Some(turn_id.as_str())
                    && s.streaming_message_id.as_deref() == Some(message_id.as_str())
            })
            .unwrap_or(false);
        if !still_this_turn {
            tracing::info!(
                session = %app_sid,
                turn = %turn_id,
                message = %message_id,
                "send_message: turn no longer active after prepare; skip prompt_for"
            );
            self.emit_for_session(&app, &app_sid);
            // Must not return Ok — automations treat Ok as "fired" and
            // advance next_run_at / disable once tasks (P0-2). Frontend
            // maps TURN_CANCELLED to a silent cancel (user Stop / stall).
            return Err(format!(
                "TURN_CANCELLED: turn {turn_id} no longer active after prepare; prompt not dispatched"
            ));
        }

        continuity_gate::record_prepared_prompt_digests(
            self,
            &app_sid,
            &pending_prompt_id,
            &journal_prompt_digest,
            &agent_prompt_text,
            native_digest.as_deref(),
            has_bootstrap,
        )
        .await;
        if backend == "mock_acp" || AcpClient::use_mock() {
            let mgr = Arc::clone(self);
            let app_done = app.clone();
            let turn_sid = app_sid.clone();
            let handle = mock_acp::spawn_fake_stream(
                app_sid.clone(),
                message_id,
                agent_prompt_text,
                Duration::from_millis(25),
                move |chunk: StreamChunk| {
                    let chunk_lens = if chunk.text.is_empty() {
                        Vec::new()
                    } else {
                        vec![utf16_len(&chunk.text)]
                    };
                    SessionManager::emit_stream_payload(
                        &app_done,
                        StreamEmitPayload {
                            session_id: chunk.session_id.clone(),
                            message_id: chunk.message_id.clone(),
                            text: chunk.text.clone(),
                            done: chunk.done,
                            kind: "assistant".into(),
                            thought_phase: "none".into(),
                            chunk_lens,
                        },
                    );
                    let pending_journal = mgr.with_session_mut(&turn_sid, |s| {
                        SessionManager::touch_stream_progress_locked(s);
                        s.stream_buf.push_str(&chunk.text);
                        // I04: throttle mid-stream; force on terminal done.
                        // Prepare under the lock, commit after it drops —
                        // same lock-vs-disk split as the real ACP stream path.
                        let pending = SessionManager::prepare_stream_journal_flush(s, chunk.done);
                        if chunk.done {
                            s.stream_buf.clear();
                            s.journal_throttle.reset();
                            s.last_stall_emit = None;
                            // Mock backend has no `session/prompt` RPC — its
                            // terminal chunk is the authoritative completion.
                            s.prompt_in_flight = false;
                            if s.fsm.state() == SessionState::Streaming {
                                let _ = s.fsm.end_stream();
                                s.streaming_message_id = None;
                                s.active_turn_id = None;
                                s.stream_message_id_locked = false;
                            }
                        }
                        pending
                    });
                    if let Some(pending) = pending_journal.flatten() {
                        SessionManager::commit_stream_journal_flush(pending);
                    }
                    if chunk.done {
                        mgr.emit_for_session(&app_done, &turn_sid);
                    }
                },
            );
            self.with_session_mut(&app_sid, |s| {
                s.mock_stream = Some(handle);
            });
            // Return the target's snapshot when possible (background path).
            if self.is_live_session(&app_sid) {
                return Ok(self.snapshot());
            }
            if let Some(snap) = self
                .background
                .lock()
                .get(&app_sid)
                .map(Self::snapshot_from_live)
            {
                return Ok(snap);
            }
            return Ok(self.snapshot());
        }

        // Bail *after* the turn was opened → roll it back, or the chat is stuck
        // forever: `prompt_in_flight` blocks both parking and the next send.
        let Some(acp) = acp else {
            self.with_session_mut(&app_sid, |s| {
                s.prompt_in_flight = false;
                s.streaming_message_id = None;
                s.active_turn_id = None;
                s.stream_message_id_locked = false;
                if s.fsm.state() == SessionState::Streaming {
                    let _ = s.fsm.end_stream();
                }
            });
            self.emit_for_session(&app, &app_sid);
            return Err("ACP client missing".into());
        };
        let mgr = Arc::clone(self);
        let app2 = app.clone();
        let turn_sid = app_sid.clone();
        tokio::spawn(async move {
            // Explicit session id: on a shared process the CLI's “recently
            // bound” id may belong to another App session — prompts must
            // target this chat's own agent session.
            let outcome = match agent_sid {
                Some(sid) => acp.prompt_for_blocks(&sid, prompt_blocks).await,
                None => Err(AgentError::new(
                    AgentErrorCode::AgentCrashed,
                    "chat has no agent session id (reconnect)",
                )),
            };
            match outcome {
                Err(e) => {
                    let prepare = mgr
                        .with_session_mut(&turn_sid, |s| {
                            !s.provider_retry_aborted
                                && matches!(
                                    s.fsm.state(),
                                    SessionState::Streaming | SessionState::AwaitingPermission
                                )
                        })
                        .unwrap_or(false);
                    if prepare {
                        mgr.handle_failed_turn(app2.clone(), &turn_sid, &turn_id, &e);
                    }
                    // A policy/effort change queued during this turn must be
                    // applied once the prompt RPC is terminal; otherwise the
                    // next ready fast-path promotes the stale ACP forever.
                    mgr.flush_pending_soft_respawn(&app2, &turn_sid).await;
                }
                Ok(()) => {
                    // #522: even if PromptComplete events were dropped/raced,
                    // a successful session/prompt must release the busy gate.
                    // Also heal sticky Streaming when `prompt_in_flight` was
                    // already cleared (dropped PromptComplete / partial finish)
                    // but FSM never left Streaming — UI shows "thinking" forever
                    // while the agent turn already ended (journal may hold body).
                    let mut need_emit = false;
                    let mut pending_emits = Vec::new();
                    let mut pending_persists = Vec::new();
                    mgr.with_session_mut(&turn_sid, |s| {
                        // Only heal sticky *Streaming* here — leave
                        // AwaitingPermission alone (user gate still live).
                        let sticky_streaming = s.fsm.state() == SessionState::Streaming;
                        if s.prompt_in_flight {
                            tracing::warn!(
                                target: "session",
                                session = %turn_sid,
                                "prompt RPC Ok but prompt_in_flight still true — force-clear (#522)"
                            );
                            s.prompt_in_flight = false;
                            if s.deferred_prompt_complete.is_none() {
                                s.deferred_prompt_complete = Some("end_turn".into());
                            }
                            need_emit = SessionManager::try_finish_deferred_prompt_complete(
                            s,
                            Some(&mut pending_emits),
                            Some(&mut pending_persists),
                        )
                            .is_some();
                        } else if sticky_streaming {
                            tracing::warn!(
                                target: "session",
                                session = %turn_sid,
                                "prompt RPC Ok but FSM still Streaming with prompt_in_flight=false — force-finish sticky stream"
                            );
                            if s.deferred_prompt_complete.is_none() {
                                s.deferred_prompt_complete = Some("end_turn".into());
                            }
                            need_emit = SessionManager::try_finish_deferred_prompt_complete(
                            s,
                            Some(&mut pending_emits),
                            Some(&mut pending_persists),
                        )
                            .is_some();
                            // If gates still block finish, at least drop busy so
                            // reconnect/send are not wedged forever.
                            if !need_emit
                                && s.open_tool_ids.is_empty()
                                && s.pending_plan_rpc_id.is_none()
                                && s.pending_ask_user_rpc_id.is_none()
                            {
                                // Best-effort take so partial stream_buf is not lost
                                // when we force-end without try_finish.
                                if let Some(p) =
                                    SessionManager::take_pending_stream_emit_done(s)
                                {
                                    pending_emits.push(p);
                                }
                                SessionManager::maybe_flush_stream_journal(s, true);
                                s.stream_buf.clear();
                                s.stream_thought.clear();
                                s.stream_last_was_assistant = false;
                                let _ = s.fsm.end_stream();
                                s.streaming_message_id = None;
                                s.active_turn_id = None;
                                s.stream_message_id_locked = false;
                                s.deferred_prompt_complete = None;
                                need_emit = true;
                            }
                        }
                    });
                    SessionManager::emit_stream_payloads(&app2, pending_emits);
                    SessionManager::commit_session_persists(Some(&app2), pending_persists);
                    if need_emit {
                        mgr.emit_for_session(&app2, &turn_sid);
                    }
                    // Always best-effort pull missing assistant/tool rows from
                    // agent chat_history after the prompt RPC completes. The
                    // CLI's final disk flush can trail the RPC response, so use
                    // a short bounded retry window off the async worker thread.
                    let changed =
                        post_turn_reconcile::reconcile_linked_session(&mgr, &turn_sid, &turn_id)
                            .await;
                    if changed > 0 {
                        let _ = app2.emit(
                            "session://journal_reconciled",
                            serde_json::json!({
                                "sessionId": turn_sid,
                                "changed": changed,
                            }),
                        );
                    }
                    // prompt RPC 成功不等于 Agent 历史已持久化；只有有界 reconcile 确认待核验 prompt 后，才推进连续性检查点。
                    continuity_gate::verify_continuity_after_turn(
                        &mgr,
                        &turn_sid,
                        &pending_prompt_id,
                    )
                    .await;
                    // 核验结果可能改变 UI 的恢复状态；同步一次快照，避免界面停留在“待核验”。
                    Self::emit_state(&app2, &mgr.snapshot());
                    // Apply deferred process-level settings only after the
                    // final journal reconcile has had a chance to read the
                    // completed turn from the agent's disk log.
                    mgr.flush_pending_soft_respawn(&app2, &turn_sid).await;
                }
            }
        });

        if self.is_live_session(&app_sid) {
            return Ok(self.snapshot());
        }
        if let Some(snap) = self
            .background
            .lock()
            .get(&app_sid)
            .map(Self::snapshot_from_live)
        {
            return Ok(snap);
        }
        Ok(self.snapshot())
    }

    /// Terminate one CLI background shell task owned by `app_sid`.
    ///
    /// Resolves the owning ACP client from the live, background, or parked
    /// slot and forwards `x.ai/task/kill` with the agent session id.
    pub async fn kill_background_task(&self, app_sid: &str, task_id: &str) -> Result<(), String> {
        let app_sid = app_sid.trim();
        let task_id = task_id.trim();
        if app_sid.is_empty() || task_id.is_empty() {
            return Err("background task: missing session or task id".into());
        }
        let (acp, agent_sid) = {
            let live = {
                let guard = self.inner.lock();
                guard
                    .as_ref()
                    .filter(|s| s.app_session_id == app_sid)
                    .map(|s| (s.acp.clone(), s.meta.agent_session_id.clone()))
            };
            if let Some(found) = live {
                found
            } else {
                let background = self.background.lock();
                if let Some(s) = background.get(app_sid) {
                    (s.acp.clone(), s.meta.agent_session_id.clone())
                } else {
                    drop(background);
                    let parked = self.parked.lock();
                    let s = parked
                        .get(app_sid)
                        .ok_or_else(|| format!("background task: chat {app_sid} is not active"))?;
                    (Some(s.acp.clone()), s.meta.agent_session_id.clone())
                }
            }
        };
        let client = acp.ok_or("background task: ACP client missing")?;
        let agent_sid =
            agent_sid.ok_or("background task: chat has no agent session id (reconnect)")?;
        client.kill_task_for(&agent_sid, task_id).await
    }

    /// Stop the turn on `session_id` (defaults to the live focus slot).
    ///
    /// Targets background turns too: the user can watch a demoted chat and hit
    /// Stop there, which previously cancelled whichever chat held focus.
    ///
    /// Inject guidance into the currently streaming turn without cancelling it.
    ///
    /// `session_id` names the chat (live or background). Omitting it uses the
    /// focused live slot. Does **not** rewrite the follow-up send queue.
    pub async fn interject_message<R: tauri::Runtime>(
        &self,
        app: AppHandle<R>,
        text: String,
        display_text: Option<String>,
        attachments: Option<Vec<MessageAttachmentStored>>,
        session_id: Option<String>,
    ) -> Result<SessionSnapshot, String> {
        let text = text.trim().to_string();
        let attachments = attachments.filter(|items| !items.is_empty());
        let has_attachments = attachments.as_ref().is_some_and(|items| !items.is_empty());
        if text.is_empty() && !has_attachments {
            return Err("empty interjection".into());
        }
        // Ensure every local attachment has a `@path` token in the steer text so
        // even a text-only fallback still tells the model where the files are.
        let text_for_images = if let Some(ref atts) = attachments {
            append_journal_attachment_refs(text.clone(), atts)
        } else {
            text.clone()
        };
        let native_images = {
            let t = text_for_images.clone();
            let atts = attachments.clone();
            match tokio::task::spawn_blocking(move || {
                crate::models_aux::build_native_image_prompt(&t, atts.as_deref())
            })
            .await
            {
                Ok(images) => images,
                Err(e) => {
                    tracing::warn!(target: "session", "interject native image task failed: {e}");
                    crate::models_aux::build_native_image_prompt(
                        &text_for_images,
                        attachments.as_deref(),
                    )
                }
            }
        };
        // Plain-text fallback keeps every attachment's `@path` ref (including
        // images that failed to convert into native blocks).
        let plain_fallback_text = text_for_images.trim().to_string();
        // Same display blank-line policy as send_message (no wholesale trim).
        let mut journal_content = display_text
            .and_then(|s| {
                let s = s.replace("\r\n", "\n").replace('\r', "\n");
                if s.trim().is_empty() {
                    None
                } else {
                    Some(s)
                }
            })
            .unwrap_or_else(|| text.clone());
        if let Some(ref atts) = attachments {
            grant_journal_attachment_paths(atts);
            journal_content = append_journal_attachment_refs(journal_content, atts);
        }
        let target = session_id.as_deref();

        // Take any pending ask-user / plan reverse-RPC so steer is not blocked
        // behind an unanswered questionnaire (diag: interject OK + ask_user hang).
        let (backend, app_sid, turn_id, agent_sid, acp, pending_ask, pending_plan) = {
            if let Some(t) = target {
                let mut guard = self.inner.lock();
                if let Some(s) = guard.as_mut().filter(|s| s.app_session_id == t) {
                    let picked = Self::pick_interjection_target(s)?;
                    let pending_ask = s.pending_ask_user_rpc_id.take();
                    let pending_plan = s.pending_plan_rpc_id.take();
                    (
                        picked.0,
                        picked.1,
                        picked.2,
                        picked.3,
                        picked.4,
                        pending_ask,
                        pending_plan,
                    )
                } else {
                    drop(guard);
                    let mut background = self.background.lock();
                    let s = background
                        .get_mut(t)
                        .ok_or_else(|| format!("interjection: chat {t} is not active"))?;
                    let picked = Self::pick_interjection_target(s)?;
                    let pending_ask = s.pending_ask_user_rpc_id.take();
                    let pending_plan = s.pending_plan_rpc_id.take();
                    (
                        picked.0,
                        picked.1,
                        picked.2,
                        picked.3,
                        picked.4,
                        pending_ask,
                        pending_plan,
                    )
                }
            } else {
                let mut guard = self.inner.lock();
                let s = guard.as_mut().ok_or("no active session")?;
                let picked = Self::pick_interjection_target(s)?;
                let pending_ask = s.pending_ask_user_rpc_id.take();
                let pending_plan = s.pending_plan_rpc_id.take();
                (
                    picked.0,
                    picked.1,
                    picked.2,
                    picked.3,
                    picked.4,
                    pending_ask,
                    pending_plan,
                )
            }
        };

        if backend != "mock_acp" && !AcpClient::use_mock() {
            let client = acp.ok_or("ACP client missing")?;
            // Unblock reverse-RPCs first — otherwise interject is accepted but
            // the agent stays wedged on ask_user_question / exit_plan_mode.
            if let Some(id) = pending_ask {
                if let Err(e) = client
                    .respond_ask_user_question(id, AskUserOutcome::Cancelled)
                    .await
                {
                    tracing::warn!("interject: auto-cancel ask_user id={id} failed: {e}");
                }
                let _ = app.emit(
                    "session://ask_user_cleared",
                    serde_json::json!({
                        "sessionId": app_sid,
                        "reason": "interject",
                    }),
                );
            }
            if let Some(id) = pending_plan {
                if let Err(e) = client.respond_exit_plan_mode(id, "cancelled", None).await {
                    tracing::warn!("interject: auto-cancel plan id={id} failed: {e}");
                }
            }
            match agent_sid {
                Some(sid) => {
                    tracing::info!(
                        "interject: app_session={app_sid} agent_session={sid} turn={turn_id}"
                    );
                    let steer_text = native_images.text.trim();
                    let steer_text =
                        if steer_text.is_empty() && native_images.image_blocks.is_empty() {
                            plain_fallback_text.as_str()
                        } else {
                            steer_text
                        };
                    client
                        .interject_for_with_blocks(
                            &sid,
                            steer_text,
                            native_images.image_blocks,
                            &plain_fallback_text,
                        )
                        .await
                        .map_err(|e| {
                            tracing::warn!("interject: ACP failed app={app_sid} agent={sid}: {e}");
                            e
                        })?;
                }
                None => {
                    return Err("interjection: chat has no agent session id (reconnect)".into());
                }
            }
        }

        let created_at = chrono::Utc::now();
        let message = ChatMessageStored {
            id: Uuid::new_v4().to_string(),
            role: "user".into(),
            content: journal_content,
            thought: None,
            created_at,
            is_error: false,
            attachments,
            marker: Some("interjection".into()),
        };

        // Session may move between live/background while the ACP RPC is in flight.
        // ACP already accepted the inject — always try to surface UI + journal.
        //
        // IMPORTANT: while holding `inner` / `background`, return
        // `snapshot_from_live` — never `self.snapshot()`, which re-locks `inner`
        // (parking_lot is non-reentrant → permanent deadlock → FE stuck on
        // 「正在引导…」 until the 55s UI timeout).
        {
            let mut guard = self.inner.lock();
            if let Some(s) = guard.as_mut() {
                if s.app_session_id == app_sid {
                    Self::commit_interjection_boundary(s, &app, &message, &app_sid, &turn_id)?;
                    return Ok(Self::snapshot_from_live(s));
                }
            }
        }
        {
            let mut background = self.background.lock();
            if let Some(s) = background.get_mut(&app_sid) {
                Self::commit_interjection_boundary(s, &app, &message, &app_sid, &turn_id)?;
                return Ok(Self::snapshot_from_live(s));
            }
        }

        // Live/background slot gone after ACP ok: still journal so history is honest
        // and FE can drop the queue item (agent already received the steer).
        tracing::warn!("interject: chat {app_sid} left live/background after ACP ok; journal-only");
        if let Err(e) = store::append_message(&app_sid, message.clone()) {
            tracing::error!("interjection journal-only append failed: {e}");
        }
        let _ = app.emit(
            "session://interjection",
            serde_json::json!({
                "sessionId": app_sid,
                "message": message,
            }),
        );
        Ok(self.snapshot())
    }

    pub async fn stop(
        self: &Arc<Self>,
        app: AppHandle,
        session_id: Option<String>,
    ) -> Result<SessionSnapshot, String> {
        Ok(self.stop_report(app, session_id).await?.snapshot)
    }

    /// Same as [`Self::stop`], plus whether `session/cancel` reached the agent.
    ///
    /// Ready is published before cancel is awaited. A cancel error still
    /// returns `Ok` with that snapshot and `cancel_delivered: false`.
    /// No ACP client, and a handshake abort, count as delivered.
    pub async fn stop_report(
        self: &Arc<Self>,
        app: AppHandle,
        session_id: Option<String>,
    ) -> Result<StopReport, String> {
        let target = match session_id {
            Some(sid) => sid,
            None => self
                .inner
                .lock()
                .as_ref()
                .map(|s| s.app_session_id.clone())
                .ok_or("no active session")?,
        };
        self.discard_turn_recovery(&target);
        self.bump_turn_recovery_epoch(&target);
        // Handshake is not a turn. Stop / Retry must tear it down so the
        // user is not stuck on 连接中 until restart.
        let abort_handshake = self.with_session_mut(&target, |s| {
            if !stop_should_abort_handshake(s.fsm.state()) {
                return (false, None);
            }
            let _ = s.fsm.connect_failed(crate::error::AgentError::new(
                crate::error::AgentErrorCode::ConnectFailed,
                "connect cancelled",
            ));
            (true, s.acp.take())
        });
        if let Some((true, acp)) = abort_handshake {
            if let Some(acp) = acp {
                Self::kill_acp_bounded(&acp).await;
            }
            self.emit_for_session(&app, &target);
            return Ok(StopReport {
                snapshot: self.snapshot(),
                cancel_delivered: true,
            });
        }
        // Also release ask_user / plan reverse-RPCs. Leaving them set kept
        // `live_session_is_busy` true after stop, so Send/park paths stayed
        // wedged until process kill (user diag 5bda6b52).
        let mut pending_persists = Vec::new();
        let (acp, agent_sid, pending_ask, pending_plan, pending_perm) = self
            .with_session_mut(&target, |s| {
                if let Some(h) = s.mock_stream.take() {
                    h.request_stop();
                }
                let pending_ask = s.pending_ask_user_rpc_id.take();
                let pending_plan = s.pending_plan_rpc_id.take();
                let pending_perm = s.pending_permission_rpc_id.take();
                s.pending_permission_options = None;
                s.pending_permission_tool_name = None;
                s.pending_permission_ui = None;
                let was_busy = s.fsm.state() == SessionState::Streaming
                    || s.fsm.state() == SessionState::AwaitingPermission
                    || s.streaming_message_id.is_some()
                    || !s.open_tool_ids.is_empty()
                    || s.prompt_in_flight
                    || pending_ask.is_some()
                    || pending_plan.is_some()
                    || pending_perm.is_some();
                // Journal a cancel marker so UI history is not left as user-only silence.
                if was_busy {
                    // Shared helper: durable chip + live emit (history matches live).
                    if let Some(boundary) = Self::prepare_journal_turn_cancelled(s, "user_stop") {
                        pending_persists
                            .push(PendingSessionPersist::TurnBoundary(Box::new(boundary)));
                    }
                    if s.fsm.state() == SessionState::Streaming
                        || s.fsm.state() == SessionState::AwaitingPermission
                    {
                        let _ = s.fsm.end_stream();
                    }
                }
                s.streaming_message_id = None;
                s.active_turn_id = None;
                s.stream_message_id_locked = false;
                s.stream_buf.clear();
                s.stream_thought.clear();
                s.stream_last_was_assistant = false;
                s.stream_attachments.clear();
                s.open_tool_ids.clear();
                s.terminal_tool_ids.clear();
                s.open_tool_seen_at.clear();
                s.deferred_prompt_complete = None;
                // Cancelled: the prompt RPC resolves as cancelled, so release the
                // turn here too — otherwise the chat can never be parked again.
                s.prompt_in_flight = false;
                s.journal_throttle.reset();
                s.last_stall_emit = None;
                (
                    s.acp.clone(),
                    s.meta.agent_session_id.clone(),
                    pending_ask,
                    pending_plan,
                    pending_perm,
                )
            })
            .ok_or("no active session")?;
        Self::commit_session_persists(Some(&app), pending_persists);
        let had_pending_ask = pending_ask.is_some();
        if had_pending_ask {
            let _ = app.emit(
                "session://ask_user_cleared",
                serde_json::json!({
                    "sessionId": target,
                    "reason": "user_stop",
                }),
            );
        }
        // Publish Ready *before* agent cancel. `session/cancel` goes through
        // stdin write (up to STDIN_WRITE_TIMEOUT) — if the agent is wedged or
        // the turn already ended with sticky Streaming, awaiting cancel first
        // left the UI/Host consumers blocked on Stop for the whole timeout
        // (user report: Stop does nothing while thinking is stuck).
        self.promote_background_ready_to_parked(&target);
        self.emit_for_session(&app, &target);
        // Prefer the stopped chat's snapshot (not the live focus slot).
        let stopped_snap = if self.is_live_session(&target) {
            self.snapshot()
        } else if let Some(snap) = self
            .background
            .lock()
            .get(&target)
            .map(Self::snapshot_from_live)
        {
            snap
        } else {
            // Parked after promote, or already idle — return live focus snap.
            self.snapshot()
        };

        // Best-effort agent cancel after UI is already unblocked.
        // No ACP client means there is nothing to deliver.
        let mut cancel_delivered = true;
        if let Some(acp) = acp {
            // Reply to reverse-RPCs before session/cancel so the agent does not
            // sit forever on an unanswered ask_user_question after Host "stop".
            if let Some(id) = pending_ask {
                if let Err(e) = acp
                    .respond_ask_user_question(id, AskUserOutcome::Cancelled)
                    .await
                {
                    tracing::warn!("stop: cancel ask_user id={id} failed: {e}");
                }
            }
            if let Some(id) = pending_plan {
                if let Err(e) = acp.respond_exit_plan_mode(id, "cancelled", None).await {
                    tracing::warn!("stop: cancel plan id={id} failed: {e}");
                }
            }
            if let Some(id) = pending_perm {
                if let Err(e) = acp
                    .respond_permission(id, PermissionOutcome::Cancelled)
                    .await
                {
                    tracing::warn!("stop: cancel permission id={id} failed: {e}");
                }
                let _ = app.emit(
                    "session://permissions_invalidated",
                    serde_json::json!({
                        "reason": "user_stop",
                        "gates": [{
                            "sessionId": target,
                            "rpcId": id,
                        }],
                    }),
                );
            }
            // Target the session explicitly (shared process safety).
            if let Err(e) = match agent_sid {
                Some(ref sid) => acp.cancel_for(sid).await,
                None => acp.cancel().await,
            } {
                cancel_delivered = false;
                tracing::warn!(
                    target: "session",
                    session = %target,
                    "stop: session/cancel after Ready emit failed (UI already settled): {e}"
                );
            }
        }
        self.flush_pending_soft_respawn(&app, &target).await;
        Ok(StopReport {
            snapshot: stopped_snap,
            cancel_delivered,
        })
    }
}

struct OpenFence {
    ch: char,
    len: usize,
}

/// CommonMark fence opener. Closing lines are handled separately.
fn opening_fence(line: &str) -> Option<OpenFence> {
    let indent = line.chars().take_while(|c| *c == ' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let ch = rest.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = rest.chars().take_while(|c| *c == ch).count();
    if len < 3 {
        return None;
    }
    let info = rest[len..].trim();
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some(OpenFence { ch, len })
}

fn closes_fence(line: &str, open: &OpenFence) -> bool {
    let trimmed = line.trim_end();
    let indent = trimmed.chars().take_while(|c| *c == ' ').count();
    if indent > 3 {
        return false;
    }
    let marks = &trimmed[indent..];
    !marks.is_empty() && marks.chars().all(|c| c == open.ch) && marks.chars().count() >= open.len
}

/// `/goal`, or `/goal` plus one of clear/status/pause/resume.
/// Any other same-line text is the objective and must stay in the body so
/// image references in the objective still reach native image delivery.
fn quote_opener(line: &str) -> Option<usize> {
    let trimmed = line.trim();
    if trimmed.chars().count() >= 3 && trimmed.chars().all(|c| c == '"') {
        Some(trimmed.chars().count())
    } else {
        None
    }
}

fn quote_closer(line: &str, open_len: usize) -> bool {
    quote_opener(line).is_some_and(|len| len >= open_len)
}

fn split_goal_command(line: &str) -> Option<(String, Option<String>)> {
    let rest = line.strip_prefix("/goal")?;
    if !rest.is_empty() && !rest.chars().next().is_some_and(|c| c.is_whitespace()) {
        return None;
    }
    let objective = rest.trim();
    if objective.is_empty() {
        return Some(("/goal".to_string(), None));
    }
    let mut words = objective.split_whitespace();
    let first = words.next().unwrap_or("");
    let single = words.next().is_none();
    if single && matches!(first, "clear" | "status" | "pause" | "resume") {
        return Some((format!("/goal {first}"), None));
    }
    Some(("/goal".to_string(), Some(objective.to_string())))
}

/// Take this send's `/goal` command out of the current request.
///
/// History bootstrap and attach transcripts are added later and may contain
/// the same line. Only a column-0 command outside fences and quote blocks
/// counts. A same-line objective stays in the request so image references
/// still reach host vision. When there is no command, the text is unchanged.
fn detach_current_goal_command(user_text: &str) -> (Option<String>, String) {
    let normalized = user_text.replace("\r\n", "\n").replace('\r', "\n");
    let parts: Vec<&str> = normalized.split('\n').collect();
    let mut fence: Option<OpenFence> = None;
    let mut quote_len: Option<usize> = None;
    let mut prev = "";
    let mut found = None;
    for (i, line) in parts.iter().enumerate() {
        if let Some(open) = fence.as_ref() {
            if closes_fence(line, open) {
                fence = None;
            }
            prev = line;
            continue;
        }
        // A quote can contain an unmatched fence. Do not let that fence
        // outlive the quote and swallow the real command.
        if let Some(len) = quote_len {
            if quote_closer(line, len) {
                quote_len = None;
            }
            prev = line;
            continue;
        }
        if let Some(open) = opening_fence(line) {
            fence = Some(open);
            prev = line;
            continue;
        }
        // Only the composer quote block opens this region, and its fence is
        // longer than any quote-only line inside the excerpt.
        if prev.trim() == "Quoted excerpt:" {
            if let Some(len) = quote_opener(line) {
                quote_len = Some(len);
                prev = line;
                continue;
            }
        }
        if split_goal_command(line).is_none() {
            prev = line;
            continue;
        }
        found = Some(i);
        break;
    }
    let Some(idx) = found else {
        return (None, user_text.to_string());
    };
    let (cmd, same_line) = split_goal_command(parts[idx]).expect("found a command");
    let mut kept = Vec::with_capacity(parts.len());
    for (i, line) in parts.iter().enumerate() {
        if i == idx {
            if let Some(objective) = same_line.clone() {
                kept.push(objective);
            }
            continue;
        }
        kept.push((*line).to_string());
    }
    (Some(cmd), kept.join("\n"))
}

/// Put a command captured from the current send at byte 0.
fn prefix_goal_command(cmd: &str, body: &str) -> String {
    if body.trim().is_empty() {
        cmd.to_string()
    } else {
        format!("{cmd}\n{body}")
    }
}

#[cfg(test)]
mod tests {
    use super::{detach_current_goal_command, prefix_goal_command};
    use crate::models_aux::build_native_image_prompt;
    use crate::store::MessageAttachmentStored;

    #[test]
    fn goal_plus_uploaded_image_builds_text_first_native_blocks_without_host_vision() {
        let dir = std::env::temp_dir().join(format!("t11-turn-img-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("shot.png");
        std::fs::write(&img, b"png-payload").unwrap();
        let img_path = img.to_string_lossy().into_owned();

        let raw = format!("/goal describe @{img_path}");
        let (goal_cmd, request_text) = detach_current_goal_command(&raw);
        let native = build_native_image_prompt(&request_text, None);
        let final_text = match goal_cmd {
            Some(cmd) => prefix_goal_command(&cmd, &native.text),
            None => native.text,
        };
        let mut blocks = Vec::new();
        blocks.push(serde_json::json!({ "type": "text", "text": final_text }));
        blocks.extend(native.image_blocks);

        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "text");
        assert!(blocks[0]["text"].as_str().unwrap().starts_with("/goal\n"));
        assert!(!blocks[0]["text"].as_str().unwrap().contains("[Host vision"));
        assert!(!blocks[0]["text"]
            .as_str()
            .unwrap()
            .contains("<image_description"));
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turn_module_never_calls_host_vision_prerun_or_history_image_rewrite() {
        let src = include_str!("turn.rs");
        let host_vision_sym = concat!("host_vision", "_will_run");
        let host_prep_sym = concat!("prepare_agent_prompt", "_for_main");
        let host_step_sym = concat!("journal_host_tool", "_step(");
        assert!(!src.contains(host_vision_sym));
        assert!(!src.contains(host_prep_sym));
        assert!(!src.contains(host_step_sym));
        let rewrite_sym = concat!("rewrite_history", "_image_refs");
        assert!(!include_str!("types.rs").contains(rewrite_sym));
    }

    #[test]
    fn uploaded_image_attachment_without_inline_ref_still_reaches_blocks() {
        let dir = std::env::temp_dir().join(format!("t11-turn-att-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("card.webp");
        std::fs::write(&img, b"webp-card").unwrap();
        let att = MessageAttachmentStored {
            path: img.to_string_lossy().into_owned(),
            name: "card.webp".into(),
            is_dir: false,
            ..Default::default()
        };
        let out =
            build_native_image_prompt("what is on this card?", Some(std::slice::from_ref(&att)));
        assert_eq!(out.image_blocks.len(), 1);
        assert_eq!(out.image_blocks[0]["mimeType"], "image/webp");
        assert_eq!(out.text, "what is on this card?");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn place(current: &str, wrapped_body: &str) -> String {
        match detach_current_goal_command(current) {
            (Some(cmd), _) => prefix_goal_command(&cmd, wrapped_body),
            (None, _) => wrapped_body.to_string(),
        }
    }

    #[test]
    fn detaches_a_leading_goal_and_prefixes_it_again() {
        let (cmd, rest) = detach_current_goal_command("/goal\nfix the bug");
        assert_eq!(cmd.as_deref(), Some("/goal"));
        assert_eq!(rest, "fix the bug");
        assert_eq!(
            prefix_goal_command(cmd.as_deref().unwrap(), &rest),
            "/goal\nfix the bug"
        );
    }

    #[test]
    fn bare_goal_has_no_extra_newline() {
        let (cmd, rest) = detach_current_goal_command("/goal\n");
        assert_eq!(cmd.as_deref(), Some("/goal"));
        assert!(rest.trim().is_empty());
        assert_eq!(prefix_goal_command("/goal", &rest), "/goal");
        assert_eq!(prefix_goal_command("/goal clear", "\n"), "/goal clear");
    }

    #[test]
    fn hoists_the_current_goal_above_history_without_taking_history_command() {
        let current = "/goal\nfix the bug";
        let (_, rest) = detach_current_goal_command(current);
        let wrapped = format!("[Prior conversation context]\nUser: /goal clear\nold\n{rest}");
        let out = place(current, &wrapped);
        let body = out.strip_prefix("/goal\n").expect("current command leads");
        assert!(body.contains("User: /goal clear\nold"));
        assert!(
            body.find("[Prior conversation context]").unwrap() < body.find("fix the bug").unwrap()
        );
        assert!(!body.starts_with("/goal"));
    }

    #[test]
    fn leaves_a_normal_send_alone_when_history_contains_goal() {
        let current = "what does this mean?";
        let (cmd, rest) = detach_current_goal_command(current);
        assert!(cmd.is_none());
        assert_eq!(rest, current);
        let wrapped = "[Prior]\n/goal\nold objective\nwhat does this mean?";
        assert_eq!(place(current, wrapped), wrapped);
    }

    #[test]
    fn hoists_goal_buried_under_quotes_or_schema_in_the_current_send() {
        let current = "\
[Structured output]
Respond as JSON.

Quoted excerpt:
\"\"\"
> quoted line
\"\"\"

/goal
ship it";
        let (cmd, rest) = detach_current_goal_command(current);
        assert_eq!(cmd.as_deref(), Some("/goal"));
        assert!(rest.contains("[Structured output]"));
        assert!(rest.contains("> quoted line"));
        assert!(rest.contains("ship it"));
        assert!(!rest.lines().any(|line| line == "/goal"));
        let out = prefix_goal_command("/goal", &format!("[Prior]\n{rest}"));
        assert!(out.starts_with("/goal\n[Prior]\n"));
    }

    #[test]
    fn does_not_take_goal_from_a_quote_block() {
        let current = "\
Quoted excerpt:
\"\"\"
/goal
quoted objective
\"\"\"

please explain";
        let (cmd, rest) = detach_current_goal_command(current);
        assert!(cmd.is_none());
        assert_eq!(rest, current);
    }

    #[test]
    fn quote_with_an_unmatched_fence_does_not_hide_the_real_command() {
        let current = "\
Quoted excerpt:
\"\"\"
```
partial fence
\"\"\"

/goal
ship it
```
/goal clear
```
";
        let (cmd, rest) = detach_current_goal_command(current);
        assert_eq!(cmd.as_deref(), Some("/goal"));
        assert!(rest.contains("ship it"));
        assert!(rest.contains("/goal clear"));
        assert!(!rest.lines().any(|line| line == "/goal"));
    }

    #[test]
    fn does_not_take_goal_from_a_docstring_inside_a_quote() {
        let current = "\
Quoted excerpt:
\"\"\"\"
def f():
    \"\"\"
/goal clear
    \"\"\"
\"\"\"\"

explain";
        let (cmd, rest) = detach_current_goal_command(current);
        assert!(cmd.is_none(), "{rest}");
        assert_eq!(rest, current);
    }

    #[test]
    fn keeps_a_same_line_objective_for_image_delivery() {
        let (cmd, rest) = detach_current_goal_command("/goal describe @/tmp/image.png");
        assert_eq!(cmd.as_deref(), Some("/goal"));
        assert_eq!(rest, "describe @/tmp/image.png");
        assert_eq!(
            prefix_goal_command("/goal", &rest),
            "/goal\ndescribe @/tmp/image.png"
        );
    }

    #[test]
    fn detaches_goal_clear_and_keeps_a_later_status_line() {
        let (cmd, rest) = detach_current_goal_command("note\n/goal clear\n");
        assert_eq!(cmd.as_deref(), Some("/goal clear"));
        assert_eq!(rest, "note\n");
        let (cmd, rest) = detach_current_goal_command("/goal\nfix it\n/goal status\n");
        assert_eq!(cmd.as_deref(), Some("/goal"));
        assert_eq!(rest, "fix it\n/goal status\n");
    }

    #[test]
    fn does_not_treat_samples_or_lookalikes_as_commands() {
        for sample in [
            "check /goals before shipping",
            "the /goalkeeper file\n/goalkeeper",
            "see /goal/readme\n",
            "please run /goal now\r\n",
            "before\n    /goal\nafter",
            "```\n/goal\ndo it\n```\nfix the bug",
            "~~~\n/goal clear\n~~~\nexplain",
            "````\n```\n/goal clear\n```\n````\nexplain this sample",
        ] {
            let (cmd, rest) = detach_current_goal_command(sample);
            assert!(cmd.is_none(), "{sample}");
            assert_eq!(rest, sample);
        }
    }

    #[test]
    fn image_only_steer_prompt_keeps_fallback_at_path() {
        let dir = std::env::temp_dir().join(format!("t11-steer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("steer.png");
        std::fs::write(&img, b"steer-bytes").unwrap();
        let att = crate::store::MessageAttachmentStored {
            path: img.to_string_lossy().into_owned(),
            name: "steer.png".into(),
            kind: Some("image".into()),
            ..Default::default()
        };
        let content =
            super::append_journal_attachment_refs(String::new(), std::slice::from_ref(&att));
        let native = build_native_image_prompt(&content, Some(std::slice::from_ref(&att)));
        assert!(native.has_images());
        assert_eq!(native.image_blocks.len(), 1);
        assert!(content.contains(&format!("@{}", img.to_string_lossy())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
