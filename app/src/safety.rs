use crate::protocol::{ActionCommand, RiskAssessment, RiskLevel, UiElement};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage, HHOOK,
    KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
    WM_XBUTTONDOWN,
};

/// Double-Escape confirmation window.
pub const DOUBLE_ESCAPE_WINDOW_MS: u64 = 1000;

/// High-byte prefix for synthetic mouse events.
pub const SYNTHETIC_MOUSE_TAG_PREFIX: usize = 0xB400_0000;
pub const SYNTHETIC_MOUSE_TAG_MASK: usize = 0xFF00_0000;

static SYNTHETIC_KB_TAG: OnceLock<usize> = OnceLock::new();

/// Per-process random nonzero `dwExtraInfo` tag for synthetic keyboard input.
pub fn synthetic_keyboard_tag() -> usize {
    *SYNTHETIC_KB_TAG.get_or_init(|| {
        let mut x = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        x ^= Instant::now().elapsed().as_nanos() as u64;
        x ^= (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let stack_addr = &x as *const u64 as u64;
        x ^= stack_addr;
        // SplitMix64 mixing
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let val = z.wrapping_add(1);
        if val == 0 {
            1
        } else {
            val as usize
        }
    })
}

/// Synthetic mouse `dwExtraInfo` tag carrying the `0xB400_0000` high-byte prefix.
pub fn synthetic_mouse_tag() -> usize {
    SYNTHETIC_MOUSE_TAG_PREFIX | (synthetic_keyboard_tag() & 0x00FF_FFFF)
}

/// Recognizes injected mouse events (`(dwExtraInfo & 0xff000000) == 0xb4000000`).
pub fn is_synthetic_mouse_extra_info(extra: usize) -> bool {
    (extra & SYNTHETIC_MOUSE_TAG_MASK) == SYNTHETIC_MOUSE_TAG_PREFIX
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleEscapeOutcome {
    Armed,
    Triggered,
}

/// Double-Escape state machine.
#[derive(Debug, Clone)]
pub struct DoubleEscapeTracker {
    window_ms: u64,
    first_escape_ms: Option<u64>,
}

impl DoubleEscapeTracker {
    pub const fn new(window_ms: u64) -> Self {
        Self {
            window_ms,
            first_escape_ms: None,
        }
    }

    pub fn reset(&mut self) {
        self.first_escape_ms = None;
    }

    pub fn on_escape(&mut self, now_ms: u64) -> DoubleEscapeOutcome {
        if let Some(first) = self.first_escape_ms {
            if now_ms > first && now_ms - first <= self.window_ms {
                self.first_escape_ms = None;
                return DoubleEscapeOutcome::Triggered;
            }
        }
        self.first_escape_ms = Some(now_ms);
        DoubleEscapeOutcome::Armed
    }
}

/// Unwraps 32-bit `KBDLLHOOKSTRUCT.time` against `GetTickCount64()`.
fn unwrap_hook_timestamp_ms(event_time: u32) -> u64 {
    let tick = unsafe { GetTickCount64() };
    let delta = (tick as u32).wrapping_sub(event_time) as i32 as i64;
    tick.wrapping_sub(delta as u64)
}

static PHYSICAL_F8: AtomicBool = AtomicBool::new(false);

pub fn push_to_talk_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F8};
    PHYSICAL_F8.load(Ordering::Acquire) && unsafe { GetAsyncKeyState(VK_F8.0 as i32) < 0 }
}

static DOUBLE_ESC_ENABLED: AtomicBool = AtomicBool::new(true);
static PHYSICAL_MOUSE_ENABLED: AtomicBool = AtomicBool::new(true);
static MONITOR_PHYSICAL_MOUSE: AtomicBool = AtomicBool::new(false);
static TAKEOVER_TRIGGERED: AtomicBool = AtomicBool::new(false);

