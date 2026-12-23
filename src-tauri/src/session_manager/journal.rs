//! Rewind timeline and journal checkpoints.

use std::sync::Arc;

use tauri::AppHandle;

use crate::acp_client::AcpClient;
use crate::cli_sessions::rewind_fence::RewindFence;
use crate::error::AgentErrorCode;
use crate::store::{self};

use super::*;

/// Budget for a single agent rewind RPC. `AcpClient::request` already allows
/// `HANDSHAKE_TIMEOUT_SECS` per method name and `rewind_execute_for` probes
/// several names, so an unbounded await can park a rewind command for minutes
/// with the rollback dialog spinning. The local journal is the UI source of
/// truth, so exceeding the budget degrades to "agent rewind failed" instead.
const REWIND_AGENT_RPC_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

impl SessionManager {
    /// True when a rewind must be refused because a turn is still running for
    /// `app_sid` — whether that chat holds the live slot or was demoted to
    /// background when the user switched away.
    ///
    /// Reading only `inner` reported idle for a demoted chat, so the journal was
    /// truncated underneath a turn that was still streaming and the agent's
    /// memory stopped matching the transcript. `live_session_is_busy` is also
    /// authoritative where the FSM is not: it honours `prompt_in_flight` after
    /// an early `prompt_complete`.
    pub(super) fn rewind_blocked_by_running_turn(&self, app_sid: &str) -> bool {
        self.with_session_mut(app_sid, |s| Self::live_session_is_busy(s))
            .unwrap_or(false)
    }

    /// Stop only this chat, then rewind. Other chats stay up.
    /// If the turn is still busy afterwards, the caller must not touch the journal.
    async fn stop_turn_before_rewind(
        self: &Arc<Self>,
        app: &AppHandle,
        app_sid: &str,
    ) -> Result<(), String> {
        if !self.rewind_blocked_by_running_turn(app_sid) {
            return Ok(());
        }
        self.stop(app.clone(), Some(app_sid.to_string())).await?;
        if self.rewind_blocked_by_running_turn(app_sid) {
            return Err("cannot rewind while a turn is running".into());
        }
        Ok(())
    }

    /// A local-only cut cannot reuse a CLI history containing the abandoned
    /// branch. With zero prompts there is no native "keep through" index at all.
    /// Forget the disk link and evict only this chat's warm shell (#1407).
    /// The caller holds the chat's journal lock. Connect serialization is only
    /// needed for detach, never for the network round trip to the CLI.
    pub(super) async fn commit_rewind(
        &self,
        app_sid: &str,
        fence: RewindFence,
        kept: &[store::ChatMessageStored],
        reset_agent: bool,
    ) -> Result<(), String> {
        let _focus_guard = if reset_agent {
            Some(
                self.try_lock_connect(std::time::Duration::from_secs(CONNECT_WALL_CLOCK_SECS))
                    .await
                    .ok_or_else(|| connect_gave_up_reason(false))?,
            )
        } else {
            None
        };
        if self.rewind_blocked_by_running_turn(app_sid) {
            return Err("cannot rewind while a turn is running".into());
        }
        if reset_agent {
            // A failed index write must leave the journal intact. If the
            // journal write fails later, bootstrap still sees the entire chat.
            store::clear_session_agent_link(app_sid)?;
            self.detach_session_agent(app_sid).await;
        }
        fence.replace_journal(app_sid, kept)?;
        let now = chrono::Utc::now();
        store::update_sessions_index(|list| {
            if let Some(meta) = list.iter_mut().find(|row| row.id == app_sid) {
                meta.updated_at = now;
            }
            Ok(())
        })
        .unwrap_or_else(|e| tracing::warn!(session = %app_sid, "rewind timestamp: {e}"));
        self.with_session_mut(app_sid, |s| s.meta.updated_at = now);
        Ok(())
    }

