//! Host session manager: real ACP default; mock only if GROK_APP_ACP=mock.
//!
//! Process policy (I01–I03) — multi-session, no monopoly:
//! - One ACP process per App session (live / background-busy / parked-ready).
//! - Switching chats **never** cancels a busy turn: Streaming / AwaitingPermission
//!   / open tools / deferred prompt_complete demote to `background` (event pump
//!   kept). Only true idle Ready parks warm.
//! - Processes are **not** stolen across App sessions (no same-cwd rebind).
//! - Cap: `maxConcurrentAgents` (default 8, cap 32). Over cap → reclaim idle
//!   parked first; `PROCESS_LIMIT` only when busy slots are full. **Never** kill
//!   background-busy or open-tool turns for capacity.
//! - Agent processes are never killed on elapsed time; only capacity reclaim
//!   and explicit user actions end them.
//! - soft_respawn skips mid-turn live sessions.
//!
//! Streaming performance (I04 / I06):
//! - Mid-stream journal upserts are throttled (≥500ms adaptive; force only at turn end).
//! - Pure stream silence: silent heal first (orphan tools / ready-eligible when
//!   the agent RPC already finished), then soft `session://stream_stall`
//!   (Keep waiting / End turn). **Never auto-cancel a user-initiated turn** —
//!   long silence re-prompts only; only the user may End turn.

mod connect;
mod continuity_gate;
mod control;
mod events;
mod events_bg;
mod fork_trim;
mod journal;
mod post_turn_reconcile;
mod process;
mod recovery;
mod stream;
mod turn;
mod types;
mod watchdog;
mod workflow_host;

// Multi-session event routing (P0 shared-process load-replay safety).
pub(crate) use stream::utf16_len;
pub(crate) use stream::StreamEmitPayload;
pub(crate) use stream::{has_turn_end_marker_after_last_user, TurnEventRoute};
#[cfg(test)]
pub(crate) use stream::{resolve_turn_event_route_with, BackgroundRoute};
#[allow(unused_imports)]
pub(crate) use stream::{
    PendingSessionPersist, PendingStreamJournalFlush, PendingTurnBoundaryPersist,
};

#[cfg(test)]
mod media_tests;
#[cfg(test)]
mod routing_tests;
#[cfg(test)]
mod stall_tests;

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, AtomicUsize},
        Arc,
    },
};

use parking_lot::Mutex;

use crate::session_fsm::SessionState;

use types::*;

pub(crate) use types::{
    extract_tool_input, tool_journal_richer, ExternalSessionSignals, RewindExecuteResult,
    RewindPointDto, SessionSnapshot, StopReport, UiAskUserRequest, UiPermissionRequest,
    TOOL_OUTPUT_MAX_PUB, TOOL_OUTPUT_SENTINEL,
};