static DOUBLE_ESC_TRACKER: OnceLock<Mutex<DoubleEscapeTracker>> = OnceLock::new();
static TAKEOVER_REASON: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static HOOKS_STARTED: AtomicBool = AtomicBool::new(false);

fn double_esc_slot() -> &'static Mutex<DoubleEscapeTracker> {
    DOUBLE_ESC_TRACKER.get_or_init(|| Mutex::new(DoubleEscapeTracker::new(DOUBLE_ESCAPE_WINDOW_MS)))
}

fn reason_slot() -> &'static Mutex<Option<String>> {
    TAKEOVER_REASON.get_or_init(|| Mutex::new(None))
}

pub fn start_hooks() {
    if HOOKS_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::Builder::new()
        .name("skydive-safety-hooks".into())
        .spawn(|| unsafe {
            let kb_hook: HHOOK =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), None, 0)
                    .unwrap_or_default();
            let ms_hook: HHOOK =
                SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0).unwrap_or_default();
            let _keep = (kb_hook, ms_hook);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
}

pub fn set_double_esc_enabled(enabled: bool) {
    DOUBLE_ESC_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn set_physical_mouse_enabled(enabled: bool) {
    PHYSICAL_MOUSE_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn arm_physical_mouse_monitor(armed: bool) {
    MONITOR_PHYSICAL_MOUSE.store(armed, Ordering::SeqCst);
}

pub fn is_takeover_triggered() -> bool {
    TAKEOVER_TRIGGERED.load(Ordering::SeqCst)
}

pub fn trigger_takeover(reason: &str) {
    TAKEOVER_TRIGGERED.store(true, Ordering::SeqCst);
    if let Ok(mut guard) = reason_slot().try_lock() {
        *guard = Some(reason.to_string());
    }
}

pub fn take_takeover_reason() -> Option<String> {
    if !TAKEOVER_TRIGGERED.load(Ordering::SeqCst) {
        return None;
    }
    if let Ok(mut guard) = reason_slot().lock() {
        guard.take()
    } else {
        Some("Emergency takeover triggered".to_string())
    }
}

pub fn clear_takeover() {
    TAKEOVER_TRIGGERED.store(false, Ordering::SeqCst);
    if let Ok(mut tracker) = double_esc_slot().try_lock() {
        tracker.reset();
    }
    if let Ok(mut guard) = reason_slot().try_lock() {
        *guard = None;
    }
}

unsafe extern "system" fn keyboard_hook_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0 {
        let info = &*(l_param.0 as *const KBDLLHOOKSTRUCT);
        if info.vkCode == windows::Win32::UI::Input::KeyboardAndMouse::VK_F8.0 as u32
            && info.flags.0 & 0x10 == 0
            && info.dwExtraInfo != synthetic_keyboard_tag()
        {
            PHYSICAL_F8.store(
                matches!(w_param.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN),
                Ordering::Release,
            );
        }
    }
    if n_code >= 0 && DOUBLE_ESC_ENABLED.load(Ordering::Relaxed) {
        let msg = w_param.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            let info = &*(l_param.0 as *const KBDLLHOOKSTRUCT);
            let is_injected =
                (info.flags.0 & 0x10) != 0 || info.dwExtraInfo == synthetic_keyboard_tag();
            if !is_injected && info.vkCode == VK_ESCAPE.0 as u32 {
                let t = unwrap_hook_timestamp_ms(info.time);
                let triggered = if let Ok(mut tracker) = double_esc_slot().try_lock() {
                    tracker.on_escape(t) == DoubleEscapeOutcome::Triggered
                } else {
                    false
                };
                if triggered {
                    crate::cursor_cloak::notify_physical_mouse_input();
                    TAKEOVER_TRIGGERED.store(true, Ordering::SeqCst);
                    if let Ok(mut slot) = reason_slot().try_lock() {
                        *slot = Some("Double-Escape kill switch pressed".to_string());
                    }
                }
            }
        }
    }
    CallNextHookEx(None, n_code, w_param, l_param)
}

