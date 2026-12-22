//! Animated cursor-click browser navigation & window closing:
//! - Always moves the frosted AI cursor and performs a real left-click on UI buttons
//!   (New Tab `+`, active tab `×`, window top-right `✕`, and Omnibox/search input).
//! - Never uses keyboard shortcuts like Ctrl+T, Ctrl+W, or Alt+F4.
use crate::a11y;
use crate::executor::{
    glide_mouse_to, send_mouse_flags, send_text_events, send_vk, unicode_pair, InputGuard,
};
use crate::native;
use crate::overlay::{AiCursorStyle, OverlayHandle};
use crate::protocol::{norm_to_screen, SpeedMode, UiElement, WindowIdentity};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, VIRTUAL_KEY, VK_CONTROL, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

fn screen_dims() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN).max(1),
            GetSystemMetrics(SM_CYSCREEN).max(1),
        )
    }
}

fn sleep_checked(dur: Duration, guard: &InputGuard) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < dur {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        thread::sleep(Duration::from_millis(12).min(dur.saturating_sub(start.elapsed())));
    }
    Ok(())
}

fn element_box_and_center(el: &UiElement, sw: i32, sh: i32) -> ((f32, f32, f32, f32), (i32, i32)) {
    let (nx, ny) = el.center();
    let px = norm_to_screen(nx, ny, sw, sh);
    let bx = el.x / 1000.0 * sw as f32;
    let by = el.y / 1000.0 * sh as f32;
    let bw = el.w / 1000.0 * sw as f32;
    let bh = el.h / 1000.0 * sh as f32;
    ((bx, by, bw, bh), px)
}

fn click_once_with_fx(px: (i32, i32), overlay: &OverlayHandle) -> Result<(), String> {
    if !send_mouse_flags(MOUSEEVENTF_LEFTDOWN) {
        return Err("Windows rejected mouse down".into());
    }
    thread::sleep(Duration::from_millis(25));
    if !send_mouse_flags(MOUSEEVENTF_LEFTUP) {
        return Err("Windows rejected mouse up".into());
    }
    overlay.trigger_click_fx(px);
    Ok(())
}

fn tap_combo(ctrl: bool, key_vk: VIRTUAL_KEY) -> bool {
    if ctrl && !send_vk(VK_CONTROL, false) {
        return false;
    }
    if ctrl {
        thread::sleep(Duration::from_millis(12));
    }
    let down = send_vk(key_vk, false);
    thread::sleep(Duration::from_millis(15));
    let up = send_vk(key_vk, true);
    if ctrl {
        thread::sleep(Duration::from_millis(12));
        let cup = send_vk(VK_CONTROL, true);
        return down && up && cup;
    }
    down && up
}

fn type_animated(
    text: &str,
    press_enter: bool,
    speed_mode: SpeedMode,
    focus_tok: &a11y::FocusedEditable,
    win: &WindowIdentity,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(), String> {
    struct TypingStyleGuard<'a>(&'a OverlayHandle);
    impl Drop for TypingStyleGuard<'_> {
        fn drop(&mut self) {
            self.0.set_cursor_style(AiCursorStyle::Normal);
        }
    }
    overlay.set_cursor_style(AiCursorStyle::IBeam);
    let _typing_style = TypingStyleGuard(overlay);

    let delay_ms = match speed_mode {
        SpeedMode::Deliberate => 34,
        SpeedMode::Balanced => 22,
        SpeedMode::Fast => 12,
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if guard.stopped() {
            return Err("Input cancelled by session stop".into());
        }
        native::verify_window_foreground(win)?;
        a11y::verify_editable_still_focused(focus_tok)?;
        let mut events = Vec::with_capacity(4);
        for &unit in c.encode_utf16(&mut [0; 2]).iter() {
            events.extend(unicode_pair(unit));
        }
        if !send_text_events(&events) {
            return Err("Windows rejected typing input".into());
        }
        if chars.peek().is_some() {
            sleep_checked(Duration::from_millis(delay_ms), guard)?;
        }
    }
    if press_enter {
        if guard.stopped() {
            return Err("Input cancelled by session stop".into());
        }
        native::verify_window_foreground(win)?;
        a11y::verify_editable_still_focused(focus_tok)?;
        if !tap_combo(false, VK_RETURN) {
            return Err("Windows rejected Enter key".into());
        }
    }
    Ok(())
}

