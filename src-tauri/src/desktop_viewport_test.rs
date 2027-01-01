//! Manual desktop regression only. Read numeric viewport measurements from
//! the test app's own main WebView without opening a remote debugging port.

use std::fs;
use std::sync::mpsc;
use std::time::Duration;

#[cfg(windows)]
mod focus;

pub(crate) fn install(window: tauri::WebviewWindow) {
    if std::env::var("GROK_APP_TEST_VIEWPORT").as_deref() != Ok("1")
        || std::env::var_os("GROK_APP_HOME").is_none()
    {
        return;
    }
    let home = crate::paths::app_data_root();
    let request = home.join("viewport-turn");
    let result = home.join("viewport-result.json");
    let switch_history = std::env::var("GROK_APP_TEST_SWITCH_HISTORY").as_deref() == Ok("1");
    // A replacement has the same label and home. Retire the exact old
    // worker even when no viewport measurement is currently requested.
    let (stop, stopped) = mpsc::channel();
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            let _ = stop.send(());
        }
    });
    #[cfg(windows)]
    let mut probe = focus::Probe::install(&window);
    std::thread::spawn(move || {
        // A CLI-launched test bundle can start behind the terminal on macOS.
        // Request focus once per obscured visit. Keep the DOM visibility
        // check so a hidden window cannot count as a successful visit.
        #[cfg(target_os = "macos")]
        let mut focused_turn = None;
        #[cfg(windows)]
        let recovery = std::env::var("GROK_APP_TEST_RECOVERY").as_deref() == Ok("1");
        #[cfg(windows)]
        if recovery && !report_browser(&window, &home) {
            return;
        }
        while home.is_dir()
            && matches!(
                stopped.recv_timeout(Duration::from_millis(150)),
                Err(mpsc::RecvTimeoutError::Timeout)
            )
        {
            #[cfg(windows)]
            if let Some(probe) = &mut probe {
                probe.poll(&window, &home);
            }
            let Ok(text) = fs::read_to_string(&request) else {
                continue;
            };
            let Ok(turn) = text.trim().parse::<u32>() else {
                continue;
            };
            // No input other than an unsigned number ever enters the script.
            let js = format!(
                "({})({turn})",
                include_str!("../../scripts/check-desktop-transcript.js")
            );
            let js = if switch_history {
                format!(
                    "({})({js})",
                    include_str!("../../scripts/check-desktop-history-switch.js")
                )
            } else {
                js
            };
            #[cfg(windows)]
            let js = if recovery {
                format!(
                    "({})({js})",
                    include_str!("../../scripts/check-webview-recovery.js")
                )
            } else {
                js
            };
            let (tx, rx) = mpsc::channel();
            if window
                .eval_with_callback(js, move |raw| {
                    let _ = tx.send(serde_json::from_str::<[i64; 7]>(&raw).ok());
                })
                .is_err()
            {
                #[cfg(windows)]
                if recovery {
                    // A fresh browser can still be navigating to the UI.
                    continue;
                }
                return;
            }
            if let Ok(Some(values)) = rx.recv_timeout(Duration::from_secs(1)) {
                if stopped.try_recv().is_ok() {
                    return;
                }
                #[cfg(target_os = "macos")]
                if switch_history && values[2] == -1 && focused_turn != Some(turn) {
                    focused_turn = Some(turn);
                    let _ = window.set_focus();
                }
                // Never write page content, user text, paths or session IDs.
                let _ = fs::write(&result, format!("{values:?}"));
            }
        }
    });
}

#[cfg(windows)]
fn report_browser(window: &tauri::WebviewWindow, home: &std::path::Path) -> bool {
    use std::sync::atomic::{AtomicU32, Ordering};
    static GENERATION: AtomicU32 = AtomicU32::new(0);
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let (tx, rx) = mpsc::channel();
    let _ = window.with_webview(move |platform| {
        let mut pid = 0;
        // SAFETY: query the current main control on its UI thread. Only
        // the numeric browser PID crosses the callback boundary.
        let result = unsafe {
            platform
                .controller()
                .CoreWebView2()
                .and_then(|core| core.BrowserProcessId(&mut pid))
        };
        if result.is_ok() && pid != 0 {
            let _ = tx.send(pid);
        }
    });
    let Ok(pid) = rx.recv_timeout(Duration::from_secs(15)) else {
        return false;
    };
    fs::write(
        home.join("viewport-browser.json"),
        format!("[{generation},{},{pid}]", std::process::id()),
    )
    .is_ok()
}