unsafe extern "system" fn mouse_hook_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0
        && matches!(
            w_param.0 as u32,
            WM_MOUSEMOVE
                | WM_LBUTTONDOWN
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
                | WM_XBUTTONDOWN
        )
    {
        let info = &*(l_param.0 as *const MSLLHOOKSTRUCT);
        // LLMHF_INJECTED = 0x01; Synthetic mouse tag prefix = 0xB4000000
        let is_injected =
            (info.flags & 0x01) != 0 || is_synthetic_mouse_extra_info(info.dwExtraInfo);
        if !is_injected && PHYSICAL_MOUSE_ENABLED.load(Ordering::Relaxed) {
            // Only hand over the cursor on physical mouse input when the user opts in;
            // otherwise Double-Escape is the sole handoff trigger so AI runs uninterrupted.
            crate::cursor_cloak::notify_physical_mouse_input();
            if w_param.0 as u32 == WM_MOUSEMOVE
                && MONITOR_PHYSICAL_MOUSE.load(Ordering::Relaxed)
            {
                MONITOR_PHYSICAL_MOUSE.store(false, Ordering::SeqCst);
                TAKEOVER_TRIGGERED.store(true, Ordering::SeqCst);
                if let Ok(mut slot) = reason_slot().try_lock() {
                    *slot = Some("Physical mouse moved — instant handoff".to_string());
                }
            }
        }
    }
    CallNextHookEx(None, n_code, w_param, l_param)
}