fn ensure_browser_window(guard: &InputGuard) -> Result<(WindowIdentity, bool), String> {
    if let Some(fg) = native::foreground_identity() {
        if native::is_browser_process(&fg.process) {
            return Ok((fg, false));
        }
    }
    if let Some(existing) = native::find_open_browser_window(Some("chrome.exe"))
        .or_else(|| native::find_open_browser_window(None))
    {
        return Ok((native::activate_window(&existing)?, false));
    }
    if guard.stopped() {
        return Err("Interrupted by takeover".into());
    }
    let launched = native::open_app("chrome").or_else(|_| native::open_app("edge"))?;
    Ok((launched.1, true))
}

fn active_browser_or_foreground() -> Result<WindowIdentity, String> {
    if let Some(fg) = native::foreground_identity() {
        if native::is_browser_process(&fg.process) {
            return Ok(fg);
        }
        if let Ok(layout) = a11y::scan_window_chrome(fg.hwnd) {
            if layout.new_tab_button.is_some() || layout.active_tab_close.is_some() {
                return Ok(fg);
            }
        }
    }
    if let Some(browser) = native::find_open_browser_window(None) {
        return native::activate_window(&browser);
    }
    Err("No open browser window found".into())
}

pub fn new_tab_animated(
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    let (sw, sh) = screen_dims();
    let win = active_browser_or_foreground()?;
    let layout = a11y::scan_window_chrome(win.hwnd)?;
    let btn = layout
        .new_tab_button
        .ok_or("No New Tab button found in the active window")?;
    let ((bx, by, bw, bh), px) = element_box_and_center(&btn, sw, sh);
    overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1200));
    glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    click_once_with_fx(px, overlay)?;
    let t4 = Instant::now();
    sleep_checked(Duration::from_millis(120), guard)?;
    let fresh = native::window_identity(windows::Win32::Foundation::HWND(win.hwnd as *mut _))
        .unwrap_or(win);
    Ok((format!("Clicked New Tab in \"{}\"", fresh.title), fresh, t4))
}

pub fn close_tab_animated(
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    let (sw, sh) = screen_dims();
    let win = active_browser_or_foreground()?;
    let mut layout = a11y::scan_window_chrome(win.hwnd)?;
    let mut close_btn = layout.active_tab_close.clone();

    if close_btn.is_none() {
        if let Some(ref tab) = layout.active_tab {
            let tab_right = ((tab.x + tab.w) / 1000.0 * sw as f32).round() as i32;
            let tab_cy = (tab.center().1 / 1000.0 * sh as f32).round() as i32;
            let hover_px = ((tab_right - 14).clamp(4, sw - 4), tab_cy.clamp(4, sh - 4));
            glide_mouse_to(hover_px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
            sleep_checked(Duration::from_millis(90), guard)?;
            layout = a11y::scan_window_chrome(win.hwnd)?;
            close_btn = layout.active_tab_close.clone();
        }
    }

    let btn = close_btn
        .or(layout.any_tab_close)
        .ok_or("No tab Close button found in the active window")?;
    let ((bx, by, bw, bh), px) = element_box_and_center(&btn, sw, sh);
    overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1200));
    glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    click_once_with_fx(px, overlay)?;
    let t4 = Instant::now();
    sleep_checked(Duration::from_millis(120), guard)?;
    let fresh = native::window_identity(windows::Win32::Foundation::HWND(win.hwnd as *mut _))
        .unwrap_or(win);
    Ok((format!("Clicked Close Tab in \"{}\"", fresh.title), fresh, t4))
}

