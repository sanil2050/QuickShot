//! Launches browsers and supported apps without registered App Paths
//! by clicking the Windows taskbar Search bar, typing the sanitized app name, and clicking
//! the matching installed App result with the animated AI cursor.
use crate::a11y::{self, FocusedEditable};
use crate::executor::{glide_search_to, send_text_events, unicode_pair, InputGuard};
use crate::native::{self, is_builtin_app, known_app_process_hint, window_identity};
use crate::overlay::{AiCursorStyle, OverlayHandle};
use crate::protocol::{norm_to_screen, SpeedMode, UiElement, WindowIdentity};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::UI::Input::KeyboardAndMouse::{MOUSEEVENTF_LEFTDOWN};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
};

fn screen_dims() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

/// Validates a caller-supplied application name for taskbar search launch.
/// Allows plain app names only (never paths, URLs, flags, scripts, or shell commands).
pub fn validate_app_search_query(raw: &str) -> Result<String, String> {
    if native::explorer_alias(raw){return Ok("explorer".into());}
    let trimmed = raw
        .trim()
        .trim_matches(['"', '\''])
        .trim()
        .trim_end_matches(['.', '!', '?', ',', ';', ':'])
        .trim();
    if trimmed.is_empty() {
        return Err("Provide an application name to open".into());
    }
    let len = trimmed.chars().count();
    if crate::app_catalog::blocked_name(trimmed) {
        return Err("Command interpreters cannot be launched automatically".into());
    }
    if len <= 150
        && (len > 48 || !trimmed.is_ascii() || trimmed.contains(['(', ')', ':', ',', '_', '#', '[', ']']))
        && !trimmed.chars().any(char::is_control)
        && !trimmed.contains(['\\', '/'])
        && crate::app_catalog::lookup(trimmed)
            .is_ok_and(|v| v.is_some_and(|t| t.display_name().eq_ignore_ascii_case(trimmed)))
    {
        return Ok(trimmed.to_owned());
    }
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

fn click_at_with_ripple(
    px: (i32, i32),
    overlay: &OverlayHandle,
    expected: isize,
    guard: &InputGuard,
) -> Result<(), String> {
    let held = crate::executor::checked_down(expected, px, guard, MOUSEEVENTF_LEFTDOWN)?;
    thread::sleep(Duration::from_millis(25));
    held.finish()?;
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

fn find_search_popup_window() -> Option<WindowIdentity> {
    native::foreground_identity().filter(is_start_or_search_flyout)
}

pub(crate) fn is_search_popup(win: &WindowIdentity) -> bool {
    is_start_or_search_flyout(win)
}

/// Never use the title alone. Many apps have their own Search window.
pub(crate) fn is_start_or_search_flyout(win: &WindowIdentity) -> bool {
    if !matches!(win.process.as_str(), "searchhost.exe" | "searchapp.exe" | "startmenuexperiencehost.exe") {
        return false;
    }
    let Some(root) = std::env::var_os("SystemRoot") else { return false };
    let trusted = std::path::PathBuf::from(root).join("SystemApps");
    native::window_executable(win).is_some_and(|path| {
        path.to_string_lossy().to_ascii_lowercase().starts_with(
            &format!("{}\\", trusted.to_string_lossy().to_ascii_lowercase()))
    })
}

// XAML flyouts often retain WS_VISIBLE after Windows cloaks the surface.
fn on_screen(win: &WindowIdentity) -> bool {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmGetWindowAttribute(hwnd: *mut std::ffi::c_void, attr: u32, out: *mut std::ffi::c_void, size: u32) -> i32;
    }
    let mut cloaked = 0u32;
    native::verify_window_alive(win).is_ok() && unsafe {
        DwmGetWindowAttribute(win.hwnd as _, 14, (&mut cloaked as *mut u32).cast(), 4) != 0 || cloaked == 0
    }
}

fn flyout_intercepts_input(win: &WindowIdentity) -> bool {
    use windows::Win32::{Foundation::{HWND,POINT,RECT}, UI::WindowsAndMessaging::{
        GetWindowRect, GetAncestor, WindowFromPoint, GA_ROOT,
    }};
    if !on_screen(win) { return false; }
    let hwnd = HWND(win.hwnd as _);
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd,&mut rect) }.is_err() { return true; }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    [(2,2),(1,1),(1,3),(3,1),(3,3)].iter().any(|(sx,sy)| {
        let p = POINT { x:rect.left + sx*width/4, y:rect.top + sy*height/4 };
        unsafe { GetAncestor(WindowFromPoint(p),GA_ROOT)==hwnd }
    })
}

pub(crate) fn dismiss_search(win: &WindowIdentity, guard: &InputGuard) -> Result<Instant,String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState,VK_ESCAPE,VK_CONTROL,VK_SHIFT,VK_MENU,VK_LWIN,VK_RWIN,
    };
    if !is_start_or_search_flyout(win) { return Err("Windows Search is not in front. No key sent.".into()); }
    if [VK_ESCAPE,VK_CONTROL,VK_SHIFT,VK_MENU,VK_LWIN,VK_RWIN].iter()
        .any(|key|unsafe{GetAsyncKeyState(key.0 as i32)}<0) {
        return Err("Release held keys before closing Windows Search.".into());
    }
    native::verify_window_foreground(win)?;
    if guard.stopped() || !crate::executor::send_vk(VK_ESCAPE,false) {return Err("Search dismissal stopped".into());}
    let at = Instant::now();
    if !crate::executor::send_vk(VK_ESCAPE,true) {
        let _ = crate::executor::send_vk(VK_ESCAPE,true);
        return Err("Escape release was not confirmed".into());
    }
    while at.elapsed()<Duration::from_millis(900) {
        sleep_checked(Duration::from_millis(25),guard)?;
        if unsafe {GetForegroundWindow()}.0 as isize != win.hwnd && !flyout_intercepts_input(win)
            && find_search_popup_window().is_none() {
            return Ok(at);
        }
    }
    Err("Windows Search dismissal could not be confirmed. No further input sent.".into())
}

