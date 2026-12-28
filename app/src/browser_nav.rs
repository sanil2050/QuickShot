//! Animated cursor-click browser navigation & window closing:
//! - Explorer windows receive WM_CLOSE directly after identity checks.
//! - Browser navigation moves the frosted AI cursor and performs a real left-click on UI buttons
//!   (New Tab `+`, active tab `×`, window top-right `✕`, and Omnibox/search input).
//! - Never uses keyboard shortcuts like Ctrl+T, Ctrl+W, or Alt+F4.
pub(crate) mod price;
pub(crate) mod site;
mod gmail;
pub(crate) use gmail::{gmail_slot,gmail_switch};
use crate::a11y;
use crate::executor::{
    glide_mouse_to, glide_search_to, send_text_events, send_vk, unicode_pair, InputGuard,
};
use crate::native;
use crate::overlay::{AiCursorStyle, OverlayHandle};
use crate::protocol::{norm_to_screen, SpeedMode, UiElement, WindowIdentity};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOUSEEVENTF_LEFTDOWN, VIRTUAL_KEY, VK_CONTROL, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
};

fn screen_dims() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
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

fn click_once_with_fx(px: (i32, i32), overlay: &OverlayHandle, expected: isize, guard: &InputGuard) -> Result<(), String> {
    let held = crate::executor::checked_down(expected, px, guard, MOUSEEVENTF_LEFTDOWN)?;
    thread::sleep(Duration::from_millis(25));
    held.finish()?;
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

fn single_browser() -> Result<Option<WindowIdentity>,String> {
    if let Some(fg)=native::foreground_identity().filter(|w|native::is_browser_process(&w.process)){
        return Ok(Some(fg));
    }
    let mut candidates=native::list_windows()?.into_iter().filter(|w|native::is_browser_process(&w.process));
    let first=candidates.next();
    if candidates.next().is_some(){return Err("Multiple browsers. Focus the intended window first.".into());}
    first.as_ref().map(native::activate_window).transpose()
}

fn ensure_browser_window(
    expected: Option<&WindowIdentity>, guard: &InputGuard,
) -> Result<WindowIdentity, String> {
    if guard.stopped() { return Err("Cancelled".into()); }
    if let Some(win) = expected.filter(|w| native::is_browser_process(&w.process)) {
        if native::verify_window_alive(win).is_ok() {
            return native::activate_window(win);
        }
        // If the previously bound window closed (e.g., Chrome's profile picker was
        // replaced by a new browser window after manual profile selection), safely
        // rebind to an open window of the same browser process.
        if let Some(same_proc) = native::find_open_browser_window(Some(&win.process)) {
            return native::activate_window(&same_proc);
        }
    }
    single_browser()?.ok_or_else(|| "No open browser. Open the intended browser first.".into())
}

pub(crate) fn active_browser_or_foreground()->Result<WindowIdentity,String>{
    single_browser()?.ok_or_else(||"No unique browser target".into())
}

fn checked_click(win:&WindowIdentity, target:&UiElement, point:(i32,i32),
    overlay:&OverlayHandle, guard:&InputGuard)->Result<(),String>{
    native::verify_window_foreground(win)?;
    a11y::verify_target(win.hwnd,target)?;
    native::verify_window_foreground(win)?;
    if guard.stopped(){return Err("Cancelled before click".into());}
    click_once_with_fx(point,overlay,win.hwnd,guard)
}

pub fn new_tab_in_window(
    expected_window: Option<&WindowIdentity>,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant, bool), String> {
    let (sw, sh) = screen_dims();
    let win = match expected_window {
        Some(w) if native::is_browser_process(&w.process) => {
            native::verify_window_foreground(w)?;
            w.clone()
        }
        Some(_) => return Err("Explicit window_id is not a browser window".into()),
        None => active_browser_or_foreground()?,
    };
    let layout = a11y::scan_window_chrome(win.hwnd)?;
    if layout.profile_picker {return Err(PROFILE_REQUIRED.into())}
    a11y::browser_page(win.hwnd,a11y::PageCheck::BeforeNewTab)?;
    let btn = layout
        .new_tab_button
        .ok_or("No New Tab button found in the active window")?;
    let ((bx, by, bw, bh), px) = element_box_and_center(&btn, sw, sh);
    overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1200));
    glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    a11y::browser_page(win.hwnd,a11y::PageCheck::SameActionTab)?;
    checked_click(&win,&btn,px,overlay,guard)?;
    let t4 = Instant::now();
    let mut verified = false;
    let mut fresh = win.clone();
    for _ in 0..8 {
        sleep_checked(Duration::from_millis(80), guard)?;
        fresh = native::verify_window_id_foreground(&win.window_id)?;
        if a11y::browser_page(win.hwnd,a11y::PageCheck::ConfirmNewTab).is_ok() {
            verified = true;
            break;
        }
    }
    Ok((format!("Clicked New Tab in \"{}\"", fresh.title), fresh, t4, verified))
}