fn resolve_close_target(
    window_id: Option<&str>,
    title: Option<&str>,
) -> Result<WindowIdentity, String> {
    if window_id.is_some_and(|s| !s.trim().is_empty()) {
        return native::focus_window(window_id, None).map(|(_, w, _)| w);
    }
    if let Some(raw_title) = title.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw_title.to_ascii_lowercase();
        if matches!(lower.as_str(), "chrome" | "google chrome") {
            let found = native::find_open_browser_window(Some("chrome.exe"))
                .ok_or("Google Chrome is not open")?;
            return native::activate_window(&found);
        }
        if matches!(lower.as_str(), "edge" | "microsoft edge") {
            let found = native::find_open_browser_window(Some("msedge.exe"))
                .ok_or("Microsoft Edge is not open")?;
            return native::activate_window(&found);
        }
        if matches!(lower.as_str(), "explorer" | "file explorer" | "windows explorer") {
            let found =
                native::find_open_explorer_window().ok_or("File Explorer is not open")?;
            return native::activate_window(&found);
        }
        return native::focus_window(None, Some(raw_title)).map(|(_, w, _)| w);
    }
    native::foreground_identity().ok_or("No active window to close".into())
}

pub fn close_window_animated(
    window_id: Option<&str>,
    title: Option<&str>,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, Option<WindowIdentity>, Instant), String> {
    let (sw, sh) = screen_dims();
    let win = resolve_close_target(window_id, title)?;
    if win.pid == std::process::id() {
        return Err("Refused to close QuickShot HUD".into());
    }
    let layout = a11y::scan_window_chrome(win.hwnd)?;
    let px = if let Some(btn) = layout.window_close_button {
        let ((bx, by, bw, bh), center_px) = element_box_and_center(&btn, sw, sh);
        overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1200));
        center_px
    } else {
        let (_, top, right, _) = layout.win_rect;
        let fallback = (
            (right - 22).clamp(0, sw - 1),
            (top + 18).clamp(0, sh - 1),
        );
        a11y::validate_point(win.hwnd, fallback.0, fallback.1)?;
        fallback
    };

    glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    click_once_with_fx(px, overlay)?;
    let t4 = Instant::now();
    let win_title = win.title.clone();
    Ok((format!("Clicked Close button on \"{}\"", win_title), None, t4))
}

pub fn browser_search_animated(
    query: &str,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("Provide a non-empty search query".into());
    }
    let (sw, sh) = screen_dims();
    let (win, launched) = ensure_browser_window(guard)?;
    if launched {
        sleep_checked(Duration::from_millis(350), guard)?;
    }

    let deadline = Instant::now() + Duration::from_millis(if launched { 1200 } else { 500 });
    let search_el = loop {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        if let Ok(layout) = a11y::scan_window_chrome(win.hwnd) {
            if let Some(el) = layout.address_or_search_box {
                break Some(el);
            }
        }
        if Instant::now() >= deadline {
            break None;
        }
        sleep_checked(Duration::from_millis(90), guard)?;
    }
    .ok_or("Could not locate browser address or search bar")?;

    let ((bx, by, bw, bh), px) = element_box_and_center(&search_el, sw, sh);
    overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1400));
    glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    click_once_with_fx(px, overlay)?;

    let focus_tok = a11y::wait_for_editable_focus(&win, Some(px), Duration::from_millis(650))?;
    let _ = tap_combo(true, VIRTUAL_KEY(b'A' as u16));
    sleep_checked(Duration::from_millis(18), guard)?;
    type_animated(trimmed, true, speed_mode, &focus_tok, &win, overlay, guard)?;
    let t4 = Instant::now();
    let fresh = native::window_identity(windows::Win32::Foundation::HWND(win.hwnd as *mut _))
        .unwrap_or(win);
    Ok((
        format!("Searched browser for \"{trimmed}\" ({})", fresh.window_id),
        fresh,
        t4,
    ))
}
