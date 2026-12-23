//! Windows shell integration for the main workbench window.
//!
//! Frameless (`decorations: false`) + tray `set_skip_taskbar` can leave the HWND
//! in a state where Explorer's **Show Desktop** (taskbar far-right / Win+D)
//! does not treat us as a significant top-level app window when we are alone.
//! With other normal windows open, minimize-all still sweeps us up — matching
//! the reported "alone = no effect; multi-window = works" symptom.
//!
//! This module forces shell-friendly styles, AppUserModelID, and taskbar tab
//! registration so the window participates in Show Desktop consistently.
//!
//! It also forwards Alt-Tab / taskbar activation through the WebView2 controller.
//! With Tauri `unstable` (multi-webview), the page is a `WRY_WEBVIEW` child and
//! wry does not subclass the parent to `MoveFocus`, so the window can be
//! foreground without the renderer owning keyboard / IME input. Setting focus
//! on the child HWND alone can leave the system IME preedit window at (0, 0).

#![cfg(windows)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Manager, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Controller, COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetFocus, VK_LBUTTON};
use windows::Win32::UI::Shell::{
    ExtractIconExW, ITaskbarList, SetCurrentProcessExplicitAppUserModelID, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DrawMenuBar, GetClassNameW, GetMenu, GetPropW, GetWindow, GetWindowLongPtrW,
    GetWindowLongW, IsChild, RemovePropW, SendMessageW, SetClassLongPtrW, SetMenu, SetPropW,
    SetWindowLongPtrW, SetWindowLongW, SetWindowPos, GCLP_HICON, GCLP_HICONSM, GWLP_HWNDPARENT,
    GWLP_WNDPROC, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, HICON, HWND_NOTOPMOST, SM_CYMENU,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WA_ACTIVE,
    WA_CLICKACTIVE, WM_ACTIVATE, WM_NCDESTROY, WM_SETFOCUS, WM_SETICON, WNDPROC, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
};

/// Call once early in process startup (before or right after creating the main window).
///
/// `id` must be the bundled Tauri `identifier` (release `com.grokapp.desktop`;
/// `pnpm dev` overlay `com.grokapp.desktop.dev`) so Explorer groups this
/// process with the matching shortcuts / toasts, not the other install.
pub fn set_process_app_user_model_id(id: &str) {
    let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if let Err(e) = SetCurrentProcessExplicitAppUserModelID(PCWSTR(wide.as_ptr())) {
            tracing::warn!("SetCurrentProcessExplicitAppUserModelID: {e}");
        }
    }
}

/// True while the physical left mouse button is down.
///
/// Used by the pet overlay: `startDragging()` often swallows WebView `pointerup`,
/// so the host must notice the button release itself.
pub fn primary_mouse_button_down() -> bool {
    unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0 }
}

/// Physical pixels a frameless `setSize` would add for the native menu.
///
/// The main window keeps File/Edit/Window/Help so Ctrl+W still closes a tab.
/// That menu is not in the frame: undecorated `WM_NCCALCSIZE` does not reserve
/// `SM_CYMENU`. tao's `set_inner_size` still adds it, so the window grows
/// taller by one menu bar (20px at 96 DPI). Returns 0 when there is no menu.
pub fn hidden_menu_bar_px(hwnd: HWND) -> u32 {
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};

    unsafe {
        if GetMenu(hwnd).is_invalid() {
            return 0;
        }
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            return 0;
        }
        let px = GetSystemMetricsForDpi(SM_CYMENU, dpi);
        if px > 0 {
            px as u32
        } else {
            0
        }
    }
}

/// Desktop-pet overlay: drop the Win32 menu bar (File / Edit / Window / Help).
///
/// Tauri `app.set_menu` attaches the app-wide menu to every window that did not
/// install its own. `SetMenu(NULL)` + `DrawMenuBar` collapses the extra strip
/// even when `decorations(false)` left the muda bar painted.
pub fn strip_overlay_native_menu(window: &WebviewWindow) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe {
        let _ = SetMenu(hwnd, None);
        let _ = DrawMenuBar(hwnd);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
    }
}

