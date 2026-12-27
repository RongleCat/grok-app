//! Host-owned turn recovery. A scheduled task owns one prepared error boundary.

use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};

use crate::error::{AgentError, AgentErrorCode, ErrorRecovery};

use super::*;

pub(super) const TURN_RECOVERY_DELAYS: [Duration; 2] =
    [Duration::from_millis(750), Duration::from_millis(2_000)];

#[derive(Clone)]
pub(super) struct RecoveryFence {
    pub turn_id: String,
    pub generation: u64,
    pub error_message_id: String,
}

pub(crate) struct TurnRecoveryState {
    pub(crate) failed_turn_id: String,
    pub(crate) boundary: PendingTurnBoundaryPersist,
    pub(crate) error_message_id: String,
    pub(crate) generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TurnRecoveryPlan {
    pub attempt: usize,
    pub generation: u64,
    pub delay: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TurnRecoveryDecision {
    Surface,
    Recover(TurnRecoveryPlan),
}

/// 只有 Host 的临时错误分类可以恢复；已有其它回合时绝不覆盖其状态。
pub(super) fn plan_turn_recovery(
    error: &AgentError,
    active_turn_id: Option<&str>,
    failed_turn_id: &str,
    previous_attempt: Option<usize>,
    previous_generation: Option<u64>,
) -> TurnRecoveryDecision {
    if error.recovery_for_turn() != ErrorRecovery::Transient
        || active_turn_id != Some(failed_turn_id)
    {
        return TurnRecoveryDecision::Surface;
    }
    let attempt = previous_attempt.map_or(0, |attempt| attempt + 1);
    TURN_RECOVERY_DELAYS
        .get(attempt)
        .map_or(TurnRecoveryDecision::Surface, |delay| {
            TurnRecoveryDecision::Recover(TurnRecoveryPlan {
                attempt,
                generation: previous_generation.map_or(1, |generation| generation + 1),
                delay: *delay,
            })
        })
}

fn recovery_epoch_is_stale(current_epoch: Option<u64>, recovery_epoch: u64) -> bool {
    current_epoch.is_some_and(|epoch| epoch > recovery_epoch)
}

pub(super) fn recovery_epoch_is_current(current: Option<u64>, expected: u64) -> bool {
    current.unwrap_or(0) == expected
}

impl SessionManager {
    /// 新发送接管会话时，仍未恢复的失败必须可见。
    pub(super) fn cancel_turn_recovery(&self, app: &AppHandle, session_id: &str) {
        if let Some(state) = self.turn_recoveries.lock().remove(session_id) {
            Self::commit_session_persists(
                Some(app),
                vec![PendingSessionPersist::TurnBoundary(Box::new(
                    state.boundary,
                ))],
            );
        }
    }

    pub(super) fn bump_turn_recovery_epoch(&self, session_id: &str) {
        let next = self
            .turn_recovery_epoch
            .lock()
            .get(session_id)
            .map_or(1, |generation| generation + 1);
        self.turn_recovery_epoch
            .lock()
            .insert(session_id.to_string(), next);
    }

    /// Stop / 删除会话不发布已被用户丢弃的旧失败。
    pub(super) fn discard_turn_recovery(&self, session_id: &str) {
        self.turn_recoveries.lock().remove(session_id);
    }

    pub(super) fn plan_failed_turn(
        &self,
        session_id: &str,
        failed_turn_id: &str,
        error: &AgentError,
    ) -> TurnRecoveryDecision {
        let active_turn_id = if self
            .with_session_mut(session_id, |session| {
                session.active_turn_id.as_deref() == Some(failed_turn_id)
                    && (session.prompt_in_flight
                        || session.fsm.state() == SessionState::Disconnected)
            })
            .unwrap_or(false)
        {
            Some(failed_turn_id)
        } else {
            None
        };
        let count = self.turn_recovery_counts.lock().get(session_id).cloned();
        let previous_attempt = count.map(|(_, attempt)| attempt);
        plan_turn_recovery(
            error,
            active_turn_id,
            failed_turn_id,
            previous_attempt,
            self.turn_recovery_epoch.lock().get(session_id).copied(),
        )
    }

    /// 统一的 ACP/turn 失败入口；空 boundary 表示该错误已过期，不产生任何副作用。
    pub(super) fn handle_failed_turn(
        self: &Arc<Self>,
        app: AppHandle,
        session_id: &str,
        failed_turn_id: &str,
        error: &AgentError,
    ) {
        let plan = self.plan_failed_turn(session_id, failed_turn_id, error);
        let Some((boundary, plan)) =
            self.prepare_failed_turn(session_id, failed_turn_id, error, plan)
        else {
            return;
        };
        if let Some(boundary) = self.schedule_turn_recovery(
            app.clone(),
            session_id.to_string(),
            failed_turn_id.to_string(),
            error,
            boundary,
            plan,
        ) {
            self.with_session_mut(session_id, |session| {
                let _ = session.fsm.fail_with(error.clone());
            });
            Self::commit_session_persists(
                Some(&app),
                vec![PendingSessionPersist::TurnBoundary(Box::new(boundary))],
            );
        }
        self.emit_for_session(&app, session_id);
    }

    pub(super) fn handle_acp_failure(
        self: &Arc<Self>,
        app: AppHandle,
        session_id: &str,
        failed_turn_id: Option<String>,
        error: &AgentError,
    ) {
        let Some(turn_id) = failed_turn_id else {
            return;
        };
        self.handle_failed_turn(app, session_id, &turn_id, error);
    }

    /// 在 session 锁内核验失败归属、准备 error boundary 并保留恢复所有权。
    pub(super) fn prepare_failed_turn(
        &self,
        session_id: &str,
        failed_turn_id: &str,
        error: &AgentError,
        plan: TurnRecoveryDecision,
    ) -> Option<(PendingTurnBoundaryPersist, TurnRecoveryDecision)> {
        self.with_session_mut(session_id, |session| {
            if session.active_turn_id.as_deref() != Some(failed_turn_id)
                || !session.prompt_in_flight
            {
                return None;
            }
            let boundary = Self::prepare_turn_error(session, error, &mut Vec::new());
            if matches!(plan, TurnRecoveryDecision::Surface) {
                let _ = session.fsm.fail_with(error.clone());
            }
            Some((boundary, plan))
        })
        .flatten()
    }

    /// 返回 Some 表示恢复未接管，调用方必须发布原错误；None 表示已排程。
    pub(super) fn schedule_turn_recovery(
        self: &Arc<Self>,
        app: AppHandle,
        session_id: String,
        failed_turn_id: String,
        error: &AgentError,
        boundary: PendingTurnBoundaryPersist,
        plan: TurnRecoveryDecision,
    ) -> Option<PendingTurnBoundaryPersist> {
        let TurnRecoveryDecision::Recover(plan) = plan else {
            return Some(boundary);
        };
        let error_message_id = boundary.message.id.clone();
        let state = TurnRecoveryState {
            failed_turn_id: failed_turn_id.clone(),
            boundary,
            error_message_id,
            generation: plan.generation,
        };
        // 新排程若替代旧排程，旧失败不得悄然消失。
        if let Some(previous) = self
            .turn_recoveries
            .lock()
            .insert(session_id.clone(), state)
        {
            Self::commit_session_persists(
                None,
                vec![PendingSessionPersist::TurnBoundary(Box::new(
                    previous.boundary,
                ))],
            );
        }
        tracing::info!(
            session = %session_id,
            turn = %failed_turn_id,
            attempt = plan.attempt,
            "transient turn failure scheduled for silent recovery"
        );
        self.turn_recovery_counts.lock().insert(
            session_id.clone(),
            (failed_turn_id.clone(), plan.attempt + 1),
        );
        self.with_session_mut(&session_id, |session| {
            session.prompt_in_flight = false;
            let _ = session.fsm.fail_with(error.clone());
        });
        self.spawn_turn_recovery(app, session_id, plan.delay);
        None
    }

    fn recovery_fence_current(&self, session_id: &str, fence: &RecoveryFence) -> bool {
        recovery_epoch_is_current(
            self.turn_recovery_epoch.lock().get(session_id).copied(),
            fence.generation,
        ) && self
            .with_session_mut(session_id, |session| {
                session.active_turn_id.as_deref() == Some(fence.turn_id.as_str())
                    && !session.prompt_in_flight
            })
            .unwrap_or(false)
    }

    fn finish_recovery_with_error(
        &self,
        app: &AppHandle,
        session_id: &str,
        fence: &RecoveryFence,
        error: AgentError,
    ) {
        let Some(state) = self.turn_recoveries.lock().remove(session_id) else {
            return;
        };
        if !self.recovery_fence_current(session_id, fence) {
            Self::commit_session_persists(
                Some(app),
                vec![PendingSessionPersist::TurnBoundary(Box::new(
                    state.boundary,
                ))],
            );
            return;
        }
        self.with_session_mut(session_id, |session| {
            let _ = session.fsm.fail_with(error);
        });
        Self::commit_session_persists(
            Some(app),
            vec![PendingSessionPersist::TurnBoundary(Box::new(
                state.boundary,
            ))],
        );
        self.emit_for_session(app, session_id);
    }

    fn spawn_turn_recovery(self: &Arc<Self>, app: AppHandle, session_id: String, delay: Duration) {
        let manager = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let mgr = manager;
            tokio::time::sleep(delay).await;
            let Some(fence) =
                mgr.turn_recoveries
                    .lock()
                    .get(&session_id)
                    .map(|state| RecoveryFence {
                        turn_id: state.failed_turn_id.clone(),
                        generation: state.generation,
                        error_message_id: state.error_message_id.clone(),
                    })
            else {
                return;
            };
            // RPC 超时不代表模型没有执行。先收齐 Agent 历史，再重连恢复上下文。
            tokio::time::sleep(Duration::from_millis(500)).await;
            let changed =
                post_turn_reconcile::reconcile_linked_session(&mgr, &session_id, &fence.turn_id)
                    .await;
            if recovery_epoch_is_stale(
                mgr.turn_recovery_epoch.lock().get(&session_id).copied(),
                fence.generation,
            ) {
                return;
            }
            mgr.with_session_mut(&session_id, |session| {
                session.active_turn_id = Some(fence.turn_id.clone());
            });
            if changed > 0 {
                let _ = app.emit(
                    "session://journal_reconciled",
                    serde_json::json!({ "sessionId": session_id, "changed": changed }),
                );
            }
            // 超时的旧 prompt 可能已经执行：先结束并回收原进程，避免重连复用
            // 仍在工作的 ACP 后再发出第二个请求。
            let original = mgr.with_session_mut(&session_id, |session| {
                (session.acp.clone(), session.meta.agent_session_id.clone())
            });
            if let Some((Some(acp), agent_sid)) = original {
                if let Some(sid) = agent_sid {
                    let _ = acp.cancel_for(&sid).await;
                } else {
                    let _ = acp.cancel().await;
                }
            }
            mgr.drop_session_agent(&app, &session_id).await;
            // 重连期间保留已取出的错误；失败时由同一持有者发布。
            let snapshot = match mgr
                .connect(app.clone(), None, Some(session_id.clone()), None, None)
                .await
            {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::warn!(session = %session_id, error = %error, "turn recovery reconnect failed");
                    if !recovery_epoch_is_stale(
                        mgr.turn_recovery_epoch.lock().get(&session_id).copied(),
                        fence.generation,
                    ) {
                        mgr.finish_recovery_with_error(
                            &app,
                            &session_id,
                            &fence,
                            crate::acp_client::classify_agent_error(&error),
                        );
                    }
                    return;
                }
            };
            if recovery_epoch_is_stale(
                mgr.turn_recovery_epoch.lock().get(&session_id).copied(),
                fence.generation,
            ) {
                return;
            }
            if snapshot.last_error.is_some() || snapshot.state != SessionState::Ready {
                let error = snapshot.last_error.clone().unwrap_or_else(|| {
                    AgentError::new(AgentErrorCode::ConnectFailed, "reconnect failed")
                });
                mgr.finish_recovery_with_error(&app, &session_id, &fence, error);
                return;
            }
            match mgr
                .send_message_recovery(
                    app.clone(),
                    session_id.clone(),
                    automatic_recovery_prompt().to_string(),
                    fence.turn_id.clone(),
                    fence.generation,
                )
                .await
            {
                Ok(_) => {
                    let _ = app.emit(
                        "session://turn_recovery",
                        serde_json::json!({
                            "sessionId": session_id,
                            "messageId": fence.error_message_id,
                            "status": "accepted",
                        }),
                    );
                }
                Err(error) => {
                    tracing::warn!(session = %session_id, error = %error, "automatic turn continuation failed");
                    if !error.starts_with("TURN_CANCELLED:") {
                        mgr.finish_recovery_with_error(
                            &app,
                            &session_id,
                            &fence,
                            crate::acp_client::classify_agent_error(&error),
                        );
                    }
                }
            }
        });
    }
}

