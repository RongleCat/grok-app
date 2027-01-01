//! Resolve once per operation. Both the picker and the writer use the same
//! project root, active GROK_HOME, name precedence and runtime generation.
use super::{
    default_workflow_template, javascript, sanitize_workflow_name, workflow_name_from_file_name,
    DiscoverWorkflowsResult, WorkflowCreateResult, WorkflowDef,
};
use crate::{cli_probe, paths, providers, store};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

pub(super) fn uses_javascript(version: Option<&str>) -> bool {
    version
        .and_then(cli_probe::extract_version_token)
        .and_then(|s| crate::app_update::parse_semver(&s))
        .is_none_or(|(major, _, _)| major >= 2)
}

pub(super) struct Folders {
    pub home: PathBuf,
    pub project: Option<PathBuf>,
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true; // FILE_ATTRIBUTE_REPARSE_POINT includes directory junctions.
        }
    }
    meta.is_symlink()
}

fn git_root(workspace: &Path) -> &Path {
    workspace
        .ancestors()
        .find(|p| {
            p.join(".git")
                .symlink_metadata()
                .is_ok_and(|m| !is_link(&m) && (m.is_file() || m.is_dir()))
        })
        .unwrap_or(workspace)
}

fn git_pointer(path: &Path, prefix: &str) -> Option<PathBuf> {
    let meta = path.symlink_metadata().ok()?;
    if is_link(&meta) || !meta.is_file() || meta.len() > 16 * 1024 {
        return None;
    }
    let mut raw = String::new();
    fs::File::open(path)
        .ok()?
        .take(16 * 1024)
        .read_to_string(&mut raw)
        .ok()?;
    let value = raw.trim_end().strip_prefix(prefix)?;
    path.parent()?.join(value).canonicalize().ok()
}

/// An unregistered path cannot grant itself trust with a forged .git file.
/// A linked checkout must also be registered back in a trusted repository.
fn linked_worktree(root: &Path, trusted: &[PathBuf]) -> bool {
    let marker = root.join(".git");
    let Some(entry) = git_pointer(&marker, "gitdir: ") else {
        return false;
    };
    let Some(owner) = entry.ancestors().nth(3) else {
        return false;
    };
    trusted.iter().any(|p| owner.starts_with(p))
        && entry.parent() == Some(owner.join(".git").join("worktrees").as_path())
        && git_pointer(&entry.join("gitdir"), "").as_deref() == Some(marker.as_path())
}

fn project_root(input: &Path, trusted: &[PathBuf]) -> Option<PathBuf> {
    if !input.is_absolute() || input.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let workspace = input.canonicalize().ok().filter(|p| p.is_dir())?;
    let root = git_root(&workspace);
    if trusted.iter().any(|p| root.starts_with(p)) || linked_worktree(root, trusted) {
        return Some(root.to_path_buf());
    }
    None
}

fn trusted_project(raw: &str) -> Option<PathBuf> {
    // path_scope also permits all of temp and explicit media grants. Neither
    // is sufficient authority to install an executable workflow.
    let trusted: Vec<_> = store::load_projects()
        .into_iter()
        .filter(|p| p.trusted && !p.is_ssh_remote() && !p.is_legacy_general())
        .map(|p| PathBuf::from(p.path))
        .filter_map(|p| p.canonicalize().ok().filter(|p| p.is_dir()))
        .collect();
    project_root(Path::new(raw), &trusted)
}