fn choose_launch_target(
    before: &[String],
    matches: Vec<WindowIdentity>,
) -> Option<WindowIdentity> {
    let mut fresh = matches.iter().filter(|w| !before.contains(&w.window_id));
    if let Some(first) = fresh.next() {
        return fresh.next().is_none().then(|| first.clone());
    }
    // A single-instance app can reuse an existing window.
    (matches.len() == 1).then(|| matches[0].clone())
}

/// Exists only while a launch is in progress, never a global Search watcher.
/// Snapshot before dispatch so another open document cannot win a race with a new one.
pub(crate) struct LaunchCover {
    flyout: WindowIdentity,
    before: Vec<String>,
    next: Instant,
    reuse_after: Instant,
}

impl LaunchCover {
    pub(crate) fn capture() -> Option<Self> {
        let flyout = find_search_popup_window()?;
        let before = native::list_windows().ok()?.into_iter().map(|w| w.window_id).collect();
        Some(Self { flyout, before, reuse_after: Instant::now() + Duration::from_millis(850), next: Instant::now() + Duration::from_millis(160) })
    }

    // A foreground switch can precede the flyout's close animation. If the
    // original flyout is actually intercepting input after settling, dismiss
    // that exact instance and return to the just-verified application.
    pub(crate) fn finish(cover: &Option<Self>, target: &WindowIdentity, guard: &InputGuard)
        -> Result<(),String> {
        if guard.stopped() { return Err("Launch cancelled".into()); }
        if let Some(state) = cover {
            let flyout = &state.flyout;
            if flyout_intercepts_input(flyout) {
                sleep_checked(Duration::from_millis(160), guard)?;
                if native::verify_window_foreground(flyout).is_ok() {
                    reveal_target(target, flyout, guard)?;
                } else if flyout_intercepts_input(flyout) {
                    native::verify_window_foreground(target)?;
                    if !is_start_or_search_flyout(flyout) { return Err("Search host changed".into()); }
                    native::activate_guarded(flyout, guard)?;
                    reveal_target(target, flyout, guard)?;
                }
            }
        }
        native::verify_window_foreground(target)
    }

    pub(crate) fn recover(
        cover: &mut Option<Self>,
        guard: &InputGuard,
        matches: impl Fn(&WindowIdentity) -> bool,
    ) -> Result<Option<WindowIdentity>, String> {
        let Some(state) = cover.as_mut() else { return Ok(None) };
        if guard.stopped() { return Err("Launch cancelled".into()); }
        if Instant::now() < state.next { return Ok(None); }
        state.next = Instant::now() + Duration::from_millis(170);
        if native::verify_window_foreground(&state.flyout).is_err() { return Ok(None); }
        let candidates = native::list_windows()?.into_iter()
            .filter(|w| !is_search_shell_process(&w.process) && matches(w) && on_screen(w))
            .collect();
        let Some(target) = choose_launch_target(&state.before, candidates) else { return Ok(None); };
        // Give a new document a short chance to appear in an already-running app.
        if state.before.contains(&target.window_id) && Instant::now() < state.reuse_after {
            return Ok(None);
        }
        let flyout = state.flyout.clone();
        *cover = None;
        let win = reveal_target(&target, &flyout, guard)?;
        Ok(Some(win))
    }
}

fn reveal_target(target: &WindowIdentity, flyout: &WindowIdentity, guard: &InputGuard)
    -> Result<WindowIdentity, String>
{
    if guard.stopped() { return Err("Launch cancelled".into()); }
    native::verify_window_alive(target)?;
    if native::verify_window_foreground(flyout).is_ok() {
        if let Err(e) = dismiss_search(flyout, guard) {
            // Windows may have completed the switch between the two foreground checks.
            if guard.stopped() || native::verify_window_foreground(target).is_err() || on_screen(flyout) {
                return Err(e);
            }
        }
    } else if native::verify_window_foreground(target).is_err() {
        return Err("Focus changed while Windows Search was closing. No further input sent.".into());
    }
    let win = native::activate_guarded(target, guard)?;
    native::verify_window_foreground(&win)?;
    Ok(win)
}

pub(crate) fn activate_found(target: &WindowIdentity, guard: &InputGuard) -> Result<WindowIdentity,String> {
    if let Some(flyout) = find_search_popup_window() {
        if flyout.window_id != target.window_id {
            return reveal_target(target, &flyout, guard);
        }
    }
    native::activate_guarded(target, guard)
}