pub(super) fn automatic_recovery_prompt() -> &'static str {
    "The previous turn stopped with a transient error.\n\
Wake up and continue the user's last request from the first unfinished step.\n\
Do not redo steps that already succeeded.\n\
Check your Steps against the real work and update them to match what you are actually doing — do this silently.\n\
Do not assume a previous permission prompt is still open — request approval again if you need to run a command."
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AgentErrorCode;

    #[test]
    fn transient_failures_get_two_bounded_attempts() {
        let error = AgentError::new(AgentErrorCode::NetworkProvider, "rpc timeout");
        let TurnRecoveryDecision::Recover(first) =
            plan_turn_recovery(&error, Some("turn-1"), "turn-1", None, None)
        else {
            panic!("first timeout must recover");
        };
        assert_eq!(first.delay, Duration::from_millis(750));
        let TurnRecoveryDecision::Recover(second) = plan_turn_recovery(
            &error,
            Some("turn-1"),
            "turn-1",
            Some(first.attempt),
            Some(first.generation),
        ) else {
            panic!("second timeout must recover");
        };
        assert_eq!(second.attempt, 1);
        assert_eq!(
            plan_turn_recovery(
                &error,
                Some("turn-1"),
                "turn-1",
                Some(second.attempt),
                Some(second.generation),
            ),
            TurnRecoveryDecision::Surface
        );
    }

    #[test]
    fn permanent_errors_and_superseded_turns_surface() {
        let auth = AgentError::new(AgentErrorCode::AuthFailed, "401");
        let transient = AgentError::new(AgentErrorCode::NetworkProvider, "timeout");
        assert_eq!(
            plan_turn_recovery(&auth, Some("turn-1"), "turn-1", None, None),
            TurnRecoveryDecision::Surface
        );
        assert_eq!(
            plan_turn_recovery(&transient, Some("turn-2"), "turn-1", None, None),
            TurnRecoveryDecision::Surface
        );
        assert_eq!(
            plan_turn_recovery(&transient, None, "turn-1", None, None),
            TurnRecoveryDecision::Surface
        );
    }

    #[test]
    fn a_new_turn_id_in_the_same_chain_uses_the_remaining_budget() {
        let error = AgentError::new(AgentErrorCode::NetworkProvider, "timeout");
        let plan = plan_turn_recovery(&error, Some("turn-2"), "turn-2", Some(0), Some(3));
        assert!(matches!(plan, TurnRecoveryDecision::Recover(_)));
        let exhausted = plan_turn_recovery(&error, Some("turn-3"), "turn-3", Some(2), Some(3));
        assert_eq!(exhausted, TurnRecoveryDecision::Surface);
    }

    #[test]
    fn only_a_newer_session_epoch_cancels_recovery() {
        assert!(!recovery_epoch_is_stale(None, 0));
        assert!(!recovery_epoch_is_stale(Some(1), 1));
        assert!(recovery_epoch_is_stale(Some(2), 1));
        assert!(!recovery_epoch_is_stale(Some(2), 3));
    }

    #[test]
    fn cancellation_does_not_start_a_new_turn() {
        let error = AgentError::new(AgentErrorCode::NetworkProvider, "turn cancelled");
        assert_eq!(
            plan_turn_recovery(&error, Some("turn-1"), "turn-1", None, None),
            TurnRecoveryDecision::Surface
        );
    }

    #[test]
    fn production_preparation_keeps_the_failed_turn_retryable() {
        let _home = crate::test_support::TestAppHome::new("recovery-prepare-order");
        let manager = SessionManager::new();
        let mut session = crate::session_manager::control::recycle_tests::ready_session(
            "recover-me",
            "proc-recover",
            "agent-recover",
            "official",
        );
        session.active_turn_id = Some("turn-1".into());
        session.prompt_in_flight = true;
        let _ = session.fsm.begin_stream();
        *manager.inner.lock() = Some(session);
        let error = AgentError::new(AgentErrorCode::NetworkProvider, "rpc timeout");
        let plan = manager.plan_failed_turn("recover-me", "turn-1", &error);
        let (boundary, plan) = manager
            .prepare_failed_turn("recover-me", "turn-1", &error, plan)
            .expect("active transient failure must prepare an error");
        assert!(matches!(plan, TurnRecoveryDecision::Recover(_)));
        assert_eq!(boundary.emit_event, "session://turn_error");
    }

    #[test]
    fn recovery_send_rejects_a_stale_epoch_before_turn_open() {
        assert!(!recovery_epoch_is_current(Some(2), 1));
        assert!(recovery_epoch_is_current(Some(1), 1));
        assert!(!recovery_epoch_is_current(None, 1));
    }

    #[test]
    fn a_stopped_turn_cannot_prepare_a_new_failure() {
        let _home = crate::test_support::TestAppHome::new("recovery-stopped-turn");
        let manager = SessionManager::new();
        let session = crate::session_manager::control::recycle_tests::ready_session(
            "stopped",
            "proc-stopped",
            "agent-stopped",
            "official",
        );
        *manager.inner.lock() = Some(session);
        let error = AgentError::new(AgentErrorCode::NetworkProvider, "late timeout");
        let plan = manager.plan_failed_turn("stopped", "turn-1", &error);
        assert!(manager
            .prepare_failed_turn("stopped", "turn-1", &error, plan)
            .is_none());
    }
}
