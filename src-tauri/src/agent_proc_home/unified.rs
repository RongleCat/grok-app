//! Build 2 keeps its native history in per-session SQLite databases, not in
//! the 1.x sessions tree. Only the databases and their CLI lock directories
//! survive a sealed home. Daemon sockets, indexes and settings stay private.

use super::{app_data_root, link_dir, sealed_share_spawn_profile};
use std::fs;
use std::path::{Path, PathBuf};

const LEAVES: &[&str] = &["sessions", "session-writers", "session-leases"];

fn root() -> PathBuf {
    app_data_root().join("agent-sessions-v2")
}

fn plain_dir(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions are reparse points too.
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir()
}

fn ensure_dir(path: &Path) -> Result<(), String> {
    if let Err(e) = fs::create_dir(path) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(format!("create {}: {e}", path.display()));
        }
    }
    if !plain_dir(path) {
        return Err(format!("expected real directory: {}", path.display()));
    }
    Ok(())
}

/// Reuse the CLI's profile boundary. An unsandboxed agent uses agent-host;
/// a sandboxed agent uses daemon/run/<actual spawn profile>. Each store has
/// its own writer and lease locks, even across concurrent process homes.
pub(super) fn mount(sealed: &Path, base: &str) -> Result<Vec<PathBuf>, String> {
    let profile = sealed_share_spawn_profile(base);
    let (runtime, partition) = if profile.is_empty() || profile == "off" {
        (sealed.join("agent-host"), root().join("off"))
    } else {
        if !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err("invalid sandbox profile for native session storage".into());
        }
        (
            sealed.join("daemon").join("run").join(&profile),
            root().join(format!("profile-{profile}")),
        )
    };
    // Both parents are excluded from the canonical snapshot. Never link a
    // whole daemon home, or write through an existing runtime directory.
    fs::create_dir_all(&runtime).map_err(|e| format!("prepare private session runtime: {e}"))?;
    ensure_dir(&root())?;
    ensure_dir(&partition)?;
    let mut targets = Vec::new();
    for name in LEAVES {
        let target = partition.join(name);
        ensure_dir(&target)?;
        link_dir(&target, &runtime.join(name)).map_err(|e| format!("link native {name}: {e}"))?;
        targets.push(target);
    }
    Ok(targets)
}

/// App deletion runs after the ACP session is dropped. Never search the user's
/// CLI home or follow directory links to remove a session. Profile settings
/// may have changed after the chat was created.
pub(crate) fn forget(id: &str) -> std::io::Result<bool> {
    if uuid::Uuid::try_parse(id).is_err() || !plain_dir(&root()) {
        return Ok(false);
    }
    let mut removed = false;
    for entry in fs::read_dir(root())? {
        let partition = entry?.path();
        if !plain_dir(&partition) {
            continue;
        }
        let sessions = partition.join("sessions");
        let target = sessions.join(id);
        if !plain_dir(&sessions) || !plain_dir(&target) || !target.join("session.sqlite").is_file()
        {
            continue;
        }
        fs::remove_dir_all(target)?;
        for leaf in &LEAVES[1..] {
            let locks = partition.join(leaf);
            if plain_dir(&locks) {
                let _ = fs::remove_file(locks.join(format!("{id}.lock")));
            }
        }
        removed = true;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_proc_home::{
        create_from, discard, prepare_session_storage, sweep_orphans,
        tests::{canonical_with_config, with_app_home},
    };

    const VERSION: Option<&str> = Some("grok 2.0.25 (public 1.0.116) [unified]");

    fn mount_test(canonical: &Path, base: &str) -> PathBuf {
        let home = create_from(canonical, true, None).unwrap();
        prepare_session_storage(&home, canonical, base, VERSION).unwrap();
        home
    }

    #[test]
    fn native_sessions_and_locks_survive_exit_and_sweep_only_in_the_same_profile() {
        with_app_home(|app| {
            let canonical = canonical_with_config(&app);
            for name in ["daemon", "agent-host"] {
                let dir = canonical.join(name);
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join("private"), "private").unwrap();
            }
            for (base, dir) in [
                ("workspace", "daemon/run/grok_app_sealed_workspace"),
                ("app_ws_abc", "daemon/run/app_ws_abc"),
                ("off", "agent-host"),
            ] {
                if base == "app_ws_abc" {
                    let config =
                        "[profiles.app_ws_abc]\nextends = 'workspace'\nread_write = ['/project']\n";
                    fs::write(canonical.join("sandbox.toml"), config).unwrap();
                }
                let id = uuid::Uuid::new_v4().to_string();
                let first = mount_test(&canonical, base);
                assert!(!first.join("daemon/private").exists());
                assert!(!first.join("agent-host/private").exists());
                let runtime = first.join(dir);
                let session = runtime.join("sessions").join(&id);
                fs::create_dir(&session).unwrap();
                fs::write(session.join("session.sqlite"), "history").unwrap();
                fs::write(session.join("session.sqlite-wal"), "last turn").unwrap();
                fs::write(runtime.join("data.sqlite"), "private").unwrap();
                for leaf in &LEAVES[1..] {
                    fs::write(runtime.join(leaf).join(format!("{id}.lock")), "lock").unwrap();
                }
                let live = mount_test(&canonical, base);
                for leaf in LEAVES {
                    assert_eq!(
                        runtime.join(leaf).canonicalize().unwrap(),
                        live.join(dir).join(leaf).canonicalize().unwrap()
                    );
                }
                discard(&first);
                sweep_orphans();
                assert!(!first.exists() && !live.exists());
                let next = mount_test(&canonical, base);
                let restored = next.join(dir).join("sessions").join(&id);
                assert_eq!(
                    fs::read(restored.join("session.sqlite")).unwrap(),
                    b"history"
                );
                assert_eq!(
                    fs::read(restored.join("session.sqlite-wal")).unwrap(),
                    b"last turn"
                );
                assert!(!next.join(dir).join("data.sqlite").exists());
                if base == "off" {
                    assert!(!next.join("sandbox.toml").exists());
                } else {
                    let grant = fs::read_to_string(next.join("sandbox.toml")).unwrap();
                    assert!(grant.contains("agent-sessions-v2"));
                    assert!(grant.contains("session-writers"));
                    assert!(!grant.contains("agent-proc"));
                }
                let other = mount_test(&canonical, "strict");
                assert!(!other
                    .join("daemon/run/grok_app_sealed_strict/sessions")
                    .join(&id)
                    .exists());
                assert!(!forget("../").unwrap());
                assert!(forget(&id).unwrap());
                assert!(!restored.exists());
                assert!(!forget(&id).unwrap());
                if base == "app_ws_abc" {
                    fs::remove_file(canonical.join("sandbox.toml")).unwrap();
                }
                discard(&next);
                discard(&other);
            }
        });
    }

    #[test]
    fn old_build_skips_new_storage_and_an_invalid_profile_cannot_redirect_it() {
        with_app_home(|app| {
            let canonical = canonical_with_config(&app);
            let home = create_from(&canonical, true, None).unwrap();
            prepare_session_storage(&home, &canonical, "off", Some("grok 1.0.116")).unwrap();
            assert!(!root().exists());
            for profile in ["../escape", "a/b", r"a\b", "C:foo", "."] {
                assert!(mount(&home, profile).is_err());
            }
            assert!(!root().exists());
            let outside = app.join("outside");
            fs::create_dir(&outside).unwrap();
            link_dir(&outside, &root()).unwrap();
            assert!(mount(&home, "workspace").is_err());
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
            discard(&home);
        });
    }
}
