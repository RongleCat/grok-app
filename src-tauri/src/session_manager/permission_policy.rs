//! A process has a fixed CLI permission mode. The host, in contrast, can
//! change how it handles the next approval while a turn is still running.
use std::collections::HashMap;

use tauri::{AppHandle, Emitter};

use super::{LiveSession, SessionManager};
use crate::{
    permission::{effective_permission_policy, PermissionPolicy, SessionAllowCache},
    store::{self, Project, SessionMeta},
};

impl SessionManager {
    /// Each window resolves its own project, session and unsent draft.
    pub(crate) fn notify_permission_policy_changed(app: &AppHandle) {
        let _ = app.emit("session://permission-policy-changed", ());
    }

    /// A connect can be in the middle of publishing a new binding. Wait for
    /// it, then read the latest committed choices once for the whole pool.
    pub async fn refresh_permission_policies(&self, app: &AppHandle) {
        let connect = self.connect_lock.lock().await;
        let global = store::load_settings().permission_policy;
        let projects = store::load_projects();
        let sessions = store::load_sessions_index();
        let changed = self.reconcile_permission_policies(&global, &projects, &sessions);
        // Both send and connect check the pending flag under connect_lock.
        // Reaping a slow CLI must not block other chats from starting.
        drop(connect);
        Self::notify_permission_policy_changed(app);
        for session_id in changed {
            self.flush_pending_soft_respawn(app, &session_id).await;
        }
    }

    pub(super) fn reconcile_permission_policies(
        &self,
        global: &str,
        projects: &[Project],
        sessions: &[SessionMeta],
    ) -> Vec<String> {
        let rows: HashMap<_, _> = sessions.iter().map(|s| (s.id.as_str(), s)).collect();
        let mut changed = Vec::new();
        let mut refresh = |meta: &mut SessionMeta,
                           policy: &mut PermissionPolicy,
                           cache: &mut SessionAllowCache,
                           has_process: bool| {
            let Some(row) = rows.get(meta.id.as_str()) else {
                return;
            };
            // A moved chat must never grant its new project's permissions
            // to a process still bound to the old working directory.
            let project = meta
                .project_id
                .as_deref()
                .and_then(|id| projects.iter().find(|p| p.id == id));
            let next = if meta.project_id == row.project_id {
                meta.permission_policy.clone_from(&row.permission_policy);
                effective_permission_policy(
                    global,
                    meta.project_id
                        .as_ref()
                        .map(|_| project.is_some_and(|p| p.trusted)),
                    project.and_then(|p| p.permission_policy.as_deref()),
                    row.permission_policy.as_deref(),
                )
            } else {
                PermissionPolicy::Ask
            };
            if *policy == next {
                return;
            }
            *policy = next;
            cache.clear();
            if has_process {
                self.pending_soft_respawn
                    .lock()
                    .entry(meta.id.clone())
                    .or_insert_with(|| "permission_policy".into());
                changed.push(meta.id.clone());
            }
        };

        // Do not let a parent move between these tables while applying a
        // decision. No filesystem access or await under the handoff lock.
        let _handoff = self.focus_handoff.write();
        let mut refresh_live = |s: &mut LiveSession| {
            refresh(
                &mut s.meta,
                &mut s.policy,
                &mut s.allow_cache,
                s.acp.is_some(),
            );
        };
        if let Some(s) = self.inner.lock().as_mut() {
            refresh_live(s);
        }
        for s in self.background.lock().values_mut() {
            refresh_live(s);
        }
        for p in self.parked.lock().values_mut() {
            refresh(&mut p.meta, &mut p.policy, &mut p.allow_cache, true);
        }
        changed
    }
}
