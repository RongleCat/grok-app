//! Build 2 ignores a symlinked workflows directory and rejects linked JS
//! modules. Keep the process copy private and refresh after startup, including
//! workflows created in Settings while the session was already connected.
use super::{
    files::{checked_dir, regular_file},
    workflow_name_from_file_name,
};
use crate::error::{AgentError, AgentErrorCode};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

fn command_name(text: &str) -> Option<&str> {
    let mut words = text.trim_start().strip_prefix('/')?.split_whitespace();
    let command = words.next()?;
    let name = if command.eq_ignore_ascii_case("workflow") {
        words.next()?
    } else {
        command
    };
    // Never interpolate untrusted slash arguments into paths.
    (super::javascript::is_valid_name(name) || super::is_valid_workflow_name(name)).then_some(name)
}

pub(crate) async fn before_command(home: PathBuf, text: &str) -> Result<(), AgentError> {
    let Some(name) = command_name(text).map(str::to_owned) else {
        return Ok(());
    };
    tokio::task::spawn_blocking(move || refresh(&crate::paths::agent_home_dir(), &home, &name))
        .await
        .map_err(io::Error::other)
        .and_then(|r| r)
        .map_err(|e| {
            AgentError::new(
                AgentErrorCode::RequestDeclined,
                format!("sync workflow: {e}"),
            )
        })
}

fn install(source: &Path, target: &Path) -> io::Result<()> {
    let mut file = fs::File::open(source)?;
    let mut temp =
        tempfile::NamedTempFile::new_in(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    io::copy(&mut file, temp.as_file_mut())?;
    temp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

pub(crate) fn prepare(canonical: &Path, home: &Path) -> io::Result<()> {
    let dest = home.join("workflows");
    fs::create_dir(&dest)?;
    let src = canonical.join("workflows");
    // Optional user modules must not prevent unrelated chats from starting.
    // An explicit invocation below will surface an unreadable definition.
    if checked_dir(&src, false).unwrap_or(false) {
        if let Ok(files) = fs::read_dir(src) {
            for entry in files.flatten() {
                let name = entry.file_name();
                if name
                    .to_str()
                    .and_then(workflow_name_from_file_name)
                    .is_some()
                    && regular_file(&entry.path())
                {
                    if let Err(error) = install(&entry.path(), &dest.join(name)) {
                        tracing::warn!(%error,"skipping unreadable workflow definition");
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn refresh(canonical: &Path, home: &Path, name: &str) -> io::Result<()> {
    let src = canonical.join("workflows");
    let dest = home.join("workflows");
    // Never recreate a process home after a simultaneous disconnect.
    if !checked_dir(&dest, false)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    let matches = |path: &Path| {
        path.file_name()
            .and_then(|s| s.to_str())
            .and_then(workflow_name_from_file_name)
            .as_deref()
            == Some(name)
    };
    let mut fresh = Vec::new();
    if checked_dir(&src, false)? {
        for entry in fs::read_dir(&src)? {
            let entry = entry?;
            let path = entry.path();
            if matches(&path) && regular_file(&path) {
                let target = dest.join(entry.file_name());
                install(&path, &target)?;
                fresh.push(target);
            }
        }
    }
    // A removed canonical module must not keep executing from stale copies.
    for entry in fs::read_dir(&dest)? {
        let path = entry?.path();
        if matches(&path) && !fresh.contains(&path) && regular_file(&path) {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflows_are_private_and_follow_creates_replacements_and_removals() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let source = data.path().join("workflows");
        let dest = home.path().join("workflows");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("check.js"), "one").unwrap();
        fs::write(source.join("auth.json"), "ignored").unwrap();
        prepare(data.path(), home.path()).unwrap();
        assert!(regular_file(&dest.join("check.js")));
        assert!(!dest.join("auth.json").exists());
        assert_eq!(fs::read(dest.join("check.js")).unwrap(), b"one");
        fs::write(source.join("check.js"), "two").unwrap();
        assert_eq!(fs::read(dest.join("check.js")).unwrap(), b"one");
        let sync = || refresh(data.path(), home.path(), "check").unwrap();
        sync();
        assert_eq!(fs::read(dest.join("check.js")).unwrap(), b"two");
        fs::remove_file(source.join("check.js")).unwrap();
        sync();
        assert!(!dest.join("check.js").exists());
        fs::write(source.join("check.js"), "new").unwrap();
        sync();
        assert_eq!(fs::read(dest.join("check.js")).unwrap(), b"new");
    }

    #[test]
    fn only_uses_the_command_name() {
        assert_eq!(command_name("/workflow check --args {}"), Some("check"));
        assert_eq!(command_name("/check more"), Some("check"));
        for input in [
            "ordinary",
            "/workflow ../check",
            "/workflow",
            "/workflow /absolute",
        ] {
            assert_eq!(command_name(input), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_redirects_on_refresh() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        prepare(data.path(), home.path()).unwrap();
        let target = home.path().join("workflows");
        fs::remove_dir(&target).unwrap();
        std::os::unix::fs::symlink(outside.path(), target).unwrap();
        fs::write(outside.path().join("check.js"), "untouched").unwrap();
        assert!(refresh(data.path(), home.path(), "check").is_err());
        assert_eq!(
            fs::read(outside.path().join("check.js")).unwrap(),
            b"untouched"
        );
    }
}