/// Ensure the main window is a normal taskbar / Alt-Tab / Show-Desktop participant.
///
/// Safe to call repeatedly (setup, show-from-tray, after skip_taskbar restore).
pub fn ensure_main_window_shell_integration(window: &WebviewWindow) {
    if let Some(icon) = window.app_handle().default_window_icon() {
        if let Err(e) = window.set_icon(icon.clone()) {
            tracing::warn!("win_shell: default_window_icon: {e}");
        }
    }
    let Ok(hwnd) = window.hwnd() else {
        tracing::warn!("win_shell: no hwnd for main window");
        return;
    };
    ensure_hwnd_shell_integration(hwnd, /*register_taskbar*/ true);
    attach_webview_keyboard_focus(window);
}

/// Push the exe's first icon onto ICON_BIG / ICON_SMALL before Explorer AddTab.
///
/// Frameless release windows often have ICON_SMALL only. After an NSIS update
/// the icon cache misses and `DeleteTab`+`AddTab` then paints a generic
/// document glyph (#943).
fn apply_exe_window_icons(hwnd: HWND) {
    // Extract once: this path runs on setup, tray restore, and skip_taskbar
    // refresh. ExtractIconExW allocates new HICONs each call.
    static ICONS: std::sync::OnceLock<(isize, isize)> = std::sync::OnceLock::new();
    let (big, small) = *ICONS.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else {
            return (0, 0);
        };
        let wide: Vec<u16> = exe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut big = HICON::default();
        let mut small = HICON::default();
        unsafe {
            let n = ExtractIconExW(
                PCWSTR(wide.as_ptr()),
                0,
                Some(std::ptr::from_mut(&mut big)),
                Some(std::ptr::from_mut(&mut small)),
                1,
            );
            if n == 0 {
                tracing::warn!("win_shell: ExtractIconExW returned 0");
                return (0, 0);
            }
            (
                if big.0.is_null() { 0 } else { big.0 as isize },
                if small.0.is_null() {
                    0
                } else {
                    small.0 as isize
                },
            )
        }
    });
    if big == 0 && small == 0 {
        return;
    }
    unsafe {
        // WM_SETICON wParam: ICON_SMALL=0, ICON_BIG=1.
        if big != 0 {
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(1)), Some(LPARAM(big)));
            let _ = SetClassLongPtrW(hwnd, GCLP_HICON, big);
        }
        if small != 0 {
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(0)), Some(LPARAM(small)));
            let _ = SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
        }
    }
}

/// Overlay / pet: TOOLWINDOW, no APPWINDOW — Explorer must not show a second Grok tab.
pub fn overlay_skip_taskbar_exstyle(ex: u32) -> u32 {
    (ex | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0
}

/// Force skip-taskbar on a tool overlay (desktop pet). Must not call
/// [`ensure_main_window_shell_integration`] — that re-applies APPWINDOW.
pub fn set_overlay_skip_taskbar(window: &WebviewWindow) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let next = overlay_skip_taskbar_exstyle(ex);
        if next != ex {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next as i32);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
            );
        }
        taskbar_set_tab(hwnd, false);
    }
}

/// Apply or clear "live in tray only" extended styles + taskbar tab.
/// Prefer this over bare `set_skip_taskbar` so TOOLWINDOW/APPWINDOW stay consistent.
pub fn set_main_window_skip_taskbar(window: &WebviewWindow, skip: bool) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe {
        let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if skip {
            ex |= WS_EX_TOOLWINDOW.0;
            ex &= !WS_EX_APPWINDOW.0;
        } else {
            ex &= !WS_EX_TOOLWINDOW.0;
            ex |= WS_EX_APPWINDOW.0;
        }
        SetWindowLongW(hwnd, GWL_EXSTYLE, ex as i32);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        taskbar_set_tab(hwnd, !skip);
    }
    if !skip {
        // Full re-assert (minimize box, owner clear, not topmost, refresh tab).
        ensure_hwnd_shell_integration(hwnd, /*register_taskbar*/ true);
        attach_webview_keyboard_focus(window);
    }
}