pub fn close_tab_in_window(
    expected_window: Option<&WindowIdentity>,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant, bool), String> {
    let (sw, sh) = screen_dims();
    let win = match expected_window {
        Some(w) if native::is_browser_process(&w.process) => {
            native::verify_window_foreground(w)?;
            w.clone()
        }
        Some(_) => return Err("Explicit window_id is not a browser window".into()),
        None => active_browser_or_foreground()?,
    };
    a11y::browser_page(win.hwnd, a11y::PageCheck::BindActionTab)?;
    let mut layout = a11y::scan_window_chrome(win.hwnd)?;
    let before_tab = layout.active_tab.as_ref().map(|t| t.name.clone());
    let before_title = win.title.clone();
    let mut close_btn = layout.active_tab_close.clone();

    if close_btn.is_none() {
        if let Some(ref tab) = layout.active_tab {
            let (ox, oy) = crate::protocol::desktop_origin();
            let tab_right = ox + ((tab.x + tab.w) / 1000.0 * sw as f32).round() as i32;
            let tab_cy = oy + (tab.center().1 / 1000.0 * sh as f32).round() as i32;
            let hover_px = (
                (tab_right - 14).clamp(ox + 4, ox + sw - 4),
                tab_cy.clamp(oy + 4, oy + sh - 4),
            );
            glide_mouse_to(hover_px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
            sleep_checked(Duration::from_millis(90), guard)?;
            layout = a11y::scan_window_chrome(win.hwnd)?;
            close_btn = layout.active_tab_close.clone();
        }
    }

    let btn = close_btn
        .ok_or("No tab Close button found in the active window")?;
    let ((bx, by, bw, bh), px) = element_box_and_center(&btn, sw, sh);
    overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1200));
    glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    let current = a11y::scan_window_chrome(win.hwnd)?;
    let same_close = current.active_tab_close.as_ref().is_some_and(|b| {
        let (bx, by) = b.center();
        let (ox, oy) = btn.center();
        (bx - ox).abs() <= 4.5 && (by - oy).abs() <= 4.5
    });
    if current.active_tab.as_ref().map(|t| &t.name) != layout.active_tab.as_ref().map(|t| &t.name)
        || !same_close
    {
        return Err("Active tab changed".into());
    }
    a11y::browser_page(win.hwnd, a11y::PageCheck::SameActionTab)?;
    let click_target = current.active_tab_close.as_ref().unwrap_or(&btn);
    let (_, click_px) = element_box_and_center(click_target, sw, sh);
    checked_click(&win, click_target, click_px, overlay, guard)?;
    let t4 = Instant::now();
    let mut verified = false;
    let mut fresh = win.clone();
    for _ in 0..8 {
        sleep_checked(Duration::from_millis(80), guard)?;
        match native::window_identity(windows::Win32::Foundation::HWND(win.hwnd as *mut _)) {
            Some(id) => {
                fresh = id;
                let after_tab = a11y::scan_window_chrome(win.hwnd)
                    .ok()
                    .and_then(|l| l.active_tab.map(|t| t.name));
                if fresh.title != before_title || (after_tab.is_some() && after_tab != before_tab) {
                    verified = true;
                    break;
                }
            }
            None => {
                // Closing the last tab closed the browser window itself.
                verified = true;
                break;
            }
        }
    }
    Ok((format!("Clicked Close Tab in \"{}\"", fresh.title), fresh, t4, verified))
}

pub(crate) fn matches_close_app(w: &WindowIdentity, name: &str) -> bool {
    if w.process.eq_ignore_ascii_case("chrome.exe")
        && w.title.trim().eq_ignore_ascii_case("Restore pages?")
    {
        return false;
    }
    native::window_matches_app_alias(w, name)
}

fn should_fallback_to_wm_close(click_err: &str) -> bool {
    click_err
        .to_ascii_lowercase()
        .contains("control changed or covered")
}

pub(crate) fn resolve_close_target(
    window_id: Option<&str>,
    title: Option<&str>,
) -> Result<WindowIdentity, String> {
    if window_id.is_some_and(|s| !s.trim().is_empty()) {
        let id = window_id.unwrap().trim();
        let target = native::list_windows()?.into_iter().find(|w| w.window_id == id)
            .ok_or("Close target no longer available")?;
        if let Some(name) = title.map(str::trim).filter(|s| !s.is_empty()) {
            if !target.title.eq_ignore_ascii_case(name) && !matches_close_app(&target, name) {
                return Err("Window ID and close target disagree".into());
            }
        }
        return native::activate_window(&target);
    }
    if let Some(name) = title.map(str::trim).filter(|s| !s.is_empty()) {
        let matches: Vec<_> = native::list_windows()?.into_iter()
            .filter(|w| matches_close_app(w, name)).collect();
        return match matches.as_slice() {
            [target] => native::activate_window(target),
            [] => Err("No verified application match. Use list_windows and an exact window_id.".into()),
            _ => Err("Multiple windows match. Specify window_id.".into()),
        };
    }
    native::foreground_identity().ok_or("No active window to close".into())
}

