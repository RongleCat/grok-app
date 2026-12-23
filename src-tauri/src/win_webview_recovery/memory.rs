//! Background WebView2 memory hint and browser-only counters (#1411).
//! No suspension, navigation or threshold-based recycle. A live turn must
//! keep receiving events and regain its normal target on activation.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Weak;
use std::time::Duration;

use tauri::{AppHandle, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
};
use windows::core::Interface;
use windows::Win32::{
    Foundation::HANDLE,
    System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

use crate::webview_recovery::MemoryTask;

static FOCUS_EPOCH: AtomicUsize = AtomicUsize::new(0);
static FOCUS_TASK: MemoryTask = MemoryTask::new();
static BROWSER_TASK: MemoryTask = MemoryTask::new();

pub(super) fn on_main_destroyed() {
    // Abort sleepers before the replacement window can start its own jobs.
    // A COM callback already posted to the UI thread still needs the epoch.
    FOCUS_EPOCH.fetch_add(1, Ordering::SeqCst);
    FOCUS_TASK.cancel();
    BROWSER_TASK.cancel();
}

pub fn on_main_focus(app: &AppHandle, focused: bool) {
    let epoch = FOCUS_EPOCH.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    let app = app.clone();
    // Dispatch outside the window callback to avoid re-entering wry. Check
    // twice: focus can change while the COM call waits in the UI queue.
    FOCUS_TASK.start(async move {
        if !focused {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        if FOCUS_EPOCH.load(Ordering::SeqCst) != epoch {
            return;
        }
        let Some(main) = app.get_webview("main") else {
            return;
        };
        let _ = main.with_webview(move |platform| {
            if FOCUS_EPOCH.load(Ordering::SeqCst) != epoch {
                return;
            }
            let Ok(core) = (unsafe { platform.controller().CoreWebView2() }) else {
                return;
            };
            let Ok(view) = core.cast::<ICoreWebView2_19>() else {
                return; // Older WebView2 runtimes have no target-level API.
            };
            let target = if focused {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            };
            if let Err(error) = unsafe { view.SetMemoryUsageTargetLevel(target) } {
                tracing::debug!(target: "webview_memory", %error, focused, "memory hint unavailable");
            }
        });
    });
}

/// Observe only the browser PID obtained from the attached main control.
/// Retain a query-only OS handle so a recycled PID cannot redirect samples.
/// The weak callback token lets an old sampler stop after a rebuild.
pub(super) fn observe_browser(core: &ICoreWebView2, lifetime: Weak<()>) {
    // Stop the old sampler even if the new PID or process handle is unavailable.
    BROWSER_TASK.cancel();
    let mut browser_pid = 0;
    if unsafe { core.BrowserProcessId(&mut browser_pid) }.is_err() || browser_pid == 0 {
        return;
    }
    let Some(process) = query_handle(browser_pid) else {
        return;
    };
    BROWSER_TASK.start(async move {
        let mut last_band = None;
        while lifetime.strong_count() > 0 {
            let Some(private_bytes) = private_usage(&process) else {
                break;
            };
            // Log baseline and 128 MiB band changes, not a heartbeat.
            let band = private_bytes / (128 * 1024 * 1024);
            if last_band != Some(band) {
                tracing::info!(target: "webview_memory", browser_pid, private_bytes,
                    "main WebView2 browser");
                last_band = Some(band);
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

fn query_handle(pid: u32) -> Option<OwnedHandle> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: OpenProcess returned a new, owned, non-null handle.
    Some(unsafe { OwnedHandle::from_raw_handle(raw.0) })
}

fn private_usage(process: &OwnedHandle) -> Option<usize> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = std::mem::size_of_val(&counters) as u32;
    // SAFETY: GetProcessMemoryInfo accepts the EX structure when cb is its
    // full size. The owned handle and stack buffer outlive the call.
    unsafe {
        GetProcessMemoryInfo(
            HANDLE(process.as_raw_handle()),
            std::ptr::from_mut(&mut counters).cast(),
            size,
        )
    }
    .ok()?;
    Some(counters.PrivateUsage)
}

#[cfg(test)]
#[test]
fn destroying_main_cancels_both_jobs_and_invalidates_posted_focus() {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::sync::Arc;

    // Query only this test runner. No WebView, desktop, or user process.
    let process = Arc::new(query_handle(std::process::id()).unwrap());
    let handle = Arc::downgrade(&process);
    let (focus, released) = channel::<()>();
    // Drop the owned handle before signaling that the browser job is gone.
    let browser = (process, focus.clone());
    let epoch = FOCUS_EPOCH.load(Ordering::SeqCst);
    FOCUS_TASK.start(async move {
        std::future::pending::<()>().await;
        drop(focus);
    });
    BROWSER_TASK.start(async move {
        std::future::pending::<()>().await;
        drop(browser);
    });

    on_main_destroyed();
    assert_ne!(epoch, FOCUS_EPOCH.load(Ordering::SeqCst));
    assert_eq!(
        released.recv_timeout(Duration::from_secs(5)),
        Err(RecvTimeoutError::Disconnected)
    );
    assert!(handle.upgrade().is_none());
}
