use crate::a11y::FocusedEditable;
use crate::overlay::{AiCursorStyle, OverlayHandle};
use crate::protocol::{
    cursor_flight_plan, ease_smoothstep, ease_spring_critically_damped, norm_to_screen,
    ActionCommand, ControlMode, CursorEasing, SpeedMode, WindowIdentity, CAPTURE_POLL_MS,
};
use crate::safety::{is_takeover_triggered, synthetic_keyboard_tag, synthetic_mouse_tag};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;

/// Workers retain the cancellation flag for the session that created them.
/// Resuming uses a fresh flag, so a stopped input can never resume later.
#[derive(Clone, Default)]
pub struct InputGuard(Arc<AtomicBool>);
impl InputGuard {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub(crate) fn stopped(&self) -> bool {
        self.0.load(Ordering::Acquire) || is_takeover_triggered()
    }
}
use std::time::{Duration, Instant};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11,
    VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_LEFT, VK_LWIN,
    VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

pub struct ExecResult {
    pub message: String,
    pub was_os_input: bool,
    pub interrupted: bool,
    pub t4_os_accepted: Option<Instant>,
    pub t5_verified: Option<Instant>,
    pub new_window: Option<WindowIdentity>,
}

impl ExecResult {
    fn ok_guide(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            was_os_input: false,
            interrupted: false,
            t4_os_accepted: None,
            t5_verified: None,
            new_window: None,
        }
    }

    fn failed(reason: impl Into<String>) -> Self {
        Self {
            message: reason.into(),
            was_os_input: false,
            interrupted: true,
            t4_os_accepted: None,
            t5_verified: None,
            new_window: None,
        }
    }

    fn cancelled() -> Self {
        Self {
            message: "Input cancelled by session stop".into(),
            was_os_input: true,
            interrupted: true,
            t4_os_accepted: None,
            t5_verified: None,
            new_window: None,
        }
    }
}

