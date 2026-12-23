// Prevents additional console window on Windows in release
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    grok_app_lib::dispatch_native_media_hook();
    grok_app_lib::run();
}
