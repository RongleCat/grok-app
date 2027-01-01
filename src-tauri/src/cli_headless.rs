//! Capture one local headless job on a blocking caller's thread.
//! Keep ownership of the child until both pipes close and it has been reaped.

use std::io::{self, ErrorKind};
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
#[cfg(not(windows))]
use tokio::process::Child;
#[cfg(not(windows))]
use tokio::time::timeout;
use tokio::time::{timeout_at, Instant};

#[cfg(windows)]
mod windows_job;

const MAX_PIPE_BYTES: usize = 16 * 1024 * 1024;

/// Called by blocking model workers and synchronous CLI probes. Some probes
/// run on a Tokio thread. Never nest block_on there or depend on the caller's
/// reactor advancing while it is waiting for this child.
pub(crate) fn output(cmd: Command, remaining: Duration) -> io::Result<Output> {
    if remaining.is_zero() {
        return Err(ErrorKind::TimedOut.into());
    }
    let deadline = Instant::now() + remaining;
    let drive = move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            if Instant::now() >= deadline {
                return Err(ErrorKind::TimedOut.into());
            }
            #[cfg(windows)]
            return windows_job::run(cmd, deadline).await;
            #[cfg(not(windows))]
            collect(&mut spawn(cmd)?, deadline).await
        });
        // On Windows Tokio reads anonymous pipes on blocking threads. Even
        // after job closure, never wait indefinitely for an outstanding read.
        #[cfg(windows)]
        runtime.shutdown_timeout(Duration::from_millis(500));
        result
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::Builder::new()
            .name("cli-output".into())
            .spawn(drive)?
            .join()
            .map_err(|_| io::Error::other("CLI output worker failed"))?
    } else {
        drive()
    }
}

#[cfg(not(windows))]
fn spawn(cmd: Command) -> io::Result<Child> {
    let mut cmd = tokio::process::Command::from(cmd);
    #[cfg(unix)]
    cmd.process_group(0);
    crate::process_util::apply_process_group_no_window_tokio(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
}

async fn read_pipe(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let pipe = pipe.ok_or_else(|| io::Error::other("headless CLI pipe missing"))?;
    let mut buf = Vec::new();
    pipe.take(MAX_PIPE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .await?;
    if buf.len() > MAX_PIPE_BYTES {
        // Never let a truncated model answer pass for a complete response.
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "headless CLI output too large",
        ));
    }
    Ok(buf)
}

#[cfg(not(windows))]
async fn collect(child: &mut Child, deadline: Instant) -> io::Result<Output> {
    let result = timeout_at(deadline, async {
        // A launcher can exit while a descendant still holds a pipe. Drain both
        // concurrently before wait() so we retain the group's PID until EOF.
        let (stdout, stderr) = tokio::try_join!(
            read_pipe(child.stdout.take()),
            read_pipe(child.stderr.take())
        )?;
        let status = child.wait().await?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    })
    .await
    .unwrap_or_else(|_| Err(io::Error::from(ErrorKind::TimedOut)));
    if result.is_err() {
        terminate(child).await;
    }
    result
}

#[cfg(not(windows))]
async fn terminate(child: &mut Child) {
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        if let Some(pgid) = i32::try_from(pid).ok().filter(|&id| id > 1) {
            // SAFETY: process_group(0) created a group for this unreaped child.
            // Reserved values are excluded so we never target the host group.
            unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
    }
    // Still reap if the group kill already exited the direct child.
    let _ = child.start_kill();
    if !matches!(
        timeout(Duration::from_secs(2), child.wait()).await,
        Ok(Ok(_))
    ) {
        tracing::warn!("could not reap headless CLI within the cleanup deadline");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(source: &str) -> Command {
        let mut cmd = Command::new("node");
        cmd.args(["-e", source]);
        cmd
    }

    #[test]
    fn preserves_working_directory_environment_and_both_pipes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("input"), "回答").unwrap();
        let mut cmd = fixture(
            "process.stdout.write(require('fs').readFileSync('input')); process.stderr.write(process.env.CLI_FIXTURE);",
        );
        cmd.current_dir(dir.path()).env("CLI_FIXTURE", "diagnostic");
        let out = output(cmd, Duration::from_secs(15)).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, "回答".as_bytes());
        assert_eq!(out.stderr, b"diagnostic");
    }

    #[test]
    fn nonzero_exit_keeps_large_stdout_and_stderr_without_blocking() {
        let cmd = fixture(
            "process.stdout.write('x'.repeat(524288)); process.stderr.write('y'.repeat(524288)); process.exitCode = 17;",
        );
        let out = output(cmd, Duration::from_secs(15)).unwrap();
        assert_eq!(out.status.code(), Some(17));
        assert_eq!(out.stdout, vec![b'x'; 524288]);
        assert_eq!(out.stderr, vec![b'y'; 524288]);
    }

    #[test]
    fn expired_budget_does_not_start_another_process() {
        let err = output(Command::new("nonexistent-cli"), Duration::ZERO).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn timeout_kills_and_reaps_the_child_before_returning() {
        let mut child = spawn(fixture("setTimeout(() => {}, 30000);")).unwrap();
        let start = Instant::now();
        let err = collect(&mut child, start + Duration::from_millis(500))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(child.id().is_none(), "child was not reaped");
        assert!(!child.try_wait().unwrap().unwrap().success());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_closes_an_inherited_pipe_even_after_the_launcher_exits() {
        use std::os::fd::AsFd;

        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & exit 0"]);
        let mut child = spawn(cmd).unwrap();
        // Our own pipe is enough to verify cleanup without enumerating processes.
        let fd = child
            .stdout
            .as_ref()
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        let err = collect(&mut child, Instant::now() + Duration::from_millis(750))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        assert!(child.try_wait().unwrap().unwrap().success());
        let mut pipe = tokio::process::ChildStdout::from_std(fd.into()).unwrap();
        let n = timeout(Duration::from_secs(2), pipe.read(&mut [0]))
            .await
            .expect("the descendant still holds stdout")
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn oversized_output_is_an_error_without_waiting_for_the_full_timeout() {
        let cmd = fixture(
            "process.stdout.write(Buffer.alloc(17 * 1024 * 1024)); setTimeout(() => {}, 30000);",
        );
        let err = output(cmd, Duration::from_secs(15)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }
}