/// Evaluates whether an incoming ActionCommand is safe, needs caution, or requires
/// explicit human confirmation before execution. Treats screen text as untrusted.
pub fn assess_risk(
    cmd: &ActionCommand,
    foreground_title: &str,
    matched_element: Option<&UiElement>,
) -> RiskAssessment {
    let win_lower = foreground_title.to_ascii_lowercase();

    match cmd {
        ActionCommand::GuideCircle { .. }
        | ActionCommand::GuideBox { .. }
        | ActionCommand::GuideArrow { .. }
        | ActionCommand::ClearOverlay
        | ActionCommand::InspectUi
        | ActionCommand::ListWindows
        | ActionCommand::MoveCursor { .. }
        | ActionCommand::Stop => RiskAssessment {
            level: RiskLevel::Safe,
            reason: "Visual overlay or read-only action".to_string(),
        },

        ActionCommand::Hotkey { keys, .. } => {
            let norm: Vec<String> = keys.iter().map(|k| k.to_ascii_lowercase()).collect();
            let joined = norm.join("+");
            if norm.iter().any(|k| k == "delete" || k == "del")
                || (norm.contains(&"alt".to_string()) && norm.contains(&"f4".to_string()))
                || ((norm.contains(&"win".to_string()) || norm.contains(&"super".to_string()))
                    && norm.contains(&"r".to_string()))
                || (norm.contains(&"ctrl".to_string())
                    && norm.contains(&"shift".to_string())
                    && norm.iter().any(|k| k == "del" || k == "delete"))
            {
                return RiskAssessment {
                    level: RiskLevel::HighRisk,
                    reason: format!("Sensitive hotkey ({}) can delete or close apps", joined),
                };
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: format!("Keyboard shortcut ({})", joined),
            }
        }

        ActionCommand::TypeText {
            text, press_enter, ..
        } => {
            let lower = text.to_ascii_lowercase();
            let dangerous_patterns = [
                "rm ",
                "rm -rf",
                "del ",
                "remove-item",
                "format ",
                "shutdown",
                "drop table",
                "sudo ",
                "password",
                "credit card",
                "cvv",
                "wire transfer",
            ];
            for pat in dangerous_patterns {
                if lower.contains(pat) {
                    return RiskAssessment {
                        level: RiskLevel::HighRisk,
                        reason: format!("Text contains sensitive pattern \"{}\"", pat.trim()),
                    };
                }
            }

            if press_enter.unwrap_or(false) {
                let sensitive_windows = [
                    "powershell",
                    "cmd",
                    "command prompt",
                    "terminal",
                    "gmail",
                    "outlook",
                    "mail",
                    "whatsapp",
                    "slack",
                    "discord",
                    "checkout",
                    "payment",
                    "bank",
                    "stripe",
                    "paypal",
                ];
                for kw in sensitive_windows {
                    if win_lower.contains(kw) {
                        return RiskAssessment {
                            level: RiskLevel::HighRisk,
                            reason: format!(
                                "Pressing Enter in sensitive window matching \"{}\"",
                                kw
                            ),
                        };
                    }
                }
            }

            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Typing into active desktop window".to_string(),
            }
        }

        ActionCommand::Click { label, .. }
        | ActionCommand::DoubleClick { label, .. }
        | ActionCommand::RightClick { label, .. } => {
            let combined = format!(
                "{} {}",
                label.as_deref().unwrap_or(""),
                matched_element.map(|e| e.name.as_str()).unwrap_or("")
            )
            .to_ascii_lowercase();

            if let Some(verb) = find_risky_click_verb(&combined) {
                return RiskAssessment {
                    level: RiskLevel::HighRisk,
                    reason: format!("Target label contains high-risk action \"{}\"", verb),
                };
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Mouse click on desktop".to_string(),
            }
        }

        ActionCommand::OpenApp { .. }
        | ActionCommand::OpenFolder { .. }
        | ActionCommand::FocusWindow { .. } => RiskAssessment {
            level: RiskLevel::Caution,
            reason: "Opening or switching the foreground application".into(),
        },
        ActionCommand::OpenUrl { .. } => RiskAssessment {
            level: RiskLevel::HighRisk,
            reason: "Confirm the HTTPS address before opening it in your browser".into(),
        },
        ActionCommand::NewTab | ActionCommand::CloseTab | ActionCommand::CloseWindow { .. } => {
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Animated cursor click on tab or window button".into(),
            }
        }
        ActionCommand::BrowserSearch { query } => {
            let lower = query.to_ascii_lowercase();
            let dangerous_patterns = [
                "rm ",
                "rm -rf",
                "del ",
                "remove-item",
                "format ",
                "shutdown",
                "drop table",
                "sudo ",
                "password",
                "credit card",
                "cvv",
                "wire transfer",
            ];
            for pat in dangerous_patterns {
                if lower.contains(pat) {
                    return RiskAssessment {
                        level: RiskLevel::HighRisk,
                        reason: format!("Search query contains sensitive pattern \"{}\"", pat.trim()),
                    };
                }
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Animated browser search".into(),
            }
        }
        ActionCommand::BatchActions { .. } => RiskAssessment {
            level: RiskLevel::HighRisk,
            reason: "Each step must be evaluated separately".into(),
        },
        ActionCommand::ClickTarget { .. } | ActionCommand::ClickElement { .. } => {
            if let Some(el) = matched_element {
                let lower = el.name.to_ascii_lowercase();
                if let Some(verb) = find_risky_click_verb(&lower) {
                    return RiskAssessment {
                        level: RiskLevel::HighRisk,
                        reason: format!(
                            "UI element \"{}\" contains high-risk action \"{}\"",
                            el.name, verb
                        ),
                    };
                }
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Clicking native accessibility control".to_string(),
            }
        }

        ActionCommand::Scroll { .. } => RiskAssessment {
            level: RiskLevel::Caution,
            reason: "Scrolling desktop window".to_string(),
        },
    }
}