// Never follow a .grok, agent-home or workflows symlink. Create each level
// individually so even a broken link cannot redirect a new directory.
pub(super) fn checked_dir(dir: &Path, create: bool) -> io::Result<bool> {
    let parent = dir.parent().ok_or(io::ErrorKind::InvalidInput)?;
    for path in [parent, dir] {
        if create {
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        match path.symlink_metadata() {
            Ok(m) if m.is_dir() && !is_link(&m) => {}
            Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
            Err(e) if !create && e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

pub(super) fn regular_file(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && !is_link(&m))
}

impl Folders {
    pub(super) fn resolve(project_path: Option<&str>, mode: &str) -> Self {
        let custom = matches!(
            providers::active_route(),
            providers::ActiveRoute::Custom { .. }
        );
        Self {
            home: paths::resolve_inference_grok_home(mode, custom),
            project: project_path
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .and_then(trusted_project),
        }
    }

    fn user_dir(&self) -> PathBuf {
        self.home.join("workflows")
    }

    fn project_dir(&self) -> Option<PathBuf> {
        self.project
            .as_ref()
            .map(|p| p.join(".grok").join("workflows"))
    }

    fn dirs(&self) -> impl Iterator<Item = (&'static str, PathBuf)> {
        self.project_dir()
            .map(|p| ("project", p))
            .into_iter()
            .chain(std::iter::once(("user", self.user_dir())))
    }

    pub(super) fn definitions(&self, javascript: bool) -> Vec<WorkflowDef> {
        let mut seen = HashSet::new();
        let mut defs = Vec::new();
        for (scope, dir) in self.dirs() {
            if !checked_dir(&dir, false).unwrap_or(false) {
                continue;
            }
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            let mut local = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = entry
                    .file_name()
                    .to_str()
                    .and_then(workflow_name_from_file_name)
                else {
                    continue;
                };
                if (javascript
                    || path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("rhai")))
                    && regular_file(&path)
                {
                    local.push(WorkflowDef {
                        name,
                        path: path.to_string_lossy().into_owned(),
                        scope: scope.into(),
                    });
                }
            }
            // Prefer project over user, JS over Rhai in a scope, then break
            // any case-only ties independently of OS directory listing order.
            local.sort_by_cached_key(|d| {
                (d.name.to_ascii_lowercase(), !d.javascript(), d.path.clone())
            });
            defs.extend(
                local
                    .into_iter()
                    .filter(|d| seen.insert(d.name.to_ascii_lowercase())),
            );
        }
        defs
    }

    pub(super) fn list(&self, javascript: bool) -> DiscoverWorkflowsResult {
        let bundled = "bundled/skills/create-workflow/SKILL.md";
        let mut skill = self.home.join(bundled);
        if !skill.is_file() {
            skill = crate::process_util::user_home().join(".grok").join(bundled);
        }
        DiscoverWorkflowsResult {
            javascript,
            workflows: self.definitions(javascript),
            user_dir: self.user_dir().to_string_lossy().into_owned(),
            project_dir: self.project_dir().map(|p| p.to_string_lossy().into_owned()),
            agent_home_dir: None,
            create_workflow_skill: skill.to_string_lossy().into_owned(),
        }
    }

    fn check_collisions(&self, stem: &str, path: &Path) -> Result<bool, String> {
        let mut exists = false;
        for (_, dir) in self.dirs() {
            if !checked_dir(&dir, false).map_err(|e| format!("invalid workflow directory: {e}"))? {
                continue;
            }
            let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
            for entry in entries {
                let other = entry.map_err(|e| e.to_string())?.path();
                if !other
                    .file_stem()
                    .is_some_and(|s| s.eq_ignore_ascii_case(stem))
                    || !other.extension().is_some_and(|s| {
                        s.eq_ignore_ascii_case("js") || s.eq_ignore_ascii_case("rhai")
                    })
                {
                    continue;
                }
                if other != path || !regular_file(&other) {
                    return Err("workflow name conflict".into());
                }
                exists = true;
            }
        }
        Ok(exists)
    }

    pub(super) fn create(
        &self,
        name: &str,
        scope: &str,
        javascript: bool,
        force: bool,
        expected: Option<&str>,
    ) -> Result<WorkflowCreateResult, String> {
        // Serialize the two-scope conflict check and publication across windows.
        static WRITE: parking_lot::Mutex<()> = parking_lot::const_mutex(());
        let _guard = WRITE.lock();
        let (stem, ext) = if javascript {
            (javascript::sanitize(name)?, "js")
        } else {
            (sanitize_workflow_name(name)?, "rhai")
        };
        let (scope, dir) = match scope.trim().to_ascii_lowercase().as_str() {
            "project" => (
                "project",
                self.project_dir().ok_or("trusted project required")?,
            ),
            "" | "user" => ("user", self.user_dir()),
            _ => return Err("unknown workflow scope".into()),
        };
        let path = dir.join(format!("{stem}.{ext}"));
        if (force && expected.is_none()) || expected.is_some_and(|s| Path::new(s) != path) {
            return Err("workflow target changed".into());
        }
        let exists = self.check_collisions(&stem, &path)?;
        if exists && !force {
            return Err(format!("workflow already exists: {}", path.display()));
        }
        if force && !exists {
            return Err("workflow target changed".into());
        }
        let body = if javascript {
            javascript::template(&stem)
        } else {
            default_workflow_template(&stem)?
        };
        checked_dir(&dir, true).map_err(|e| format!("invalid workflow directory: {e}"))?;
        let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
        temp.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        // Publish by replacement, never truncate through a symlink or hard link.
        if self.check_collisions(&stem, &path)? != exists {
            return Err("workflow target changed".into());
        }
        if exists {
            temp.persist(&path)
        } else {
            temp.persist_noclobber(&path)
        }
        .map_err(|e| e.error.to_string())?;
        Ok(WorkflowCreateResult {
            name: stem,
            path: path.display().to_string(),
            scope: scope.into(),
            created: !exists,
            overwritten: exists,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_workflows::local_workflow_result;
    use std::time::Instant;

    fn fixture() -> (tempfile::TempDir, Folders) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("repo");
        fs::create_dir(&project).unwrap();
        (
            tmp,
            Folders {
                home: root.join("profile"),
                project: Some(project),
            },
        )
    }

    #[test]
    fn only_known_legacy_versions_use_rhai() {
        for version in [
            None,
            Some(""),
            Some("grok unknown"),
            Some("grok 1.9broken"),
            Some("grok v2.0.0"),
            Some("3.1"),
        ] {
            assert!(uses_javascript(version), "{version:?}");
        }
        for version in ["grok 0.2.117", "Grok Build v1.2.3 (abcd)", "1.9"] {
            assert!(!uses_javascript(Some(version)), "{version}");
        }
    }

    #[test]
    fn git_root_stays_within_trusted_scope() {
        let (tmp, folders) = fixture();
        let repo = folders.project.unwrap();
        let nested = repo.join("src");
        fs::create_dir(&nested).unwrap();
        let trusted = std::slice::from_ref(&repo);
        assert_eq!(project_root(&nested, trusted).as_ref(), Some(&nested));
        fs::create_dir(repo.join(".git")).unwrap();
        assert_eq!(project_root(&nested, trusted).as_ref(), Some(&repo));
        assert!(project_root(&nested, std::slice::from_ref(&nested)).is_none());
        assert!(project_root(tmp.path(), trusted).is_none());
        // PathBuf::push normalizes ".." on Windows verbatim paths. Exercise
        // the literal input we receive from IPC on every platform.
        let mut raw = nested.as_os_str().to_owned();
        raw.push(std::path::MAIN_SEPARATOR_STR);
        raw.push("..");
        assert!(project_root(Path::new(&raw), trusted).is_none());
        assert!(project_root(Path::new("."), trusted).is_none());
        assert!(project_root(&repo, &[]).is_none());
    }

    #[test]
    fn worktree_must_have_a_reciprocal_registration_in_the_trusted_repository() {
        let (_tmp, folders) = fixture();
        let repo = folders.project.unwrap();
        let worktree = repo.parent().unwrap().join("linked");
        let marker = worktree.join(".git");
        let entry = repo.join(".git").join("worktrees").join("linked");
        fs::create_dir_all(&entry).unwrap();
        fs::create_dir(&worktree).unwrap();
        fs::write(&marker, format!("gitdir: {}\n", entry.display())).unwrap();
        let trusted = std::slice::from_ref(&repo);
        assert!(project_root(&worktree, trusted).is_none());
        fs::write(
            entry.join("gitdir"),
            format!("{}\n", repo.join(".git").display()),
        )
        .unwrap();
        assert!(project_root(&worktree, trusted).is_none());
        fs::write(entry.join("gitdir"), format!("{}\n", marker.display())).unwrap();
        assert_eq!(project_root(&worktree, trusted).as_ref(), Some(&worktree));
        assert!(project_root(&worktree, &[]).is_none());
    }

    #[test]
    fn discovery_uses_the_live_directories_and_stable_precedence() {
        let (_tmp, folders) = fixture();
        let user = folders.user_dir();
        let project = folders.project_dir().unwrap();
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(&project).unwrap();
        for filename in [
            "test.js",
            "alpha.js",
            "Legacy_File.rhai",
            "ignored.md",
            "README.js",
        ] {
            fs::write(user.join(filename), "").unwrap();
        }
        for filename in [
            "test.rhai",
            "test.js",
            "Alpha.rhai",
            "Upper.js",
            "my--file.js",
            "bad name.rhai",
        ] {
            fs::write(project.join(filename), "").unwrap();
        }
        let list = folders.list(true);
        assert!(list.javascript);
        assert_eq!(list.user_dir, user.display().to_string());
        assert_eq!(list.project_dir.as_deref(), project.to_str());
        let defs = list.workflows;
        assert_eq!(
            defs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["Alpha", "test", "Legacy_File"]
        );
        assert_eq!(defs[0].scope, "project");
        assert_eq!(Path::new(&defs[1].path), project.join("test.js"));
        assert_eq!(defs[2].scope, "user");
        let legacy = folders.list(false);
        assert!(!legacy.javascript);
        assert_eq!(
            Path::new(&legacy.workflows[1].path),
            project.join("test.rhai")
        );
    }

    #[test]
    fn creating_and_checking_metadata_never_runs_the_module() {
        let (_tmp, folders) = fixture();
        let created = folders
            .create("Audit_Repo.rhai", "user", true, false, None)
            .unwrap();
        assert_eq!(created.name, "audit-repo");
        let script = folders.user_dir().join("audit-repo.js");
        assert_eq!(Path::new(&created.path), script);
        let d = folders.definitions(true).pop().unwrap();
        let check = |mode| local_workflow_result("audit-repo", mode, Some(&d), Instant::now());
        let valid = check("validate");
        assert!(valid.ok);
        assert_eq!(valid.reason, "ok");
        assert_eq!(valid.invoke_path, "local_metadata");
        assert!(valid.log.is_none() && valid.cli_path.is_none());
        assert_eq!(check("launch").reason, "session_required");
        fs::write(&script, javascript::template("different-name")).unwrap();
        assert_eq!(check("validate").reason, "invalid_metadata");
        fs::write(&script, "export default function noHeader() {}").unwrap();
        assert!(!check("validate").ok);
        fs::remove_file(script).unwrap();
        assert!(!check("validate").ok);
    }

    #[test]
    fn unavailable_project_still_exposes_local_user_checks() {
        let (_tmp, mut folders) = fixture();
        folders.project = None;
        assert!(folders
            .create("demo", "project", true, false, None)
            .is_err());
        folders.create("demo", "user", true, false, None).unwrap();
        let list = folders.list(true);
        assert!(list.project_dir.is_none());
        assert_eq!(list.workflows[0].scope, "user");
        assert!(
            local_workflow_result("demo", "validate", list.workflows.first(), Instant::now()).ok
        );
    }

    #[test]
    fn confirmation_is_bound_to_the_exact_existing_file_and_generation() {
        let (_tmp, folders) = fixture();
        let created = folders
            .create("check", "project", true, false, None)
            .unwrap();
        let expected = Some(created.path.as_str());
        fs::write(&created.path, "original").unwrap();
        assert!(folders
            .create("check", "project", true, false, expected)
            .unwrap_err()
            .contains("already exists"));
        assert!(folders
            .create("check", "project", true, true, None)
            .is_err());
        assert!(folders
            .create("check", "user", true, true, expected)
            .is_err());
        assert!(folders
            .create("check", "project", false, true, expected)
            .is_err());
        assert!(folders
            .create("changed", "project", true, true, expected)
            .is_err());
        assert!(folders.create("check", "user", true, false, None).is_err());
        assert!(folders
            .create("CHECK", "project", false, false, None)
            .is_err());
        let other = folders.project_dir().unwrap().join("check.rhai");
        fs::write(&other, "legacy").unwrap();
        assert!(folders
            .create("check", "project", true, true, expected)
            .is_err());
        assert_eq!(fs::read_to_string(&created.path).unwrap(), "original");
        fs::remove_file(other).unwrap();
        assert!(
            folders
                .create("check", "project", true, true, expected)
                .unwrap()
                .overwritten
        );
        fs::remove_file(&created.path).unwrap();
        assert!(folders
            .create("check", "project", true, true, expected)
            .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_directories_and_file_targets_never_redirect_writes() {
        use std::os::unix::fs::symlink;
        let (_tmp, folders) = fixture();
        let project = folders.project.as_ref().unwrap();
        let outside = project.parent().unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        let parent = project.join(".grok");
        let dir = folders.project_dir().unwrap();
        for link in [&parent, &dir] {
            symlink(&outside, link).unwrap();
            assert!(folders
                .create("check", "project", true, false, None)
                .is_err());
            assert!(folders.definitions(true).is_empty());
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
            fs::remove_file(link).unwrap();
            fs::create_dir(link).unwrap();
        }
        let original = outside.join("original");
        let path = dir.join("check.js");
        symlink(&original, &path).unwrap();
        assert!(folders
            .create("check", "project", true, false, None)
            .is_err());
        fs::write(&original, "keep me").unwrap();
        assert!(folders
            .create("check", "project", true, true, path.to_str())
            .is_err());
        assert!(folders.definitions(true).is_empty());
        assert_eq!(fs::read_to_string(original).unwrap(), "keep me");
    }
}
