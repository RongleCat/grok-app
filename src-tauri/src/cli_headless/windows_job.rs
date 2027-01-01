//! A launcher can exit before its child closes stdout. Own the job from
//! before the first instruction until both redirected pipes have drained.
use super::{read_pipe, timeout_at, Command, Duration, ErrorKind, Instant, Output, Stdio};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::{ChildExt, CommandExt};
use std::process::Child;
use tokio::process::{ChildStderr, ChildStdout};
use windows::Win32::{
    Foundation::HANDLE,
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{ResumeThread, CREATE_SUSPENDED},
    },
};

fn new_job() -> io::Result<OwnedHandle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: an unnamed, non-inheritable handle is owned exactly once, and
    // the limits buffer lives through the synchronous call with its exact size.
    unsafe {
        let handle = CreateJobObjectW(None, None)?;
        let job = OwnedHandle::from_raw_handle(handle.0);
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )?;
        Ok(job)
    }
}

fn attach(job: &OwnedHandle, child: &Child) -> io::Result<()> {
    // SAFETY: std owns these handles until we finish assigning and resuming
    // the suspended child. No thread IDs or process IDs are looked up by name.
    unsafe {
        AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(child.as_raw_handle()))?;
        if ResumeThread(HANDLE(child.main_thread_handle().as_raw_handle())) == u32::MAX {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(super) async fn run(mut cmd: Command, deadline: Instant) -> io::Result<Output> {
    let job = new_job()?;
    let mut child = cmd
        .creation_flags(crate::process_util::windows_process_group_flags() | CREATE_SUSPENDED.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Err(error) = attach(&job, &child) {
        let _ = child.kill();
        return Err(error);
    }

    // The last job handle closes on every return, including cancellation.
    // Close it before Tokio shuts down its blocking pipe readers.
    timeout_at(deadline, async {
        let stdout = child.stdout.take().map(ChildStdout::from_std).transpose()?;
        let stderr = child.stderr.take().map(ChildStderr::from_std).transpose()?;
        let (stdout, stderr) = tokio::try_join!(read_pipe(stdout), read_pipe(stderr))?;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    #[test]
    fn timeout_drops_the_job_even_when_the_launcher_has_exited() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("node");
        cmd.current_dir(dir.path()).args([
            "-e",
            r#"
          const child = require('child_process').spawn(process.execPath,
            ['-e', 'setTimeout(() => {}, 30000)'], { stdio: 'inherit' });
          require('fs').writeFileSync('descendant.pid', String(child.pid));
          child.unref();
          process.exit(0);
        "#,
        ]);
        let start = Instant::now();
        let err = crate::cli_headless::output(cmd, Duration::from_secs(3)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(10));
        let pid = std::fs::read_to_string(dir.path().join("descendant.pid"))
            .unwrap()
            .parse()
            .unwrap();
        // SAFETY: open for synchronization only. The process may have been
        // reaped already. Otherwise its handle must signal within the bound.
        unsafe {
            match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                Ok(raw) => {
                    let _handle = OwnedHandle::from_raw_handle(raw.0);
                    assert_eq!(WaitForSingleObject(raw, 2000), WAIT_OBJECT_0);
                }
                Err(e) => assert_eq!(e.code(), ERROR_INVALID_PARAMETER.to_hresult()),
            }
        }
    }
}
