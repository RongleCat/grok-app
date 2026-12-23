//! Keep the media guard private to one local, custom ACP process. Grok dispatches
//! PreToolUse itself. In particular, a bare .sh on Windows can never read the
//! event from PowerShell and can stall subsequent tool calls (#1420).

use serde_json::json;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

const MANIFEST: &str = "grok-app-block-native-imagine.json";
const LEGACY_SCRIPT: &str = "grok-app-block-native-imagine.sh";
const SCRIPT_PS: &str = "grok-app-block-native-imagine.ps1";
const SCRIPT_PY: &str = "grok-app-block-native-imagine.py";
const LEGACY_MARKER: &str =
    "# Managed by Grok App — do not edit; recreated on spawn when inject is on.";
const READ_TOOLS: &str = "read_file|Read|NotebookRead|hashline_read";
const IMAGINE_REASON: &str = "Use official-aux__image_gen, official-aux__image_edit, official-aux__image_to_video or official-aux__reference_to_video instead. Native Imagine is unavailable on this route.";
const READ_REASON: &str = "This text-only model cannot accept image_url. Report generated paths directly or use official-aux__vision_describe.";

fn manifest(dir: &Path, windows: bool, text_only: bool) -> serde_json::Value {
    let mut tools = super::native_media_tools_to_disallow_on_custom_main().join("|");
    if text_only {
        tools.push('|');
        tools.push_str(READ_TOOLS);
    }
    let mut handler = json!({
        "type": "command", "command": SCRIPT_PY, "timeout": 2, "failClosed": false
    });
    if windows {
        // Windows PowerShell 5.1 can consume redirected pipeline input before
        // -File starts. Disable that reader so the script owns the raw pipe.
        // Grok passes args directly, without a shell or path interpolation.
        let shell = which::which("powershell.exe")
            .or_else(|_| which::which("pwsh.exe"))
            .unwrap_or_else(|_| "powershell.exe".into());
        handler["command"] = json!(shell.to_string_lossy());
        handler["args"] = json!([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "None",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            dir.join(SCRIPT_PS).to_string_lossy()
        ]);
    }
    json!({"hooks": {"PreToolUse": [{
        "matcher": format!("^({tools})$"),
        "hooks": [handler]
    }]}})
}

fn legacy_manifest() -> serde_json::Value {
    json!({"hooks": {"PreToolUse": [{
        "matcher": "^(image_gen|image_edit|image_to_video|reference_to_video|read_file|Read|NotebookRead)$",
        "hooks": [{"type": "command", "command": LEGACY_SCRIPT, "timeout": 5}]
    }]}})
}

fn real_dir(dir: &Path) -> bool {
    let Ok(meta) = dir.symlink_metadata() else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            // FILE_ATTRIBUTE_REPARSE_POINT
            return false;
        }
    }
    meta.is_dir()
}

/// Migrate only the old App-generated files. A user-edited manifest, a replacement
/// script or a linked directory must never be removed solely on the basis of its name.
pub(super) fn remove_legacy(home: &Path) -> io::Result<()> {
    let dir = home.join("hooks");
    if !real_dir(home) || !real_dir(&dir) {
        return Ok(());
    }
    let path = dir.join(MANIFEST);
    let script = dir.join(LEGACY_SCRIPT);
    let has_script = script.try_exists()?;
    if has_script
        && (!script.symlink_metadata()?.is_file()
            || fs::read_to_string(&script)?.lines().nth(1) != Some(LEGACY_MARKER))
    {
        return Ok(());
    }
    if path.try_exists()? {
        if !path.symlink_metadata()?.is_file()
            || serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?).ok()
                != Some(legacy_manifest())
        {
            return Ok(());
        }
        fs::remove_file(path)?;
    }
    if has_script {
        fs::remove_file(script)?;
    }
    Ok(())
}

