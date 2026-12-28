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
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};

pub struct ExecResult {
    pub message: String,
    pub was_os_input: bool,
    pub interrupted: bool,
    pub lookup_miss: bool,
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
            lookup_miss: false,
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
            lookup_miss: false,
            t4_os_accepted: None,
            t5_verified: None,
            new_window: None,
        }
    }

    // Partial SendInput batches must never be considered safe to replay.
    fn after_input(mut self, accepted: Option<Instant>, attempted: bool) -> Self {
        self.was_os_input |= attempted || accepted.is_some();
        self.t4_os_accepted = self.t4_os_accepted.or(accepted);
        self
    }

    fn cancelled() -> Self {
        Self {
            message: "Input cancelled by session stop".into(),
            was_os_input: true,
            interrupted: true,
            lookup_miss: false,
            t4_os_accepted: None,
            t5_verified: None,
            new_window: None,
        }
    }
}

#[test]
fn partial_input_never_looks_like_a_preflight_refusal() {
    let at = Instant::now();
    let r = ExecResult::failed("interrupted").after_input(Some(at), false);
    assert!(r.was_os_input && r.interrupted && r.t5_verified.is_none());
    assert_eq!(r.t4_os_accepted,Some(at));
    assert!(ExecResult::failed("rejected").after_input(None,true).was_os_input);
    assert!(!ExecResult::failed("blocked").after_input(None,false).was_os_input);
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
    notice_owner: Option<&WindowIdentity>,
    target: Option<&crate::protocol::UiElement>,
    editable_focus: Option<&FocusedEditable>,
    approved_cross_window_dest: Option<isize>,
    allow_continue_paint: bool,
    launch_search: bool,
    new_tab_search: bool,
    cdp_port: Option<u16>,
) -> ExecResult {
    let wrong_window = || {
        expected_window
            .is_none_or(|w| crate::native::verify_window_or_owned_foreground(w).is_err())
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
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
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
        ActionCommand::GuideNote { x,y,title,body,path,color } => {
            match overlay.guide_note((*x,*y),title,body,path,color) {
                Ok(()) => ExecResult::ok_guide("Animated screen guide queued. No app input."),
                Err(msg) => ExecResult::failed(msg),
            }
        }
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
        ActionCommand::DomInspect => {
            ExecResult::ok_guide("DOM inspection requires a validated dispatch context")
        }
        ActionCommand::DomClick { .. }
        | ActionCommand::DomType { .. }
        | ActionCommand::DomSelect { .. }
        | ActionCommand::ExcelStatus | ActionCommand::ExcelSelectBlank | ActionCommand::ExcelClearLast
        | ActionCommand::ExcelSelectRange { .. } | ActionCommand::ExcelClearRange { .. } | ActionCommand::ExcelCutRange { .. }
        | ActionCommand::ClearLastText =>
            ExecResult::failed("This edit requires a validated dispatch context"),
        ActionCommand::SelectChromeProfile{..} | ActionCommand::LearnedClick{..}=>ExecResult::failed("Missing verified workflow target"),
        ActionCommand::DragBetween{from,to}=>{
            if control_mode==ControlMode::GuideOnly{return ExecResult::ok_guide(cmd.summary())}
            let Some(win)=expected_window else {return ExecResult::failed("No bound drag window")};
            let result=(||->Result<Instant,String>{
                crate::native::verify_window_foreground(win)?;
                let source=crate::a11y::resolve_target(from)?;
                let destination=crate::a11y::resolve_target(to)?;
                let center=|e:&crate::protocol::UiElement|{let (x,y)=e.center();norm_to_screen(x,y,sw,sh)};
                let points=[center(&source),center(&destination)];
                if points[0]==points[1]{return Err("Drag needs two distinct controls".into())}
                drag_path(win,&points,guard,speed_mode,overlay,sw,sh,Some((&source,&destination)))
            })();
            match result {
                Ok(t)=>ExecResult{message:"Drag sent. Inspect the destination.".into(),was_os_input:true,
                    interrupted:false,lookup_miss:false,t4_os_accepted:Some(t),t5_verified:None,new_window:None},
                Err(e)=>ExecResult::failed(e)
            }
        }
        ActionCommand::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            from_label,
            to_label,
            ..
        } => {
            let start = norm_to_screen(*from_x, *from_y, sw, sh);
            let end = norm_to_screen(*to_x, *to_y, sw, sh);
            if control_mode == ControlMode::GuideOnly {
                overlay.add_arrow(
                    start.0 as f32,
                    start.1 as f32,
                    end.0 as f32,
                    end.1 as f32,
                    from_label.clone().or_else(|| to_label.clone()),
                );
                return ExecResult::ok_guide(cmd.summary());
            }
            let Some(win) = expected_window else {
                return ExecResult::failed("No bound drag window");
            };
            if start == end {
                return ExecResult::failed("Drag needs two distinct points");
            }
            let result = (|| -> Result<Instant, String> {
                crate::native::verify_window_foreground(win)?;
                crate::a11y::validate_point(win.hwnd, start.0, start.1)?;
                if let Some(dest_hwnd) = approved_cross_window_dest {
                    drag_cross_window(
                        win,
                        dest_hwnd,
                        start,
                        end,
                        guard,
                        speed_mode,
                        overlay,
                        sw,
                        sh,
                    )
                } else {
                    // Within-window drag MUST NOT silently escalate to cross-window drop.
                    crate::a11y::validate_point(win.hwnd, end.0, end.1)?;
                    drag_path(win, &[start, end], guard, speed_mode, overlay, sw, sh, None)
                }
            })();
            match result {
                Ok(t) => ExecResult {
                    message: format!(
                        "Drag sent from ({}, {}) to ({}, {}). Inspect the destination.",
                        start.0, start.1, end.0, end.1
                    ),
                    was_os_input: true,
                    interrupted: false,
                    lookup_miss: false,
                    t4_os_accepted: Some(t),
                    t5_verified: None,
                    new_window: None,
                },
                Err(e) => ExecResult::failed(e),
            }
        }
        ActionCommand::MoveCursor { x, y } => {
            let px = norm_to_screen(*x, *y, sw, sh);
            let from_px = current_os_cursor_pos(sw, sh);
            let (duration, easing) = visual_glide_plan(from_px, px, speed_mode);
            overlay.start_cursor_flight_from(from_px, px, duration, easing);
            ExecResult::ok_guide("Moved overlay only")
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

            if target.is_none() {
                return ExecResult::failed("No verified control for click");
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
                if let Err(reason) = crate::a11y::verify_at(expected_hwnd, target, Some(px)) {
                    return ExecResult::failed(reason);
                }
                if guard.stopped() {
                    return ExecResult::cancelled();
                }
            } else {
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
            if wrong_window() {
                return changed();
            }
            match cmd {
                ActionCommand::Click { .. } => {
                    if let Some(owner) = notice_owner {
                        if !expected_window.zip(target).is_some_and(|(dialog,button)|
                            crate::a11y::modal::still_active(owner,dialog)
                            && crate::a11y::modal::verified_notice(dialog,&button.name)) {
                            return ExecResult::failed("Dialog changed before confirmation");
                        }
                    }
                    let release = match checked_down(expected_hwnd, px, guard, MOUSEEVENTF_LEFTDOWN) {
                        Ok(release) => release,
                        Err(e) => return ExecResult::failed(e),
                    };
                    thread::sleep(Duration::from_millis(25));
                    if release.finish().is_err() {
                        return rejected();
                    }
                    overlay.trigger_click_fx(px);
                }
                ActionCommand::DoubleClick { .. } => {
                    for click in 0..2 {
                        if wrong_window() {
                            return changed();
                        }
                        if click == 1 {
                            if let Some(target) = target {
                                if let Err(e) = crate::a11y::verify_at(expected_hwnd, target, Some(px)) {
                                    return ExecResult::failed(e);
                                }
                            }
                        }
                        if guard.stopped() {
                            return ExecResult::cancelled();
                        }
                        let release = match checked_down(expected_hwnd, px, guard, MOUSEEVENTF_LEFTDOWN)
                        {
                            Ok(release) => release,
                            Err(e) => return ExecResult::failed(e),
                        };
                        thread::sleep(Duration::from_millis(20));
                        if release.finish().is_err() {
                            return rejected();
                        }
                        thread::sleep(Duration::from_millis(55));
                    }
                    overlay.trigger_click_fx(px);
                }
                ActionCommand::RightClick { .. } => {
                    let release = match checked_down(expected_hwnd, px, guard, MOUSEEVENTF_RIGHTDOWN) {
                        Ok(release) => release,
                        Err(e) => return ExecResult::failed(e),
                    };
                    thread::sleep(Duration::from_millis(25));
                    if release.finish().is_err() {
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
                lookup_miss: false,
                t4_os_accepted: Some(now),
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::VisualClick { x, y, label } => {
            let px = norm_to_screen(*x, *y, sw, sh);
            if control_mode == ControlMode::GuideOnly {
                let from_px = current_os_cursor_pos(sw, sh);
                let (flight_dur, easing) = plan_for(px);
                overlay.start_cursor_flight_from(from_px, px, flight_dur, easing);
                let tag = if label.trim().is_empty() {
                    "Click here".to_string()
                } else {
                    label.trim().to_string()
                };
                overlay.add_circle(px, 44.0, Some(tag), Some("cyan"));
                return ExecResult::ok_guide(format!(
                    "Guide Only: highlighted ({}, {}) instead of clicking",
                    px.0, px.1
                ));
            }
            if wrong_window() {
                return changed();
            }
            if let Err(reason) = crate::a11y::validate_point(expected_hwnd, px.0, px.1) {
                return ExecResult::failed(reason);
            }
            overlay.add_target_box(
                (px.0 - 24) as f32,
                (px.1 - 24) as f32,
                48.0,
                48.0,
                Some(label.trim().to_string()),
                Some("amber"),
                Duration::from_millis(1400),
            );
            if let Err(err) = glide_mouse_to(px, speed_mode, overlay, guard, sw, sh) {
                return err;
            }
            if guard.stopped() {
                return ExecResult::cancelled();
            }
            if wrong_window() {
                return changed();
            }
            if let Err(reason) = crate::a11y::validate_point(expected_hwnd, px.0, px.1) {
                return ExecResult::failed(reason);
            }
            if !move_mouse_abs(px.0, px.1, sw, sh) {
                return rejected();
            }
            if guard.stopped() {
                return ExecResult::cancelled();
            }
            if wrong_window() {
                return changed();
            }
            let Some(win)=expected_window else {return changed()};
            let is_browser = crate::native::is_browser_process(&win.process);
            if !crate::native::verify_window_id_foreground(&win.window_id)
                .is_ok_and(|v| !is_browser || v.title == win.title)
                || crate::a11y::validate_point(expected_hwnd, px.0, px.1).is_err()
                || guard.stopped()
            {
                return changed();
            }
            thread::sleep(Duration::from_millis(35));
            if guard.stopped() {
                return ExecResult::cancelled();
            }
            if wrong_window() {
                return changed();
            }
            let before_crop = crate::capture::capture_region_bgra(px.0, px.1, 48).ok();
            let release = match checked_down(expected_hwnd, px, guard, MOUSEEVENTF_LEFTDOWN) {
                Ok(release) => release,
                Err(e) => return ExecResult::failed(e),
            };
            thread::sleep(Duration::from_millis(25));
            if release.finish().is_err() {
                return rejected();
            }
            overlay.trigger_click_fx(px);
            let accepted_at = Instant::now();
            // 300 ms settle for non-UIA surface redraw before capturing after-click crop.
            for _ in 0..12 {
                if guard.stopped() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            let after_crop = crate::capture::capture_region_bgra(px.0, px.1, 48).ok();
            let diff_note = match (before_crop.as_ref(), after_crop.as_ref()) {
                (Some(before), Some(after)) => {
                    let diff = crate::capture::compare_crops(before, after);
                    if diff.visually_changed {
                        format!(
                            "target region pixels changed ({:.1}%, {}/{} px), semantic effect unverified",
                            diff.changed_ratio * 100.0,
                            diff.changed_pixels,
                            diff.total_pixels
                        )
                    } else {
                        format!(
                            "target region appeared unchanged ({}/{} px), effect unverified",
                            diff.changed_pixels, diff.total_pixels
                        )
                    }
                }
                _ => "visual diff unavailable, effect unverified".to_string(),
            };
            // Always report t5_verified: None (verified: false) because pixel comparison cannot prove semantic UI state.
            ExecResult {
                message: format!(
                    "Visual click sent on \"{}\" at ({}, {}); {}",
                    label.trim(),
                    px.0,
                    px.1,
                    diff_note
                ),
                was_os_input: true,
                interrupted: false,
                lookup_miss: false,
                t4_os_accepted: Some(accepted_at),
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::Scroll { x, y, delta_y, .. } => {
            let px = match (x, y) {
                (Some(nx), Some(ny)) => norm_to_screen(*nx, *ny, sw, sh),
                _ => crate::a11y::window_interior_center(expected_hwnd)
                    .unwrap_or_else(|| norm_to_screen(500.0, 500.0, sw, sh)),
            };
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
            if let Err(reason) = crate::a11y::validate_point(expected_hwnd, px.0, px.1) {
                return ExecResult::failed(reason);
            }
            if !move_mouse_abs(px.0, px.1, sw, sh) {
                return rejected();
            }
            let (step_delta, notches) = scroll_wheel_notches(*delta_y);
            let mut t4 = None;
            for n in 0..notches {
                if guard.stopped() {
                    return ExecResult::cancelled().after_input(t4,false);
                }
                if wrong_window() {
                    return changed().after_input(t4,false);
                }
                if !send_mouse_wheel(step_delta) {
                    return rejected().after_input(t4,true);
                }
                t4.get_or_insert_with(Instant::now);
                if n + 1 < notches {
                    let delay_ms = scroll_step_delay_ms(*delta_y);
                    if delta_y.saturating_abs() >= 30 {
                        let mut waited = 0u64;
                        while waited < delay_ms {
                            let slice = (delay_ms - waited).min(30);
                            thread::sleep(Duration::from_millis(slice));
                            waited += slice;
                            if guard.stopped() {
                                return ExecResult::cancelled().after_input(t4, false);
                            }
                            if wrong_window() {
                                return changed().after_input(t4, false);
                            }
                        }
                    } else {
                        thread::sleep(Duration::from_millis(delay_ms));
                    }
                }
            }
            overlay.add_ripple(px, (56, 189, 248));
            ExecResult {
                message: format!(
                    "Scrolled {} ({} notch{}) at ({}, {})",
                    delta_y,
                    notches,
                    if notches == 1 { "" } else { "es" },
                    px.0,
                    px.1
                ),
                was_os_input: true,
                interrupted: false,
                lookup_miss: false,
                t4_os_accepted: t4,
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
                return ExecResult::ok_guide(cmd.summary());
            }
            let Some(focus_target) = editable_focus else {
                return ExecResult::failed("Refused to type without verified editable focus");
            };
            if focus_target.role == "DataItem" {
                if guard.stopped() || wrong_window() { return changed(); }
                if let Err(reason) = crate::a11y::fill_excel_cell(focus_target, text, guard) {
                    return ExecResult::failed(reason);
                }
                // Excel commits directly. A synthetic Enter would move the selection.
                let now = Instant::now();
                return ExecResult {
                    message: "Excel cell value committed and verified".into(),
                    was_os_input: true, interrupted: false, lookup_miss: false,
                    t4_os_accepted: None, t5_verified: Some(now), new_window: None,
                };
            }
            let candidate=crate::a11y::text_edit::begin(focus_target,text,press_enter.unwrap_or(false));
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
                4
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
                    return ExecResult::cancelled().after_input(t4,false);
                }
                if wrong_window() {
                    return changed().after_input(t4,false);
                }
                if let Err(reason) = crate::a11y::verify_editable_still_focused(focus_target) {
                    let mut failure = ExecResult::failed(reason);
                    failure.t4_os_accepted = t4;
                    failure.was_os_input = t4.is_some();
                    return failure;
                }
                events.clear();
                for c in chars.by_ref().take(chunk) {
                    for &unit in c.encode_utf16(&mut [0; 2]).iter() {
                        events.extend(unicode_pair(unit));
                    }
                }
                if guard.stopped() || wrong_window() {return changed().after_input(t4,false);}
                if !send_text_events(&events) {
                    return rejected().after_input(t4,true);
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
                    return ExecResult::cancelled().after_input(t4,false);
                }
                if wrong_window() {
                    return changed().after_input(t4,false);
                }
                if let Err(reason) = crate::a11y::verify_editable_still_focused(focus_target) {
                    let mut failure = ExecResult::failed(reason);
                    failure.t4_os_accepted = t4;
                    failure.was_os_input = t4.is_some();
                    return failure;
                }
                if guard.stopped() || wrong_window() {return changed().after_input(t4,false);}
                if !send_vk(VK_RETURN, false) {
                    return rejected().after_input(t4,true);
                }
                t4.get_or_insert_with(Instant::now);
                thread::sleep(Duration::from_millis(12));
                if !send_vk(VK_RETURN, true) {
                    let _ = send_vk(VK_RETURN, true);
                    return rejected().after_input(t4,true);
                }
            }
            let verified=candidate.is_some_and(|id| crate::a11y::text_edit::record(id,focus_target,text,guard));
            let now = Instant::now();
            ExecResult {
                message: if verified {format!("Verified insertion of {} characters in the focused field", char_count)}
                    else {format!("Sent {} characters. Destination value unverified.", char_count)},
                was_os_input: true,
                interrupted: false,
                lookup_miss: false,
                t4_os_accepted: t4.or(Some(now)),
                t5_verified: verified.then_some(now),
                new_window: None,
            }
        }
        ActionCommand::FillTable {
            styled,
            headers,
            rows,
            start_x,
            start_y,
            ..
        } => {
            if control_mode == ControlMode::GuideOnly {
                let total = rows.len() + usize::from(!headers.is_empty());
                return ExecResult::ok_guide(format!("Guide Only: would fill {total}-row table"));
            }
            let matrix = match crate::protocol::validate_table_matrix(headers, rows) {
                Ok(m) => m,
                Err(e) => return ExecResult::failed(e),
            };
            let Some(win) = expected_window else {
                return ExecResult::failed("No target window bound for fill_table");
            };
            if let Err(e) = crate::native::verify_window_foreground(win) {
                return ExecResult::failed(e);
            }
            if !win.process.eq_ignore_ascii_case("excel.exe") {
                return ExecResult::failed("Table entry requires Excel with verifiable cell readback. No keys sent.");
            }
            if start_x.is_some() || start_y.is_some() {
                return ExecResult::failed("Select the first blank Excel cell before filling. Coordinate starts are disabled.");
            }
            match crate::a11y::fill_excel_table(win, &matrix, *styled, !headers.is_empty(), guard) {
                Ok(msg) => {
                    let now = Instant::now();
                    ExecResult {
                        message: msg,
                        was_os_input: true,
                        interrupted: false,
                        lookup_miss: false,
                        t4_os_accepted: None,
                        t5_verified: Some(now),
                        new_window: None,
                    }
                }
                Err(e) => ExecResult::failed(e),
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
            let clip_verb = clipboard_hotkey_verb(keys);
            if clip_verb.is_some() {
                overlay.set_cursor_style(AiCursorStyle::Copy);
            } else if keys.len() == 2 && keys.iter().any(|k| k.eq_ignore_ascii_case("v"))
                && keys.iter().any(|k| k.eq_ignore_ascii_case("ctrl") || k.eq_ignore_ascii_case("control")) {
                overlay.set_cursor_style(AiCursorStyle::Paste);
            }
            let before_clip_seq = clip_verb.map(|_| clipboard_sequence_number());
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
            if let (Some(verb), Some(before_seq)) = (clip_verb, before_clip_seq) {
                let mut updated = false;
                for _ in 0..9 {
                    if guard.stopped() {
                        break;
                    }
                    if clipboard_sequence_number() != before_seq {
                        updated = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                let excel_cut = verb == "Cut" && expected_window
                    .is_some_and(|w| w.process.eq_ignore_ascii_case("excel.exe"));
                return ExecResult {
                    message: if updated && excel_cut {
                        "Excel clipboard changed. Source removal unverified. Use excel_cut_range to check cut mode.".into()
                    } else if updated {
                        format!("Checked · {verb} to clipboard")
                    } else {
                        format!(
                            "Sent hotkey {} · clipboard unchanged (state_unchanged)",
                            keys.join("+")
                        )
                    },
                    was_os_input: true,
                    interrupted: false,
                    lookup_miss: false,
                    t4_os_accepted: Some(now),
                    t5_verified: (updated && !excel_cut).then(Instant::now),
                    new_window: None,
                };
            }
            ExecResult {
                message: format!("Sent hotkey {}. Result unverified. Inspect before claiming a change.", keys.join("+")),
                was_os_input: true,
                interrupted: false,
                lookup_miss: false,
                t4_os_accepted: Some(now),
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::Zoom {
            direction,
            steps,
            ..
        } => {
            let dir = direction.trim().to_ascii_lowercase();
            let (style, key_vk, label) = match dir.as_str() {
                "in" => (AiCursorStyle::ZoomIn, VIRTUAL_KEY(0xBB), "Zoom in"),
                "out" => (AiCursorStyle::ZoomOut, VIRTUAL_KEY(0xBD), "Zoom out"),
                "reset" => (AiCursorStyle::Normal, VIRTUAL_KEY(b'0' as u16), "Reset zoom"),
                _ => return ExecResult::failed("Zoom direction must be in, out, or reset"),
            };
            let count = if dir == "reset" {
                1usize
            } else {
                steps.unwrap_or(1).clamp(1, 5) as usize
            };
            let center = crate::a11y::window_interior_center(expected_hwnd)
                .unwrap_or_else(|| norm_to_screen(500.0, 500.0, sw, sh));
            if control_mode == ControlMode::GuideOnly {
                let from_px = current_os_cursor_pos(sw, sh);
                let (flight_dur, easing) = plan_for(center);
                overlay.set_cursor_style(style);
                overlay.start_cursor_flight_from(from_px, center, flight_dur, easing);
                overlay.add_circle(center, 36.0, Some(label.into()), Some("cyan"));
                return ExecResult::ok_guide(format!("Guide only · {}", cmd.summary()));
            }
            if wrong_window() {
                return changed();
            }
            if let Err(err) = glide_with_style(center, speed_mode, overlay, guard, sw, sh, style) {
                return err;
            }
            struct ResetZoomStyle<'a>(&'a OverlayHandle);
            impl Drop for ResetZoomStyle<'_> {
                fn drop(&mut self) {
                    self.0.set_cursor_style(AiCursorStyle::Normal);
                }
            }
            let _reset = ResetZoomStyle(overlay);
            overlay.set_cursor_style(style);
            let mut t4 = None;
            for i in 0..count {
                if guard.stopped() {
                    return ExecResult::cancelled().after_input(t4,false);
                }
                if wrong_window() {
                    return changed().after_input(t4,false);
                }
                if !send_vk(VK_CONTROL, false) {
                    return rejected().after_input(t4,true);
                }
                t4.get_or_insert_with(Instant::now);
                thread::sleep(Duration::from_millis(12));
                if guard.stopped() || wrong_window() {
                    let _ = send_vk(VK_CONTROL, true);
                    return (if guard.stopped() {
                        ExecResult::cancelled()
                    } else {
                        changed()
                    }).after_input(t4,true);
                }
                let ok_down = send_vk(key_vk, false);
                thread::sleep(Duration::from_millis(15));
                let ok_up = send_vk(key_vk, true);
                thread::sleep(Duration::from_millis(12));
                let ok_ctrl = send_vk(VK_CONTROL, true);
                if !ok_down || !ok_up || !ok_ctrl {
                    return rejected().after_input(t4,true);
                }
                if i + 1 < count {
                    thread::sleep(Duration::from_millis(45));
                }
            }
            overlay.add_ripple(center, (56, 189, 248));
            ExecResult {
                message: format!(
                    "{label} sent ({count} step{}).",
                    if count == 1 { "" } else { "s" }
                ),
                was_os_input: true,
                interrupted: false,
                lookup_miss: false,
                t4_os_accepted: t4,
                t5_verified: None,
                new_window: None,
            }
        }
        ActionCommand::ManageWindow {
            op,
            dx,
            dy,
            x,
            y,
            width,
            height,
            window_id,
            title,
        } => {
            if control_mode == ControlMode::GuideOnly {
                if let Some(win) = expected_window {
                    if let Ok(geo) = crate::native::inspect_window_geometry(win.hwnd) {
                        overlay.add_circle(
                            geo.anchor_point(),
                            36.0,
                            Some(cmd.summary()),
                            Some("cyan"),
                        );
                    }
                }
                return ExecResult::ok_guide(format!("Guide only · {}", cmd.summary()));
            }
            if guard.stopped() {
                return ExecResult::cancelled();
            }
            if let Some(win) = expected_window {
                if let Ok(geo) = crate::native::inspect_window_geometry(win.hwnd) {
                    if geo.state != "minimized" {
                        let _ = glide_mouse_to(
                            geo.anchor_point(),
                            speed_mode,
                            overlay,
                            guard,
                            sw,
                            sh,
                        );
                        if guard.stopped() {
                            return ExecResult::cancelled();
                        }
                    }
                }
            }
            match crate::native::manage_window(
                expected_window,
                op,
                *dx,
                *dy,
                *x,
                *y,
                *width,
                *height,
                window_id.as_deref(),
                title.as_deref(),
            ) {
                Ok((msg, new_win, t4, verified)) => {
                    crate::a11y::invalidate_cache();
                    ExecResult {
                        message: msg,
                        was_os_input: true,
                        interrupted: false,
                        lookup_miss: false,
                        t4_os_accepted: Some(t4),
                        t5_verified: verified.then(Instant::now),
                        new_window: Some(new_win),
                    }
                }
                Err(reason) => ExecResult::failed(reason),
            }
        }
        ActionCommand::PriceFilter {min,max,currency,site,..} => {
            if control_mode == ControlMode::GuideOnly {
                return ExecResult::ok_guide(format!("Guide only · {}", cmd.summary()));
            }
            let Some(w) = expected_window else {return ExecResult::failed("Missing shopping tab");};
            let accepted = std::cell::Cell::new(None);
            let result = crate::browser_nav::price::apply(w,*min,*max,currency.as_deref(),
                site.as_deref(),speed_mode,overlay,guard,&accepted);
            let t4 = accepted.get();
            match result {
                Ok((message, win)) => ExecResult {
                    message, was_os_input:t4.is_some(), interrupted:false, lookup_miss:false,
                    t4_os_accepted:t4, t5_verified:Some(Instant::now()), new_window:Some(win),
                },
                Err(reason) => ExecResult { was_os_input:t4.is_some(), t4_os_accepted:t4, ..ExecResult::failed(reason) },
            }
        }
        ActionCommand::SearchWindows{..} | ActionCommand::DismissWindowsSearch | ActionCommand::BlenderGeneral | ActionCommand::BlenderTask{..}
        | ActionCommand::OpenApp { .. }
        | ActionCommand::LocalFile { .. } | ActionCommand::DrawPicture { .. } | ActionCommand::EditPicture {..}
        | ActionCommand::OpenFolder { .. }
        | ActionCommand::FocusWindow { .. }
        | ActionCommand::OpenUrl { .. }
        | ActionCommand::NewTab
        | ActionCommand::CloseTab
        | ActionCommand::CloseWindow { .. }
        | ActionCommand::OpenSearchResult { .. }
        | ActionCommand::BrowserSearch { .. } => {
            if control_mode == ControlMode::GuideOnly {
                return ExecResult::ok_guide(format!("Guide only · {}", cmd.summary()));
            }
            let result = match cmd {
                ActionCommand::SearchWindows{app,launch} => crate::app_search::search_windows(app,*launch,speed_mode,overlay,guard)
                    .map(|(message,win,at)|(message,launch.then_some(win),at)),
                ActionCommand::DismissWindowsSearch => expected_window.ok_or_else(||"Missing Windows Search target".to_string())
                    .and_then(|w|crate::app_search::dismiss_search(w,guard))
                    .map(|at|("Windows Search dismissed".into(),None,at)),
                ActionCommand::BlenderTask{spec} => {
                    let Some(win)=expected_window else{return ExecResult::failed("Missing Blender target")};
                    return match crate::native::blender::run(win,spec,guard,speed_mode,overlay){
                        Ok((message,verified))=>ExecResult{message,was_os_input:true,interrupted:false,lookup_miss:false,t4_os_accepted:Some(Instant::now()),t5_verified:verified.then(Instant::now),new_window:crate::native::verify_window_id_foreground(&win.window_id).ok()},
                        Err(e)=>ExecResult::failed(e)
                    }
                }
                ActionCommand::BlenderGeneral => expected_window.ok_or_else(||"Missing Blender editor".to_string())
                    .and_then(|w|crate::native::blender::select_general(w,guard,speed_mode,overlay))
                    .map(|(w,at)|("Selected General. The New File menu closed and the Blender workspace is visible.".into(),Some(w),at)),
                ActionCommand::OpenApp { app } => {
                    crate::app_search::open_app_animated(app, speed_mode, overlay, guard)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::EditPicture {ids,replacement,window_id} => match expected_window {
                    Some(w) if allow_continue_paint && window_id.as_ref()==Some(&w.window_id) =>
                        crate::native::documents::edits::edit(w,ids,replacement,guard,speed_mode,overlay)
                            .map(|(m,w,t)|(m,Some(w),t)),
                    _=>Err("A verified Paint drawing is required before editing.".into()),
                },
                ActionCommand::DrawPicture { subject, strokes } =>
                    crate::native::documents::draw(expected_window, subject, strokes, allow_continue_paint, guard, speed_mode, overlay).map(|(m, w, t)| (m, Some(w), t)),
                ActionCommand::LocalFile { name, select_only } =>
                    crate::native::documents::file(expected_window, name, *select_only, guard).map(|(m,w,t)| (m,Some(w),t)),
                ActionCommand::OpenFolder { path } => {
                    crate::explorer_nav::open_folder_animated(path, expected_window, speed_mode, overlay, guard)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::FocusWindow { window_id, title } => {
                    crate::native::focus_window(guard, window_id.as_deref(), title.as_deref())
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::OpenUrl { url } => {
                    crate::browser_nav::navigate_animated(expected_window, url, true, false, false, speed_mode, overlay, guard, cdp_port)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                ActionCommand::NewTab => {
                    match crate::browser_nav::new_tab_in_window(expected_window, speed_mode, overlay, guard) {
                        Ok((m, w, t, verified)) => {
                            return ExecResult {
                                message: m,
                                was_os_input: true,
                                interrupted: false,
                                lookup_miss: false,
                                t4_os_accepted: Some(t),
                                t5_verified: verified.then(Instant::now),
                                new_window: Some(w),
                            };
                        }
                        Err(e) => Err(e),
                    }
                }
                ActionCommand::CloseTab => {
                    match crate::browser_nav::close_tab_in_window(expected_window, speed_mode, overlay, guard) {
                        Ok((m, w, t, verified)) => {
                            return ExecResult {
                                message: m,
                                was_os_input: true,
                                interrupted: false,
                                lookup_miss: false,
                                t4_os_accepted: Some(t),
                                t5_verified: verified.then(Instant::now),
                                new_window: Some(w),
                            };
                        }
                        Err(e) => Err(e),
                    }
                }
                ActionCommand::CloseWindow { window_id, .. } => {
                    let Some(win) = expected_window.filter(|w| {
                        window_id.as_deref() == Some(w.window_id.as_str())
                    }) else {
                        return ExecResult::failed("Missing verified close target");
                    };
                    crate::browser_nav::close_window_animated(
                        win,
                        speed_mode,
                        overlay,
                        guard,
                    )
                }
                ActionCommand::OpenSearchResult { query, rank } => {
                    match crate::browser_nav::open_search_result(expected_window, query, *rank, speed_mode, overlay, guard) {
                        Ok(Some((m, w, t))) => Ok((m, Some(w), t)),
                        Ok(None) => return ExecResult {
                            lookup_miss: true,
                            ..ExecResult::failed("No matching organic search result found. Check results before retrying.")
                        },
                        Err(e) => Err(e),
                    }
                }
                ActionCommand::BrowserSearch { query } => {
                    crate::browser_nav::navigate_animated(expected_window, query, false, launch_search, new_tab_search, speed_mode, overlay, guard, cdp_port)
                        .map(|(m, w, t)| (m, Some(w), t))
                }
                _ => unreachable!(),
            };
            match result {
                Ok((message, new_win, t4)) => {
                    let mut message=message;
                    let mut evidence=true;
                    if let ActionCommand::BrowserSearch{query}=cmd {
                        let url_ms=t4.elapsed().as_millis();
                        evidence=!guard.stopped() && new_win.as_ref().is_some_and(|w|
                            (0..3).any(|attempt| {
                                if attempt>0 {std::thread::sleep(std::time::Duration::from_millis(100));}
                                !guard.stopped() && crate::native::verify_window_foreground(w).is_ok()
                                    && crate::a11y::has_result(w.hwnd,query)
                            }) && !guard.stopped() && crate::native::verify_window_foreground(w).is_ok());
                        message=if evidence {format!("Search URL confirmed at +{url_ms} ms, visible result link at +{} ms. Inspect before describing results.",t4.elapsed().as_millis())}
                        else{format!("Search URL confirmed at +{url_ms} ms. Results not confirmed. Inspect before retrying.")};
                    }
                    if new_tab_search && matches!(cmd,ActionCommand::BrowserSearch{..}) {
                        message=format!("New tab verified. {message}");
                    }
                    let verified_open_url =
                        matches!(cmd, ActionCommand::OpenUrl { .. }) && message.starts_with("Verified ");
                    ExecResult {
                    message,
                    was_os_input: true,
                    interrupted: false,
                    lookup_miss: false,
                    t4_os_accepted: Some(t4),
                    t5_verified: ((evidence && (matches!(cmd,ActionCommand::OpenUrl{url} if crate::browser_nav::flipkart_query(url).is_some() || crate::inference::listing_url(url).is_some()) || matches!(cmd,ActionCommand::SearchWindows{..}|ActionCommand::BlenderGeneral|ActionCommand::DismissWindowsSearch|ActionCommand::DrawPicture{..}|ActionCommand::EditPicture{..}|ActionCommand::OpenApp{..}|ActionCommand::OpenFolder{..}|
                        ActionCommand::FocusWindow{..}|ActionCommand::CloseWindow{..}|
                        ActionCommand::BrowserSearch{..}|ActionCommand::OpenSearchResult{..})))
                        || verified_open_url).then(Instant::now),
                    new_window: new_win,
                }},
                Err(reason) => ExecResult::failed(reason),
            }
        }
        ActionCommand::NewTabSearch { .. }
        | ActionCommand::BatchActions { .. }
        | ActionCommand::ClickTarget { .. }
        | ActionCommand::RightClickTarget { .. }
        | ActionCommand::DoubleClickTarget { .. } => {
            ExecResult::failed("Unresolved action")
        }
        ActionCommand::ClickElement { element_id, .. }
        | ActionCommand::RightClickElement { element_id, .. }
        | ActionCommand::DoubleClickElement { element_id, .. } => {
            ExecResult::ok_guide(format!("Element #{} must be resolved before execute", element_id))
        }
        ActionCommand::InspectPage { .. } | ActionCommand::InspectUi => ExecResult::ok_guide("UI tree inspection triggered"),
        ActionCommand::ListWindows => ExecResult::ok_guide("Window listing triggered"),
        ActionCommand::Stop => ExecResult {
            message: "Stopped".into(),
            was_os_input: false,
            interrupted: true,
            lookup_miss: false,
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
        (pt.x, pt.y)
    } else {
        norm_to_screen(500., 500., sw, sh)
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
    glide_with_style(target_px, speed_mode, overlay, guard, sw, sh, AiCursorStyle::Normal)
}

pub(crate) fn glide_search_to(
    target_px: (i32, i32),
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
    sw: i32,
    sh: i32,
) -> Result<(), ExecResult> {
    glide_with_style(target_px, speed_mode, overlay, guard, sw, sh, AiCursorStyle::Search)
}

fn glide_with_style(
    target_px: (i32, i32),
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
    sw: i32,
    sh: i32,
    style: AiCursorStyle,
) -> Result<(), ExecResult> {
    let from_px = current_os_cursor_pos(sw, sh);
    let (dur, easing) = visual_glide_plan(from_px, target_px, speed_mode);
    overlay.claim_ai_cursor_for_move(from_px, style);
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

pub(crate) fn drag_path(win:&WindowIdentity,points:&[(i32,i32)],guard:&InputGuard,
    speed:SpeedMode,overlay:&OverlayHandle,sw:i32,sh:i32,
    targets:Option<(&crate::protocol::UiElement,&crate::protocol::UiElement)>)->Result<Instant,String>{
    use windows::Win32::{Foundation::{HWND,RECT},UI::WindowsAndMessaging::GetWindowRect};
    let bounds=||->Result<_,String>{
        let mut r=RECT::default();
        unsafe{GetWindowRect(HWND(win.hwnd as _),&mut r)}.map_err(|_|"Lost drawing window")?;
        Ok((r.left,r.top,r.right,r.bottom))
    };
    let original=bounds()?;
    let check=|(x,y):(i32,i32)|->Result<(),String>{
        if guard.stopped() || bounds()?!=original || !desktop_contains(x,y,sw,sh){return Err("Drag cancelled or window moved".into())}
        crate::a11y::validate_point(win.hwnd,x,y)
    };
    crate::native::verify_window_foreground(win)?;
    for &p in points {
        check(p)?;
    }
    let start = *points.first().ok_or("Empty stroke")?;
    glide_mouse_to(start, speed, overlay, guard, sw, sh).map_err(|e| e.message)?;
    if let Some((a, b)) = targets {
        crate::a11y::verify_target(win.hwnd, a)?;
        crate::a11y::verify_target(win.hwnd, b)?;
    }
    struct Release<'a>(&'a OverlayHandle);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.0.set_cursor_style(AiCursorStyle::Normal);
        }
    }
    check(start)?;
    crate::native::verify_window_foreground(win)?;
    let _style = Release(overlay);
    let held = checked_down(win.hwnd, start, guard, MOUSEEVENTF_LEFTDOWN)?;
    let t = Instant::now();
    overlay.set_cursor_style(AiCursorStyle::Grabbing);
    let stride = match speed {
        SpeedMode::Fast => 10,
        SpeedMode::Balanced => 6,
        SpeedMode::Deliberate => 4,
    };
    let mut prev = start;
    for pair in points.windows(2) {
        let ((x, y), (u, v)) = (pair[0], pair[1]);
        let n = ((u - x).abs().max((v - y).abs()) + stride - 1) / stride;
        for i in 1..=n {
            let p = (x + (u - x) * i / n, y + (v - y) * i / n);
            check(p)?;
            let pos=current_os_cursor_pos(sw,sh);
            if (pos.0-prev.0).abs()>3 || (pos.1-prev.1).abs()>3 {return Err("Physical pointer moved during drag".into())}
            if !move_mouse_abs(p.0,p.1,sw,sh){return Err("Windows rejected drag".into())}
            overlay.start_cursor_flight_from(prev,p,Duration::ZERO,CursorEasing::Smoothstep);
            prev=p;
            thread::sleep(Duration::from_millis(8));
        }
    }
    check(prev)?;
    if let Some((_,end))=targets { crate::a11y::verify_at(win.hwnd,end,Some(prev))?; check(prev)?; }
    held.finish()?;
    Ok(t)
}

fn desktop_contains(x: i32, y: i32, w: i32, h: i32) -> bool {
    let (ox, oy, width, height) = crate::protocol::desktop_geometry();
    (width, height) == (w, h) && (ox..ox + w).contains(&x) && (oy..oy + h).contains(&y)
}
pub(crate) fn move_mouse_abs(px: i32, py: i32, sw: i32, sh: i32) -> bool {
    if !desktop_contains(px,py,sw,sh){return false}
    let (ox,oy)=crate::protocol::desktop_origin();
    let (px,py)=(px-ox,py-oy);
    let abs_x = ((px as f64 / (sw - 1).max(1) as f64) * 65535.0).round() as i32;
    let abs_y = ((py as f64 / (sh - 1).max(1) as f64) * 65535.0).round() as i32;
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: abs_x,
                dy: abs_y,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE
                    | MOUSEEVENTF_ABSOLUTE
                    | windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: synthetic_mouse_tag(),
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

#[must_use]
pub(crate) struct MouseRelease(Option<windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS>);
impl MouseRelease {
    pub(crate) fn finish(mut self) -> Result<(), String> {
        if self.0.is_some_and(send_mouse_flags) {
            self.0 = None;
            Ok(())
        } else {
            // Drop retries a rejected release. Do not continue the gesture.
            Err("Windows rejected mouse up".into())
        }
    }
}
impl Drop for MouseRelease {
    fn drop(&mut self) {
        if let Some(flags) = self.0 {
            for _ in 0..3 {
                if send_mouse_flags(flags) {
                    break;
                }
                thread::sleep(Duration::from_millis(8));
            }
        }
    }
}

pub(crate) fn checked_down(
    expected: isize,
    point: (i32, i32),
    guard: &InputGuard,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) -> Result<MouseRelease, String> {
    if guard.stopped() {
        return Err("Cancelled before mouse down".into());
    }
    let mut pos = POINT::default();
    unsafe { GetCursorPos(&mut pos) }.map_err(|_| "Cursor unavailable")?;
    if (pos.x - point.0).abs() > 1 || (pos.y - point.1).abs() > 1 {
        return Err("Pointer moved before mouse down".into());
    }
    let click = crate::brain::prepare_click(expected, (pos.x, pos.y), flags == MOUSEEVENTF_RIGHTDOWN)?;
    crate::brain::validate_click(expected, (pos.x, pos.y))?;
    if guard.stopped() {
        return Err("Cancelled before mouse down".into());
    }
    if !send_mouse_flags(flags) {
        return Err("Windows rejected mouse down".into());
    }
    let release = MouseRelease(Some(if flags == MOUSEEVENTF_RIGHTDOWN {
        MOUSEEVENTF_RIGHTUP
    } else {
        MOUSEEVENTF_LEFTUP
    }));
    crate::brain::sent(click, (pos.x, pos.y));
    Ok(release)
}

pub(crate) fn send_mouse_flags(
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) -> bool {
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
    let mut flags = if key_up {
        KEYEVENTF_KEYUP
    } else {
        Default::default()
    };
    if matches!(
        vk,
        VK_DELETE
            | VK_HOME
            | VK_END
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_NEXT
            | VK_PRIOR
            | VK_LWIN
    ) {
        flags |= windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_EXTENDEDKEY;
    }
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

#[link(name = "user32")]
extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
}

fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

fn clipboard_hotkey_verb(keys: &[String]) -> Option<&'static str> {
    let norm: Vec<String> = keys
        .iter()
        .map(|k| k.trim().to_ascii_lowercase())
        .collect();
    let is_ctrl = norm.iter().any(|k| k == "ctrl" || k == "control");
    let is_alt = norm.iter().any(|k| k == "alt" || k == "menu");
    let is_shift = norm.iter().any(|k| k == "shift");
    if is_ctrl && !is_alt && !is_shift && norm.len() == 2 {
        if norm.iter().any(|k| k == "c") {
            return Some("Copied");
        }
        if norm.iter().any(|k| k == "x") {
            return Some("Cut");
        }
    }
    None
}

fn scroll_step_delay_ms(delta_y: i32) -> u64 {
    if delta_y.saturating_abs() >= 30 {
        240
    } else {
        18
    }
}

fn scroll_wheel_notches(delta_y: i32) -> (i32, usize) {
    if delta_y == 0 {
        return (-120, 1);
    }
    let sign = if delta_y < 0 { -1 } else { 1 };
    let abs = delta_y.saturating_abs();
    let notches = if abs <= 24 {
        abs.clamp(1, 24) as usize
    } else {
        (abs / 120).clamp(1, 24) as usize
    };
    (sign * 120, notches)
}

fn drag_cross_window(
    source_win: &WindowIdentity,
    approved_dest_hwnd: isize,
    start: (i32, i32),
    end: (i32, i32),
    guard: &InputGuard,
    speed: SpeedMode,
    overlay: &OverlayHandle,
    sw: i32,
    sh: i32,
) -> Result<Instant, String> {
    if guard.stopped()
        || !desktop_contains(start.0, start.1, sw, sh)
        || !desktop_contains(end.0, end.1, sw, sh)
    {
        return Err("Drag endpoints are outside visible desktop bounds".into());
    }
    crate::native::verify_window_foreground(source_win)?;
    crate::a11y::validate_point(source_win.hwnd, start.0, start.1)?;
    if crate::a11y::visible_root_window_at(end.0, end.1) != Some(approved_dest_hwnd) {
        return Err("Drag destination window changed before drag".into());
    }
    glide_mouse_to(start, speed, overlay, guard, sw, sh).map_err(|e| e.message)?;
    if guard.stopped() {
        return Err("Drag cancelled".into());
    }
    crate::native::verify_window_foreground(source_win)?;
    crate::a11y::validate_point(source_win.hwnd, start.0, start.1)?;
    if crate::a11y::visible_root_window_at(end.0, end.1) != Some(approved_dest_hwnd) {
        return Err("Drag destination window changed before mouse-down".into());
    }
    if !move_mouse_abs(start.0, start.1, sw, sh) {
        return Err("Windows rejected drag start".into());
    }
    overlay.set_cursor_style(AiCursorStyle::Grabbing);
    struct ResetStyle<'a>(&'a OverlayHandle);
    impl Drop for ResetStyle<'_> {
        fn drop(&mut self) {
            self.0.set_cursor_style(AiCursorStyle::Normal);
        }
    }
    let _reset = ResetStyle(overlay);
    let release = checked_down(source_win.hwnd, start, guard, MOUSEEVENTF_LEFTDOWN)?;
    let accepted = Instant::now();
    let dist = ((end.0 - start.0) as f64).hypot((end.1 - start.1) as f64);
    let steps = ((dist / 16.0).ceil() as usize).clamp(12, 48);
    let step_delay = match speed {
        SpeedMode::Deliberate => 14,
        SpeedMode::Balanced => 10,
        SpeedMode::Fast => 6,
    };
    let mut prev = start;
    for step in 1..=steps {
        if guard.stopped() {
            let _ = release.finish();
            return Err("Drag cancelled".into());
        }
        let pos = current_os_cursor_pos(sw, sh);
        if (pos.0 - prev.0).abs() > 3 || (pos.1 - prev.1).abs() > 3 {
            let _ = release.finish();
            return Err("Physical pointer moved during drag".into());
        }
        let t = step as f64 / steps as f64;
        let x = (start.0 as f64 + (end.0 - start.0) as f64 * t).round() as i32;
        let y = (start.1 as f64 + (end.1 - start.1) as f64 * t).round() as i32;
        if !move_mouse_abs(x, y, sw, sh) {
            let _ = release.finish();
            return Err("Windows rejected drag move".into());
        }
        overlay.start_cursor_flight_from(prev, (x, y), Duration::ZERO, CursorEasing::Smoothstep);
        prev = (x, y);
        thread::sleep(Duration::from_millis(step_delay));
    }
    if guard.stopped() {
        let _ = release.finish();
        return Err("Drag cancelled".into());
    }
    if crate::a11y::visible_root_window_at(end.0, end.1) != Some(approved_dest_hwnd) {
        let _ = release.finish();
        return Err("Drag destination window changed before release".into());
    }
    thread::sleep(Duration::from_millis(45));
    release.finish().map_err(|_| "Windows rejected drag release".to_string())?;
    overlay.trigger_click_fx(end);
    Ok(accepted)
}

fn parse_vk(key: &str) -> Option<VIRTUAL_KEY> {
    let k = key.trim().to_ascii_lowercase();
    let vk = match k.as_str() {
        "ctrl" | "control" => VK_CONTROL,
        "alt" | "menu" => VK_MENU,
        "shift" => VK_SHIFT,
        "win" | "windows" | "super" | "meta" | "cmd" => VK_LWIN,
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

    #[test]
    fn parse_vk_accepts_windows_and_super_aliases() {
        assert_eq!(parse_vk("windows"), Some(VK_LWIN));
        assert_eq!(parse_vk("Windows"), Some(VK_LWIN));
        assert_eq!(parse_vk("super"), Some(VK_LWIN));
        assert_eq!(parse_vk("win"), Some(VK_LWIN));
        assert_eq!(parse_vk("r"), Some(VIRTUAL_KEY(b'R' as u16)));
    }

    #[test]
    fn scroll_notches_and_clipboard_hotkey_detection() {
        assert_eq!(scroll_wheel_notches(-5), (-120, 5));
        assert_eq!(scroll_wheel_notches(3), (120, 3));
        assert_eq!(scroll_wheel_notches(-600), (-120, 5));
        assert_eq!(scroll_wheel_notches(0), (-120, 1));
        assert_eq!(scroll_step_delay_ms(-5), 18);
        assert_eq!(scroll_step_delay_ms(29), 18);
        assert_eq!(scroll_step_delay_ms(30), 240);
        assert_eq!(scroll_step_delay_ms(-60), 240);
        assert_eq!(scroll_step_delay_ms(-600), 240);
        assert_eq!(scroll_step_delay_ms(i32::MIN), 240);
        assert_eq!(clipboard_hotkey_verb(&["ctrl".into(), "c".into()]), Some("Copied"));
        assert_eq!(clipboard_hotkey_verb(&["Control".into(), "X".into()]), Some("Cut"));
        assert_eq!(clipboard_hotkey_verb(&["ctrl".into(), "a".into()]), None);
        assert_eq!(clipboard_hotkey_verb(&["ctrl".into(), "shift".into(), "c".into()]), None);
    }
}