const COLD_START_WAIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
enum AppAlias {
    Builtin(&'static str),
    Canonical(&'static str),
    Passthrough,
}

fn normalize_alias_key(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(['"', '\''])
        .trim()
        .trim_end_matches(['.', '!', '?', ',', ';', ':'])
        .trim();
    trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn resolve_app_alias(raw: &str) -> AppAlias {
    let clean = normalize_alias_key(raw);
    match clean.as_str() {
        "chrome" | "google chrome" | "chrome browser" | "google chrome browser" => {
            AppAlias::Canonical("Google Chrome")
        }
        "edge"
        | "ms edge"
        | "msedge"
        | "microsoft edge"
        | "edge browser"
        | "microsoft edge browser" => AppAlias::Canonical("Microsoft Edge"),
        "firefox" | "mozilla firefox" | "firefox browser" => AppAlias::Canonical("Firefox"),
        "brave" | "brave browser" => AppAlias::Canonical("Brave"),
        "paint" | "ms paint" | "mspaint" | "microsoft paint" | "paint app" => {
            AppAlias::Builtin("paint")
        }
        "notepad" | "windows notepad" | "notepad app" => AppAlias::Builtin("notepad"),
        "calc" | "calculator" | "windows calculator" | "calculator app" => {
            AppAlias::Builtin("calculator")
        }
        "vs code" | "vscode" | "code" | "visual studio code" => {
            AppAlias::Canonical("Visual Studio Code")
        }
        "excel" | "ms excel" | "microsoft excel" => AppAlias::Canonical("Excel"),
        "word" | "ms word" | "microsoft word" => AppAlias::Canonical("Word"),
        "powerpoint" | "ms powerpoint" | "microsoft powerpoint" | "ppt" => {
            AppAlias::Canonical("PowerPoint")
        }
        "outlook" | "ms outlook" | "microsoft outlook" => AppAlias::Canonical("Outlook"),
        "onenote" | "one note" | "microsoft onenote" => AppAlias::Canonical("OneNote"),
        "teams" | "ms teams" | "microsoft teams" => AppAlias::Canonical("Microsoft Teams"),
        "obs" | "obs studio" => AppAlias::Canonical("OBS Studio"),
        _ if is_builtin_app(&clean) => match clean.as_str() {
            "explorer" => AppAlias::Builtin("explorer"),
            "notepad" => AppAlias::Builtin("notepad"),
            "calculator" => AppAlias::Builtin("calculator"),
            "paint" => AppAlias::Builtin("paint"),
            _ => AppAlias::Passthrough,
        },
        _ => AppAlias::Passthrough,
    }
}

fn normalize_win_path_components(path: &std::path::Path) -> Vec<String> {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped
        .split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

/// True only for an app-specific local installation directory (never a drive root
/// or shared OS/user folder such as `C:\Windows\System32`, `C:\Program Files`, or `Desktop`).
fn is_dedicated_install_dir(dir: &std::path::Path) -> bool {
    let parts = normalize_win_path_components(dir);
    // parts[0] is the drive letter (e.g. "c:"); remaining elements are folder names.
    if parts.len() < 3 || !parts[0].ends_with(':') {
        return false;
    }
    let segs = &parts[1..];
    if segs.len() == 1 {
        return false;
    }
    if segs.len() == 2 && matches!(segs[0].as_str(), "windows" | "users") {
        return false;
    }
    if segs.len() == 3
        && segs[0] == "users"
        && matches!(
            segs[2].as_str(),
            "desktop" | "downloads" | "documents" | "appdata"
        )
    {
        return false;
    }
    if segs.len() == 4
        && segs[0] == "users"
        && segs[2] == "appdata"
        && matches!(segs[3].as_str(), "local" | "roaming" | "locallow")
    {
        return false;
    }
    true
}

fn exe_in_install_dir(win_exe: &std::path::Path, install_dir: &std::path::Path) -> bool {
    if !is_dedicated_install_dir(install_dir) {
        return false;
    }
    let exe_parts = normalize_win_path_components(win_exe);
    let dir_parts = normalize_win_path_components(install_dir);
    exe_parts.len() > dir_parts.len() && exe_parts[..dir_parts.len()] == dir_parts[..]
}

fn is_descendant_pid(pid: u32, ancestor_pid: u32) -> bool {
    if pid == 0 || ancestor_pid == 0 {
        return false;
    }
    if pid == ancestor_pid {
        return true;
    }
    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut std::ffi::c_void;
        fn Process32FirstW(snap: *mut std::ffi::c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snap: *mut std::ffi::c_void, entry: *mut ProcessEntry32W) -> i32;
    }
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == (-1isize as *mut std::ffi::c_void) {
        return false;
    }
    let mut parents = std::collections::HashMap::<u32, u32>::new();
    let mut entry = ProcessEntry32W {
        dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0u16; 260],
    };
    unsafe {
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                parents.insert(entry.th32_process_id, entry.th32_parent_process_id);
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(snap));
    }
    let mut cur = pid;
    for _ in 0..8 {
        let Some(&parent) = parents.get(&cur) else {
            return false;
        };
        if parent == ancestor_pid {
            return true;
        }
        if parent == 0 || parent == cur {
            return false;
        }
        cur = parent;
    }
    false
}

/// Pure matcher deciding whether a visible window belongs to a launched executable
/// (including launcher-wrapper binaries such as `blender-launcher.exe` -> `blender.exe`).
fn matches_launched_exe_candidate(
    win_process: &str,
    win_title: &str,
    win_exe: Option<&std::path::Path>,
    launched_process: &str,
    install_dir: Option<&std::path::Path>,
    expected_procs: Option<&[&str]>,
    is_descendant: bool,
) -> bool {
    if is_search_shell_process(win_process) || crate::app_catalog::blocked_name(win_process) {
        return false;
    }
    if win_process.eq_ignore_ascii_case(launched_process) {
        return true;
    }
    if expected_procs
        .is_some_and(|list| list.iter().any(|p| win_process.eq_ignore_ascii_case(p)))
    {
        return true;
    }
    if win_title.trim().is_empty() {
        return false;
    }
    if let (Some(exe), Some(dir)) = (win_exe, install_dir) {
        if exe_in_install_dir(exe, dir) {
            return true;
        }
    }
    is_descendant
}

/// Enforces browser-profile safety (Chrome must not be on the profile picker, and
/// must expose its address/search bar before being declared ready).
fn verify_browser_ready(id: &WindowIdentity, guard: &InputGuard) -> Result<bool, String> {
    if !id.process.eq_ignore_ascii_case("chrome.exe") {
        return Ok(true);
    }
    let layout = a11y::scan_window_chrome(id.hwnd);
    if layout.as_ref().is_ok_and(|l| l.profile_picker) {
        return Err(crate::browser_nav::PROFILE_REQUIRED.into());
    }
    if !layout.is_ok_and(|l| l.address_or_search_box.is_some()) {
        sleep_checked(Duration::from_millis(130), guard)?;
        return Ok(false);
    }
    native::verify_window_foreground(id)?;
    Ok(true)
}

fn find_matching_open_app(query: &str) -> Option<WindowIdentity> {
    let hints=known_app_process_hint(query)?;
    let mut matches=native::list_windows().ok()?.into_iter()
        .filter(|w|hints.iter().any(|p|w.process.eq_ignore_ascii_case(p)));
    let first=matches.next()?;
    if matches.next().is_some(){None}else{Some(first)}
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
    native::verify_window_foreground(search_win)?;
    a11y::verify_editable_still_focused(focus_tok)?;
    // Select any leftover query in Windows Search before typing fresh text.
    if guard.stopped() {
        return Err("Interrupted by takeover".into());
    }
    if !crate::executor::send_vk(windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL, false) {
        return Err("Could not start Windows Search selection".into());
    }
    thread::sleep(Duration::from_millis(12));
    let down = !guard.stopped() && native::verify_window_foreground(search_win).is_ok() && crate::executor::send_vk(
        windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(b'A' as u16),
        false,
    );
    thread::sleep(Duration::from_millis(12));
    let up = crate::executor::send_vk(
        windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(b'A' as u16),
        true,
    );
    thread::sleep(Duration::from_millis(12));
    let released = crate::executor::send_vk(windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL, true);
    if !down || !up || !released { return Err("Windows Search selection failed".into()); }
    sleep_checked(Duration::from_millis(18), guard)?;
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

/// Resolves a registered Windows App Paths executable strictly for an allowlisted
/// process image name in `expected_images`. Never accepts caller paths or arguments.
fn resolve_registered_app_exe(expected_images: &[&str]) -> Option<std::path::PathBuf> {
    // RegGetValue expands REG_EXPAND_SZ unless RRF_NOEXPAND is supplied.
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            root: isize,
            path: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut u16,
            bytes: *mut u32,
        ) -> i32;
    }
    for img in expected_images {
        if !img.ends_with(".exe") || img.contains(['\\','/',':','\0']){continue;}
        let key:Vec<u16>=format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{img}").encode_utf16().chain([0]).collect();
        for root in [0x80000001u32 as i32 as isize,0x80000002u32 as i32 as isize] {
            let mut value=vec![0u16;32768];
            let mut bytes=(value.len()*2) as u32;
            if unsafe{RegGetValueW(root,key.as_ptr(),std::ptr::null(),6,std::ptr::null_mut(),value.as_mut_ptr(),&mut bytes)}!=0{continue;}
            let path=String::from_utf16_lossy(&value[..value.iter().position(|&v|v==0).unwrap_or(value.len())]);
            if let Some((p,n))=crate::app_catalog::is_safe_local_exe(std::path::Path::new(path.trim().trim_matches('"'))){
                if n.eq_ignore_ascii_case(img){return Some(p)}
            }
        }
    }
    None
}