pub struct SessionManager {
    /// Child ACP session → owning App session and lifecycle subagent ID.
    /// process_id → child_session_id → route（嵌套映射避免热路径查找时分配 key）。
    pub(super) child_sessions: Mutex<HashMap<String, HashMap<String, ChildSessionRoute>>>,
    /// 子会话路由总数；为 0 时普通 token 事件可完全跳过 child_sessions 锁。
    pub(super) child_route_count: AtomicUsize,
    /// Currently focused live session (UI-bound for send).
    pub(super) inner: Mutex<Option<LiveSession>>,
    /// Busy sessions still receiving ACP events (streaming / permission).
    /// Keyed by app session id. Enables multi-session parallel streaming.
    pub(super) background: Mutex<HashMap<String, LiveSession>>,
    /// Warm Ready agents for other App sessions (keyed by app session id).
    pub(super) parked: Mutex<HashMap<String, ParkedAgent>>,
    /// Process prewarmed while the user is composing a new chat (no session yet).
    pub(super) prewarm: Mutex<PrewarmState>,
    /// Generation token for cancellable prewarm tasks. A task that started
    /// before recycle/route change must not publish a stale Ready child after
    /// a newer prewarm has taken ownership of the slot.
    pub(super) prewarm_epoch: AtomicU64,
    /// Tool identity learned from in_progress `tool_call` notifications
    /// (terminal `tool_call_update` payloads are status-only). Keyed by
    /// app session id → tool call id. See `remember_tool_identity`.
    pub(super) tool_identities: std::sync::Mutex<
        std::collections::HashMap<String, std::collections::HashMap<String, ToolIdentity>>,
    >,
    /// Serialize connect / park / unpark so openSession prefetch cannot race first send.
    pub(super) connect_lock: tokio::sync::Mutex<()>,
    /// Latest-wins generation for `session_connect`. A timed-out or superseded
    /// waiter must not enter `connect_inner` after it finally acquires the lock.
    pub(super) connect_epoch: AtomicU64,
    /// ACP children spawned inside `connect_inner` that are not yet (or no
    /// longer) the live/parked slot owner. Wall-clock abort sweeps this list
    /// with `kill_acp_bounded` so a cancelled handshake cannot leak workers.
    pub(super) pending_children: Mutex<Vec<PendingAcpChild>>,
    /// Per-session locks that serialize a prompt's user-journal append with
    /// post-turn reconciliation. Retry sleeps never hold these locks, and one
    /// chat never delays another chat's send.
    pub(super) post_turn_journal_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Soft-respawn requested while the session was mid-turn (YOLO off,
    /// effort change, proxy, …). Flushed when the turn becomes idle so
    /// the next process picks up spawn flags (P0-5 / #598).
    pub(super) pending_soft_respawn: Mutex<HashMap<String, String>>,
    /// 每个失败回合最多一个恢复任务；新回合、Stop 和删除会话使旧任务失效。
    pub(super) turn_recoveries: Mutex<HashMap<String, recovery::TurnRecoveryState>>,
    /// 已排程/执行中的恢复不留在 map 时也保留次数，防止失败链无限重试。
    pub(super) turn_recovery_counts: Mutex<HashMap<String, (String, usize)>>,
    pub(super) turn_recovery_epoch: Mutex<HashMap<String, u64>>,
    /// 测试专用：强制 `set_config_option` 热路径的结果，绕过真实 RPC。
    #[cfg(test)]
    pub(super) hot_effort_result: Mutex<Option<Result<(), String>>>,
}

#[derive(Clone)]
pub(super) struct ChildSessionRoute {
    pub app_session_id: String,
    pub subagent_id: String,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            child_sessions: Mutex::new(HashMap::new()),
            child_route_count: AtomicUsize::new(0),
            inner: Mutex::new(None),
            background: Mutex::new(HashMap::new()),
            parked: Mutex::new(HashMap::new()),
            prewarm: Mutex::new(PrewarmState::None),
            prewarm_epoch: AtomicU64::new(0),
            tool_identities: std::sync::Mutex::new(std::collections::HashMap::new()),
            connect_lock: tokio::sync::Mutex::new(()),
            connect_epoch: AtomicU64::new(0),
            pending_children: Mutex::new(Vec::new()),
            post_turn_journal_locks: Mutex::new(HashMap::new()),
            pending_soft_respawn: Mutex::new(HashMap::new()),
            turn_recoveries: Mutex::new(HashMap::new()),
            turn_recovery_counts: Mutex::new(HashMap::new()),
            turn_recovery_epoch: Mutex::new(HashMap::new()),
            #[cfg(test)]
            hot_effort_result: Mutex::new(None),
        }
    }

    /// Drop bookkeeping for a chat that no longer exists in the store.
    pub fn forget_deleted_session(&self, session_id: &str) {
        self.pending_soft_respawn.lock().remove(session_id);
        self.discard_turn_recovery(session_id);
        self.turn_recovery_counts.lock().remove(session_id);
        self.bump_turn_recovery_epoch(session_id);
        self.remove_session_child_routes(session_id);
        let kids: Vec<PendingAcpChild> = {
            let mut list = self.pending_children.lock();
            let mut taken = Vec::new();
            list.retain(|c| {
                if c.session_id.as_deref() == Some(session_id) {
                    taken.push(c.clone());
                    false
                } else {
                    true
                }
            });
            taken
        };
        if !kids.is_empty() {
            tokio::spawn(async move {
                for child in kids {
                    SessionManager::kill_acp_bounded(&child.acp).await;
                }
            });
        }
    }

    pub(super) fn invalidate_prewarm_epoch(&self) {
        self.prewarm_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    pub(super) fn post_turn_journal_lock(
        &self,
        app_session_id: &str,
    ) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.post_turn_journal_locks.lock();
        Arc::clone(
            locks
                .entry(app_session_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// True when any live or background session is mid-turn (streaming / tools / connect).
    /// Used by the host automation scheduler to avoid stealing agent slots.
    pub fn any_turn_busy(&self) -> bool {
        {
            let guard = self.inner.lock();
            if let Some(s) = guard.as_ref() {
                if s.prompt_in_flight
                    || matches!(
                        s.fsm.state(),
                        SessionState::Streaming
                            | SessionState::AwaitingPermission
                            | SessionState::Connecting
                    )
                    || !s.open_tool_ids.is_empty()
                {
                    return true;
                }
            }
        }
        let bg = self.background.lock();
        for s in bg.values() {
            if s.prompt_in_flight
                || matches!(
                    s.fsm.state(),
                    SessionState::Streaming
                        | SessionState::AwaitingPermission
                        | SessionState::Connecting
                )
                || !s.open_tool_ids.is_empty()
            {
                return true;
            }
        }
        false
    }
}
