use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use crate::agent_home_config::with_config_write_lock;

const CONFIG: &str = "config.toml";

/// Don't recopy a case alias (e.g. Config.toml on Windows) outside the lock.
/// On case-sensitive volumes a distinct file with that name is still copied.
pub(super) fn handled(name: &OsStr, dir: &Path) -> bool {
    name == CONFIG || (name.eq_ignore_ascii_case(CONFIG) && dir.join(name).exists())
}

/// Prefs can sync outside the route/auth lock. Include the existence check
/// under their lock so even the initial write is complete before we copy.
pub(super) fn copy(canonical: &Path, dir: &Path) -> Result<(), String> {
    let src = canonical.join(CONFIG);
    with_config_write_lock(|| {
        match fs::symlink_metadata(&src) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("stat {}: {e}", src.display())),
            Ok(_) => {}
        }
        super::share_file(&src, &dir.join(CONFIG))
            .map_err(|e| format!("share {}: {e}", src.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{canonical_with_config, with_app_home};
    use super::*;
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;

    #[test]
    fn scan_skips_only_the_managed_config_and_its_case_aliases() {
        with_app_home(|root| {
            let canonical = root.join("agent-home");
            let dest = root.join("snapshot");
            fs::create_dir(&canonical).unwrap();
            fs::create_dir(&dest).unwrap();
            copy(&canonical, &dest).unwrap();
            assert!(!dest.join(CONFIG).exists());
            assert!(handled(OsStr::new(CONFIG), &dest));

            let name = OsStr::new("Config.toml");
            fs::write(canonical.join(name), "custom").unwrap();
            copy(&canonical, &dest).unwrap();
            assert_eq!(handled(name, &dest), canonical.join(CONFIG).exists());
            assert!(!handled(OsStr::new("prefs.toml"), &dest));
        });
    }

    #[test]
    fn snapshot_waits_for_in_place_config_update() {
        with_app_home(|root| {
            let canonical = canonical_with_config(&root);
            let src = canonical.join("config.toml");
            let dest = root.join("snapshot");
            fs::create_dir(&dest).unwrap();
            let next = b"default = \"custom\"\n";
            std::thread::scope(|scope| {
                let (start, started) = channel();
                let (finish, finished) = channel();
                let (canonical, dest) = (&canonical, &dest);
                let reader = move || {
                    start.send(()).unwrap();
                    finish.send(copy(canonical, dest)).unwrap();
                };
                let blocked = with_config_write_lock(|| {
                    // Pause a writer exactly between truncate and write.
                    fs::write(&src, []).unwrap();
                    scope.spawn(reader);
                    started.recv().unwrap();
                    let result = finished.recv_timeout(Duration::from_millis(150));
                    fs::write(&src, next).unwrap();
                    matches!(result, Err(RecvTimeoutError::Timeout))
                });
                assert!(blocked, "snapshot read a partially written config");
                finished
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
            });
            assert_eq!(fs::read(dest.join("config.toml")).unwrap(), next);
        });
    }

    #[cfg(unix)]
    #[test]
    fn linked_config_keeps_its_mode_and_snapshot_is_private() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        with_app_home(|root| {
            let canonical = root.join("agent-home");
            fs::create_dir(&canonical).unwrap();
            let src = canonical.join("config.toml");
            let target = root.join("prefs.toml");
            fs::write(&target, "old").unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            symlink(&target, &src).unwrap();
            crate::agent_home_config::update_config_toml("independent", |_| "new".into()).unwrap();
            assert!(src.is_symlink());
            assert_eq!(fs::read_to_string(&target).unwrap(), "new");
            let dir = super::super::create_from(&canonical, true, None).unwrap();
            let sealed = dir.join("config.toml");
            assert!(!sealed.is_symlink());
            for path in [&target, &sealed] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            fs::write(&target, "later").unwrap();
            assert_eq!(fs::read_to_string(&sealed).unwrap(), "new");
        });
    }
}