fn ensure_hwnd_shell_integration(hwnd: HWND, register_taskbar: bool) {
    apply_exe_window_icons(hwnd);
    unsafe {
        // Clear accidental owner (GWLP_HWNDPARENT on a top-level window is the owner).
        // Owned windows are often skipped by Show Desktop when alone.
        let owner_ptr = GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT);
        if owner_ptr != 0 {
            let _ = SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, 0);
            tracing::debug!("win_shell: cleared window owner");
        }
        if let Ok(gw_owner) = GetWindow(hwnd, GW_OWNER) {
            if !gw_owner.0.is_null() {
                let _ = SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, 0);
            }
        }

        let mut style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let mut changed = false;

        if style & WS_MINIMIZEBOX.0 == 0 {
            style |= WS_MINIMIZEBOX.0;
            changed = true;
        }
        // Frameless HWNDs still need MAXIMIZEBOX so IsZoomed / SW_MAXIMIZE work.
        if style & WS_MAXIMIZEBOX.0 == 0 {
            style |= WS_MAXIMIZEBOX.0;
            changed = true;
        }
        // Visible app windows must not be tool windows — TOOLWINDOW alone is excluded
        // from Show Desktop's "significant window" set when it is the only one open.
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            ex &= !WS_EX_TOOLWINDOW.0;
            changed = true;
        }
        if ex & WS_EX_APPWINDOW.0 == 0 {
            ex |= WS_EX_APPWINDOW.0;
            changed = true;
        }
        let was_topmost = ex & WS_EX_TOPMOST.0 != 0;
        if was_topmost {
            ex &= !WS_EX_TOPMOST.0;
            changed = true;
        }

        if changed {
            SetWindowLongW(hwnd, GWL_STYLE, style as i32);
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex as i32);
        }

        // Always poke FRAMECHANGED so Explorer re-reads styles; drop TOPMOST z-order if needed.
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        if was_topmost {
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        } else {
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags | SWP_NOZORDER);
        }

        if register_taskbar {
            // Delete+Add forces Explorer to refresh the button / ToggleDesktop set.
            taskbar_set_tab(hwnd, true);
        }
    }
}

fn taskbar_set_tab(hwnd: HWND, present: bool) {
    // COM calls are unsafe; the closure body is not covered by `com_scope`'s
    // outer `unsafe` block (only the call site of `f()` is).
    let _ = com_scope(|| unsafe {
        let taskbar: ITaskbarList = CoCreateInstance(&TaskbarList, None, CLSCTX_SERVER)?;
        taskbar.HrInit()?;
        if present {
            let _ = taskbar.DeleteTab(hwnd);
            taskbar.AddTab(hwnd)?;
        } else {
            taskbar.DeleteTab(hwnd)?;
        }
        Ok(())
    });
}

fn com_scope<F, T>(f: F) -> windows::core::Result<T>
where
    F: FnOnce() -> windows::core::Result<T>,
{
    unsafe {
        // CoInitializeEx returns HRESULT (not Result). S_OK / S_FALSE both succeed and
        // must be balanced with CoUninitialize (MSDN). RPC_E_CHANGED_MODE → skip uninit.
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr.is_ok();
        let result = f();
        if need_uninit {
            CoUninitialize();
        }
        result
    }
}

// WebView2 controllers are apartment-bound: store and use them only on the UI
// thread. Clone out of the map before MoveFocus, which can re-enter WndProc.
thread_local! {
    static FOCUS_CONTROLLERS: RefCell<HashMap<isize, ICoreWebView2Controller>> =
        RefCell::new(HashMap::new());
}
/// Stored original WndProc pointer (`SetWindowLongPtr` subclass).
const ORIG_PROC_PROP: PCWSTR = windows::core::w!("GrokWvKbdFocusOrig");
static FORWARDING_KEYBOARD_FOCUS: AtomicBool = AtomicBool::new(false);

/// Restore renderer keyboard / IME ownership through the WebView2 controller.
///
/// Safe to call repeatedly (skips if the original WndProc prop is already set).
pub fn attach_webview_keyboard_focus(window: &WebviewWindow) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let key = hwnd.0 as isize;
    if let Err(error) = window.with_webview(move |webview| {
        let controller = webview.controller();
        let mut webview_hwnd = HWND::default();
        // In multi-webview mode wry creates a WRY_WEBVIEW child and handles its
        // WM_SETFOCUS by SetFocus(first Chrome child). The top-level window does
        // not see that transition, and the first child may lack the TSF context.
        let webview_hwnd = unsafe {
            if controller.ParentWindow(&mut webview_hwnd).is_ok()
                && IsChild(HWND(key as *mut std::ffi::c_void), webview_hwnd).as_bool()
                && is_webview_focus_container(&hwnd_class_name(webview_hwnd))
            {
                Some(webview_hwnd)
            } else {
                None
            }
        };
        // Each HWND has its own WM_NCDESTROY. Never retain a controller for
        // a parent or child whose cleanup hook could not be installed.
        let attach = |hwnd: HWND| {
            attach_hwnd_webview_keyboard_focus(hwnd, || {
                FOCUS_CONTROLLERS.with(|controllers| {
                    controllers
                        .borrow_mut()
                        .insert(hwnd.0 as isize, controller.clone())
                });
            });
        };
        attach(HWND(key as *mut std::ffi::c_void));
        if let Some(child) = webview_hwnd {
            attach(child);
        }
    }) {
        tracing::warn!(%error, "win_shell: attach WebView2 focus controller");
    }
}

