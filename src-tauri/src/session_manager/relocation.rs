//! Relocating a project changes the cwd of existing chats, including warm
//! agents that can accept a send without another session/connect.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use tauri::AppHandle;

use super::SessionManager;
use crate::store::{self, Project, SessionMeta};

/// Canonicalizing a missing folder fails precisely when the user needs
/// relocation. Compare verbatim drive/UNC paths to their picker forms too.
fn under_old_root(worktree: &str, old: &Path) -> bool {
    if Path::new(worktree).starts_with(old) {
        return true;
    }
    let root = old.to_string_lossy();
    if !root.starts_with(r"\\") && root.as_bytes().get(1) != Some(&b':') {
        return false;
    }
    let windows_path = |p: &str| {
        let norm = crate::cli_sessions::normalize_cwd_path(p);
        if let Some(unc) = norm.strip_prefix("//?/unc/") {
            format!("//{unc}")
        } else {
            norm.strip_prefix("//?/").unwrap_or(&norm).to_owned()
        }
    };
    Path::new(&windows_path(worktree)).starts_with(windows_path(&root))
}

fn reset_binding(row: &mut SessionMeta, old: &Path, canonical: Option<&Path>) {
    row.agent_session_id = None;
    row.fork_agent_session = false;
    row.fork_rewind_prompt_index = None;
    // Session API worktrees use canonical paths (e.g. Windows extended paths).
    // Keep independent checkouts, but never let a badge for the old root
    // override the new project path. Match components, not a string prefix.
    if row.worktree_path.as_deref().is_some_and(|p| {
        under_old_root(p, old) || canonical.is_some_and(|root| Path::new(p).starts_with(root))
    }) {
        row.worktree_path = None;
        row.worktree_branch = None;
        row.is_worktree_session = false;
    }
}

#[test]
fn relocation_matches_windows_canonical_worktrees_without_touching_siblings() {
    assert!(under_old_root(r"\\?\C:\Code\App", Path::new("c:/code/app")));
    assert!(under_old_root(
        r"\\?\UNC\S\Share\App\w1",
        Path::new(r"\\s\share\app")
    ));
    assert!(!under_old_root(
        r"\\?\C:\Code\App-old",
        Path::new("C:/Code/App")
    ));
    assert!(!under_old_root("/tmp/App-old", Path::new("/tmp/App")));
}

impl SessionManager {
    /// A single chat can move to a different project even when its ACP is
    /// parked. A plain disconnect would leave it available to direct sends.
    pub(crate) async fn rebind_session_project(
        &self,
        app: Option<&AppHandle>,
        id: &str,
        project_id: Option<String>,
        keep_fork_source: bool,
    ) -> Result<SessionMeta, String> {
        // Same lock order as send: let a rewind finish before locking focus.
        let journal = self.post_turn_journal_lock(id);
        let _journal = tokio::time::timeout(Duration::from_secs(5), journal.lock())
            .await
            .map_err(|_| "session_move_busy")?;
        let _connect = self
            .try_lock_connect(Duration::from_secs(5))
            .await
            .ok_or("session_move_busy")?;
        let plan = store::precheck_session_move(id, project_id.clone())?;
        if plan.cwd_changes {
            let _handoff = self.focus_handoff.read();
            // The parent may be idle while a child still writes in the old cwd.
            if self.session_is_busy(id)
                || self.pending_fast_sends.lock().contains_key(id)
                || self
                    .with_session_mut(id, |s| {
                        s.acp.as_ref().is_some_and(|a| a.has_active_subagents())
                    })
                    .unwrap_or(false)
                || self
                    .parked
                    .lock()
                    .get(id)
                    .is_some_and(|p| p.acp.has_active_subagents())
            {
                return Err("session_move_busy".into());
            }
        }
        // Commit before detaching: a refused or failed move must leave the
        // original process usable. No turn can open until detach completes.
        let meta = if keep_fork_source {
            store::set_session_project(id, project_id)?
        } else {
            store::move_session_to_project(id, project_id)?
        };
        if !plan.cwd_changes {
            return Ok(meta);
        }
        self.detach_session_agent(id).await;
        if let Some(s) = self
            .inner
            .lock()
            .as_mut()
            .filter(|s| s.app_session_id == id)
        {
            s.meta.clone_from(&meta);
            s.project_path = Some(plan.work_dir.clone());
            s.allow_cache = Default::default();
        }
        if let Some(app) = app {
            Self::emit_state(app, &self.snapshot());
            crate::remote_im::retarget_bindings_for_app_session(
                id,
                meta.project_id.clone(),
                &plan.work_dir,
            );
        }
        Ok(meta)
    }

