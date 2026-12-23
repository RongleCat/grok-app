//! Single-shot PreToolUse handler. No app state, shell, network or async runtime.
use serde_json::{json, Value};
use std::io::{self, BufReader, Read, Write};
use std::sync::mpsc;
use std::time::Duration;

pub(super) const FLAG: &str = "--grok-app-native-media-hook";
pub(super) const IMAGINE_TOOLS: &[&str] = &[
    "image_gen",
    "image_edit",
    "image_to_video",
    "reference_to_video",
];
pub(super) const READ_TOOLS: &[&str] = &["read_file", "Read", "NotebookRead", "hashline_read"];
pub(super) const IMAGINE_REASON: &str = "Use official-aux__image_gen, official-aux__image_edit, official-aux__image_to_video or official-aux__reference_to_video instead. Native Imagine is unavailable on this route.";
pub(super) const READ_REASON: &str = "This text-only model cannot accept image_url. Report generated paths directly or use official-aux__vision_describe.";

fn is_image(value: &Value) -> bool {
    let Some((_, ext)) = value.as_str().and_then(|p| p.trim_end().rsplit_once('.')) else {
        return false;
    };
    [
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "heic", "avif", "svg",
    ]
    .iter()
    .any(|image| ext.eq_ignore_ascii_case(image))
}

fn denial(event: &Value) -> Option<&'static str> {
    let tool = event["toolName"]
        .as_str()
        .or_else(|| event["tool_name"].as_str())?;
    if IMAGINE_TOOLS
        .iter()
        .any(|name| tool.eq_ignore_ascii_case(name))
    {
        return Some(IMAGINE_REASON);
    }
    if !READ_TOOLS
        .iter()
        .any(|name| tool.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let input = event["toolInput"]
        .as_object()
        .or_else(|| event["tool_input"].as_object())?;
    let mut paths = ["target_file", "path", "file_path", "filePath", "paths"]
        .iter()
        .filter_map(|key| input.get(*key));
    paths
        .any(|v| is_image(v) || v.as_array().is_some_and(|arr| arr.iter().any(is_image)))
        .then_some(READ_REASON)
}

fn read_decision(reader: impl Read + Send + 'static) -> Option<&'static str> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            // Parse the first self-delimiting JSON object. from_reader::<Value>
            // alone would wait for EOF even for a complete, newline-free object.
            let input = BufReader::new(reader.take(1024 * 1024));
            let mut events = serde_json::Deserializer::from_reader(input).into_iter::<Value>();
            let reason = events.next().and_then(Result::ok).as_ref().and_then(denial);
            let _ = tx.send(reason);
        })
        .ok()?;
    // Never join a reader stuck on an empty or truncated pipe.
    rx.recv_timeout(Duration::from_millis(500)).ok().flatten()
}

/// Called before Tauri and single-instance setup. Only this dedicated child
/// exits here, including when a launcher holds its stdin pipe open (#1420).
pub fn dispatch_native_media_hook() {
    if !std::env::args_os().nth(1).is_some_and(|arg| arg == FLAG) {
        return;
    }
    if let Some(reason) = read_decision(io::stdin()) {
        let reply = json!({"decision":"deny", "reason":reason});
        let _ = writeln!(io::stdout().lock(), "{reply}");
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn only_native_imagine_and_matching_image_reads_are_denied() {
        for tool in IMAGINE_TOOLS {
            assert_eq!(denial(&json!({"toolName":tool})), Some(IMAGINE_REASON));
        }
        for tool in READ_TOOLS {
            let read = |path: &str| json!({"tool_name":tool,"tool_input":{"target_file":path}});
            assert_eq!(denial(&read("MEMORY.md")), None);
            assert_eq!(denial(&read(r"C:\项目\索引.md")), None);
            assert_eq!(denial(&read(r"C:\项目\图像.PNG")), Some(READ_REASON));
        }
        for tool in ["official-aux__image_gen", "write", "read_directory"] {
            assert_eq!(
                denial(&json!({"toolName":tool, "toolInput":{"path":"a.jpg"}})),
                None
            );
        }
        assert_eq!(
            denial(&json!({"toolName":"Read","toolInput":{"paths":["a.txt","image.jpg"]}})),
            Some(READ_REASON)
        );
    }

    struct HeldOpen {
        bytes: &'static [u8],
        closed: mpsc::Receiver<()>,
    }

    impl Read for HeldOpen {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.bytes.is_empty() {
                // A regression to a synchronous read should fail, not hang CI.
                let _ = self.closed.recv_timeout(Duration::from_secs(3));
            }
            self.bytes.read(buf)
        }
    }

    #[test]
    fn complete_event_without_eof_returns_a_decision_and_incomplete_input_times_out() {
        for (bytes, expected) in [
            (
                br#"{"toolName":"Read","toolInput":{"path":"image.PNG"}}"#.as_slice(),
                Some(READ_REASON),
            ),
            (b"{\"toolName\":".as_slice(), None),
            (b"".as_slice(), None),
        ] {
            let (tx, closed) = mpsc::channel();
            let start = Instant::now();
            assert_eq!(read_decision(HeldOpen { bytes, closed }), expected);
            assert!(start.elapsed() < Duration::from_secs(2));
            drop(tx);
        }
    }

    #[test]
    fn malformed_and_oversized_input_fail_open() {
        assert_eq!(read_decision(b"not json".as_slice()), None);
        let big = json!({"toolName":"image_gen", "body":"a".repeat(1024 * 1024)});
        assert_eq!(read_decision(io::Cursor::new(big.to_string())), None);
    }
}
