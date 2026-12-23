//! Exercise the actual executable, including the Windows GUI subsystem and
//! the dispatcher ahead of single-instance activation. Keep stdin open until
//! the child exits, as Grok can hold its pipe for the entire hook deadline.
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn native_hook_reads_one_event_without_waiting_for_eof_or_launching_the_gui() {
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
        let mut child = Command::new(env!("CARGO_BIN_EXE_grok-app"))
            .arg("--grok-app-native-media-hook")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(body.as_bytes()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("native media hook missed the 2s deadline for {body:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        drop(pipe);
        assert!(output.status.success(), "hook failed: {}", output.status);
        if deny {
            let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(reply["decision"], "deny");
        } else {
            assert!(output.stdout.is_empty());
        }
    }
}