/// Executes an already safety-approved command. Never blocks the UI thread if called from a worker.
#[allow(clippy::too_many_arguments)]
pub fn execute_command(
    cmd: &ActionCommand,
    control_mode: ControlMode,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
    expected_window: Option<&WindowIdentity>,
    check_point: bool,
    target: Option<&crate::protocol::UiElement>,
    editable_focus: Option<&FocusedEditable>,
) -> ExecResult {
    let wrong_window = || {
        expected_window
            .is_none_or(|w| crate::native::verify_window_foreground(w).is_err())
    };
    let expected_hwnd = expected_window.map(|w| w.hwnd).unwrap_or(0);
    if guard.stopped() && !cmd.is_guide_only() {
        return ExecResult::cancelled();
    }
    let rejected = || ExecResult::failed("Windows rejected the requested input");
    let changed = || {
        ExecResult::failed(
            "Input stopped because the foreground window changed or identity could not be verified",
        )
    };
    let (sw, sh) = unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN).max(1),
            GetSystemMetrics(SM_CYSCREEN).max(1),
        )
    };
    let dpi_scale = unsafe { (GetDpiForSystem() as f64 / 96.0).max(1.0) };
    let cur = overlay.current_cursor_pos();
    let plan_for = |target: (i32, i32)| {
        let dx = target.0 as f64 - cur.0 as f64;
        let dy = target.1 as f64 - cur.1 as f64;
        let dist_px = dx.hypot(dy);
        cursor_flight_plan(dist_px, dpi_scale, speed_mode, None, false)
    };

    match cmd {
        ActionCommand::GuideCircle {
            x,
            y,
            radius,
            label,
            color,
        } => {
            let px = norm_to_screen(*x, *y, sw, sh);
            let (flight_dur, easing) = plan_for(px);
            overlay.start_cursor_flight(px, flight_dur, easing);
            overlay.add_circle(px, radius.unwrap_or(46.0), label.clone(), color.as_deref());
            ExecResult::ok_guide(format!("Drew guide circle at ({}, {})", px.0, px.1))
        }
        ActionCommand::GuideBox {
            x,
            y,
            w,
            h,
            label,
            color,
        } => {
            let (px, py) = norm_to_screen(*x, *y, sw, sh);
            let pw = (w.clamp(0.0, 1000.0) / 1000.0) * sw as f32;
            let ph = (h.clamp(0.0, 1000.0) / 1000.0) * sh as f32;
            overlay.add_box(
                px as f32,
                py as f32,
                pw,
                ph,
                label.clone(),
                color.as_deref(),
            );
            ExecResult::ok_guide(format!("Drew guide box at ({}, {})", px, py))
        }
        ActionCommand::GuideArrow {
            from_x,
            from_y,
            to_x,
            to_y,
            label,
        } => {
            let p1 = norm_to_screen(*from_x, *from_y, sw, sh);
            let p2 = norm_to_screen(*to_x, *to_y, sw, sh);
            overlay.add_arrow(
                p1.0 as f32,
                p1.1 as f32,
                p2.0 as f32,
                p2.1 as f32,
                label.clone(),
            );
            ExecResult::ok_guide(format!(
                "Drew arrow ({},{}) → ({},{})",
                p1.0, p1.1, p2.0, p2.1
            ))
        }
        ActionCommand::MoveCursor { x, y } => {
            let px = norm_to_screen(*x, *y, sw, sh);
            let from_px = current_os_cursor_pos(sw, sh);
            if control_mode == ControlMode::ActWithGuardrails {
                overlay.begin_ai_cursor_session(from_px);
                let glide_res = glide_mouse_to(px, speed_mode, overlay, guard, sw, sh);
                overlay.end_ai_cursor_session();
                if let Err(err) = glide_res {
                    return err;
                }
                ExecResult {
                    message: format!("Moved AI cursor to ({}, {})", px.0, px.1),
                    was_os_input: true,
                    interrupted: false,
                    t4_os_accepted: Some(Instant::now()),
                    t5_verified: None,
                    new_window: None,
                }
            } else {
                let (flight_dur, easing) = visual_glide_plan(from_px, px, speed_mode);
                overlay.start_cursor_flight_from(from_px, px, flight_dur, easing);
                ExecResult::ok_guide(format!("Moved AI cursor to ({}, {})", px.0, px.1))
            }
        }
        ActionCommand::ClearOverlay => {
            overlay.clear_annotations();
            ExecResult::ok_guide("Cleared screen overlay annotations")
        }
        ActionCommand::Click { x, y, label }
        | ActionCommand::DoubleClick { x, y, label }
        | ActionCommand::RightClick { x, y, label } => {
            let px = norm_to_screen(*x, *y, sw, sh);
            if control_mode == ControlMode::GuideOnly {
                let from_px = current_os_cursor_pos(sw, sh);
                let (flight_dur, easing) = plan_for(px);
                overlay.start_cursor_flight_from(from_px, px, flight_dur, easing);
                let tag = label
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Click here".into());
                overlay.add_circle(px, 44.0, Some(tag), Some("cyan"));
                return ExecResult::ok_guide(format!(
                    "Guide Only: highlighted ({}, {}) instead of clicking",
                    px.0, px.1
                ));
            }

            if let Some(target) = target {
                let bx = target.x / 1000.0 * sw as f32;
                let by = target.y / 1000.0 * sh as f32;
                let bw = target.w / 1000.0 * sw as f32;
                let bh = target.h / 1000.0 * sh as f32;
                overlay.add_target_box(
                    bx,
                    by,
                    bw,
                    bh,
                    Some(target.name.clone()),
                    Some("cyan"),
                    Duration::from_millis(1400),
                );
            }

            if let Err(err) = glide_mouse_to(px, speed_mode, overlay, guard, sw, sh) {
                return err;
            }

            if wrong_window() {
                return changed();
            }
            if let Some(target) = target {
                if let Err(reason) = crate::a11y::verify_target(expected_hwnd, target) {
                    return ExecResult::failed(reason);
                }
                if guard.stopped() {
                    return ExecResult::cancelled();
                }
            } else if check_point {
                if let Err(reason) = crate::a11y::validate_point(expected_hwnd, px.0, px.1) {
                    return ExecResult::failed(reason);
                }
            }
            if !move_mouse_abs(px.0, px.1, sw, sh) {
                return rejected();
            }
            if guard.stopped() {
                return ExecResult::cancelled();
            }
            if wrong_window() {return changed();}
            match cmd {
                ActionCommand::Click { .. } => {
                    if !send_mouse_flags(MOUSEEVENTF_LEFTDOWN) {
                        return rejected();
                    }
                    thread::sleep(Duration::from_millis(25));
                    if !send_mouse_flags(MOUSEEVENTF_LEFTUP) {
                        return rejected();
                    }
                    overlay.trigger_click_fx(px);
                }
                ActionCommand::DoubleClick { .. } => {
                    for _ in 0..2 {
                        if guard.stopped() {
                            return ExecResult::cancelled();
                        }
                        if !send_mouse_flags(MOUSEEVENTF_LEFTDOWN) {
                            return rejected();
                        }
                        thread::sleep(Duration::from_millis(20));
                        if !send_mouse_flags(MOUSEEVENTF_LEFTUP) {
                            return rejected();
                        }
                        thread::sleep(Duration::from_millis(55));
                    }
                    overlay.trigger_click_fx(px);
                }
                ActionCommand::RightClick { .. } => {
                    if !send_mouse_flags(MOUSEEVENTF_RIGHTDOWN) {
                        return rejected();
                    }
                    thread::sleep(Duration::from_millis(25));
                    if !send_mouse_flags(MOUSEEVENTF_RIGHTUP) {
                        return rejected();
                    }
                    overlay.trigger_click_fx(px);
                }
                _ => {}
            }
            let now = Instant::now();
            ExecResult {
                message: format!("Executed {} at ({}, {})", cmd.summary(), px.0, px.1),
                was_os_input: true,
                interrupted: false,
                t4_os_accepted: Some(now),
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::Scroll { x, y, delta_y } => {
            let px = norm_to_screen(*x, *y, sw, sh);
            if control_mode == ControlMode::GuideOnly {
                let from_px = current_os_cursor_pos(sw, sh);
                let (flight_dur, easing) = plan_for(px);
                overlay.start_cursor_flight_from(from_px, px, flight_dur, easing);
                overlay.add_circle(px, 38.0, Some("Scroll here".into()), Some("cyan"));
                return ExecResult::ok_guide(
                    "Guide Only: highlighted scroll region (OS input skipped)",
                );
            }
            if let Err(err) = glide_mouse_to(px, speed_mode, overlay, guard, sw, sh) {
                return err;
            }
            if wrong_window() {
                return changed();
            }
            if check_point {
                if let Err(reason) = crate::a11y::validate_point(expected_hwnd, px.0, px.1) {
                    return ExecResult::failed(reason);
                }
            }
            if !move_mouse_abs(px.0, px.1, sw, sh) {
                return rejected();
            }
            if guard.stopped() {
                return ExecResult::cancelled();
            }
            if !send_mouse_wheel(*delta_y) {
                return rejected();
            }
            let now = Instant::now();
            overlay.add_ripple(px, (56, 189, 248));
            ExecResult {
                message: format!("Scrolled {} at ({}, {})", delta_y, px.0, px.1),
                was_os_input: true,
                interrupted: false,
                t4_os_accepted: Some(now),
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::TypeText {
            text,
            press_enter,
            ..
        } => {
            if control_mode == ControlMode::GuideOnly {
                return ExecResult::ok_guide(format!("Guide Only: would type \"{}\"", text));
            }
            let Some(focus_target) = editable_focus else {
                return ExecResult::failed("Refused to type without verified editable focus");
            };
            struct TypingStyleGuard<'a>(&'a OverlayHandle);
            impl Drop for TypingStyleGuard<'_> {
                fn drop(&mut self) {
                    self.0.set_cursor_style(AiCursorStyle::Working);
                }
            }
            overlay.set_cursor_style(AiCursorStyle::IBeam);
            let _typing_style = TypingStyleGuard(overlay);
            // Animate short interactive text letter-by-letter so users see typing clearly;
            // keep bounded bursts only for longer Fast-mode text.
            let char_count = text.chars().count();
            let mut chars = text.chars().peekable();
            let chunk = if speed_mode == SpeedMode::Fast && char_count > 64 {
                24
            } else {
                1
            };
            let char_delay_ms = if chunk > 1 {
                1
            } else {
                match speed_mode {
                    SpeedMode::Deliberate => 36,
                    SpeedMode::Balanced => 24,
                    SpeedMode::Fast => 10,
                }
            };
            let mut events = Vec::with_capacity(chunk * 4);
            let mut t4 = None;
            while chars.peek().is_some() {
                if guard.stopped() {
                    return ExecResult::cancelled();
                }
                if wrong_window() {
                    return changed();
                }
                if let Err(reason) = crate::a11y::verify_editable_still_focused(focus_target) {
                    return ExecResult::failed(reason);
                }
                events.clear();
                for c in chars.by_ref().take(chunk) {
                    for &unit in c.encode_utf16(&mut [0; 2]).iter() {
                        events.extend(unicode_pair(unit));
                    }
                }
                if guard.stopped() || wrong_window() {return changed();}
                if !send_text_events(&events) {
                    return rejected();
                }
                if t4.is_none() {
                    t4 = Some(Instant::now());
                }
                if chars.peek().is_some() {
                    thread::sleep(Duration::from_millis(char_delay_ms));
                }
            }
            if press_enter.unwrap_or(false) {
                if guard.stopped() {
                    return ExecResult::cancelled();
                }
                if wrong_window() {
                    return changed();
                }
                if let Err(reason) = crate::a11y::verify_editable_still_focused(focus_target) {
                    return ExecResult::failed(reason);
                }
                if guard.stopped() || wrong_window() {return changed();}
                if !send_vk(VK_RETURN, false) {
                    return rejected();
                }
                thread::sleep(Duration::from_millis(12));
                if !send_vk(VK_RETURN, true) {
                    return rejected();
                }
            }
            let now = Instant::now();
            ExecResult {
                message: format!("Typed {} chars", text.chars().count()),
                was_os_input: true,
                interrupted: false,
                t4_os_accepted: t4.or(Some(now)),
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::Hotkey { keys, .. } => {
            if control_mode == ControlMode::GuideOnly {
                return ExecResult::ok_guide(format!(
                    "Guide Only: suggested hotkey {}",
                    keys.join("+")
                ));
            }
            let vks: Vec<VIRTUAL_KEY> = keys.iter().filter_map(|k| parse_vk(k)).collect();
            if vks.is_empty() || vks.len() != keys.len() || keys.len() > 8 {
                return ExecResult::failed(format!("Unknown hotkey keys: {}", keys.join("+")));
            }
            for (i, vk) in vks.iter().enumerate() {
                if guard.stopped() || wrong_window() {
                    for held in vks[..i].iter().rev() {
                        send_vk(*held, true);
                    }
                    return if guard.stopped() {
                        ExecResult::cancelled()
                    } else {
                        changed()
                    };
                }
                if !send_vk(*vk, false) {
                    for held in vks[..i].iter().rev() {
                        send_vk(*held, true);
                    }
                    return rejected();
                }
                thread::sleep(Duration::from_millis(15));
            }
            let mut released = true;
            for vk in vks.iter().rev() {
                released &= send_vk(*vk, true);
                thread::sleep(Duration::from_millis(15));
            }
            if !released {
                return rejected();
            }
            let now = Instant::now();
            ExecResult {
                message: format!("Sent hotkey {}", keys.join("+")),
                was_os_input: true,
                interrupted: false,
                t4_os_accepted: Some(now),
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::OpenApp { .. }
        | ActionCommand::OpenFolder { .. }
        | ActionCommand::FocusWindow { .. }
        | ActionCommand::OpenUrl { .. }
        | ActionCommand::NewTab
        | ActionCommand::CloseTab
        | ActionCommand::CloseWindow { .. }
        | ActionCommand::BrowserSearch { .. } => {
            if control_mode == ControlMode::GuideOnly {
                return ExecResult::ok_guide(format!("Guide only · {}", cmd.summary()));
            }
            let result = match cmd {
                ActionCommand::OpenApp { app } => {
                    crate::app_search::open_app_animated(app, speed_mode, overlay, guard)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::OpenFolder { path } => {
                    crate::explorer_nav::open_folder_animated(path, speed_mode, overlay, guard)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::FocusWindow { window_id, title } => {
                    crate::native::focus_window(window_id.as_deref(), title.as_deref())
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::OpenUrl { url } => {
                    crate::native::open_url(url).map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::NewTab => {
                    crate::browser_nav::new_tab_animated(speed_mode, overlay, guard)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::CloseTab => {
                    crate::browser_nav::close_tab_animated(speed_mode, overlay, guard)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::CloseWindow { window_id, title } => {
                    crate::browser_nav::close_window_animated(
                        window_id.as_deref(),
                        title.as_deref(),
                        speed_mode,
                        overlay,
                        guard,
                    )
                }
                ActionCommand::BrowserSearch { query } => {
                    crate::browser_nav::browser_search_animated(query, speed_mode, overlay, guard)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                _ => unreachable!(),
            };
            match result {
                Ok((message, new_win, t4)) => ExecResult {
                    message,
                    was_os_input: true,
                    interrupted: false,
                    t4_os_accepted: Some(t4),
                    t5_verified: Some(Instant::now()),
                    new_window: new_win,
                },
                Err(reason) => ExecResult::failed(reason),
            }
        }
        ActionCommand::BatchActions { .. } | ActionCommand::ClickTarget { .. } => {
            ExecResult::failed("Unresolved action")
        }
        ActionCommand::ClickElement { element_id } => {
            ExecResult::ok_guide(format!("Element #{} must be resolved before execute", element_id))
        }
        ActionCommand::InspectUi => ExecResult::ok_guide("UI tree inspection triggered"),
        ActionCommand::ListWindows => ExecResult::ok_guide("Window listing triggered"),
        ActionCommand::Stop => ExecResult {
            message: "Stopped".into(),
            was_os_input: false,
            interrupted: true,
            t4_os_accepted: None,
            t5_verified: None,
            new_window: None,
        },
    }
}

fn wait_with_takeover(duration: Duration, guard: &InputGuard) -> bool {
    if duration.is_zero() {
        return guard.stopped();
    }
    let start = Instant::now();
    while start.elapsed() < duration {
        if guard.stopped() {
            return true;
        }
        thread::sleep(
            Duration::from_millis(CAPTURE_POLL_MS).min(duration.saturating_sub(start.elapsed())),
        );
    }
    guard.stopped()
}

pub(crate) fn current_os_cursor_pos(sw: i32, sh: i32) -> (i32, i32) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        (pt.x.clamp(0, (sw - 1).max(0)), pt.y.clamp(0, (sh - 1).max(0)))
    } else {
        ((sw / 2).max(0), (sh / 2).max(0))
    }
}

pub(crate) fn visual_glide_plan(
    from_px: (i32, i32),
    to_px: (i32, i32),
    speed_mode: SpeedMode,
) -> (Duration, CursorEasing) {
    let dist = ((to_px.0 - from_px.0) as f64).hypot((to_px.1 - from_px.1) as f64);
    if dist < 6.0 {
        return (Duration::from_millis(35), CursorEasing::Spring);
    }
    let ms = match speed_mode {
        SpeedMode::Deliberate => (300.0 + dist * 0.45).clamp(440.0, 920.0),
        SpeedMode::Balanced => (220.0 + dist * 0.32).clamp(340.0, 680.0),
        SpeedMode::Fast => (130.0 + dist * 0.16).clamp(170.0, 330.0),
    };
    (Duration::from_millis(ms.round() as u64), CursorEasing::Spring)
}

pub(crate) fn glide_mouse_to(
    target_px: (i32, i32),
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
    sw: i32,
    sh: i32,
) -> Result<(), ExecResult> {
    let from_px = current_os_cursor_pos(sw, sh);
    let (dur, easing) = visual_glide_plan(from_px, target_px, speed_mode);
    overlay.claim_ai_cursor_for_move(from_px);
    overlay.set_cursor_style(AiCursorStyle::Normal);
    overlay.start_cursor_flight_from(from_px, target_px, dur, easing);
    let mut switched_hand = false;
    let start = Instant::now();
    loop {
        if guard.stopped() {
            return Err(ExecResult::failed(
                "Interrupted by takeover during cursor flight",
            ));
        }
        let elapsed = start.elapsed();
        let t = (elapsed.as_secs_f64() / dur.as_secs_f64().max(0.001)).clamp(0.0, 1.0);
        if !switched_hand && t >= 0.82 {
            switched_hand = true;
            overlay.set_cursor_style(AiCursorStyle::Hand);
        }
        let eased = match easing {
            CursorEasing::Spring => ease_spring_critically_damped(t),
            CursorEasing::Smoothstep => ease_smoothstep(t),
        };
        let ix = (from_px.0 as f64 + (target_px.0 - from_px.0) as f64 * eased).round() as i32;
        let iy = (from_px.1 as f64 + (target_px.1 - from_px.1) as f64 * eased).round() as i32;
        if !move_mouse_abs(ix, iy, sw, sh) {
            return Err(ExecResult::failed("Windows rejected the requested input"));
        }
        if t >= 1.0 {
            break;
        }
        thread::sleep(Duration::from_millis(8));
    }
    if !switched_hand {
        overlay.set_cursor_style(AiCursorStyle::Hand);
    }
    if !move_mouse_abs(target_px.0, target_px.1, sw, sh) {
        return Err(ExecResult::failed("Windows rejected the requested input"));
    }
    if wait_with_takeover(Duration::from_millis(40), guard) {
        return Err(ExecResult::failed(
            "Interrupted by takeover during cursor hover",
        ));
    }
    Ok(())
}

pub(crate) fn move_mouse_abs(px: i32, py: i32, sw: i32, sh: i32) -> bool {
    let abs_x = ((px as f64 / (sw - 1).max(1) as f64) * 65535.0).round() as i32;
    let abs_y = ((py as f64 / (sh - 1).max(1) as f64) * 65535.0).round() as i32;
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: abs_x,
                dy: abs_y,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                time: 0,
                dwExtraInfo: synthetic_mouse_tag(),
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

pub(crate) fn send_mouse_flags(flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> bool {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: synthetic_mouse_tag(),
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

fn send_mouse_wheel(delta_y: i32) -> bool {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta_y as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: synthetic_mouse_tag(),
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

pub(crate) fn unicode_pair(unit: u16) -> [INPUT; 2] {
    let tag = synthetic_keyboard_tag();
    let down = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE,
                time: 0,
                dwExtraInfo: tag,
            },
        },
    };
    let up = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: tag,
            },
        },
    };
    [down, up]
}

pub(crate) fn send_text_events(events: &[INPUT]) -> bool {
    unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) as usize == events.len() }
}

pub(crate) fn send_vk(vk: VIRTUAL_KEY, key_up: bool) -> bool {
    let flags = if key_up {
        KEYEVENTF_KEYUP
    } else {
        Default::default()
    };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: synthetic_keyboard_tag(),
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

fn parse_vk(key: &str) -> Option<VIRTUAL_KEY> {
    let k = key.trim().to_ascii_lowercase();
    let vk = match k.as_str() {
        "ctrl" | "control" => VK_CONTROL,
        "alt" | "menu" => VK_MENU,
        "shift" => VK_SHIFT,
        "win" | "super" | "meta" | "cmd" => VK_LWIN,
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" | "bksp" => VK_BACK,
        "del" | "delete" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pgup" | "pageup" => VK_PRIOR,
        "pgdn" | "pagedown" => VK_NEXT,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "f1" => VK_F1,
        "f2" => VK_F2,
        "f3" => VK_F3,
        "f4" => VK_F4,
        "f5" => VK_F5,
        "f6" => VK_F6,
        "f7" => VK_F7,
        "f8" => VK_F8,
        "f9" => VK_F9,
        "f10" => VK_F10,
        "f11" => VK_F11,
        "f12" => VK_F12,
        s if s.len() == 1 => {
            let b = s.as_bytes()[0].to_ascii_uppercase();
            if b.is_ascii_alphanumeric() {
                VIRTUAL_KEY(b as u16)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_cancels_in_flight_click_even_after_resume() {
        let current = InputGuard::default();
        let worker = current.clone();
        let waiting = thread::spawn(move || wait_with_takeover(Duration::from_secs(1), &worker));
        current.cancel();
        let resumed = InputGuard::default();
        assert!(waiting.join().unwrap());
        assert!(!wait_with_takeover(Duration::ZERO, &resumed));
    }
}
