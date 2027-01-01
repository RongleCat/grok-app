//! Manual desktop regression only. Read numeric viewport measurements from
//! the test app's own main WebView without opening a remote debugging port.

use std::fs;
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
    #[cfg(windows)]
    let mut probe = focus::Probe::install(&window);
    std::thread::spawn(move || {
        while home.is_dir() {
            std::thread::sleep(Duration::from_millis(150));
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
            let (tx, rx) = std::sync::mpsc::channel();
            if window
                .eval_with_callback(js, move |raw| {
                    let _ = tx.send(serde_json::from_str::<[i64; 7]>(&raw).ok());
                })
                .is_err()
            {
                return;
            }
            if let Ok(Some(values)) = rx.recv_timeout(Duration::from_secs(1)) {
                // Never write page content, user text, paths or session IDs.
                let _ = fs::write(&result, format!("{values:?}"));
            }
        }
    });
}