fn attach_hwnd_webview_keyboard_focus(hwnd: HWND, register: impl FnOnce()) {
    unsafe {
        if !GetPropW(hwnd, ORIG_PROC_PROP).0.is_null() {
            return register();
        }
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            keyboard_focus_wndproc as *const () as isize,
        );
        if prev == 0 {
            return;
        }
        if SetPropW(
            hwnd,
            ORIG_PROC_PROP,
            Some(HANDLE(prev as *mut std::ffi::c_void)),
        )
        .is_err()
        {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev);
            return;
        }
    }
    register();
}

unsafe extern "system" fn keyboard_focus_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let orig = GetPropW(hwnd, ORIG_PROC_PROP);
    if msg == WM_NCDESTROY {
        let _ = RemovePropW(hwnd, ORIG_PROC_PROP);
        // Release the COM reference after dropping the map borrow. Release
        // can dispatch another window message synchronously.
        FOCUS_CONTROLLERS.with(|controllers| controllers.borrow_mut().remove(&(hwnd.0 as isize)));
    }
    type WndProcFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;
    let prev: WNDPROC = if orig.0.is_null() {
        None
    } else {
        Some(std::mem::transmute::<*mut std::ffi::c_void, WndProcFn>(
            orig.0,
        ))
    };
    // Let the parent finish activation first. DefWindowProc(WM_ACTIVATE) can
    // focus the top-level HWND; forwarding before it lets that overwrite the
    // renderer focus we just restored.
    let result = CallWindowProcW(prev, hwnd, msg, wparam, lparam);
    if should_handle_focus_message(msg, wparam.0 as u32) {
        forward_keyboard_focus_to_webview(hwnd);
    }
    result
}

fn forward_keyboard_focus_to_webview(hwnd: HWND) {
    if FORWARDING_KEYBOARD_FOCUS.swap(true, Ordering::SeqCst) {
        return;
    }
    let _guard = ForwardingGuard;
    unsafe {
        let focus = GetFocus();
        if IsChild(hwnd, focus).as_bool() && !is_webview_focus_container(&hwnd_class_name(focus)) {
            return; // A renderer (including an embedded browser) already owns input.
        }
        let controller = FOCUS_CONTROLLERS
            .with(|controllers| controllers.borrow().get(&(hwnd.0 as isize)).cloned());
        if let Some(controller) = controller {
            // SetFocus(WRY_WEBVIEW) only reaches Chromium's container HWND.
            // JS can still receive keys while TSF is detached: keyCode 229,
            // no compositionstart, and the system preedit window at (0, 0).
            // MoveFocus lets WebView2 activate the renderer and its IME context.
            if let Err(error) = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) {
                tracing::warn!(%error, "win_shell: restore WebView2 input focus");
            }
        }
    }
}

struct ForwardingGuard;
impl Drop for ForwardingGuard {
    fn drop(&mut self) {
        FORWARDING_KEYBOARD_FOCUS.store(false, Ordering::SeqCst);
    }
}

fn hwnd_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

/// `WM_SETFOCUS`, or `WM_ACTIVATE` that is not minimize / deactivate.
fn should_handle_focus_message(msg: u32, wparam: u32) -> bool {
    if msg == WM_SETFOCUS {
        return true;
    }
    if msg != WM_ACTIVATE {
        return false;
    }
    let state = wparam & 0xffff;
    let minimized = ((wparam >> 16) & 0xffff) != 0;
    !minimized && (state == WA_ACTIVE || state == WA_CLICKACTIVE)
}

fn is_webview_focus_container(name: &str) -> bool {
    name.eq_ignore_ascii_case("WRY_WEBVIEW")
        || name.to_ascii_lowercase().starts_with("chrome_widgetwin_")
}