fn script_body(windows: bool) -> String {
    let template = if windows {
        include_str!("native_media_hook.ps1")
    } else {
        include_str!("native_media_hook.py")
    };
    template
        .replace("__IMAGINE_REASON__", IMAGINE_REASON)
        .replace("__READ_REASON__", READ_REASON)
}

/// Called only after copying to a fresh agent-proc directory. Write the script
/// first and register it last. Never replace a user's same-named file.
fn install(home: &Path, text_only: bool, windows: bool) -> io::Result<()> {
    let dir = home.join("hooks");
    fs::create_dir_all(&dir)?;
    if dir.join(MANIFEST).try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let script = if windows { SCRIPT_PS } else { SCRIPT_PY };
    let mut file = fs::File::create_new(dir.join(script))?;
    file.write_all(script_body(windows).as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    fs::File::create_new(dir.join(MANIFEST))?
        .write_all(manifest(&dir, windows, text_only).to_string().as_bytes())
}

pub(super) fn configure(home: &Path, inject: bool, route: &str, model: &str) -> io::Result<()> {
    // A locked or linked canonical hooks directory may still have been copied.
    remove_legacy(home)?;
    if !inject {
        return Ok(());
    }
    let text_only = crate::providers::list_custom_providers()
        .ok()
        .and_then(|list| list.providers.into_iter().find(|p| p.id == route))
        .map(|mut p| {
            if let Some(row) = p.models.iter().find(|m| {
                m.id == model || crate::providers::generic_model_section_id(route, &m.id) == model
            }) {
                p.model = row.id.clone();
            }
            crate::models_aux::custom_provider_is_text_only(&p)
        })
        .unwrap_or(true);
    install(home, text_only, cfg!(windows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    struct Home(PathBuf);

    impl Home {
        fn fresh() -> Self {
            let home = std::env::temp_dir().join(format!("grok hook {}", uuid::Uuid::new_v4()));
            fs::create_dir_all(home.join("hooks")).unwrap();
            Self(home)
        }

        fn hooks(&self) -> PathBuf {
            self.0.join("hooks")
        }

        fn seed_legacy(&self) {
            fs::write(self.hooks().join(MANIFEST), legacy_manifest().to_string()).unwrap();
            fs::write(
                self.hooks().join(LEGACY_SCRIPT),
                format!("#!/bin/sh\n{LEGACY_MARKER}\n"),
            )
            .unwrap();
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn windows_migrates_old_shell_guard_and_keeps_other_hooks() {
        let home = Home::fresh();
        home.seed_legacy();
        let user = home.hooks().join("my-hook.json");
        fs::write(&user, "{}").unwrap();
        remove_legacy(&home.0).unwrap();
        remove_legacy(&home.0).unwrap();
        install(&home.0, true, true).unwrap();
        let body = fs::read_to_string(home.hooks().join(MANIFEST)).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&body).unwrap();
        let group = &doc["hooks"]["PreToolUse"][0];
        let hook = &group["hooks"][0];
        let exe = Path::new(hook["command"].as_str().unwrap());
        assert!(exe.ends_with("powershell.exe") || exe.ends_with("pwsh.exe"));
        assert_eq!(hook["args"][3], "-InputFormat");
        assert_eq!(hook["args"][4], "None");
        assert_eq!(hook["args"][7], "-File");
        assert_eq!(hook["args"][8], json!(home.hooks().join(SCRIPT_PS)));
        assert_eq!(hook["failClosed"], false);
        assert_eq!(hook["timeout"], 2);
        assert!(group["matcher"].as_str().unwrap().contains("read_file"));
        assert!(home.hooks().join(SCRIPT_PS).is_file());
        assert!(!home.hooks().join(LEGACY_SCRIPT).exists());
        assert!(!body.contains(".sh"));
        assert_eq!(fs::read_to_string(user).unwrap(), "{}");
    }

    #[test]
    fn vision_route_never_starts_a_script_on_read() {
        for windows in [true, false] {
            let doc = manifest(Path::new("hooks"), windows, false);
            let matcher = doc["hooks"]["PreToolUse"][0]["matcher"].as_str().unwrap();
            assert_eq!(
                matcher,
                "^(image_gen|image_edit|image_to_video|reference_to_video)$"
            );
        }
    }

    #[test]
    fn official_or_disabled_route_removes_legacy_without_reinstalling() {
        let home = Home::fresh();
        home.seed_legacy();
        configure(&home.0, false, "official", "grok").unwrap();
        assert_eq!(home.hooks().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn same_named_user_hook_is_not_an_upgrade_target() {
        let home = Home::fresh();
        home.seed_legacy();
        let path = home.hooks().join(MANIFEST);
        fs::write(&path, "{}").unwrap();
        remove_legacy(&home.0).unwrap();
        assert!(install(&home.0, true, true).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{}");
        assert!(!home.hooks().join(SCRIPT_PS).exists());
        let shell = home.hooks().join(LEGACY_SCRIPT);
        home.seed_legacy();
        fs::write(&shell, "#!/bin/sh\nexit 0\n").unwrap();
        remove_legacy(&home.0).unwrap();
        assert!(shell.is_file());
        assert!(home.hooks().join(MANIFEST).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn never_clean_a_linked_hooks_tree() {
        let home = Home::fresh();
        let other = Home::fresh();
        other.seed_legacy();
        fs::remove_dir(home.hooks()).unwrap();
        std::os::unix::fs::symlink(other.hooks(), home.hooks()).unwrap();
        remove_legacy(&home.0).unwrap();
        assert!(other.hooks().join(MANIFEST).is_file());
    }

    #[test]
    fn installed_script_denies_only_media_even_when_stdin_stays_open() {
        check_open_pipe(cfg!(windows), None);
    }

    #[test]
    fn powershell_core_uses_the_same_open_pipe_contract_when_available() {
        if let Ok(program) = which::which("pwsh") {
            check_open_pipe(true, Some(&program));
        }
    }

    fn check_open_pipe(windows: bool, program: Option<&Path>) {
        let home = Home::fresh();
        install(&home.0, true, windows).unwrap();
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(home.hooks().join(MANIFEST)).unwrap()).unwrap();
        let handler = &doc["hooks"]["PreToolUse"][0]["hooks"][0];
        let command = handler["command"].as_str().unwrap();
        let installed = if windows {
            PathBuf::from(command)
        } else {
            home.hooks().join(command)
        };
        let exe = program.unwrap_or(&installed);
        let args: Vec<String> = serde_json::from_value(handler["args"].clone()).unwrap_or_default();
        let check = |input: &str, expected: Option<&str>| {
            let mut child = Command::new(exe)
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // Keep the write end alive. Dropping it here masks an EOF hang
            // and lets a ReadToEnd() regression pass on every platform.
            let mut pipe = child.stdin.take().unwrap();
            pipe.write_all(input.as_bytes()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("media hook {exe:?} blocked on an open stdin for {input:?}");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            drop(pipe);
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            if let Some(reason) = expected {
                let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(reply, json!({"decision":"deny","reason":reason}));
            } else {
                assert!(out.stdout.is_empty());
            }
        };
        check(
            r#"{"toolName":"read_file","toolInput":{"target_file":"MEMORY.md"}}"#,
            None,
        );
        check(
            r#"{"tool_name":"read_file","tool_input":{"path":"C:\\项目\\索引.md"}}"#,
            None,
        );
        check(
            r#"{"toolName":"Read","toolInput":{"filePath":"image.PNG"}}"#,
            Some(READ_REASON),
        );
        check(r#"{"tool_name":"image_gen"}"#, Some(IMAGINE_REASON));
        check(r#"{"toolName":"official-aux__image_gen"}"#, None);
        check("{\"toolName\":", None);
        check("", None);
    }
}
