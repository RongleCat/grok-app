//! Single-shot PreToolUse handler. No app state, shell, network or async runtime.
use serde_json::{json, Value};
use std::io::{self, BufReader, Read, Write};
#[cfg(any(test, not(unix)))]
use std::sync::mpsc;
use std::time::Duration;

const INPUT_LIMIT: u64 = 1024 * 1024;
const INPUT_TIMEOUT: Duration = Duration::from_millis(500);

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

fn first_decision(reader: impl Read) -> Option<&'static str> {
    // Parse one self-delimiting object without waiting for a newline or EOF.
    let input = BufReader::new(reader.take(INPUT_LIMIT));
    let mut events = serde_json::Deserializer::from_reader(input).into_iter::<Value>();
    events.next()?.ok().as_ref().and_then(denial)
}

// Windows anonymous pipes are not pollable. Let the dedicated process exit
// without joining a reader stuck on an empty or truncated pipe.
#[cfg(any(test, not(unix)))]
fn read_decision(reader: impl Read + Send + 'static) -> Option<&'static str> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(first_decision(reader));
        })
        .ok()?;
    rx.recv_timeout(INPUT_TIMEOUT).ok().flatten()
}

/// Read already queued input on the dispatch thread. During a cold macOS
/// launch, scheduling another thread can consume the entire input budget
/// before that thread has read even one byte. Keep one deadline across fills.
#[cfg(unix)]
struct TimedPipe<R> {
    pipe: R,
    deadline: std::time::Instant,
}

#[cfg(unix)]
impl<R: Read + std::os::fd::AsFd> Read for TimedPipe<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use rustix::event::{poll, PollFd, PollFlags, Timespec};
        let remaining = self
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let timeout = Timespec::try_from(remaining).map_err(|_| io::ErrorKind::InvalidInput)?;
        let mut fds = [PollFd::new(&self.pipe, PollFlags::IN)];
        if poll(&mut fds, Some(&timeout))? == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.pipe.read(buf)
    }
}

#[cfg(unix)]
fn stdin_decision() -> Option<&'static str> {
    use std::os::fd::AsFd;
    // Do not poll behind stdio's internal read-ahead buffer.
    let pipe = std::fs::File::from(io::stdin().as_fd().try_clone_to_owned().ok()?);
    first_decision(TimedPipe {
        pipe,
        deadline: std::time::Instant::now() + INPUT_TIMEOUT,
    })
}

/// Called before Tauri and single-instance setup. Only this dedicated child
/// exits here, including when a launcher holds its stdin pipe open (#1420).
pub fn dispatch_native_media_hook() {
    if !std::env::args_os().nth(1).is_some_and(|arg| arg == FLAG) {
        return;
    }
    #[cfg(unix)]
    let reason = stdin_decision();
    #[cfg(not(unix))]
    let reason = read_decision(io::stdin());
    if let Some(reason) = reason {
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
    #[cfg(unix)]
    fn queued_event_and_partial_input_share_a_single_read_deadline() {
        use std::os::unix::net::UnixStream;
        let (pipe, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(br#"{"toolName":"image_edit"}"#).unwrap();
        let mut input = TimedPipe {
            pipe,
            deadline: Instant::now() + INPUT_TIMEOUT,
        };
        assert_eq!(first_decision(&mut input), Some(IMAGINE_REASON));
        writer.write_all(br#"{"toolName":"#).unwrap();
        // A regression to an unbounded read must not hang the test runner.
        input
            .pipe
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        input.deadline = Instant::now() + Duration::from_millis(40);
        assert_eq!(first_decision(&mut input), None);
        assert_eq!(
            input.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(input.deadline.elapsed() < Duration::from_secs(1));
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