pub fn close_window_animated(
    win: &WindowIdentity,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, Option<WindowIdentity>, Instant), String> {
    let (sw, sh) = screen_dims();
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsWindow, IsWindowVisible, PostMessageW, WM_CLOSE,
    };
    native::verify_window_foreground(win)?;
    let hwnd = HWND(win.hwnd as *mut _);
    let current = native::window_identity(hwnd).ok_or("Close target unavailable")?;
    if current.window_id != win.window_id || current.title != win.title {
        return Err("Close target changed".into());
    }
    if win.pid == std::process::id() {
        return Err("Refused to close QuickShot HUD".into());
    }
    let send_verified_wm_close = || -> Result<(), String> {
        native::verify_window_foreground(win)?;
        let recheck = native::window_identity(hwnd).ok_or("Close target unavailable")?;
        if recheck.window_id != win.window_id
            || recheck.title != win.title
            || recheck.pid == std::process::id()
        {
            return Err("Close target changed".into());
        }
        if guard.stopped() {
            return Err("Cancelled before closing window".into());
        }
        unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }
            .map_err(|e| format!("Window close request failed: {e}"))
    };
    if native::is_file_manager(win) {
        if guard.stopped() {
            return Err("Cancelled before closing Explorer".into());
        }
        unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) }
            .map_err(|e| format!("Explorer close request failed: {e}"))?;
    } else if let Some(btn) = a11y::scan_window_chrome(win.hwnd)
        .ok()
        .and_then(|layout| layout.window_close_button)
    {
        let ((bx, by, bw, bh), px) = element_box_and_center(&btn, sw, sh);
        overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1200));
        glide_mouse_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
        if let Err(err) = checked_click(win, &btn, px, overlay, guard) {
            // Auto-hiding UWP/WinUI3 titlebars (e.g. Microsoft Photos) can shift or cover
            // the UIA Close button under hover; re-verify identity and fall back to WM_CLOSE.
            if !guard.stopped() && should_fallback_to_wm_close(&err) {
                send_verified_wm_close()?;
            } else {
                return Err(err);
            }
        }
    } else {
        // Custom-titlebar window without a UIA Close button: verify identity and send WM_CLOSE
        // instead of guessing screen coordinates.
        send_verified_wm_close()?;
    }
    let t4 = Instant::now();
    while unsafe { IsWindow(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() } {
        if a11y::foreground_hwnd() != win.hwnd && t4.elapsed() >= Duration::from_millis(100) {
            if let Some(dlg) = native::find_owned_dialog(win) {
                let dlg_title = if dlg.title.trim().is_empty() {
                    "confirmation dialog"
                } else {
                    dlg.title.as_str()
                };
                return Err(format!(
                    "Window still open with owned dialog \"{dlg_title}\" ({}). Inspect or resolve it before retrying.",
                    dlg.window_id
                ));
            }
        }
        if t4.elapsed() >= Duration::from_secs(2) {
            return Err("Window still open. Check for unsaved changes, a Save prompt or an update dialog. Resolve it before retrying.".into());
        }
        sleep_checked(Duration::from_millis(25), guard)?;
    }
    Ok((format!("Closed window {}", win.title), None, t4))
}

fn wait_for_page(win: &WindowIdentity, guard: &InputGuard, check: impl Fn() -> a11y::PageCheck) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if guard.stopped() { return Err("Navigation cancelled".into()); }
        native::verify_window_foreground(win)?;
        match a11y::browser_page(win.hwnd, check()) {
            Ok(()) => return native::verify_window_foreground(win),
            Err(e) if start.elapsed() >= Duration::from_secs(6) => return Err(e),
            Err(_) => sleep_checked(Duration::from_millis(200), guard)?,
        }
    }
}

pub const PROFILE_REQUIRED: &str = "Choose a Chrome profile manually or type select Chrome profile NAME in QuickShot, then repeat your search";

fn normalized_host(u: &url::Url) -> Option<String> {
    let h = u.domain()?.to_ascii_lowercase();
    Some(h.strip_prefix("www.").unwrap_or(&h).to_owned())
}

fn urls_match_host(expected: &url::Url, actual: &url::Url) -> Option<String> {
    let exp = normalized_host(expected)?;
    let act = normalized_host(actual)?;
    (exp == act).then_some(exp)
}

fn is_new_tab_url(u: &url::Url, window_title: &str) -> bool {
    if matches!(u.scheme(), "about" | "chrome" | "edge") {
        return true;
    }
    let Some(host) = normalized_host(u) else {
        return false;
    };
    let path = u.path().to_ascii_lowercase();
    let is_known_ntp = host == "ntp.msn.com"
        || host == "assets.msn.com"
        || (host == "msn.com" && path.starts_with("/spartan/ntp"));
    if is_known_ntp {
        return true;
    }
    let title_low = window_title.trim().to_ascii_lowercase();
    title_low.starts_with("new tab")
        && matches!(host.as_str(), "msn.com" | "bing.com" | "google.com")
        && matches!(path.as_str(), "/" | "/webhp" | "/spartan/ntp")
}

pub fn flipkart_query(raw:&str)->Option<String> {
    let url=url::Url::parse(raw).ok()?;
    if url.scheme()!="https" || url.domain()!=Some("www.flipkart.com") || url.port().is_some() || url.path()!="/search" {return None;}
    let mut pairs=url.query_pairs();
    let (k,v)=pairs.next()?;
    (k=="q" && !v.is_empty() && pairs.next().is_none()).then(||v.into_owned())
}

