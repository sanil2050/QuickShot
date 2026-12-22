//! Animated in-Explorer folder navigation:
//! 1. Reuses the already-open File Explorer window (or opens a single plain Home window).
//! 2. Moves both the OS cursor and glowing overlay cursor smoothly to visible sidebar/folder items.
//! 3. If not directly visible, glides to the Search Box, clicks, visibly types the folder name,
//!    glides to the matching search result, and double-clicks it.
use crate::a11y::{self, ExplorerLayout, FocusedEditable};
use crate::executor::{
    glide_mouse_to, send_mouse_flags, send_text_events, send_vk, unicode_pair, InputGuard,
};
use crate::native::{
    self, canonical_path_eq, checked_folder_path, current_explorer_directory,
    ResolvedFolderRequest,
};
use crate::overlay::{AiCursorStyle, OverlayHandle};
use crate::protocol::{norm_to_screen, SpeedMode, UiElement, WindowIdentity};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, VK_CONTROL, VK_ESCAPE, VK_RETURN,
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

fn tap_combo(ctrl: bool, key_vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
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

fn click_once_with_ripple(px: (i32, i32), overlay: &OverlayHandle) -> Result<(), String> {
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

fn double_click_with_ripple(
    px: (i32, i32),
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(), String> {
    for _ in 0..2 {
        if guard.stopped() {
            return Err("Input cancelled by session stop".into());
        }
        if !send_mouse_flags(MOUSEEVENTF_LEFTDOWN) {
            return Err("Windows rejected mouse down".into());
        }
        thread::sleep(Duration::from_millis(20));
        if !send_mouse_flags(MOUSEEVENTF_LEFTUP) {
            return Err("Windows rejected mouse up".into());
        }
        thread::sleep(Duration::from_millis(55));
    }
    overlay.trigger_click_fx(px);
    Ok(())
}

fn type_animated(
    text: &str,
    press_enter: bool,
    speed_mode: SpeedMode,
    focus_tok: &FocusedEditable,
    win: &WindowIdentity,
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
    let _typing_style = TypingStyleGuard(overlay);
    let delay_ms = match speed_mode {
        SpeedMode::Deliberate => 38,
        SpeedMode::Balanced => 28,
        SpeedMode::Fast => 14,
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

fn element_box_and_center(el: &UiElement, sw: i32, sh: i32) -> ((f32, f32, f32, f32), (i32, i32)) {
    let (nx, ny) = el.center();
    let px = norm_to_screen(nx, ny, sw, sh);
    let bx = el.x / 1000.0 * sw as f32;
    let by = el.y / 1000.0 * sh as f32;
    let bw = el.w / 1000.0 * sw as f32;
    let bh = el.h / 1000.0 * sh as f32;
    ((bx, by, bw, bh), px)
}

fn rect_box_and_center(r: (i32, i32, i32, i32)) -> ((f32, f32, f32, f32), (i32, i32)) {
    let (l, t, ri, b) = r;
    let w = (ri - l).max(12);
    let h = (b - t).max(12);
    ((l as f32, t as f32, w as f32, h as f32), (l + w / 2, t + h / 2))
}

fn normalize_nav_label(name: &str) -> String {
    let mut s = name.trim().to_ascii_lowercase();
    for suffix in [" (pinned)", ", pinned", " - pinned", " (system)"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim().to_string();
        }
    }
    s
}

fn primary_item_label(name: &str) -> String {
    let first_line = name
        .lines()
        .next()
        .unwrap_or(name)
        .split(';')
        .next()
        .unwrap_or(name);
    first_line.trim().to_ascii_lowercase()
}

fn is_known_profile_root(dir: &Path) -> bool {
    let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
        return false;
    };
    ["Downloads", "Documents", "Desktop", "Pictures", "Music", "Videos"]
        .iter()
        .any(|name| canonical_path_eq(dir, &profile.join(name)))
}

fn can_use_sidebar(req: &ResolvedFolderRequest) -> bool {
    if !req.is_explicit_path {
        return true;
    }
    req.canonical_dir
        .as_deref()
        .is_some_and(is_known_profile_root)
}

fn match_sidebar_item<'a>(
    nav_items: &'a [UiElement],
    req: &ResolvedFolderRequest,
) -> Option<&'a UiElement> {
    if !can_use_sidebar(req) {
        return None;
    }
    let target = req.leaf_name.trim().to_ascii_lowercase();
    nav_items
        .iter()
        .find(|el| normalize_nav_label(&el.name) == target)
}

fn match_folder_item<'a>(
    folder_items: &'a [UiElement],
    req: &ResolvedFolderRequest,
    before_dir: Option<&Path>,
    allow_search_match: bool,
) -> Option<&'a UiElement> {
    if !allow_search_match && req.is_explicit_path {
        let parent_ok = match (req.canonical_dir.as_deref().and_then(Path::parent), before_dir) {
            (Some(parent), Some(cur)) => canonical_path_eq(parent, cur),
            (_, None) => true,
            _ => false,
        };
        if !parent_ok {
            return None;
        }
    }
    let target = req.leaf_name.trim().to_ascii_lowercase();
    let matches: Vec<&UiElement> = folder_items
        .iter()
        .filter(|el| primary_item_label(&el.name) == target)
        .collect();
    if matches.len() == 1 {
        return Some(matches[0]);
    }
    if matches.len() > 1 {
        if let Some(expected) = req.canonical_dir.as_deref() {
            let expected_low = expected.to_string_lossy().to_ascii_lowercase();
            let parent_low = expected
                .parent()
                .map(|p| p.to_string_lossy().to_ascii_lowercase());
            if let Some(exact) = matches.iter().copied().find(|el| {
                let n = el.name.to_ascii_lowercase();
                n.contains(&expected_low)
                    || parent_low.as_deref().is_some_and(|p| n.contains(p))
            }) {
                return Some(exact);
            }
        }
        return Some(matches[0]);
    }
    None
}

