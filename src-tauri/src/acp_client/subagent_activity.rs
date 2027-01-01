//! Process lifetime is longer than a prompt. A detached subagent can keep
//! working after its parent turn is Ready and the parent chat is parked.

use super::{
    AcpClient, Duration, HashMap, Instant, SubagentPhase, SubagentUpdate, PROMPT_IDLE_TIMEOUT_SECS,
};
use std::collections::VecDeque;

// Keep a bounded history of completed child identities, never their output.
const RECENT_FINISHES: usize = 1024;

#[derive(Default)]
pub(super) struct Activity {
    // CLI parent + child, scoped to this ACP process. Never retain output.
    active: HashMap<(String, String), Instant>,
    finished: VecDeque<(String, String)>,
}

impl Activity {
    fn expire(&mut self, now: Instant) {
        // Lost terminal frames must not pin a process indefinitely. Progress
        // renews this window, so there is no absolute run-duration limit.
        let idle = Duration::from_secs(PROMPT_IDLE_TIMEOUT_SECS);
        self.active
            .retain(|_, seen| now.saturating_duration_since(*seen) < idle);
    }

    fn note(&mut self, parent: &str, sub: &SubagentUpdate, now: Instant) {
        let key = (parent.to_owned(), sub.subagent_id.clone());
        match sub.phase {
            SubagentPhase::Spawned => {
                self.expire(now);
                if !self.finished.contains(&key) {
                    self.active.entry(key).or_insert(now);
                }
            }
            SubagentPhase::Progress => {
                // A delayed progress frame cannot revive a cancelled child.
                if let Some(seen) = self.active.get_mut(&key) {
                    *seen = now;
                }
            }
            SubagentPhase::Finished => {
                self.active.remove(&key);
                self.remember_finish(key);
            }
        }
    }

    fn remember_finish(&mut self, key: (String, String)) {
        if !self.finished.contains(&key) {
            if self.finished.len() == RECENT_FINISHES {
                self.finished.pop_front();
            }
            self.finished.push_back(key);
        }
    }

    /// A child may request a tool with its own wire session id. Only the
    /// enclosing chat has a permission surface. Never guess between parents.
    pub(super) fn gate_owner(&mut self, wire: &str) -> String {
        self.expire(Instant::now());
        let mut parents = self
            .active
            .keys()
            .filter(|(_, child)| child == wire)
            .map(|(parent, _)| parent);
        match (parents.next(), parents.next()) {
            (Some(parent), None) => parent.clone(),
            _ => wire.to_owned(),
        }
    }

    pub(super) fn cancel(&mut self, session_id: &str) {
        let ended: Vec<_> = self
            .active
            .keys()
            .filter(|(parent, _)| parent == session_id)
            .cloned()
            .collect();
        for key in ended {
            self.active.remove(&key);
            self.remember_finish(key);
        }
    }
}

impl AcpClient {
    pub(crate) fn has_active_child_for(&self, parent: &str, child: Option<&str>) -> bool {
        let mut activity = self.subagent_activity.lock();
        activity.expire(Instant::now());
        activity
            .active
            .keys()
            .any(|(owner, id)| owner == parent && child.is_none_or(|c| c == id))
    }

    pub(crate) fn has_active_subagents(&self) -> bool {
        let mut activity = self.subagent_activity.lock();
        activity.expire(Instant::now());
        !activity.active.is_empty()
    }

    pub(crate) fn note_subagent(&self, parent: &str, sub: &SubagentUpdate) {
        self.subagent_activity
            .lock()
            .note(parent, sub, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_client::{parse_subagent_update, AcpEvent};
    use serde_json::json;

    fn event(kind: &str) -> SubagentUpdate {
        let Some(AcpEvent::Subagent(sub)) =
            parse_subagent_update(kind, &json!({"subagent_id":"child"}))
        else {
            panic!("subagent event");
        };
        sub
    }

    #[test]
    fn subagent_activity_survives_parent_completion_and_releases_per_owner() {
        let client = AcpClient::test_stub(true);
        let spawn = event("subagent_spawned");
        let progress = event("subagent_progress");
        let finish = event("subagent_finished");
        client.note_subagent("one", &spawn);
        assert_eq!(client.subagent_activity.lock().gate_owner("child"), "one");
        client.note_subagent("two", &spawn);
        assert_eq!(client.subagent_activity.lock().gate_owner("child"), "child");
        client.subagent_activity.lock().cancel("one");
        assert!(client.has_active_subagents());
        assert_eq!(client.subagent_activity.lock().gate_owner("child"), "two");
        client.note_subagent("two", &finish);
        client.note_subagent("one", &progress);
        client.note_subagent("two", &progress);
        client.note_subagent("one", &spawn);
        client.note_subagent("two", &spawn);
        assert!(!client.has_active_subagents());
        assert_eq!(client.subagent_activity.lock().gate_owner("child"), "child");
    }

    #[test]
    fn subagent_activity_renews_on_progress_and_expires_silent_orphans() {
        let mut activity = Activity::default();
        let now = Instant::now();
        let idle = Duration::from_secs(PROMPT_IDLE_TIMEOUT_SECS);
        activity.note("a", &event("subagent_spawned"), now);
        activity.note("a", &event("subagent_progress"), now + idle / 2);
        activity.expire(now + idle);
        assert_eq!(activity.active.len(), 1);
        activity.expire(now + 2 * idle);
        assert!(activity.active.is_empty());
    }
}
