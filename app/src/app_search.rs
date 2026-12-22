//! Launches installed Windows applications that are outside the fast built-in allowlist
//! by clicking the Windows taskbar Search bar, typing the sanitized app name, and clicking
//! the matching installed App result with the animated AI cursor.
use crate::a11y::{self, FocusedEditable};
use crate::executor::{glide_mouse_to, send_mouse_flags, send_text_events, unicode_pair, InputGuard};
use crate::native::{self, is_builtin_app, known_app_process_hint, window_identity};
use crate::overlay::{AiCursorStyle, OverlayHandle};
use crate::protocol::{norm_to_screen, SpeedMode, UiElement, WindowIdentity};
use std::collections::HashSet;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId,
    IsWindowVisible, SM_CXSCREEN, SM_CYSCREEN,
};

fn screen_dims() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN).max(1),
            GetSystemMetrics(SM_CYSCREEN).max(1),
        )
    }
}

/// Validates a caller-supplied application name for taskbar search launch.
/// Allows plain app names only (never paths, URLs, flags, scripts, or shell commands).
pub fn validate_app_search_query(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return Err("Provide an application name to open".into());
    }
    let len = trimmed.chars().count();
    if len > 48 {
        return Err("Application name is too long".into());
    }
    if trimmed.starts_with('-') || trimmed.starts_with('.') {
        return Err("Application name cannot start with a flag or dot".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "it" | "this" | "that" | "here" | "there" | "app" | "application" | "program"
    ) {
        return Err("Specify which installed application to open".into());
    }
    if lower.contains("http://") || lower.contains("https://") || lower.contains("://") {
        return Err("Use open_url for web addresses".into());
    }
    for blocked_ext in [
        ".exe", ".bat", ".cmd", ".ps1", ".vbs", ".js", ".msi", ".scr", ".com", ".lnk", ".url",
    ] {
        if lower.contains(blocked_ext) {
            return Err("Pass the application display name, not an executable or script file".into());
        }
    }
    if matches!(
        lower.as_str(),
        "cmd" | "command prompt" | "powershell" | "pwsh" | "bash" | "wsl" | "regedit"
    ) {
        return Err("Shell and registry tools are blocked from automatic launch".into());
    }
    if !trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '+' | '.' | '&' | '\'')
    }) {
        return Err("Application name contains unsupported characters".into());
    }
    let normalized = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(normalized)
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

fn click_at_with_ripple(px: (i32, i32), overlay: &OverlayHandle) -> Result<(), String> {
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

fn is_search_shell_process(proc_name: &str) -> bool {
    matches!(
        proc_name.to_ascii_lowercase().as_str(),
        "searchhost.exe"
            | "searchapp.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
    )
}

unsafe extern "system" fn collect_hwnds_proc(hwnd: HWND, data: LPARAM) -> BOOL {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && pid != std::process::id() && IsWindowVisible(hwnd).as_bool() {
        let slot = &mut *(data.0 as *mut HashSet<isize>);
        slot.insert(hwnd.0 as isize);
    }
    BOOL(1)
}

fn visible_hwnd_set() -> HashSet<isize> {
    let mut set = HashSet::new();
    unsafe {
        let _ = EnumWindows(
            Some(collect_hwnds_proc),
            LPARAM(&mut set as *mut _ as isize),
        );
    }
    set
}

fn find_search_popup_window() -> Option<WindowIdentity> {
    let fg = native::foreground_identity();
    if let Some(ref w) = fg {
        if is_search_shell_process(&w.process) {
            return fg;
        }
    }
    native::list_windows()
        .ok()?
        .into_iter()
        .find(|w| is_search_shell_process(&w.process))
}

fn find_matching_open_app(query: &str) -> Option<WindowIdentity> {
    let hints = known_app_process_hint(query);
    let q_low = query.to_ascii_lowercase();
    let short_q = q_low
        .strip_prefix("microsoft ")
        .unwrap_or(&q_low)
        .trim();
    let wins = native::list_windows().ok()?;
    if let Some(procs) = hints {
        if let Some(w) = wins
            .iter()
            .find(|w| procs.iter().any(|p| w.process.eq_ignore_ascii_case(p)))
        {
            return Some(w.clone());
        }
    }
    let title_hits: Vec<_> = wins
        .into_iter()
        .filter(|w| {
            !is_search_shell_process(&w.process)
                && !w.process.eq_ignore_ascii_case("explorer.exe")
                && !native::is_browser_process(&w.process)
                && w.title.to_ascii_lowercase().contains(short_q)
                && short_q.len() >= 3
        })
        .collect();
    if title_hits.len() == 1 {
        Some(title_hits[0].clone())
    } else {
        None
    }
}

fn type_into_search_box(
    text: &str,
    speed_mode: SpeedMode,
    focus_tok: &FocusedEditable,
    search_win: &WindowIdentity,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(), String> {
    struct TypingStyleGuard<'a>(&'a OverlayHandle);
    impl Drop for TypingStyleGuard<'_> {
        fn drop(&mut self) {
            self.0.set_cursor_style(AiCursorStyle::Working);
        }
    }
    overlay.set_cursor_style(AiCursorStyle::IBeam);
    let _style = TypingStyleGuard(overlay);
    let delay_ms = match speed_mode {
        SpeedMode::Deliberate => 42,
        SpeedMode::Balanced => 30,
        SpeedMode::Fast => 16,
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        native::verify_window_foreground(search_win)?;
        a11y::verify_editable_still_focused(focus_tok)?;
        let mut events = Vec::with_capacity(4);
        for &unit in c.encode_utf16(&mut [0; 2]).iter() {
            events.extend(unicode_pair(unit));
        }
        if !send_text_events(&events) {
            return Err("Windows rejected Search typing input".into());
        }
        if chars.peek().is_some() {
            sleep_checked(Duration::from_millis(delay_ms), guard)?;
        }
    }
    Ok(())
}