/// Pure helper for unit tests: Alt-Tab / Show-Desktop significance rules (simplified).
#[cfg(test)]
pub fn is_shell_significant_for_tests(style: u32, ex: u32, has_owner: bool) -> bool {
    let tool = ex & WS_EX_TOOLWINDOW.0 != 0;
    let app = ex & WS_EX_APPWINDOW.0 != 0;
    let minbox = style & WS_MINIMIZEBOX.0 != 0;
    if has_owner && !app {
        return false;
    }
    if tool && !app {
        return false;
    }
    minbox && (app || !tool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_ACTIVATEAPP;

    #[test]
    fn failed_focus_subclass_does_not_retain_a_controller() {
        let mut registered = false;
        // A missing HWND cannot send WM_NCDESTROY and needs no GUI fixture.
        attach_hwnd_webview_keyboard_focus(HWND::default(), || registered = true);
        assert!(!registered);
    }

    #[test]
    fn overlay_skip_taskbar_clears_appwindow() {
        let ex = overlay_skip_taskbar_exstyle(WS_EX_APPWINDOW.0);
        assert_eq!(ex & WS_EX_TOOLWINDOW.0, WS_EX_TOOLWINDOW.0);
        assert_eq!(ex & WS_EX_APPWINDOW.0, 0);
        let already = overlay_skip_taskbar_exstyle(WS_EX_TOOLWINDOW.0 | WS_EX_APPWINDOW.0);
        assert_eq!(already & WS_EX_APPWINDOW.0, 0);
        assert_eq!(already & WS_EX_TOOLWINDOW.0, WS_EX_TOOLWINDOW.0);
    }

    #[test]
    fn toolwindow_without_appwindow_is_not_significant() {
        let style = WS_MINIMIZEBOX.0;
        let ex = WS_EX_TOOLWINDOW.0;
        assert!(!is_shell_significant_for_tests(style, ex, false));
    }

    #[test]
    fn appwindow_with_minimize_is_significant() {
        let style = WS_MINIMIZEBOX.0;
        let ex = WS_EX_APPWINDOW.0;
        assert!(is_shell_significant_for_tests(style, ex, false));
    }

    #[test]
    fn owned_without_appwindow_is_not_significant() {
        let style = WS_MINIMIZEBOX.0;
        let ex = 0;
        assert!(!is_shell_significant_for_tests(style, ex, true));
    }

    #[test]
    fn owned_with_appwindow_is_significant() {
        let style = WS_MINIMIZEBOX.0;
        let ex = WS_EX_APPWINDOW.0;
        assert!(is_shell_significant_for_tests(style, ex, true));
    }

    #[test]
    fn containers_need_controller_focus_but_renderer_focus_is_preserved() {
        assert!(is_webview_focus_container("WRY_WEBVIEW"));
        assert!(is_webview_focus_container("wry_webview"));
        assert!(is_webview_focus_container("Chrome_WidgetWin_0"));
        assert!(is_webview_focus_container("Chrome_WidgetWin_1"));
        assert!(!is_webview_focus_container("Chrome_RenderWidgetHostHWND"));
        assert!(!is_webview_focus_container("Edit"));
        assert!(!is_webview_focus_container(""));
    }

    #[test]
    fn alt_tab_activate_and_setfocus_forward_to_webview() {
        assert!(should_handle_focus_message(WM_SETFOCUS, 0));
        assert!(should_handle_focus_message(WM_ACTIVATE, WA_ACTIVE));
        assert!(should_handle_focus_message(WM_ACTIVATE, WA_CLICKACTIVE));
        assert!(!should_handle_focus_message(WM_ACTIVATE, 0));
        // HIWORD set → window is minimized while activating.
        assert!(!should_handle_focus_message(
            WM_ACTIVATE,
            WA_ACTIVE | (1 << 16)
        ));
        assert!(!should_handle_focus_message(WM_ACTIVATEAPP, WA_ACTIVE));
    }

    #[test]
    fn applies_exe_icons_before_taskbar_addtab() {
        let src = include_str!("win_shell.rs");
        let extract = src
            .find("ExtractIconExW")
            .expect("ExtractIconExW loads the exe icon");
        let seticon = src
            .find("WM_SETICON")
            .expect("WM_SETICON pushes ICON_BIG / ICON_SMALL");
        let addtab = src
            .rfind("taskbar.AddTab")
            .expect("AddTab registers the refreshed button");
        assert!(
            extract < seticon && seticon < addtab,
            "exe icons must land on the HWND before Explorer AddTab"
        );
    }
}
