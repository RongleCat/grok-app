//! Exercise the actual executable, including the Windows GUI subsystem and
//! the dispatcher ahead of single-instance activation. Keep stdin open until
//! the child exits, as Grok can hold its pipe for the entire hook deadline.
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn native_hook_reads_one_event_without_waiting_for_eof_or_launching_the_gui() {
    // macOS runs the Python hook in production. Measure first launch of a
    // newly linked desktop binary separately, with an EOF-terminated event.
    // All six open-pipe checks below retain their two-second deadline,
    // including the very first native launch on Windows.
    #[cfg(target_os = "macos")]
    {
        let start = Instant::now();
        check_event(
            r#"{"toolName":"image_edit"}"#,
            true,
            false,
            Duration::from_secs(10),
        );
        eprintln!("macOS closed-pipe desktop launch: {:?}", start.elapsed());
    }
    for (body, deny) in [
        (
            r#"{"toolName":"read_file","toolInput":{"path":"MEMORY.md"}}"#,
            false,
        ),
        (
            r#"{"tool_name":"Read","tool_input":{"path":"项目/图.PNG"}}"#,
            true,
        ),
        (r#"{"tool_name":"image_gen"}"#, true),
        (r#"{"toolName":"official-aux__image_gen"}"#, false),
        (r#"{"toolName":"#, false),
        ("", false),
    ] {
        check_event(body, deny, true, Duration::from_secs(2));
    }
}

fn check_event(body: &str, deny: bool, hold_open: bool, timeout: Duration) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_grok-app"))
        .arg("--grok-app-native-media-hook")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    pipe.write_all(body.as_bytes()).unwrap();
    let pipe = hold_open.then_some(pipe);
    let deadline = Instant::now() + timeout;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("native media hook missed the {timeout:?} deadline for {body:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    drop(pipe);
    assert!(output.status.success(), "hook failed: {}", output.status);
    if deny {
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            panic!("missing or invalid denial for {body:?} (hold_open={hold_open}, {} bytes): {err}", output.stdout.len())
        });
        assert_eq!(reply["decision"], "deny");
    } else {
        assert!(output.stdout.is_empty());
    }
}