    pub async fn rewind_drop_last_user_turn(
        self: &Arc<Self>,
        app: AppHandle,
        session_id: Option<String>,
    ) -> Result<SessionSnapshot, String> {
        let app_sid = self.resolve_target_session(session_id)?;
        let journal_lock = self.post_turn_journal_lock(&app_sid);
        let _journal_guard = journal_lock.lock().await;
        self.stop_turn_before_rewind(&app, &app_sid).await?;
        let (backend, acp, agent_sid) = {
            let guard = self.inner.lock();
            let s = guard.as_ref().ok_or("no active session")?;
            if s.app_session_id != app_sid {
                return Err(format!(
                    "{}: chat {app_sid} is not focused — reconnect and retry",
                    AgentErrorCode::ConnectFailed.as_str()
                ));
            }
            (
                s.backend.clone(),
                s.acp.clone(),
                s.meta.agent_session_id.clone(),
            )
        };
        let msgs = store::load_messages(&app_sid);
        let user_prompt_count = store::user_prompt_count(&msgs);
        if user_prompt_count == 0 {
            return Err("no user message to rewind".into());
        }
        let rewind_fence = RewindFence::capture(&app_sid, user_prompt_count.saturating_sub(1));

        // Agent: discard last user turn. TUI semantics keep the selected turn and drop after;
        // so for "drop last user" we target the previous turn when count > 1.
        // Target 0 keeps the first turn. For the only turn reset the binding instead.
        let real_agent = backend != "mock_acp" && !AcpClient::use_mock();
        let mut agent_rewind_ok: Option<bool> = None;
        if real_agent && user_prompt_count > 1 {
            if let Some(client) = acp {
                let target = user_prompt_count.saturating_sub(1);
                let exec_index =
                    store::drop_last_user_prompt_exec_index(user_prompt_count).unwrap_or(0);
                let sid = agent_sid.as_deref().ok_or("chat has no agent session id")?;
                let first = tokio::time::timeout(
                    REWIND_AGENT_RPC_BUDGET,
                    client.rewind_execute_for(sid, exec_index, false),
                )
                .await;
                match first {
                    Ok(Ok(_)) => {
                        agent_rewind_ok = Some(true);
                        tracing::info!(
                            target: "session",
                            "rewind_drop_last_user_turn: agent rewound target={exec_index} (user_turns={user_prompt_count})"
                        );
                    }
                    Err(_) => {
                        // Timed out: spending a second budget on the fallback
                        // index would double the stall the user already felt.
                        agent_rewind_ok = Some(false);
                        tracing::warn!(
                            target: "session",
                            "rewind_execute({exec_index}) timed out; leaving local journal intact"
                        );
                    }
                    Ok(Err(e)) => {
                        agent_rewind_ok = Some(false);
                        if let Some(have) = store::parse_agent_prompt_count_from_rewind_error(&e) {
                            if let Some(mapped) = store::drop_last_user_prompt_exec_index(have) {
                                if mapped != exec_index {
                                    tracing::warn!(
                                        target: "session",
                                        error = %e,
                                        "rewind_execute({exec_index}) out of range (have {have}); retrying mapped {mapped}"
                                    );
                                    match tokio::time::timeout(
                                        REWIND_AGENT_RPC_BUDGET,
                                        client.rewind_execute_for(sid, mapped, false),
                                    )
                                    .await
                                    {
                                        Ok(Ok(_)) => {
                                            agent_rewind_ok = Some(true);
                                        }
                                        Ok(Err(e2)) => {
                                            tracing::warn!(
                                                target: "session",
                                                error = %e2,
                                                "mapped agent rewind failed; leaving local journal intact"
                                            );
                                        }
                                        Err(_) => {
                                            tracing::warn!(
                                                target: "session",
                                                "mapped agent rewind timed out; leaving local journal intact"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        if agent_rewind_ok == Some(true) {
                            tracing::info!(
                                target: "session",
                                "rewind_drop_last_user_turn: mapped agent rewind ok"
                            );
                        } else if crate::acp_client::rpc_looks_like_method_not_found(&e) {
                            tracing::warn!(
                                target: "session",
                                error = %e,
                                "rewind_execute({exec_index}) failed; leaving local journal intact"
                            );
                        } else if agent_rewind_ok != Some(true) {
                            // Fallback: try targeting the last turn itself (some builds discard at/after index).
                            tracing::warn!(
                                target: "session",
                                error = %e,
                                "rewind_execute({exec_index}) failed; trying last-turn index {target}"
                            );
                            match tokio::time::timeout(
                                REWIND_AGENT_RPC_BUDGET,
                                client.rewind_execute_for(sid, target, false),
                            )
                            .await
                            {
                                Ok(Ok(_)) => {
                                    agent_rewind_ok = Some(true);
                                }
                                Ok(Err(e2)) => {
                                    tracing::warn!(
                                        target: "session",
                                        error = %e2,
                                        "agent rewind failed; leaving local journal intact"
                                    );
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        target: "session",
                                        "agent rewind timed out; leaving local journal intact"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        if !store::drop_last_should_truncate_journal(agent_rewind_ok) {
            return Err("agent rewind failed; local journal left intact".into());
        }

        // Local journal: keep messages strictly before the last *prompt* user message.
        let cut = store::cut_index_before_last_user_prompt(&msgs);
        let kept = &msgs[..cut];
        let reset_agent = real_agent && agent_rewind_ok.is_none();
        self.commit_rewind(&app_sid, rewind_fence, kept, reset_agent)
            .await?;
        let snap = self.snapshot();
        Self::emit_state(&app, &snap);
        Ok(snap)
    }

    /// List rewind points for an app session journal (one per user prompt).
    /// Prefer the local journal so the UI timeline always matches what the user sees.
    pub fn list_rewind_points(
        &self,
        session_id: Option<String>,
    ) -> Result<Vec<RewindPointDto>, String> {
        let app_sid = match session_id {
            Some(id) if !id.trim().is_empty() => id,
            _ => {
                let guard = self.inner.lock();
                let s = guard.as_ref().ok_or("no active session")?;
                s.app_session_id.clone()
            }
        };
        // Ensure session exists in the index (or at least has a journal dir).
        let known = store::load_sessions_index().iter().any(|s| s.id == app_sid);
        if !known && store::load_messages(&app_sid).is_empty() {
            return Err(format!("session not found: {app_sid}"));
        }
        Ok(Self::rewind_points_from_journal(&app_sid))
    }

    pub(super) fn rewind_points_from_journal(app_sid: &str) -> Vec<RewindPointDto> {
        let msgs = store::load_messages(app_sid);
        let mut out = Vec::new();
        let mut idx = 0u32;
        for m in msgs {
            if !store::is_user_prompt_message(&m) {
                continue;
            }
            let raw = m.content.split_whitespace().collect::<Vec<_>>().join(" ");
            let preview = if raw.chars().count() > 80 {
                let truncated: String = raw.chars().take(79).collect();
                format!("{truncated}…")
            } else if raw.is_empty() {
                "…".into()
            } else {
                raw
            };
            out.push(RewindPointDto {
                prompt_index: idx,
                message_id: Some(m.id),
                preview,
            });
            idx = idx.saturating_add(1);
        }
        out
    }

    /// Rewind a session to a user-prompt index (keep that turn, drop after).
    /// Truncates the local journal to the selected prompt. Agent rewind is
    /// best-effort when this session is the live ACP session (`agent_ok`).
    pub async fn rewind_to_prompt_index(
        self: &Arc<Self>,
        app: AppHandle,
        target_prompt_index: u32,
        restore_files: bool,
        session_id: Option<String>,
    ) -> Result<RewindExecuteResult, String> {
        let app_sid = match session_id {
            Some(id) if !id.trim().is_empty() => id,
            _ => {
                let guard = self.inner.lock();
                let s = guard.as_ref().ok_or("no active session")?;
                s.app_session_id.clone()
            }
        };

        let journal_lock = self.post_turn_journal_lock(&app_sid);
        let _journal_guard = journal_lock.lock().await;
        self.stop_turn_before_rewind(&app, &app_sid).await?;

        let (live_match, backend, acp, agent_sid) = {
            let guard = self.inner.lock();
            match guard.as_ref() {
                Some(s) if s.app_session_id == app_sid => (
                    true,
                    s.backend.clone(),
                    s.acp.clone(),
                    s.meta.agent_session_id.clone(),
                ),
                _ => (false, String::new(), None, None),
            }
        };

        let msgs = store::load_messages(&app_sid);
        let user_count = store::user_prompt_count(&msgs);
        if user_count == 0 {
            return Err("no user messages to rewind".into());
        }
        if target_prompt_index >= user_count {
            return Err(format!(
                "user prompt index out of range: {target_prompt_index} (have {user_count})"
            ));
        }

        let rewind_fence = RewindFence::capture(&app_sid, target_prompt_index.saturating_add(1));

        let mut agent_ok = true;
        let mut agent_error: Option<String> = None;

        // Agent path only when this is the live session with a real ACP client.
        if live_match && backend != "mock_acp" && !AcpClient::use_mock() {
            if let (Some(client), Some(sid)) = (acp, agent_sid) {
                match tokio::time::timeout(
                    REWIND_AGENT_RPC_BUDGET,
                    client.rewind_execute_for(&sid, target_prompt_index, restore_files),
                )
                .await
                {
                    Ok(Ok(_)) => {
                        tracing::info!(
                            target: "session",
                            "rewind_to_prompt_index: agent rewound target={target_prompt_index}"
                        );
                    }
                    Ok(Err(e)) => {
                        let mut mapped_ok = false;
                        if let Some(have) = store::parse_agent_prompt_count_from_rewind_error(&e) {
                            match store::map_host_rewind_index_to_agent(
                                target_prompt_index,
                                user_count,
                                have,
                            ) {
                                Some(mapped) if mapped != target_prompt_index => {
                                    tracing::warn!(
                                        target: "session",
                                        error = %e,
                                        "agent rewind index {target_prompt_index} out of range (have {have}); retrying mapped {mapped}"
                                    );
                                    match tokio::time::timeout(
                                        REWIND_AGENT_RPC_BUDGET,
                                        client.rewind_execute_for(&sid, mapped, restore_files),
                                    )
                                    .await
                                    {
                                        Ok(Ok(_)) => {
                                            mapped_ok = true;
                                            tracing::info!(
                                                target: "session",
                                                "rewind_to_prompt_index: agent rewound mapped target={mapped}"
                                            );
                                        }
                                        Ok(Err(e2)) => {
                                            agent_ok = false;
                                            agent_error = Some(e2);
                                        }
                                        Err(_) => {
                                            agent_ok = false;
                                            agent_error = Some("agent rewind timed out".into());
                                        }
                                    }
                                }
                                None => {
                                    agent_ok = false;
                                    agent_error = Some(
                                        "turn exists only in reconstructed history after agent restart"
                                            .into(),
                                    );
                                    mapped_ok = true; // skip generic failure log
                                }
                                Some(_) => {}
                            }
                        }
                        if !mapped_ok {
                            agent_ok = false;
                            agent_error = Some(e.clone());
                            tracing::warn!(
                                target: "session",
                                error = %e,
                                "agent rewind failed; leaving local journal intact"
                            );
                        }
                    }
                    Err(_) => {
                        agent_ok = false;
                        agent_error = Some("agent rewind timed out".into());
                        tracing::warn!(
                            target: "session",
                            "agent rewind timed out; leaving local journal intact"
                        );
                    }
                }
            } else {
                agent_ok = false;
                agent_error = Some("agent not connected".into());
            }
        } else if !live_match {
            agent_ok = false;
            agent_error = Some("session not live; local journal only".into());
        }

        // A live agent that rejected rewind must keep the journal and the
        // bubbles. Truncating anyway is how the next send answers the prompt
        // the user just removed.
        if live_match && !agent_ok {
            return Err(agent_error
                .unwrap_or_else(|| "agent rewind failed; local journal left intact".into()));
        }

        let kept = store::truncate_through_user_prompt(&msgs, target_prompt_index)?;
        let kept_count = kept.len();
        self.commit_rewind(&app_sid, rewind_fence, &kept, !agent_ok)
            .await?;

        let snap = self.snapshot();
        Self::emit_state(&app, &snap);
        Ok(RewindExecuteResult {
            snapshot: snap,
            agent_ok,
            agent_error,
            local_ok: true,
            kept_count,
        })
    }
}