fn package_matches(pid: u32, wanted: &str) -> bool {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    #[link(name = "kernel32")]
    extern "system" {
        fn GetApplicationUserModelId(handle: *mut std::ffi::c_void, len: *mut u32, buf: *mut u16)
            -> i32;
    }
    unsafe {
        let Ok(process)=OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,false,pid) else{return false};
        let mut buf=[0u16;512];let mut len=buf.len() as u32;
        let rc=GetApplicationUserModelId(process.0,&mut len,buf.as_mut_ptr());
        let _=CloseHandle(process);
        rc==0 && len>1 && len<=512 && String::from_utf16_lossy(&buf[..len as usize-1]).eq_ignore_ascii_case(wanted)
    }
}

fn launch_verified_exe(
    display_name: &str,
    exe_path: &std::path::Path,
    process_name: &str,
    expected_procs: Option<&[&str]>,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    if guard.stopped() {
        return Err("Action cancelled".into());
    }
    let install_dir = exe_path
        .parent()
        .map(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf()));
    let matches_window = |w: &WindowIdentity, spawned_pid: Option<u32>| -> bool {
        let win_exe = native::window_executable(w)
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
        let descendant = spawned_pid.is_some_and(|sp| is_descendant_pid(w.pid, sp));
        matches_launched_exe_candidate(
            &w.process,
            &w.title,
            win_exe.as_deref(),
            process_name,
            install_dir.as_deref(),
            expected_procs,
            descendant,
        )
    };
    let unique_window = |spawned_pid: Option<u32>| -> Result<Option<WindowIdentity>, String> {
        let mut matches = native::list_windows()?
            .into_iter()
            .filter(|w| matches_window(w, spawned_pid));
        let first = matches.next();
        if matches.next().is_some() {
            return Err(format!(
                "Multiple {display_name} windows are open. Specify the window_id."
            ));
        }
        Ok(first)
    };

    if let Some(existing) = unique_window(None)? {
        let win = activate_found(&existing, guard)?;
        if win.process.eq_ignore_ascii_case("chrome.exe")
            && a11y::scan_window_chrome(win.hwnd).is_ok_and(|l| l.profile_picker)
        {
            return Err(crate::browser_nav::PROFILE_REQUIRED.into());
        }
        crate::brain::resolved_launch(&win.process);
        return Ok((
            format!("{display_name} is in the foreground ({})", win.window_id),
            win,
            Instant::now(),
        ));
    }

    if guard.stopped() {
        return Err("Action cancelled".into());
    }
    let mut cmd = std::process::Command::new(exe_path);
    if let Some(parent) = exe_path.parent() {
        cmd.current_dir(parent);
    }
    let cover = LaunchCover::capture();
    if guard.stopped() { return Err("Action cancelled".into()); }
    let child = cmd
        .spawn()
        .map_err(|e| format!("Could not launch {display_name}: {e}"))?;
    let spawned_pid = child.id();
    let t4 = Instant::now();
    overlay.set_cursor_style(AiCursorStyle::Loading);

    let mut next_scan = Duration::from_millis(550);
    while t4.elapsed() < COLD_START_WAIT {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        if let Some(fg) = native::foreground_identity() {
            if matches_window(&fg, Some(spawned_pid)) {
                if !verify_browser_ready(&fg, guard)? {
                    continue;
                }
                LaunchCover::finish(&cover, &fg, guard)?;
                crate::brain::resolved_launch(&fg.process);
                return Ok((format!("Opened {display_name} ({})", fg.window_id), fg, t4));
            }
        }
        if t4.elapsed() >= next_scan {
            if let Some(found) = unique_window(Some(spawned_pid))? {
                let win = activate_found(&found, guard)?;
                if !verify_browser_ready(&win, guard)? {
                    next_scan = t4.elapsed() + Duration::from_millis(450);
                    continue;
                }
                crate::brain::resolved_launch(&win.process);
                return Ok((format!("Opened {display_name} ({})", win.window_id), win, t4));
            }
            next_scan = t4.elapsed() + Duration::from_millis(500);
        }
        sleep_checked(Duration::from_millis(75), guard)?;
    }
    Err(format!(
        "{display_name} is still starting — its window did not appear within {} seconds. Wait a moment or check it, then list_windows.",
        COLD_START_WAIT.as_secs()
    ))
}

