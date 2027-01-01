//! Rewind timeline and journal checkpoints.

use std::sync::Arc;

use tauri::AppHandle;

use crate::acp_client::{AcpClient, RewindOutcome};
use crate::cli_sessions::rewind_fence::{RewindFence, RewindJournal};
use crate::error::AgentErrorCode;
use crate::store::{self};

use super::*;

/// Budget for a single agent rewind RPC. `AcpClient::request` already allows
/// `HANDSHAKE_TIMEOUT_SECS` per method name and `rewind_execute_for` probes
/// several names, so an unbounded await can park a rewind command for minutes
/// with the rollback dialog spinning. The local journal is the UI source of
/// truth, so exceeding the budget degrades to "agent rewind failed" instead.
const REWIND_AGENT_RPC_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

/// Only retry an index when the agent has explicitly reported how many
/// prompts it holds. Guessing an adjacent index can keep the abandoned turn.
async fn rewind_agent(
    client: &AcpClient,
    sid: &str,
    target: u32,
    host_count: u32,
    files: bool,
) -> Result<RewindOutcome, String> {
    tokio::time::timeout(REWIND_AGENT_RPC_BUDGET, async {
        match client.rewind_execute_for(sid, target, files).await {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                let Some(have) = store::parse_agent_prompt_count_from_rewind_error(&error) else {
                    return Err(error);
                };
                match store::map_host_rewind_index_to_agent(target, host_count, have) {
                    Some(mapped) if mapped != target => {
                        client.rewind_execute_for(sid, mapped, files).await
                    }
                    None if !files => Ok(RewindOutcome::NeedsFreshSession),
                    _ => Err(error),
                }
            }
        }
    })
    .await
    .map_err(|_| "agent rewind timed out".to_string())?
}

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
        journal: &RewindJournal<'_>,
        fence: RewindFence,
        cut: usize,
        reset_agent: bool,
        applied_agent: Option<&str>,
    ) -> Result<(), String> {
        let app_sid = journal.id;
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
        let detached = if reset_agent {
            // Avoid dropping a good link on an already stale local cut.
            // replace_journal checks again under the interprocess lock.
            journal.check_current()?;
            let detached = store::exclusively_owned_agent(&store::load_sessions_index(), app_sid);
            // A failed index write must leave the journal intact. If the
            // journal write fails later, bootstrap still sees the entire chat.
            store::clear_session_agent_link(app_sid, None)?;
            self.detach_session_agent(app_sid).await;
            detached
        } else {
            None
        };
        if let Err(error) = fence.replace_journal(journal, cut) {
            // Native rewind already ran, but the journal still contains the
            // old branch. Rebuild from disk on the next send. Never unlink
            // a replacement agent installed by another window.
            if let Some(agent) = applied_agent.filter(|_| !reset_agent) {
                self.discard_diverged_rewind_agent(app_sid, agent).await;
            }
            return Err(error);
        }
        if let Some(id) = detached {
            // Only release a private App store. Never remove shared terminal history.
            if let Err(e) = crate::agent_proc_home::unified::forget(&id) {
                tracing::warn!(session = %app_sid, %e, "retired private history still in use");
            }
        }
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

    async fn discard_diverged_rewind_agent(&self, id: &str, agent: &str) {
        let Some(_guard) = self
            .try_lock_connect(std::time::Duration::from_secs(CONNECT_WALL_CLOCK_SECS))
            .await
        else {
            tracing::warn!(session = %id, "could not lock session after rewind conflict");
            return;
        };
        if let Err(e) = store::clear_session_agent_link(id, Some(agent)) {
            tracing::warn!(session = %id, %e, "failed to invalidate rewound agent");
        }
        let obsolete = self
            .with_session_mut(id, |s| {
                s.meta.agent_session_id.as_deref() == Some(agent) && !Self::live_session_is_busy(s)
            })
            .unwrap_or_else(|| {
                self.parked
                    .lock()
                    .get(id)
                    .is_some_and(|s| s.meta.agent_session_id.as_deref() == Some(agent))
            });
        if obsolete {
            self.detach_session_agent(id).await;
        }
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
        let journal = RewindJournal::read(&app_sid)?;
        let user_prompt_count = store::user_prompt_count(&journal.rows);
        if user_prompt_count == 0 {
            return Err("no user message to rewind".into());
        }
        let rewind_fence = RewindFence::capture(&journal, user_prompt_count.saturating_sub(1));

        // Agent: discard last user turn. TUI semantics keep the selected turn and drop after;
        // so for "drop last user" we target the previous turn when count > 1.
        // Target 0 keeps the first turn. For the only turn reset the binding instead.
        let real_agent = backend != "mock_acp" && !AcpClient::use_mock();
        let reset_agent = if !real_agent {
            false
        } else if let (Some(client), Some(sid), Some(target)) = (
            acp,
            agent_sid.as_deref(),
            store::drop_last_user_prompt_exec_index(user_prompt_count),
        ) {
            rewind_agent(&client, sid, target, user_prompt_count, false).await?
                == RewindOutcome::NeedsFreshSession
        } else {
            true
        };

        // Local journal: keep messages strictly before the last *prompt* user message.
        let cut = store::cut_index_before_last_user_prompt(&journal.rows);
        let applied = agent_sid.as_deref().filter(|_| real_agent && !reset_agent);
        self.commit_rewind(&journal, rewind_fence, cut, reset_agent, applied)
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

        let journal = RewindJournal::read(&app_sid)?;
        let user_count = store::user_prompt_count(&journal.rows);
        if user_count == 0 {
            return Err("no user messages to rewind".into());
        }
        if target_prompt_index >= user_count {
            return Err(format!(
                "user prompt index out of range: {target_prompt_index} (have {user_count})"
            ));
        }

        let rewind_fence = RewindFence::capture(&journal, target_prompt_index.saturating_add(1));
        let kept_count = store::end_index_through_user_prompt(&journal.rows, target_prompt_index)
            .ok_or("invalid rewind cut")?;

        let real_agent = backend != "mock_acp" && !AcpClient::use_mock();
        let outcome = if !live_match {
            RewindOutcome::NeedsFreshSession
        } else if !real_agent {
            RewindOutcome::Applied
        } else if let (Some(client), Some(sid)) = (acp, agent_sid.as_deref()) {
            rewind_agent(&client, sid, target_prompt_index, user_count, restore_files).await?
        } else {
            return Err("agent not connected".into());
        };
        if restore_files {
            outcome.require_native()?;
        }
        let agent_ok = outcome == RewindOutcome::Applied;
        let agent_error =
            (!agent_ok).then(|| "conversation rebuilt from local history".to_string());

        let applied = agent_sid.as_deref().filter(|_| real_agent && agent_ok);
        self.commit_rewind(&journal, rewind_fence, kept_count, !agent_ok, applied)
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