/// Launches built-in apps directly; launches any other installed app by gliding the
/// animated AI cursor to the Windows taskbar Search bar, typing the app name, and clicking
/// the matching App result.
pub fn open_app_animated(
    app: &str,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    let clean_low = app.trim().to_ascii_lowercase();
    if is_builtin_app(&clean_low) {
        return native::open_app(&clean_low);
    }
    let query = validate_app_search_query(app)?;
    if guard.stopped() {
        return Err("Action cancelled".into());
    }

    // If the app is already open, bring it cleanly to the foreground.
    if let Some(existing) = find_matching_open_app(&query) {
        let win = native::activate_window(&existing)?;
        return Ok((
            format!("{query} is in the foreground ({})", win.window_id),
            win,
            Instant::now(),
        ));
    }

    let (sw, sh) = screen_dims();
    let before = visible_hwnd_set();

    // 1. Find the Windows taskbar Search button/box on Shell_TrayWnd.
    let tray_hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }
        .map_err(|_| "Windows taskbar is unavailable")?;
    if tray_hwnd.0.is_null() {
        return Err("Windows taskbar could not be found".into());
    }
    let search_btn = a11y::find_taskbar_search_button(tray_hwnd.0 as isize)?;

    // 2. Highlight and glide the AI cursor smoothly down to the taskbar Search bar, then click.
    let ((bx, by, bw, bh), px) = element_box_and_center(&search_btn, sw, sh);
    overlay.set_cursor_style(AiCursorStyle::Search);
    overlay.add_target_box(
        bx,
        by,
        bw,
        bh,
        Some("Windows Search".into()),
        Some("cyan"),
        Duration::from_millis(1400),
    );
    glide_mouse_to(px, speed_mode, overlay, guard, sw, sh)
        .map_err(|r| r.message)?;
    click_at_with_ripple(px, overlay)?;

    // 3. Wait for the Windows Search overlay (SearchHost / StartMenuExperienceHost) to open.
    let start_wait = Instant::now();
    let search_win = loop {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        if let Some(w) = find_search_popup_window() {
            if w.is_foreground || start_wait.elapsed() >= Duration::from_millis(350) {
                break w;
            }
        }
        if start_wait.elapsed() >= Duration::from_millis(2200) {
            return Err("Windows Search bar did not open after clicking Search".into());
        }
        thread::sleep(Duration::from_millis(35));
    };

    // 4. Verify editable focus inside the Search popup; if needed, click its search edit box.
    let focus_tok = match a11y::wait_for_editable_focus(
        &search_win,
        None,
        Duration::from_millis(900),
    ) {
        Ok(tok) => tok,
        Err(_) => {
            let (_, maybe_edit) =
                a11y::find_start_search_app_result(search_win.hwnd, &query).unwrap_or((None, None));
            let Some(edit_el) = maybe_edit else {
                return Err("Could not confirm focus in the Windows Search input box".into());
            };
            let ((ex, ey, ew, eh), epx) = element_box_and_center(&edit_el, sw, sh);
            overlay.add_target_box(
                ex,
                ey,
                ew,
                eh,
                Some("Search input".into()),
                Some("cyan"),
                Duration::from_millis(1200),
            );
            glide_mouse_to(epx, speed_mode, overlay, guard, sw, sh)
                .map_err(|r| r.message)?;
            click_at_with_ripple(epx, overlay)?;
            a11y::wait_for_editable_focus(&search_win, Some(epx), Duration::from_millis(1000))?
        }
    };

    // 5. Type the sanitized app name visibly into Windows Search.
    type_into_search_box(&query, speed_mode, &focus_tok, &search_win, overlay, guard)?;
    sleep_checked(Duration::from_millis(350), guard)?;

    // 6. Poll Windows Search UIA for the best matching installed App result (never web results).
    overlay.set_cursor_style(AiCursorStyle::Search);
    let poll_start = Instant::now();
    let app_result = loop {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        if let Ok((Some(item), _)) = a11y::find_start_search_app_result(search_win.hwnd, &query) {
            break item;
        }
        if poll_start.elapsed() >= Duration::from_millis(2400) {
            return Err(format!(
                "Could not find an installed app matching \"{query}\" in Windows Search"
            ));
        }
        thread::sleep(Duration::from_millis(140));
    };

    // 7. Highlight, glide smoothly onto the matching App result, and click it!
    let ((rx, ry, rw, rh), rpx) = element_box_and_center(&app_result, sw, sh);
    overlay.add_target_box(
        rx,
        ry,
        rw,
        rh,
        Some(app_result.name.clone()),
        Some("cyan"),
        Duration::from_millis(1400),
    );
    glide_mouse_to(rpx, speed_mode, overlay, guard, sw, sh)
        .map_err(|r| r.message)?;
    native::verify_window_foreground(&search_win)?;
    click_at_with_ripple(rpx, overlay)?;
    let t4 = Instant::now();
    overlay.set_cursor_style(AiCursorStyle::Loading);

    // 8. Wait for the launched app window to become the foreground window.
    let hints = known_app_process_hint(&query);
    let short_q = query.to_ascii_lowercase();
    let short_q = short_q.strip_prefix("microsoft ").unwrap_or(&short_q).trim();
    let launch_start = Instant::now();
    while launch_start.elapsed() < Duration::from_millis(6500) {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null() {
            if let Some(id) = window_identity(fg) {
                if !is_search_shell_process(&id.process) {
                    let is_hint = hints
                        .is_some_and(|ps| ps.iter().any(|p| id.process.eq_ignore_ascii_case(p)));
                    let is_new = !before.contains(&id.hwnd);
                    let title_hit =
                        short_q.len() >= 3 && id.title.to_ascii_lowercase().contains(short_q);
                    if is_hint || is_new || title_hit {
                        return Ok((
                            format!("Opened {query} via Windows Search ({})", id.window_id),
                            id,
                            t4,
                        ));
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(60));
    }
    Err(format!(
        "Clicked \"{}\" in Windows Search, but {query} window did not focus in time",
        app_result.name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_safe_app_search_queries() {
        assert_eq!(validate_app_search_query("Excel").unwrap(), "Excel");
        assert_eq!(
            validate_app_search_query("  Microsoft   Excel ").unwrap(),
            "Microsoft Excel"
        );
        assert_eq!(validate_app_search_query("VS Code").unwrap(), "VS Code");
        assert_eq!(validate_app_search_query("Blender 5.3").unwrap(), "Blender 5.3");
        assert_eq!(validate_app_search_query("Notepad++").unwrap(), "Notepad++");

        for bad in [
            "",
            "it",
            "app",
            "-flag",
            "cmd",
            "powershell",
            "cmd.exe /C echo hi",
            "notepad.exe",
            "script.ps1",
            r"C:\Windows\notepad.exe",
            "https://example.com",
            "Excel; calc",
            "Excel | whoami",
            "Excel\nEnter",
        ] {
            assert!(validate_app_search_query(bad).is_err(), "{bad}");
        }
    }
}