fn launch_catalog_app(
    target: crate::app_catalog::AppTarget,
    expected_procs: Option<&[&str]>,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    if guard.stopped() {
        return Err("Action cancelled".into());
    }
    match target {
        crate::app_catalog::AppTarget::Exe {
            display_name,
            exe_path,
            process_name,
        } => launch_verified_exe(
            &display_name,
            &exe_path,
            &process_name,
            expected_procs,
            overlay,
            guard,
        ),
        crate::app_catalog::AppTarget::Packaged { display_name, app_id } => {
            let mut cover = LaunchCover::capture();
            if guard.stopped() { return Err("Action cancelled".into()); }
            let explorer = std::env::var_os("SystemRoot")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
                .join("explorer.exe");
            std::process::Command::new(&explorer)
                .arg(format!(r"shell:AppsFolder\{app_id}"))
                .spawn()
                .map_err(|e| format!("Could not launch {display_name}: {e}"))?;
            let t4 = Instant::now();
            overlay.set_cursor_style(AiCursorStyle::Loading);
            while t4.elapsed() < COLD_START_WAIT {
                if guard.stopped() {
                    return Err("Interrupted by takeover".into());
                }
                let fg = unsafe { GetForegroundWindow() };
                if let Some(id) = LaunchCover::recover(&mut cover, guard, |w| package_matches(w.pid, &app_id) && !crate::app_catalog::blocked_name(&w.process))?.or_else(|| window_identity(fg)) {
                    if package_matches(id.pid, &app_id)
                        && !crate::app_catalog::blocked_name(&id.process)
                        && native::verify_window_foreground(&id).is_ok()
                    {
                        LaunchCover::finish(&cover,&id,guard)?;
                        crate::brain::resolved_launch(&id.process);
                        return Ok((format!("Opened {display_name} ({})", id.window_id), id, t4));
                    }
                }
                sleep_checked(Duration::from_millis(75), guard)?;
            }
            Err(format!(
                "{display_name} is still starting — its window did not appear within {} seconds. Wait a moment or check it, then list_windows.",
                COLD_START_WAIT.as_secs()
            ))
        }
    }
}

/// Launches built-in apps directly; resolves ALL installed apps (including browsers and
/// versioned/wrapper apps) via Start Menu / AppsFolder catalog and registered Windows
/// App Paths BEFORE falling back to strictly verified Windows taskbar Search clicking.
pub fn open_app_animated(
    app: &str,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    if guard.stopped() {
        return Err("Action cancelled".into());
    }
    if native::explorer_alias(app) {
        return native::open_app_guarded("explorer", guard);
    }
    let query = match resolve_app_alias(app) {
        AppAlias::Builtin(builtin) => return native::open_app_guarded(builtin, guard),
        AppAlias::Canonical(canonical) => canonical.to_owned(),
        AppAlias::Passthrough => validate_app_search_query(app)?,
    };

    let expected = known_app_process_hint(&query);

    // 1. If the requested app is already open uniquely, bring it to the foreground.
    if let Some(existing) = find_matching_open_app(&query) {
        let win = activate_found(&existing, guard)?;
        if win.process.eq_ignore_ascii_case("chrome.exe")
            && a11y::scan_window_chrome(win.hwnd).is_ok_and(|l| l.profile_picker)
        {
            return Err(crate::browser_nav::PROFILE_REQUIRED.into());
        }
        crate::brain::resolved_launch(&win.process);
        return Ok((
            format!("{query} is in the foreground ({})", win.window_id),
            win,
            Instant::now(),
        ));
    }

    // 2. Resolve generically via Start Menu / AppsFolder catalog BEFORE Windows Search
    // (for ALL apps including browsers, versioned names, and launcher-wrapper binaries).
    if let Some(target) = crate::app_catalog::lookup(&query)? {
        return launch_catalog_app(target, expected, overlay, guard);
    }

    // 3. Fall back to verified Windows App Paths registration, then Windows Search
    // only for allowlisted apps with known process identity.
    if let Some(expected_procs) = expected {
        if let Some(exe) = resolve_registered_app_exe(expected_procs) {
            if let Some(proc_name) = exe.file_name().and_then(|n| n.to_str()) {
                return launch_verified_exe(
                    &query,
                    &exe,
                    proc_name,
                    Some(expected_procs),
                    overlay,
                    guard,
                );
            }
        }
        return search_app(&query, Some(expected_procs), speed_mode, overlay, guard);
    }

    // Preserve the requested app name in the failure outcome (never overwrite with "app not installed").
    Err(format!(
        "No matching installed application for \"{query}\" in the Start Menu or AppsFolder."
    ))
}