pub fn navigate_animated(
    expected: Option<&WindowIdentity>,
    query: &str,
    is_url: bool,
    launch_search: bool,
    new_tab_search: bool,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
    cdp_port: Option<u16>,
) -> Result<(String, WindowIdentity, Instant), String> {
    if is_url {
        native::checked_url(query)?;
    } else if query.chars().any(char::is_control) || query.len() > 512 || query.contains("://") {
        return Err("Use plain search terms only".into());
    }
    if native::explorer_alias(query) {
        return Err("File Manager is an application. Use open_app with explorer.".into());
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("Provide a non-empty search query".into());
    }
    let (sw, sh) = screen_dims();
    if !is_url {
        if let Some(w)=expected.filter(|w|native::is_browser_process(&w.process)){
            native::verify_window_alive(w)?;
        }
    }
    let win = if new_tab_search {
        let original=expected.filter(|w|native::is_browser_process(&w.process)).ok_or("No bound browser for new tab")?;
        if guard.stopped(){return Err("Command cancelled".into())}
        native::verify_window_foreground(original)?;
        let (_,fresh,_,verified)=new_tab_in_window(Some(original),speed_mode,overlay,guard)?;
        if !verified {return Err("Could not verify a newly selected tab. No search sent. Check the tab strip.".into())}
        fresh
    }else{ensure_browser_window(expected, guard)?};
    let mut site_route=None;
    // A locally parsed launch + web query is independent of the start
    // page's embedded news document. Never derive this intent from a site failure.
    let web = new_tab_search || !is_url && launch_search && !trimmed.to_ascii_lowercase().contains(" on ")
        && !trimmed.to_ascii_lowercase().contains(" in ");
    if new_tab_search {
        a11y::browser_page(win.hwnd,a11y::PageCheck::SameActionTab)?;
    } else if web {
        if guard.stopped() || !expected.is_some_and(|w|w.window_id==win.window_id && w.title==win.title){
            return Err("Browser changed before launch search".into())
        }
        a11y::browser_page(win.hwnd,a11y::PageCheck::BindTab)?;
        a11y::browser_page(win.hwnd,a11y::PageCheck::BindActionTab)?;
    } else if !is_url {
        if guard.stopped(){return Err("Search cancelled".into())}
        if let Some(result)=site::extension(&win,trimmed,guard){
            let (url,submitted,unchanged)=result?;
            a11y::browser_page(win.hwnd,a11y::PageCheck::BindTab).map_err(|_|"Navigation sent. Could not bind result tab. Inspect before retrying.")?;
            if !unchanged {
                site::record(&url,"extension",true);
            }
            return Ok(("Site Access verified same-tab search URL. Displayed results need inspection.".into(),native::verify_window_id_foreground(&win.window_id)?,submitted))
        }
        if let Some(port)=cdp_port{
            if let Some(result)=crate::cdp::search_site(&win,port,trimmed,guard){
                let (url,submitted)=result?;
                a11y::browser_page(win.hwnd,a11y::PageCheck::BindTab).map_err(|_|"Navigation sent. Could not bind result tab. Inspect before retrying.")?;
                site::record(&url,"cdp",true);
                return Ok(("CDP verified same-tab search URL. Inspect results before describing them.".into(),native::verify_window_id_foreground(&win.window_id)?,submitted))
            }
        }
        let u = a11y::read_site(win.hwnd, true)
            .map_err(|e| format!("Site search stopped before input: {e}"))?;
        if !is_new_tab_url(&u, &win.title) {
            let destination=match site::resolve(&u,trimmed){
                Ok(dest) if !site::avoid(&u,"uia")=>dest,
                Err(e) if !e.starts_with("No known")=>return Err(format!("Site search stopped before input: {e}")),
                _=>{
                    if site::avoid(&u,"field"){return Err("Site search stopped before input: Repeated site field failures. Inspect visually or pair Site Access. No web search sent.".into())}
                    let result=site::field(&win,&u,trimmed,speed_mode,overlay,guard);
                    if !guard.stopped(){site::record(&u,"field",result.is_ok());}
                    return result;
                }
            };
            native::checked_url(destination.as_str())
                .map_err(|e| format!("Site search stopped before input: {e}"))?;
            site_route=Some((u,destination));
        }else{site_route=Some((u,url::Url::parse("about:blank").unwrap()));}
    }
    let dest=site_route.as_ref().map(|(_,u)|u).filter(|u|u.scheme()=="https");
    let trimmed=dest.map_or(trimmed,|u|u.as_str());
    overlay.set_cursor_style(AiCursorStyle::Search);
    let deadline = Instant::now() + Duration::from_millis(1600);
    let search_el = loop {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        if let Ok(layout) = a11y::scan_window_chrome(win.hwnd) {
            if layout.profile_picker { return Err(PROFILE_REQUIRED.into()); }
            if let Some(el) = layout.address_or_search_box {
                break Some(el);
            }
        }
        if Instant::now() >= deadline {
            break None;
        }
        sleep_checked(Duration::from_millis(90), guard)?;
    }
    .ok_or("Site search stopped before input: Could not locate browser address or search bar")?;

    let flipkart = if is_url {flipkart_query(trimmed)} else {None};
    let listing=if is_url{crate::inference::listing_url(trimmed)}else{None};
    if flipkart.is_some() || listing.is_some() {
        a11y::browser_page(win.hwnd, a11y::PageCheck::BindTab)?;
    }
    let ((bx, by, bw, bh), px) = element_box_and_center(&search_el, sw, sh);
    overlay.add_target_box(bx, by, bw, bh, None, Some("cyan"), Duration::from_millis(1400));
    glide_search_to(px, speed_mode, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    if let Some((source,_))=&site_route{
        if a11y::read_site(win.hwnd,false)?!=*source{return Err("Site or tab changed during navigation".into())}
    }
    if web {a11y::browser_page(win.hwnd,a11y::PageCheck::SameActionTab)?;}
    checked_click(&win,&search_el,px,overlay,guard)?;

    let focus_tok = a11y::wait_for_editable_focus(&win, Some(px), Duration::from_millis(650))?;
    native::verify_window_foreground(&win)?;
    a11y::verify_editable_still_focused(&focus_tok)?;
    if web {a11y::browser_page(win.hwnd,a11y::PageCheck::ShoppingAddress(None))?;}
    if guard.stopped() || !tap_combo(true,VIRTUAL_KEY(b'A' as u16)){return Err("Selection cancelled".into());}
    sleep_checked(Duration::from_millis(18), guard)?;
    // A colon in the omnibox can invoke a registered URI scheme.
    let search_url;
    let input = if !is_url && dest.is_none() && trimmed.contains(':') {
        let mut u = url::Url::parse("https://www.google.com/search").map_err(|e| e.to_string())?;
        u.query_pairs_mut().append_pair("q", trimmed);
        search_url = u.to_string();
        search_url.as_str()
    } else {
        trimmed
    };
    type_animated(input, is_url, speed_mode, &focus_tok, &win, overlay, guard)?;
    if web {
        a11y::browser_page(win.hwnd,a11y::PageCheck::ShoppingAddress(Some(input.to_owned())))?;
        a11y::verify_editable_still_focused(&focus_tok)?;
        if guard.stopped() || !tap_combo(false,VK_RETURN){return Err("Search interrupted".into())}
    } else if let Some((source,_))=&site_route{
        if a11y::read_site(win.hwnd,false)?!=*source{return Err("Site changed before Enter".into())}
        a11y::verify_editable_still_focused(&focus_tok)?;
        if guard.stopped()|| !tap_combo(false,VK_RETURN){return Err("Search interrupted".into())}
    }
    let t4 = Instant::now();
    if let Some(want)=dest{
        let checked=wait_for_page(&win,guard,||a11y::PageCheck::Site(want.clone()));
        if !guard.stopped(){site::record(want,"uia",checked.is_ok());}
        checked?;
        return Ok(("Verified site search URL in the same tab. Inspect displayed results separately.".into(),native::verify_window_id_foreground(&win.window_id)?,t4));
    }else if let Some(want)=&listing{
        wait_for_page(&win,guard,||a11y::PageCheck::Listing(want.clone()))?;
    }else if let Some(term) = &flipkart {
        wait_for_page(&win, guard, || a11y::PageCheck::Flipkart(term.clone()))?;
    } else if !is_url {
        wait_for_page(&win, guard, || a11y::PageCheck::Query(trimmed.to_owned()))?;
    }
    native::verify_window_foreground(&win)?;
    if new_tab_search {a11y::browser_page(win.hwnd,a11y::PageCheck::SameActionTab)?;}
    let fresh = native::window_identity(windows::Win32::Foundation::HWND(win.hwnd as *mut _))
        .ok_or("Browser closed during navigation")?;
    if listing.is_some(){return Ok(("Verified the listing URL, query and requested parameters in the same tab. Displayed prices and order still need checking.".into(),fresh,t4));}
    if flipkart.is_some() {
        return Ok(("Verified Flipkart search URL and query in the same tab. Product visibility unverified.".into(),fresh,t4));
    }
    if is_url {
        if let Ok(expected_url) = url::Url::parse(trimmed) {
            if normalized_host(&expected_url).is_some() {
                let verify_start = Instant::now();
                while verify_start.elapsed() < Duration::from_millis(2200) {
                    if guard.stopped() {
                        return Err("Navigation cancelled".into());
                    }
                    native::verify_window_foreground(&win)?;
                    if let Ok(actual) = a11y::read_site(win.hwnd, false) {
                        if let Some(matched_host) = urls_match_host(&expected_url, &actual) {
                            return Ok((
                                format!("Verified {} in {}", matched_host, fresh.process),
                                fresh,
                                t4,
                            ));
                        }
                    }
                    sleep_checked(Duration::from_millis(120), guard)?;
                }
            }
        }
        return Ok((format!("Submitted URL in {}. Page load unverified.", fresh.process), fresh, t4));
    }
    Ok((
        format!("Searched browser for \"{trimmed}\" ({})", fresh.window_id),
        fresh,
        t4,
    ))
}

fn same_destination(a: &str, b: &str) -> bool {
    fn key(raw: &str) -> Option<url::Url> {
        let mut u = url::Url::parse(raw).ok()?;
        let keep: Vec<_> = u
            .query_pairs()
            .filter(|(k, _)| {
                let k = k.to_ascii_lowercase();
                !(k.starts_with("utm_")
                    || matches!(k.as_str(), "affid" | "srsltid" | "gclid" | "fbclid" | "msclkid"))
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        u.set_query(None);
        if !keep.is_empty() {
            u.query_pairs_mut().extend_pairs(keep);
        }
        Some(u)
    }
    key(a).is_some_and(|a| key(b) == Some(a))
}

fn is_search_engine_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let h = h.strip_prefix("www.").unwrap_or(&h);
    h == "bing.com"
        || h.ends_with(".bing.com")
        || h == "duckduckgo.com"
        || h.ends_with(".duckduckgo.com")
        || h == "yahoo.com"
        || h.ends_with(".yahoo.com")
        || h == "baidu.com"
        || h.ends_with(".baidu.com")
        || h.starts_with("google.")
        || h.contains(".google.")
        || h.starts_with("yandex.")
        || h.contains(".yandex.")
}

fn is_sponsored_or_ad_label(label: &str) -> bool {
    let low = label.trim().to_ascii_lowercase();
    low.contains("sponsored")
        || low.starts_with("ad ")
        || low.starts_with("ad·")
        || low.starts_with("ad ·")
        || low.starts_with("ads ")
        || low.contains(" · ad")
        || low.contains(" - ad")
}

fn is_valid_organic_https_url(url: &url::Url) -> bool {
    let Some(domain) = url.domain() else {
        return false;
    };
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && !domain.is_empty()
        && !is_search_engine_host(domain)
}

fn query_terms(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| {
            s.len() >= 2
                && !matches!(
                    s.as_str(),
                    "the" | "on" | "in" | "of" | "to" | "for" | "and" | "link" | "result"
                        | "website" | "site" | "page" | "open" | "click" | "first" | "second"
                        | "third"
                )
        })
        .collect()
}

fn query_match_score(label: &str, url: &url::Url, query: &str) -> usize {
    let compact: String = query.split_whitespace().collect::<String>().to_ascii_lowercase();
    if !compact.is_empty() && a11y::homepage_matches(url, &compact) {
        return 1000;
    }
    let terms = query_terms(query);
    if terms.is_empty() {
        return 0;
    }
    let host = url.domain().unwrap_or_default().to_ascii_lowercase();
    let path = url.path().to_ascii_lowercase();
    let label_low = label.to_ascii_lowercase();
    let mut matched = 0usize;
    let mut url_matched = 0usize;
    let mut score = 0usize;
    for term in &terms {
        let in_host = host.contains(term.as_str());
        let in_path = path.contains(term.as_str());
        let in_label = label_low.contains(term.as_str());
        if in_host || in_path || in_label {
            matched += 1;
            if in_host || in_path {
                url_matched += 1;
            }
            if in_host {
                score += 40;
            }
            if in_path {
                score += 30;
            }
            if in_label {
                score += 15;
            }
        }
    }
    let min_needed = if terms.len() <= 3 {
        terms.len()
    } else {
        (terms.len() * 2).div_ceil(3)
    };
    if matched < min_needed || url_matched == 0 {
        return 0;
    }
    if matched == terms.len() {
        score += 50;
    }
    score
}

/// Pure, unit-tested organic search-result selector supporting both ordinal selection
/// (`rank = Some(1..=10)`, e.g. "first link") and query/deep-link matching (`rank = None`,
/// e.g. "Wikipedia Australia" -> `https://en.wikipedia.org/wiki/Australia`).
/// Each slot's `Option<String>` is `Some(resolved_url)` or `None` for an unresolved
/// redirect wrapper; keeping `None` slots prevents shifting result #2 into slot #1.
fn select_search_result_candidate(
    candidates: &[(UiElement, String, Option<String>)],
    query: &str,
    rank: Option<usize>,
) -> Result<(UiElement, String, String), String> {
    enum OrganicSlot {
        Resolved(UiElement, String, String, url::Url),
        UnresolvedRedirect,
    }
    let mut organic: Vec<OrganicSlot> = Vec::new();
    for (item, raw_href, maybe_dest) in candidates {
        if is_sponsored_or_ad_label(&item.name) {
            continue;
        }
        let Some(dest_str) = maybe_dest else {
            organic.push(OrganicSlot::UnresolvedRedirect);
            continue;
        };
        let Ok(url) = url::Url::parse(dest_str) else {
            continue;
        };
        if !is_valid_organic_https_url(&url) {
            continue;
        }
        if organic.iter().any(|slot| match slot {
            OrganicSlot::Resolved(_, _, old, _) => same_destination(old, dest_str),
            OrganicSlot::UnresolvedRedirect => false,
        }) {
            continue;
        }
        organic.push(OrganicSlot::Resolved(
            item.clone(),
            raw_href.clone(),
            dest_str.clone(),
            url,
        ));
    }

    if let Some(n) = rank {
        if !(1..=10).contains(&n) {
            return Err("Search result rank must be between 1 and 10.".into());
        }
        let slot = organic.get(n - 1);
        return match slot {
            Some(OrganicSlot::Resolved(item, raw, dest, _)) => {
                Ok((item.clone(), raw.clone(), dest.clone()))
            }
            Some(OrganicSlot::UnresolvedRedirect) => Err(format!(
                "Search result #{n} is wrapped in an unverified redirect; click it manually or specify the exact URL."
            )),
            None => Err(format!(
                "Only {} organic search result(s) visible; cannot open result #{n}.",
                organic.len()
            )),
        };
    }

    let resolved: Vec<(&UiElement, &String, &String, &url::Url)> = organic
        .iter()
        .filter_map(|slot| match slot {
            OrganicSlot::Resolved(item, raw, dest, url) => Some((item, raw, dest, url)),
            OrganicSlot::UnresolvedRedirect => None,
        })
        .collect();

    if query.trim().is_empty() {
        return match resolved.as_slice() {
            [(item, raw, dest, _)] => Ok(((*item).clone(), (*raw).clone(), (*dest).clone())),
            [] => Err("No visible organic search results found.".into()),
            _ => Err(
                "Specify which search result to open (for example, \"first link\" or the site name)."
                    .into(),
            ),
        };
    }

    let mut scored: Vec<(usize, usize, &(&UiElement, &String, &String, &url::Url))> = resolved
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            let s = query_match_score(&entry.0.name, entry.3, query);
            (s > 0).then_some((s, idx, entry))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let Some(&(top_score, _, top)) = scored.first() else {
        return Err(format!(
            "No visible search result matched \"{query}\". Specify the exact link or say \"first link\"."
        ));
    };
    if let Some(&(second_score, _, second)) = scored.get(1) {
        let same_host = top.3.domain() == second.3.domain();
        if top_score == second_score && !same_host {
            return Err(
                "Multiple matching search results. Specify the exact site or say \"first link\"."
                    .into(),
            );
        }
    }
    Ok((top.0.clone(), top.1.clone(), top.2.clone()))
}

pub fn open_search_result(
    expected: Option<&WindowIdentity>,
    query: &str,
    rank: Option<usize>,
    speed: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<Option<(String, WindowIdentity, Instant)>, String> {
    if guard.stopped() {
        return Err("Cancelled".into());
    }
    if let Some(n) = rank {
        if !(1..=10).contains(&n) {
            return Err("Search result rank must be between 1 and 10.".into());
        }
    }
    let win = ensure_browser_window(expected, guard)?;
    // Allow Mini-bar collapse to finish settling WindowLevel::AlwaysOnTop before UIA checks.
    sleep_checked(Duration::from_millis(120), guard)?;
    if native::verify_window_foreground(&win).is_err() {
        let _ = native::activate_window(&win)?;
    }
    overlay.set_cursor_style(AiCursorStyle::Search);
    let start = Instant::now();
    let (candidates, page) = loop {
        native::verify_window_foreground(&win)?;
        if guard.stopped() {
            return Err("Cancelled".into());
        }
        match a11y::search_result_candidates(win.hwnd, query, rank) {
            Ok(found) => break found,
            Err(_) if start.elapsed() >= Duration::from_millis(1800) => {
                // A lookup miss can be retried only on the same live results page, before input.
                native::verify_window_foreground(&win)?;
                a11y::browser_page(win.hwnd, a11y::PageCheck::Query(query.to_owned()))?;
                return Ok(None);
            }
            Err(_) => sleep_checked(Duration::from_millis(180), guard)?,
        }
    };

    // Resolve direct URLs immediately (zero network I/O) and up to 3 redirect wrappers in parallel,
    // always prioritizing the requested ordinal slot when `rank = Some(n)` and preserving exact slots.
    let mut resolved_map: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    let mut saw_unverified_redirect = false;
    let mut redirect_indices = Vec::new();
    if let Some(n) = rank {
        let target_idx = if candidates.len() >= n {
            Some(n - 1)
        } else {
            None
        };
        if let Some(ti) = target_idx {
            if !candidates[ti].2 {
                redirect_indices.push(ti);
            }
        }
    }
    for (i, (_, raw_url, is_direct)) in candidates.iter().enumerate() {
        if *is_direct {
            resolved_map.insert(i, raw_url.clone());
        } else if redirect_indices.len() < 3 && !redirect_indices.contains(&i) {
            redirect_indices.push(i);
        }
    }
    if !redirect_indices.is_empty() && (rank.is_some() || resolved_map.is_empty()) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut waiting = 0usize;
        let resolve_start = Instant::now();
        for i in redirect_indices {
            if guard.stopped() {
                return Err("Cancelled".into());
            }
            saw_unverified_redirect = true;
            let (sender, url) = (tx.clone(), candidates[i].1.clone());
            std::thread::Builder::new()
                .name("quickshot-link".into())
                .spawn(move || {
                    let _ = sender.send((i, crate::brain::provider::resolve_redirect_location(&url)));
                })
                .map_err(|e| e.to_string())?;
            waiting += 1;
        }
        drop(tx);
        while waiting > 0 {
            if guard.stopped() {
                return Err("Cancelled".into());
            }
            if resolve_start.elapsed() >= Duration::from_millis(1500) {
                break;
            }
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok((i, location)) => {
                    waiting -= 1;
                    if let Some(loc) = location {
                        if let Ok(checked) = native::checked_url(&loc) {
                            resolved_map.insert(i, checked);
                        }
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err("Link verification stopped".into()),
            }
        }
    }

    let ordered_resolved: Vec<(UiElement, String, Option<String>)> = candidates
        .iter()
        .enumerate()
        .map(|(i, (item, raw_href, _))| (item.clone(), raw_href.clone(), resolved_map.get(&i).cloned()))
        .collect();

    let (link, raw_href, destination) =
        match select_search_result_candidate(&ordered_resolved, query, rank) {
            Ok(chosen) => chosen,
            Err(e) => {
                if saw_unverified_redirect
                    && rank.is_none()
                    && ordered_resolved.iter().all(|(_, _, d)| d.is_none())
                {
                    return Err("Google wrapped this result in an unverified redirect; click it manually or specify the exact URL.".into());
                }
                return Err(e);
            }
        };

    let (sw, sh) = screen_dims();
    let ((x, y, w, h), point) = element_box_and_center(&link, sw, sh);
    overlay.add_target_box(x, y, w, h, None, Some("cyan"), Duration::from_millis(1200));
    glide_search_to(point, speed, overlay, guard, sw, sh).map_err(|e| e.message)?;
    native::verify_window_foreground(&win)?;
    let (fresh_candidates, document) = a11y::search_result_candidates(win.hwnd, query, rank)?;
    if document != page {
        return Err("Search page or result changed before the click".into());
    }
    if rank.is_some() && (fresh_candidates.len()!=ordered_resolved.len() ||
        fresh_candidates.iter().zip(&ordered_resolved).any(|((a,x,_),(b,y,_))|x!=y||a.name!=b.name)){
        return Err("Search result order changed. Inspect the page again.".into())
    }
    let (ccx, ccy) = (link.center().0, link.center().1);
    let current = fresh_candidates
        .into_iter()
        .find(|(item, raw, _)| {
            raw == &raw_href
                && item.name == link.name
                && (item.center().0 - ccx).abs() <= 4.5
                && (item.center().1 - ccy).abs() <= 4.5
        })
        .map(|(item, _, _)| item)
        .ok_or("Search page or result changed before the click")?;
    let (_, click_point) = element_box_and_center(&current, sw, sh);
    checked_click(&win, &current, click_point, overlay, guard)?;
    let accepted = Instant::now();
    wait_for_page(&win, guard, || a11y::PageCheck::Destination(destination.clone()))?;
    Ok(Some((format!("Verified {destination} in {}", win.process), win, accepted)))
}

#[test]
fn tracking_links_preserve_meaningful_differences() {
    let a = "https://www.flipkart.com/";
    assert!(same_destination(a,"https://www.flipkart.com/?srsltid=test"));
    assert!(same_destination(
        a,
        "https://www.flipkart.com/?affid=test&utm_source=x"
    ));
    assert!(!same_destination(a, "https://www.flipkart.com/?q=phone"));
    assert!(!same_destination(a, "https://www.flipkart.com.example.com/"));
}

#[test]
fn close_app_matching_and_wm_close_fallback_rules() {
    let paint = WindowIdentity {
        window_id: WindowIdentity::encode_id(1, 100, 10),
        hwnd: 1,
        pid: 100,
        create_time: 10,
        process: "mspaint.exe".into(),
        title: "Untitled - Paint".into(),
        is_foreground: true,
    };
    let photos = WindowIdentity {
        window_id: WindowIdentity::encode_id(2, 101, 11),
        hwnd: 2,
        pid: 101,
        create_time: 11,
        process: "ApplicationFrameHost.exe".into(),
        title: "IMG_001.jpg - Photos".into(),
        is_foreground: true,
    };
    let restore = WindowIdentity {
        window_id: WindowIdentity::encode_id(3, 102, 12),
        hwnd: 3,
        pid: 102,
        create_time: 12,
        process: "chrome.exe".into(),
        title: "Restore pages?".into(),
        is_foreground: true,
    };
    for q in ["paint", "Paint!", "mspaint.", "ms paint", "Microsoft Paint?"] {
        assert!(matches_close_app(&paint, q), "{q}");
    }
    assert!(matches_close_app(&photos, "Photos"));
    assert!(matches_close_app(&photos, "Microsoft Photos!"));
    assert!(!matches_close_app(&restore, "chrome"));

    assert!(should_fallback_to_wm_close("Control changed or covered. Inspect again."));
    assert!(!should_fallback_to_wm_close("Foreground window changed"));
    assert!(!should_fallback_to_wm_close("Cancelled"));
}

#[test]
fn search_result_selector_supports_ordinal_and_deep_links_and_blocks_ads() {
    let mk = |id: usize, name: &str, url: &str, y: f32| -> (UiElement, String, Option<String>) {
        (
            UiElement {
                id,
                role: "Hyperlink".into(),
                name: name.into(),
                x: 100.0,
                y,
                w: 300.0,
                h: 24.0,
            },
            url.into(),
            Some(url.into()),
        )
    };
    let mk_unresolved = |id: usize, name: &str, raw: &str, y: f32| -> (UiElement, String, Option<String>) {
        (
            UiElement {
                id,
                role: "Hyperlink".into(),
                name: name.into(),
                x: 100.0,
                y,
                w: 300.0,
                h: 24.0,
            },
            raw.into(),
            None,
        )
    };
    let candidates = vec![
        mk(1, "Sponsored · Cheap Flights to Australia", "https://ads.example.com/au", 180.0),
        mk(2, "Google Images", "https://www.google.com/imghp", 120.0),
        mk(3, "Insecure HTTP Result", "http://en.wikipedia.org/wiki/Australia", 210.0),
        mk(4, "Australia - Wikipedia", "https://en.wikipedia.org/wiki/Australia", 260.0),
        mk(5, "Tourism Australia", "https://www.australia.com/en", 340.0),
    ];

    // Ordinal "first link" skips sponsored/Google-chrome/non-HTTPS and picks 1st organic result.
    let first = select_search_result_candidate(&candidates, "", Some(1)).unwrap();
    assert_eq!(first.2, "https://en.wikipedia.org/wiki/Australia");

    // Ordinal "second link" picks 2nd organic result.
    let second = select_search_result_candidate(&candidates, "", Some(2)).unwrap();
    assert_eq!(second.2, "https://www.australia.com/en");

    for n in [2,10] {
        assert!(select_search_result_candidate(&candidates[4..], "", Some(n)).is_err());
    }

    // Unresolved redirect in slot #1 must NOT shift result #2 into slot #1.
    let with_unresolved = vec![
        mk_unresolved(20, "Australia - Wikipedia", "https://www.google.com/url?q=...", 260.0),
        mk(21, "Tourism Australia", "https://www.australia.com/en", 340.0),
    ];
    let err = select_search_result_candidate(&with_unresolved, "", Some(1)).unwrap_err();
    assert!(err.contains("unverified redirect") && err.contains("#1"), "{err}");
    let slot2 = select_search_result_candidate(&with_unresolved, "", Some(2)).unwrap();
    assert_eq!(slot2.2, "https://www.australia.com/en");

    // Multi-word deep-link query "Wikipedia Australia" resolves en.wikipedia.org/wiki/Australia.
    let wiki = select_search_result_candidate(&candidates, "Wikipedia Australia", None).unwrap();
    assert_eq!(wiki.2, "https://en.wikipedia.org/wiki/Australia");

    // Out-of-range rank rejected.
    assert!(select_search_result_candidate(&candidates, "", Some(0)).is_err());
    assert!(select_search_result_candidate(&candidates, "", Some(11)).is_err());

    // Equal-score different hosts rejected as ambiguous.
    let ambig = vec![
        mk(10, "Australia Guide", "https://sitea.example.org/australia", 200.0),
        mk(11, "Australia Guide", "https://siteb.example.net/australia", 260.0),
    ];
    assert!(select_search_result_candidate(&ambig, "Australia", None).is_err());
}

#[test]
fn new_tab_detection_and_host_match() {
    let parse = |s: &str| url::Url::parse(s).unwrap();
    assert!(is_new_tab_url(&parse("about:blank"), ""));
    assert!(is_new_tab_url(&parse("edge://newtab/"), "New tab - Microsoft Edge"));
    assert!(is_new_tab_url(&parse("chrome://newtab/"), "New Tab - Google Chrome"));
    assert!(is_new_tab_url(&parse("https://ntp.msn.com/edge/ntp"), "Microsoft Edge"));
    assert!(is_new_tab_url(&parse("https://assets.msn.com/service/news"), "Other"));
    assert!(is_new_tab_url(&parse("https://www.msn.com/spartan/ntp"), "Other"));
    assert!(is_new_tab_url(&parse("https://www.google.com/webhp"), "New Tab - Google Chrome"));
    assert!(is_new_tab_url(&parse("https://www.bing.com/"), "New tab - Microsoft Edge"));
    assert!(!is_new_tab_url(&parse("https://www.google.com/search?q=rust"), "New Tab"));
    assert!(!is_new_tab_url(&parse("https://www.reddit.com/"), "New Tab"));
    assert!(!is_new_tab_url(&parse("https://www.bing.com/"), "Bing - Search"));

    assert_eq!(
        urls_match_host(&parse("https://www.reddit.com/r/rust"), &parse("https://reddit.com/")),
        Some("reddit.com".to_owned())
    );
    assert_eq!(
        urls_match_host(&parse("https://intel.com/gaming"), &parse("https://www.intel.com/content")),
        Some("intel.com".to_owned())
    );
    assert_eq!(
        urls_match_host(&parse("https://example.com/"), &parse("https://other.com/")),
        None
    );
}