    pub(crate) async fn relocate_project(
        &self,
        app: Option<&AppHandle>,
        id: &str,
        path: String,
    ) -> Result<Project, String> {
        // Serialize the busy check, both writes and detach with opening turns.
        // In particular a queued connect cannot restore the old parked child.
        let _guard = self
            .try_lock_connect(Duration::from_secs(5))
            .await
            .ok_or("project_connect_busy")?;
        let old = store::load_projects()
            .into_iter()
            .find(|p| p.id == id)
            .ok_or("project not found")?;
        if old.path == path {
            return store::relocate_project(id, path);
        }
        let (attached, live) = {
            let _handoff = self.focus_handoff.read();
            if self
                .any_busy_turn_for_project(Some(id), &old.path)
                .is_some()
            {
                return Err("agent_busy".into());
            }
            // Detached children can still write after the parent's prompt
            // ended. Their parent may be parked, with no active turn.
            let mut attached = HashSet::new();
            let mut include = |sid: &str, acp: Option<&crate::acp_client::AcpClient>| {
                if acp.is_some_and(|a| a.has_active_subagents()) {
                    return Err("agent_busy".to_owned());
                }
                attached.insert(sid.to_owned());
                Ok(())
            };
            let belongs = |row: &SessionMeta| row.project_id.as_deref() == Some(id);
            let live = {
                let slot = self.inner.lock();
                if let Some(s) = slot.as_ref().filter(|s| belongs(&s.meta)) {
                    include(&s.app_session_id, s.acp.as_deref())?;
                    Some(s.app_session_id.clone())
                } else {
                    None
                }
            };
            for s in self.background.lock().values().filter(|s| belongs(&s.meta)) {
                include(&s.app_session_id, s.acp.as_deref())?;
            }
            for s in self.parked.lock().values().filter(|s| belongs(&s.meta)) {
                include(&s.app_session_id, Some(&s.acp))?;
            }
            // Fast preflight can release connect_lock before a turn starts.
            if self
                .pending_fast_sends
                .lock()
                .keys()
                .any(|sid| attached.contains(sid))
            {
                return Err("agent_busy".into());
            }
            (attached, live)
        };

        // Validate and commit the folder before touching any resume links.
        // One index transaction also covers chats without a resident process.
        let old_path = Path::new(&old.path);
        let canonical = old_path.canonicalize().ok();
        let project = store::relocate_project(id, path)?;
        let result = store::update_sessions_index(|rows| {
            for row in rows
                .iter_mut()
                .filter(|s| s.project_id.as_deref() == Some(id))
            {
                reset_binding(row, old_path, canonical.as_deref());
            }
            Ok(())
        });
        if let Err(error) = result {
            // The original directory may no longer exist, so a reverse
            // relocate_project (which validates is_dir) would not suffice.
            let mut projects = store::load_projects();
            if let Some(row) = projects
                .iter_mut()
                .find(|p| p.id == id && p.path == project.path)
            {
                row.path = old.path;
                row.path_ok = old.path_ok;
                row.last_opened_at = old.last_opened_at;
                store::save_projects(&projects)?;
            }
            return Err(error);
        }
        for sid in attached {
            self.detach_session_agent(&sid).await;
        }
        if let Some(sid) = live {
            if let Some(s) = self
                .inner
                .lock()
                .as_mut()
                .filter(|s| s.app_session_id == sid)
            {
                reset_binding(&mut s.meta, old_path, canonical.as_deref());
                s.project_path = super::connect::session_cwd(
                    Some(&project),
                    s.meta.worktree_path.as_deref(),
                    None,
                )
                .map(str::to_owned);
            }
            if let Some(app) = app {
                Self::emit_state(app, &self.snapshot());
            }
        }
        Ok(project)
    }
}