fn find_risky_click_verb(text: &str) -> Option<&'static str> {
    let risky = [
        "confirm order",
        "shut down",
        "uninstall",
        "purchase",
        "delete",
        "remove",
        "erase",
        "format",
        "submit",
        "restart",
        "send",
        "pay",
        "buy",
    ];
    for kw in risky {
        if text.contains(kw) {
            return Some(kw);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_guide_actions_are_safe() {
        let cmd = ActionCommand::GuideCircle {
            x: 500.0,
            y: 500.0,
            radius: Some(40.0),
            label: Some("Delete button".into()),
            color: None,
        };
        assert_eq!(assess_risk(&cmd, "PowerShell", None).level, RiskLevel::Safe);
    }

    #[test]
    fn test_high_risk_hotkeys() {
        let del = ActionCommand::Hotkey {
            keys: vec!["delete".into()],
            window_id: None,
        };
        assert_eq!(
            assess_risk(&del, "Explorer", None).level,
            RiskLevel::HighRisk
        );

        let alt_f4 = ActionCommand::Hotkey {
            keys: vec!["alt".into(), "f4".into()],
            window_id: None,
        };
        assert_eq!(
            assess_risk(&alt_f4, "Notepad", None).level,
            RiskLevel::HighRisk
        );

        let copy = ActionCommand::Hotkey {
            keys: vec!["ctrl".into(), "c".into()],
            window_id: None,
        };
        assert_eq!(
            assess_risk(&copy, "Notepad", None).level,
            RiskLevel::Caution
        );
    }

    #[test]
    fn test_high_risk_typing_and_sensitive_windows() {
        let rm = ActionCommand::TypeText {
            text: "rm -rf /tmp/test".into(),
            press_enter: Some(false),
            window_id: None,
        };
        assert_eq!(assess_risk(&rm, "Notepad", None).level, RiskLevel::HighRisk);

        let enter_shell = ActionCommand::TypeText {
            text: "dir".into(),
            press_enter: Some(true),
            window_id: None,
        };
        assert_eq!(
            assess_risk(&enter_shell, "Windows PowerShell", None).level,
            RiskLevel::HighRisk
        );

        let normal_note = ActionCommand::TypeText {
            text: "hello world".into(),
            press_enter: Some(true),
            window_id: None,
        };
        assert_eq!(
            assess_risk(&normal_note, "Untitled - Notepad", None).level,
            RiskLevel::Caution
        );
    }

    #[test]
    fn test_high_risk_click_element() {
        let el = UiElement {
            id: 4,
            role: "Button".into(),
            name: "Send Email".into(),
            x: 100.0,
            y: 100.0,
            w: 80.0,
            h: 30.0,
        };
        let cmd = ActionCommand::ClickElement { element_id: 4 };
        assert_eq!(
            assess_risk(&cmd, "Gmail - Chrome", Some(&el)).level,
            RiskLevel::HighRisk
        );
    }

    #[test]
    fn test_synthetic_tags_and_double_escape() {
        let kb1 = synthetic_keyboard_tag();
        let kb2 = synthetic_keyboard_tag();
        assert_ne!(kb1, 0);
        assert_eq!(kb1, kb2);

        let mouse_tag = synthetic_mouse_tag();
        assert!(is_synthetic_mouse_extra_info(mouse_tag));
        assert!(!is_synthetic_mouse_extra_info(0));

        let mut tracker = DoubleEscapeTracker::new(DOUBLE_ESCAPE_WINDOW_MS);
        assert_eq!(tracker.on_escape(1000), DoubleEscapeOutcome::Armed);
        // Same timestamp should re-arm, not trigger (`now > first`)
        assert_eq!(tracker.on_escape(1000), DoubleEscapeOutcome::Armed);
        // Within 1000 ms triggers and resets
        assert_eq!(tracker.on_escape(2000), DoubleEscapeOutcome::Triggered);
        // After trigger, next press arms again
        assert_eq!(tracker.on_escape(2100), DoubleEscapeOutcome::Armed);
        // Beyond 1000 ms re-arms instead of triggering
        assert_eq!(tracker.on_escape(3101), DoubleEscapeOutcome::Armed);
        assert_eq!(tracker.on_escape(3600), DoubleEscapeOutcome::Triggered);
    }
}
