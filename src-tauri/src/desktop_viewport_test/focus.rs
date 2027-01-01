//! Windows-only part of the opt-in debug viewport test.
//! Exercise the window, never the production memory setter.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicI8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use tauri::{Manager, WebviewWindow, WindowEvent};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
};
use windows::core::Interface;

pub(super) struct Probe {
    focused: Arc<AtomicI8>,
    last_request: u32,
}

impl Probe {
    pub(super) fn install(window: &WebviewWindow) -> Option<Self> {
        if std::env::var("GROK_APP_TEST_FOCUS").as_deref() != Ok("1") {
            return None;
        }
        // Tauri synthesizes these events from WebView2 focus. The parent HWND
        // alone can appear unfocused when the embedded control has focus.
        let focused = Arc::new(AtomicI8::new(-1));
        let observed = Arc::clone(&focused);
        window.on_window_event(move |event| {
            if let WindowEvent::Focused(value) = event {
                observed.store(i8::from(*value), Ordering::SeqCst);
            }
        });
        Some(Self {
            focused,
            last_request: 0,
        })
    }

    pub(super) fn poll(&mut self, window: &WebviewWindow, home: &Path) {
        let Ok(data) = fs::read(home.join("focus-request.json")) else {
            return;
        };
        let Ok([id, action, turn]) = serde_json::from_slice::<[u32; 3]>(&data) else {
            return;
        };
        if id <= self.last_request || turn == 0 {
            return;
        }
        self.last_request = id;
        let result = match action {
            0 => Ok(()),
            1 => window.minimize(),
            2 => window
                .unminimize()
                .and_then(|_| window.set_focus())
                .and_then(|_| {
                    if let Some(view) = window.get_webview("main") {
                        view.set_focus()?;
                    }
                    Ok(())
                }),
            _ => return,
        };
        let minimized = window.is_minimized().map(i32::from).unwrap_or(-1);
        let target = if result.is_ok() {
            memory_target(window).unwrap_or(-1)
        } else {
            -1
        };
        // Hidden renderers may throttle scripts. The host journal measures
        // background progress, the visible DOM is checked on both sides.
        let visible = if minimized == 0 && action != 1 {
            visible_reply_length(window, turn).unwrap_or(0)
        } else {
            0
        };
        let focused = self.focused.load(Ordering::SeqCst);
        let _ = fs::write(
            home.join("focus-result.json"),
            format!("[{id},{focused},{minimized},{target},{visible}]"),
        );
    }
}

fn memory_target(window: &WebviewWindow) -> Option<i32> {
    let (tx, rx) = mpsc::channel();
    window
        .with_webview(move |platform| {
            // SAFETY: read the live control on its UI thread with a writable
            // out parameter. No COM object leaves this callback.
            let level = unsafe {
                platform.controller().CoreWebView2().and_then(|core| {
                    let view = core.cast::<ICoreWebView2_19>()?;
                    let mut target = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(-1);
                    view.MemoryUsageTargetLevel(&mut target)?;
                    Ok(target.0)
                })
            };
            let _ = tx.send(level.ok());
        })
        .ok()?;
    rx.recv_timeout(Duration::from_secs(1)).ok().flatten()
}

fn visible_reply_length(window: &WebviewWindow, turn: u32) -> Option<u32> {
    let js = format!(
        r#"(() => {{
            if (!document.hasFocus()) return 0;
            const root = document.querySelector(".lobe-chat__inner");
            const clip = root?.closest(".lobe-chat__scroll")?.getBoundingClientRect();
            if (!clip) return 0;
            const rows = [...root.querySelectorAll("[data-message-id]")].filter(row =>
                row.innerText.includes("Round {turn} ready"));
            if (rows.length !== 1) return 0;
            const rect = rows[0].getBoundingClientRect();
            return rect.height > 0 && rect.bottom > clip.top && rect.top < clip.bottom
                ? rows[0].innerText.length : 0;
        }})()"#
    );
    let (tx, rx) = mpsc::channel();
    window
        .eval_with_callback(js, move |raw| {
            let _ = tx.send(serde_json::from_str::<u32>(&raw).ok());
        })
        .ok()?;
    rx.recv_timeout(Duration::from_secs(1)).ok().flatten()
}