pub(crate) fn search_windows(app:&str, launch:bool, speed_mode:SpeedMode, overlay:&OverlayHandle, guard:&InputGuard)
    -> Result<(String,WindowIdentity,Instant),String> {
    let images = known_app_process_hint(app).ok_or("Unknown Windows Search target")?;
    let query = match resolve_app_alias(app) {
        AppAlias::Builtin("paint") => "Paint",
        AppAlias::Builtin("calculator") => "Calculator",
        AppAlias::Builtin("notepad") => "Notepad",
        AppAlias::Canonical(display) => display,
        _ => app,
    };
    search_app(query,launch.then_some(images),speed_mode,overlay,guard)
}

fn search_app(query:&str,launch:Option<&[&str]>,speed_mode:SpeedMode,overlay:&OverlayHandle,guard:&InputGuard)
    -> Result<(String,WindowIdentity,Instant),String> {
    let fallback = |reason:String| {
        if !guard.stopped() && launch.is_some() && query=="Microsoft Edge" {
            native::open_app_guarded("edge",guard).map_err(|e|format!("{reason}. Edge launch: {e}"))
        } else { Err(reason) }
    };
    overlay.set_cursor_style(AiCursorStyle::Search);
    let (sw, sh) = screen_dims();
    // 2. If Windows Search is already open and foreground, reuse it instead of toggling it closed.
    let search_win = if let Some(existing_search) = find_search_popup_window() {
        existing_search
    } else {
        let Ok(tray_hwnd) = (unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }) else {
            return fallback("Windows taskbar is unavailable".into());
        };
        if tray_hwnd.0.is_null() {
            return fallback("Windows taskbar could not be found".into());
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        let search_btn = loop {
            if guard.stopped() {
                return Err("Cancelled before Windows Search".into());
            }
            match a11y::find_taskbar_search_button(tray_hwnd.0 as isize) {
                Ok(button) => break button,
                Err(e) if Instant::now() >= deadline => return fallback(format!("Taskbar Search: {e}")),
                Err(_) => sleep_checked(Duration::from_millis(100), guard)?,
            }
        };

        // Highlight and glide the AI cursor smoothly down to the taskbar Search bar, then click.
        let ((bx, by, bw, bh), px) = element_box_and_center(&search_btn, sw, sh);
        overlay.set_cursor_style(AiCursorStyle::Search);
        overlay.add_target_box(
            bx,
            by,
            bw,
            bh,
            None,
            Some("cyan"),
            Duration::from_millis(1400),
        );
        glide_search_to(px, speed_mode, overlay, guard, sw, sh)
            .map_err(|r| r.message)?;
        let fresh = a11y::find_taskbar_search_button(tray_hwnd.0 as isize)?;
        if fresh.center() != search_btn.center() || fresh.name != search_btn.name || guard.stopped() {
            return Err("Taskbar Search changed".into());
        }
        // The taskbar isn't normally the foreground window. Verify its hit-test root
        // (with one short settle retry if a closing popup was transiently over the bar).
        let check_tray_hit = || unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};
            GetAncestor(
                WindowFromPoint(windows::Win32::Foundation::POINT { x: px.0, y: px.1 }),
                GA_ROOT,
            )
        };
        let mut root = check_tray_hit();
        if root != tray_hwnd && !guard.stopped() {
            sleep_checked(Duration::from_millis(180), guard)?;
            root = check_tray_hit();
        }
        if guard.stopped() {
            return Err("Taskbar Search cancelled".into());
        }
        if root != tray_hwnd {
            let root_info = native::window_identity(root)
                .map(|w| format!("{} ({})", w.process, w.title))
                .unwrap_or_else(|| format!("hwnd={:?}", root.0));
            return Err(format!("Taskbar Search covered by {root_info}"));
        }
        click_at_with_ripple(px, overlay, tray_hwnd.0 as isize, guard)?;

        // 3. Wait for the Windows Search overlay (SearchHost / StartMenuExperienceHost) to open.
        let start_wait = Instant::now();
        loop {
            if guard.stopped() {
                return Err("Interrupted by takeover".into());
            }
            if let Some(w) = find_search_popup_window() {
                if w.is_foreground || start_wait.elapsed() >= Duration::from_millis(350) {
                    break w;
                }
            }
            if start_wait.elapsed() >= Duration::from_millis(3500) {
                return fallback("Windows Search bar did not open after clicking Search".into());
            }
            thread::sleep(Duration::from_millis(35));
        }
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
                None,
                Some("cyan"),
                Duration::from_millis(1200),
            );
            glide_search_to(epx, speed_mode, overlay, guard, sw, sh)
                .map_err(|r| r.message)?;
            native::verify_window_foreground(&search_win)?;
            a11y::verify_target(search_win.hwnd,&edit_el)?;
            if guard.stopped(){return Err("Cancelled".into());}
            click_at_with_ripple(epx, overlay, search_win.hwnd, guard)?;
            a11y::wait_for_editable_focus(&search_win, Some(epx), Duration::from_millis(1000))?
        }
    };

    // 5. Type the sanitized app name visibly into Windows Search.
    native::verify_window_foreground(&search_win)?;
    if guard.stopped() { return Err("Search cancelled".into()); }
    type_into_search_box(&query, speed_mode, &focus_tok, &search_win, overlay, guard)?;
    let searched_at = Instant::now();
    sleep_checked(Duration::from_millis(350), guard)?;

    let Some(expected) = launch else {
        native::verify_window_foreground(&search_win)?;
        let deadline = Instant::now() + Duration::from_millis(1600);
        let tile = loop {
            if guard.stopped() { return Err("Search cancelled".into()); }
            native::verify_window_foreground(&search_win)?;
            match a11y::find_start_search_app_result(search_win.hwnd,query) {
                Ok((Some(item), _)) => break Some(item),
                _ if Instant::now() >= deadline => break None,
                _ => sleep_checked(Duration::from_millis(120),guard)?,
            }
        };
        native::verify_window_foreground(&search_win)?;
        let found = tile.is_some();
        let note = if let Some(item) = tile {
            let ((x,y,w,h),_) = element_box_and_center(&item,sw,sh);
            overlay.add_target_box(x,y,w,h,None,Some("cyan"),Duration::from_millis(1500));
            format!("Found {query} in Windows Search. Nothing launched.")
        } else {
            format!("Sent {query} to Windows Search. No installed result verified or launched.")
        };
        if found { sleep_checked(Duration::from_millis(260),guard)?; }
        dismiss_search(&search_win, guard)?;
        if !found { return Err(format!("{note} Search dismissed.")); }
        return Ok((format!("{note} Search dismissed."),search_win,searched_at));
    };

    // 6. Poll Windows Search UIA for the best matching installed App result (never web results).
    overlay.set_cursor_style(AiCursorStyle::Search);
    let poll_start = Instant::now();
    let app_result = loop {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        native::verify_window_foreground(&search_win)?;
        let reason = match a11y::find_start_search_app_result(search_win.hwnd, &query) {
            Ok((Some(item), _)) => break item,
            Ok((None, _)) => "No verified installed app tile".to_string(),
            Err(error) => error,
        };
        let timeout = if query=="Microsoft Edge" {Duration::from_millis(1500)} else {Duration::from_secs(5)};
        if poll_start.elapsed() >= timeout {
            native::verify_window_foreground(&search_win)?;
            dismiss_search(&search_win, guard)?;
            return fallback(format!("Windows Search for {query}: {reason}"));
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
        None,
        Some("cyan"),
        Duration::from_millis(1400),
    );
    glide_search_to(rpx, speed_mode, overlay, guard, sw, sh)
        .map_err(|r| r.message)?;
    native::verify_window_foreground(&search_win)?;
    let (fresh, _) = a11y::find_start_search_app_result(search_win.hwnd, &query)?;
    let fresh = fresh.ok_or("App result disappeared")?;
    let (fcx, fcy) = fresh.center();
    let (acx, acy) = app_result.center();
    if fresh.name != app_result.name
        || fresh.role != app_result.role
        || (fcx - acx).abs() > 4.5
        || (fcy - acy).abs() > 4.5
    {
        return Err("Windows Search results changed; no click sent".into());
    }
    let (_, click_px) = element_box_and_center(&fresh, sw, sh);
    // SearchHost WebView2 tiles frequently hit-test an inner icon/span rather than
    // the outer ListItem. After the live re-scan confirmed name, role, and bounds
    // within 4.5 normalized units, still enforce strict root-window coverage checking.
    if a11y::verify_target(search_win.hwnd, &fresh).is_err() {
        a11y::validate_point(search_win.hwnd, click_px.0, click_px.1)?;
    }
    native::verify_window_foreground(&search_win)?;
    if guard.stopped() { return Err("Cancelled".into()); }
    let mut cover = LaunchCover::capture().filter(|c| c.flyout.window_id == search_win.window_id);
    native::verify_window_foreground(&search_win)?;
    click_at_with_ripple(click_px, overlay, search_win.hwnd, guard)?;
    let t4 = Instant::now();
    overlay.set_cursor_style(AiCursorStyle::Loading);

    // 8. Wait for the launched app window to become the foreground window.
    let launch_start = Instant::now();
    while launch_start.elapsed() < COLD_START_WAIT {
        if guard.stopped() {
            return Err("Interrupted by takeover".into());
        }
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null() {
            let revealed = LaunchCover::recover(&mut cover, guard, |w| expected.iter().any(|p| w.process.eq_ignore_ascii_case(p)))?;
            if let Some(id) = revealed.or_else(||window_identity(fg)) {
                if !is_search_shell_process(&id.process)
                    && expected.iter().any(|p| id.process.eq_ignore_ascii_case(p))
                {
                    if !verify_browser_ready(&id, guard)? {
                        continue;
                    }
                    LaunchCover::finish(&cover,&id,guard)?;
                    crate::brain::resolved_launch(&id.process);
                    return Ok((
                        format!("Opened {query} via Windows Search ({})", id.window_id),
                        id,
                        t4,
                    ));
                }
            }
        }
        sleep_checked(Duration::from_millis(75), guard)?;
    }
    if !guard.stopped() && native::verify_window_foreground(&search_win).is_ok() {
        dismiss_search(&search_win, guard)?;
    }
    Err(format!(
        "{query} is still starting — clicked \"{}\" in Windows Search, but its window did not appear within {} seconds. Wait a moment or check it, then list_windows.",
        app_result.name,
        COLD_START_WAIT.as_secs()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_recovery_requires_one_identifiable_target() {
        let window = |id: &str| WindowIdentity {
            window_id: id.into(), hwnd: 1, pid: 1, create_time: 1, process: "mspaint.exe".into(),
            title: "Untitled - Paint".into(), is_foreground: false,
        };
        let old = vec!["old".to_string(),"old2".to_string()];
        assert!(choose_launch_target(&old, vec![]).is_none());
        assert!(choose_launch_target(&old, vec![window("old"),window("old2")]).is_none());
        assert!(choose_launch_target(&old, vec![window("new"),window("new2")]).is_none());
        assert_eq!(choose_launch_target(&old, vec![window("old"),window("new")]).unwrap().window_id,"new");
        assert_eq!(choose_launch_target(&old, vec![window("old")]).unwrap().window_id,"old");
    }

    #[test]
    fn alias_table_normalizes_variants_and_trailing_punctuation() {
        for edge in [
            "edge",
            "Edge!",
            "ms edge.",
            "msedge?",
            "Microsoft Edge,",
            "edge browser",
            "Microsoft Edge Browser;",
        ] {
            assert_eq!(
                resolve_app_alias(edge),
                AppAlias::Canonical("Microsoft Edge"),
                "{edge}"
            );
        }
        for paint in ["paint", "Paint!", "mspaint", "ms paint.", "Microsoft Paint?", "paint app"] {
            assert_eq!(resolve_app_alias(paint), AppAlias::Builtin("paint"), "{paint}");
        }
        assert_eq!(resolve_app_alias("chrome browser!"), AppAlias::Canonical("Google Chrome"));
        assert_eq!(resolve_app_alias("VS Code."), AppAlias::Canonical("Visual Studio Code"));
        assert_eq!(resolve_app_alias("Blender 5.3!"), AppAlias::Passthrough);
    }

    #[test]
    fn wrapper_matcher_verifies_same_dir_or_child_and_blocks_interpreters() {
        use std::path::Path;
        let blender_dir = Path::new(r"C:\Program Files\Blender Foundation\Blender 5.3");
        let blender_exe = Path::new(r"C:\Program Files\Blender Foundation\Blender 5.3\blender.exe");
        let other_blender = Path::new(r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe");
        // Wrapper -> real app in same dedicated install directory (even without expected_procs).
        assert!(matches_launched_exe_candidate(
            "blender.exe",
            "Blender",
            Some(blender_exe),
            "blender-launcher.exe",
            Some(blender_dir),
            None,
            false,
        ));
        // Nested Electron/Squirrel style subfolder inside dedicated install dir.
        assert!(matches_launched_exe_candidate(
            "discord.exe",
            "Discord",
            Some(Path::new(r"C:\Users\Alex\AppData\Local\Discord\app-1.0.9\Discord.exe")),
            "update.exe",
            Some(Path::new(r"C:\Users\Alex\AppData\Local\Discord")),
            None,
            false,
        ));
        // Descendant process match.
        assert!(matches_launched_exe_candidate(
            "real-app.exe",
            "Real App",
            None,
            "wrapper.exe",
            None,
            None,
            true,
        ));
        // Different install dir and not descendant / expected => rejected.
        assert!(!matches_launched_exe_candidate(
            "blender.exe",
            "Blender",
            Some(other_blender),
            "blender-launcher.exe",
            Some(blender_dir),
            None,
            false,
        ));
        // Shared system directories are never treated as dedicated install dirs.
        assert!(!is_dedicated_install_dir(Path::new(r"C:\Windows\System32")));
        assert!(!is_dedicated_install_dir(Path::new(r"C:\Program Files")));
        assert!(!is_dedicated_install_dir(Path::new(r"C:\Users\Alex\Desktop")));
        assert!(!matches_launched_exe_candidate(
            "notepad.exe",
            "Notepad",
            Some(Path::new(r"C:\Windows\System32\notepad.exe")),
            "wrapper.exe",
            Some(Path::new(r"C:\Windows\System32")),
            None,
            false,
        ));
        // Blocked interpreters are ALWAYS rejected even if descendant or same dir.
        assert!(!matches_launched_exe_candidate(
            "cmd.exe",
            "Command Prompt",
            Some(Path::new(r"C:\Program Files\Foo\cmd.exe")),
            "foo-launcher.exe",
            Some(Path::new(r"C:\Program Files\Foo")),
            None,
            true,
        ));
        // Search shell and untitled windows are rejected for wrapper matching.
        assert!(!matches_launched_exe_candidate(
            "SearchHost.exe",
            "Search",
            None,
            "foo-launcher.exe",
            Some(Path::new(r"C:\Program Files\Foo")),
            None,
            true,
        ));
        assert!(!matches_launched_exe_candidate(
            "blender.exe",
            "",
            Some(blender_exe),
            "blender-launcher.exe",
            Some(blender_dir),
            None,
            true,
        ));
    }

    #[test]
    fn validates_safe_app_search_queries() {
        assert_eq!(validate_app_search_query("Excel").unwrap(), "Excel");
        assert_eq!(validate_app_search_query("Blender!").unwrap(), "Blender");
        assert_eq!(validate_app_search_query("Blender 5.3?").unwrap(), "Blender 5.3");
        assert_eq!(validate_app_search_query("Spotify.").unwrap(), "Spotify");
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