fn confirm_explorer_navigation(
    hwnd: HWND,
    req: &ResolvedFolderRequest,
    before_dir: Option<&Path>,
    timeout: Duration,
    guard: &InputGuard,
) -> Result<Option<PathBuf>, String> {
    let start = Instant::now();
    let target_leaf = req.leaf_name.trim().to_ascii_lowercase();
    while start.elapsed() < timeout {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        if let Some(now_dir) = current_explorer_directory(hwnd) {
            let matched = match req.canonical_dir.as_deref() {
                Some(expected) => canonical_path_eq(&now_dir, expected),
                None => {
                    let changed = before_dir.is_none_or(|b| !canonical_path_eq(&now_dir, b));
                    let leaf_ok = now_dir
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase() == target_leaf)
                        .unwrap_or(false);
                    changed && leaf_ok && checked_folder_path(&now_dir.to_string_lossy()).is_ok()
                }
            };
            if matched {
                return Ok(Some(now_dir));
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(None)
}

fn find_search_target(layout: &ExplorerLayout, sw: i32, sh: i32) -> Option<((f32, f32, f32, f32), (i32, i32))> {
    if let Some(ref sb) = layout.search_box {
        return Some(element_box_and_center(sb, sw, sh));
    }
    if let Some(ref btn) = layout.search_button {
        return Some(element_box_and_center(btn, sw, sh));
    }
    None
}

pub fn open_folder_animated(
    raw_query: &str,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    let (sw, sh) = screen_dims();

    // 1. Reuse already-open File Explorer window instead of spawning a shortcut window.
    let mut win = if let Some(existing) = native::find_open_explorer_window() {
        native::activate_window(&existing)?
    } else {
        let (_, opened_win, _) = native::open_app("explorer")?;
        sleep_checked(Duration::from_millis(250), guard)?;
        opened_win
    };

    let hwnd = HWND(win.hwnd as *mut _);
    let before_dir = current_explorer_directory(hwnd);
    let req = native::resolve_explorer_folder_request(raw_query, before_dir.as_deref())?;

    if let (Some(cur), Some(expected)) = (before_dir.as_deref(), req.canonical_dir.as_deref()) {
        if canonical_path_eq(cur, expected) {
            return Ok((
                format!("Already viewing \"{}\" ({})", req.leaf_name, win.window_id),
                win,
                Instant::now(),
            ));
        }
    }

    // 2. Attempt 1: Glide directly to visible sidebar TreeItem or main-pane ListItem and click.
    let layout = a11y::scan_explorer_layout(win.hwnd)?;
    let visible_match = match_sidebar_item(&layout.nav_items, &req)
        .map(|el| (el, true))
        .or_else(|| {
            match_folder_item(&layout.folder_items, &req, before_dir.as_deref(), false)
                .map(|el| (el, false))
        });

    if let Some((el, is_nav_tree)) = visible_match {
        let ((bx, by, bw, bh), px) = element_box_and_center(el, sw, sh);
        overlay.add_target_box(
            bx,
            by,
            bw,
            bh,
            Some(req.leaf_name.clone()),
            Some("cyan"),
            Duration::from_millis(1300),
        );
        glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
        native::verify_window_foreground(&win)?;
        if is_nav_tree {
            click_once_with_ripple(px, overlay)?;
        } else {
            double_click_with_ripple(px, overlay, guard)?;
        }
        let t4 = Instant::now();
        if let Some(dir) =
            confirm_explorer_navigation(hwnd, &req, before_dir.as_deref(), Duration::from_millis(2000), guard)?
        {
            win = native::window_identity(hwnd).unwrap_or(win);
            return Ok((
                format!("Navigated to \"{}\" in File Explorer ({})", dir.display(), win.window_id),
                win,
                t4,
            ));
        }
    }

    // 3. Attempt 2: Glide to Explorer Search Box, click, animate typing query + Enter,
    //    wait for matching result, glide to result, and double-click.
    native::verify_window_foreground(&win)?;
    let mut search_layout = a11y::scan_explorer_layout(win.hwnd)?;
    let mut search_target = find_search_target(&search_layout, sw, sh);
    if search_target.is_none() {
        let _ = tap_combo(true, windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(b'F' as u16));
        sleep_checked(Duration::from_millis(140), guard)?;
        search_layout = a11y::scan_explorer_layout(win.hwnd)?;
        search_target = find_search_target(&search_layout, sw, sh)
            .or_else(|| search_layout.focused_rect.map(rect_box_and_center));
    }

    if let Some(((bx, by, bw, bh), search_px)) = search_target {
        overlay.add_target_box(
            bx,
            by,
            bw,
            bh,
            Some("Search".into()),
            Some("cyan"),
            Duration::from_millis(1400),
        );
        glide_mouse_to(search_px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
        native::verify_window_foreground(&win)?;
        click_once_with_ripple(search_px, overlay)?;

        let focus_tok = match a11y::wait_for_editable_focus(&win, None, Duration::from_millis(450)) {
            Ok(tok) => Ok(tok),
            Err(_) => {
                // First click may have opened an outer search container; reveal inner Edit via Ctrl+F.
                let _ = tap_combo(
                    true,
                    windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(b'F' as u16),
                );
                a11y::wait_for_editable_focus(&win, None, Duration::from_millis(700))
            }
        };

        if let Ok(tok) = focus_tok {
            let _ = tap_combo(
                true,
                windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(b'A' as u16),
            );
            sleep_checked(Duration::from_millis(15), guard)?;
            type_animated(&req.leaf_name, true, speed_mode, &tok, &win, overlay, guard)?;
            overlay.set_cursor_style(AiCursorStyle::Working);
            let search_t4 = Some(Instant::now());

            let poll_start = Instant::now();
            while poll_start.elapsed() < Duration::from_millis(3400) {
                if guard.stopped() {
                    return Err("Interrupted by takeover".into());
                }
                native::verify_window_foreground(&win)?;
                if let Ok(results_layout) = a11y::scan_explorer_layout(win.hwnd) {
                    if let Some(found_el) =
                        match_folder_item(&results_layout.folder_items, &req, before_dir.as_deref(), true)
                    {
                        let ((rx, ry, rw, rh), rpx) = element_box_and_center(found_el, sw, sh);
                        overlay.add_target_box(
                            rx,
                            ry,
                            rw,
                            rh,
                            Some(req.leaf_name.clone()),
                            Some("cyan"),
                            Duration::from_millis(1300),
                        );
                        glide_mouse_to(rpx, speed_mode, overlay, guard, sw, sh)
                            .map_err(|e| e.message)?;
                        native::verify_window_foreground(&win)?;
                        double_click_with_ripple(rpx, overlay, guard)?;
                        let click_t4 = Instant::now();
                        if let Some(dir) = confirm_explorer_navigation(
                            hwnd,
                            &req,
                            before_dir.as_deref(),
                            Duration::from_millis(2000),
                            guard,
                        )? {
                            win = native::window_identity(hwnd).unwrap_or(win);
                            return Ok((
                                format!(
                                    "Searched and opened \"{}\" in File Explorer ({})",
                                    dir.display(),
                                    win.window_id
                                ),
                                win,
                                search_t4.unwrap_or(click_t4),
                            ));
                        }
                        break;
                    }
                }
                sleep_checked(Duration::from_millis(140), guard)?;
            }
        }
    }

    // 4. Attempt 3: Animated Address-Bar fallback ONLY for verified existing disk directories.
    if let Some(expected_dir) = req.canonical_dir.as_deref() {
        let _ = tap_combo(false, VK_ESCAPE);
        sleep_checked(Duration::from_millis(60), guard)?;
        let _ = tap_combo(
            true,
            windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(b'L' as u16),
        );
        sleep_checked(Duration::from_millis(120), guard)?;
        let addr_layout = a11y::scan_explorer_layout(win.hwnd)?;
        let addr_target = addr_layout
            .address_bar
            .as_ref()
            .map(|el| element_box_and_center(el, sw, sh))
            .or_else(|| addr_layout.focused_rect.map(rect_box_and_center));
        if let Some(((ax, ay, aw, ah), apx)) = addr_target {
            overlay.add_target_box(
                ax,
                ay,
                aw,
                ah,
                Some("Address bar".into()),
                Some("cyan"),
                Duration::from_millis(1400),
            );
            glide_mouse_to(apx, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
            native::verify_window_foreground(&win)?;
            click_once_with_ripple(apx, overlay)?;
        }
        let tok = a11y::wait_for_editable_focus(&win, None, Duration::from_millis(700))?;
        let _ = tap_combo(
            true,
            windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(b'A' as u16),
        );
        sleep_checked(Duration::from_millis(15), guard)?;
        type_animated(
            &expected_dir.to_string_lossy(),
            true,
            speed_mode,
            &tok,
            &win,
            overlay,
            guard,
        )?;
        let t4 = Instant::now();
        if let Some(dir) = confirm_explorer_navigation(
            hwnd,
            &req,
            before_dir.as_deref(),
            Duration::from_millis(2000),
            guard,
        )? {
            win = native::window_identity(hwnd).unwrap_or(win);
            return Ok((
                format!(
                    "Navigated via address bar to \"{}\" in File Explorer ({})",
                    dir.display(),
                    win.window_id
                ),
                win,
                t4,
            ));
        }
    }

    Err(format!(
        "Could not find or open folder \"{}\" inside File Explorer",
        req.leaf_name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::visual_glide_plan;

    fn item(id: usize, role: &str, name: &str) -> UiElement {
        UiElement {
            id,
            role: role.into(),
            name: name.into(),
            x: 10.0,
            y: 10.0,
            w: 100.0,
            h: 24.0,
        }
    }

    #[test]
    fn matches_sidebar_and_pinned_labels() {
        assert_eq!(normalize_nav_label("Downloads (Pinned)"), "downloads");
        assert_eq!(normalize_nav_label("Documents, pinned"), "documents");
        assert_eq!(primary_item_label("Skydive; File folder"), "skydive");

        let req = ResolvedFolderRequest {
            canonical_dir: None,
            leaf_name: "Downloads".into(),
            is_explicit_path: false,
        };
        let nav = vec![
            item(1, "TreeItem", "Home"),
            item(2, "TreeItem", "Downloads (Pinned)"),
        ];
        assert_eq!(match_sidebar_item(&nav, &req).unwrap().id, 2);

        let files = vec![
            item(3, "ListItem", "Desktop"),
            item(4, "ListItem", "Downloads\nSystem folder"),
        ];
        assert_eq!(
            match_folder_item(&files, &req, None, false).unwrap().id,
            4
        );
    }

    #[test]
    fn visual_glide_duration_is_smooth_and_bounded() {
        let (d_del, _) = visual_glide_plan((100, 100), (900, 500), SpeedMode::Deliberate);
        let (d_bal, _) = visual_glide_plan((100, 100), (900, 500), SpeedMode::Balanced);
        let (d_fast, _) = visual_glide_plan((100, 100), (900, 500), SpeedMode::Fast);
        assert!(d_del > d_bal && d_bal > d_fast);
        assert!(d_fast.as_millis() >= 170 && d_del.as_millis() <= 920);
    }
}
