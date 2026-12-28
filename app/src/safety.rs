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

/// Double-Escape confirmation window (1000 ms).
pub const DOUBLE_ESCAPE_WINDOW_MS: u64 = 1000;

/// High-byte prefix for QuickShot's synthetic mouse events.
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

/// Recognizes QuickShot's injected mouse events (`(dwExtraInfo & 0xff000000) == 0xb4000000`).
pub fn is_synthetic_mouse_extra_info(extra: usize) -> bool {
    (extra & SYNTHETIC_MOUSE_TAG_MASK) == SYNTHETIC_MOUSE_TAG_PREFIX
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleEscapeOutcome {
    Armed,
    Triggered,
}

/// Double-Escape kill-switch state machine.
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

static MONITOR_FAILED: AtomicBool = AtomicBool::new(false);
pub fn monitor_available() -> bool {
    !MONITOR_FAILED.load(Ordering::Acquire)
}
fn monitoring_failed(reason: &str) {
    MONITOR_FAILED.store(true, Ordering::Release);
    trigger_takeover(reason);
}

pub fn start_hooks() {
    if HOOKS_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if thread::Builder::new()
        .name("quickshot-safety-hooks".into())
        .spawn(|| unsafe {
            let kb_hook: HHOOK =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), None, 0)
                    .unwrap_or_default();
            let ms_hook: HHOOK =
                SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0).unwrap_or_default();
            if kb_hook.0.is_null() || ms_hook.0.is_null() {
                monitoring_failed("Global input monitoring unavailable. Restart QuickShot.");
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            monitoring_failed("Input monitoring stopped");
        })
        .is_err()
    {
        monitoring_failed("Unable to start input monitoring");
    }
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
    !monitor_available() || TAKEOVER_TRIGGERED.load(Ordering::SeqCst)
}

pub fn trigger_takeover(reason: &str) {
    TAKEOVER_TRIGGERED.store(true, Ordering::SeqCst);
    crate::cursor_cloak::notify_physical_mouse_input();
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
    if !monitor_available(){return}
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
        if info.flags.0 & 0x10 == 0 && info.dwExtraInfo != synthetic_keyboard_tag()
            && matches!(w_param.0 as u32,WM_KEYDOWN|WM_SYSKEYDOWN) {
            // Only a manual boundary. Never send the key, scan code or modifiers.
            if !matches!(info.vkCode, 0x1b | 0x77) {
                crate::brain::workflow::manual();
                if PHYSICAL_MOUSE_ENABLED.load(Ordering::Relaxed)
                    && MONITOR_PHYSICAL_MOUSE.swap(false, Ordering::SeqCst)
                {
                    trigger_takeover("Physical keyboard input");
                }
            }
        }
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
                    TAKEOVER_TRIGGERED.store(true, Ordering::SeqCst);
                    crate::cursor_cloak::notify_physical_mouse_input();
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
                | windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP
                | WM_LBUTTONDOWN
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
                | WM_XBUTTONDOWN
        )
    {
        let info = &*(l_param.0 as *const MSLLHOOKSTRUCT);
        // LLMHF_INJECTED = 0x01; QuickShot synthetic mouse tag prefix = 0xB4000000
        let is_injected =
            (info.flags & 0x01) != 0 || is_synthetic_mouse_extra_info(info.dwExtraInfo);
        if !is_injected {
            crate::brain::workflow::pointer(w_param.0 as u32,info.pt.x,info.pt.y);
        }
        if !is_injected && PHYSICAL_MOUSE_ENABLED.load(Ordering::Relaxed) {
            // Only hand over the cursor on physical mouse input when the user opts in;
            // otherwise Double-Escape is the sole handoff trigger so AI runs uninterrupted.
            // Button-up from Send or Approve is not a mouse movement. It must
            // not uncloak the Windows pointer after the worker has resumed.
            if w_param.0 as u32 != windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP
                && MONITOR_PHYSICAL_MOUSE.load(Ordering::Relaxed)
            {
                MONITOR_PHYSICAL_MOUSE.store(false, Ordering::SeqCst);
                TAKEOVER_TRIGGERED.store(true, Ordering::SeqCst);
                crate::cursor_cloak::notify_physical_mouse_input();
                if let Ok(mut slot) = reason_slot().try_lock() {
                    *slot = Some("Physical mouse input — instant handoff".to_string());
                }
            }
        }
    }
    CallNextHookEx(None, n_code, w_param, l_param)
}

/// Evaluates whether an incoming ActionCommand is safe, needs caution, or requires
/// explicit human confirmation before execution. Treats screen text as untrusted.
pub(crate) mod targets;

pub fn assess_risk(
    cmd: &ActionCommand,
    foreground_title: &str,
    matched_element: Option<&UiElement>,
) -> RiskAssessment {
    let win_lower = foreground_title.to_ascii_lowercase();

    match cmd {
        ActionCommand::ClearLastText => RiskAssessment {
            level: RiskLevel::HighRisk, reason: "Confirm removal from the same unchanged text field".into()
        },
        ActionCommand::VisualClick { label, .. } => {
            let low = label.to_ascii_lowercase();
            let title_low = foreground_title.to_ascii_lowercase();
            let sensitive_terms = [
                "password", "passwd", "passcode", "credential", "login", "log in", "sign in",
                "signin", "sign-in", "log-in", "cvv", "cvc", "credit card", "debit card",
                "bank", "wire", "billing", "payment", "checkout", "place order", "purchase",
                "auth", "2fa", "mfa", "otp", "token", "secret", "api key", "ssn",
                "account", "security", "permission", "admin", "uac", "uninstall",
            ];
            let has_sensitive = targets::visual("", foreground_title, label)
                || sensitive_terms.iter().any(|t| contains_phrase(&low, t))
                || ["password", "credential", "payment", "checkout", "sign in", "log in", "uac"]
                    .iter()
                    .any(|t| contains_phrase(&title_low, t));
            if let Some(verb) = find_risky_click_verb(label) {
                RiskAssessment {
                    level: RiskLevel::HighRisk,
                    reason: format!("Visual coordinate click on “{label}” contains high-risk action \"{verb}\""),
                }
            } else if has_sensitive {
                RiskAssessment {
                    level: RiskLevel::HighRisk,
                    reason: format!("Visual coordinate click on “{label}” targets a sensitive surface"),
                }
            } else {
                RiskAssessment {
                    level: RiskLevel::Caution,
                    reason: format!("Visual coordinate click on “{label}”"),
                }
            }
        },
        ActionCommand::ExcelCutRange { .. } => RiskAssessment {
            level: RiskLevel::HighRisk, reason: "Confirm the exact Excel cells before cutting to the clipboard".into()
        },
        ActionCommand::ExcelClearLast => RiskAssessment {
            level: RiskLevel::HighRisk, reason: "Confirm the exact Excel range before clearing its contents".into()
        },
        ActionCommand::ExcelClearRange { range, .. } => RiskAssessment {
            level: RiskLevel::HighRisk,
            reason: format!("Confirm clearing explicit Excel range {range}"),
        },
        ActionCommand::ExcelStatus | ActionCommand::GuideCircle { .. }
        | ActionCommand::GuideBox { .. }
        | ActionCommand::GuideNote { .. } | ActionCommand::GuideArrow { .. }
        | ActionCommand::ClearOverlay
        | ActionCommand::InspectPage { .. }
        | ActionCommand::InspectUi
        | ActionCommand::DomInspect
        | ActionCommand::ListWindows
        | ActionCommand::MoveCursor { .. }
        | ActionCommand::Stop => RiskAssessment {
            level: RiskLevel::Safe,
            reason: "Visual overlay or read-only action".to_string(),
        },

        ActionCommand::Hotkey { keys, .. } => {
            let norm: Vec<String> = keys
                .iter()
                .map(|k| match k.trim().to_ascii_lowercase().as_str() {
                    "control" => "ctrl".into(),
                    "menu" => "alt".into(),
                    "cmd" | "meta" | "super" | "windows" | "lwin" | "rwin" => "win".into(),
                    other => other.to_owned(),
                })
                .collect();
            let joined = norm.join("+");
            if norm.iter().any(|k| k == "delete" || k == "del")
                || (norm.iter().any(|k| k == "ctrl")
                    && norm.iter().any(|k| k == "shift")
                    && norm.iter().any(|k| k == "w" || k == "q"))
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
            );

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

        ActionCommand::PriceFilter { .. } => RiskAssessment {
            level: RiskLevel::Caution,
            reason: "Changing price filters on the current web page".into(),
        },
        ActionCommand::SearchWindows{..} | ActionCommand::DismissWindowsSearch | ActionCommand::BlenderGeneral | ActionCommand::BlenderTask{..}
        | ActionCommand::OpenApp { .. }
        | ActionCommand::ExcelSelectBlank | ActionCommand::ExcelSelectRange { .. } | ActionCommand::SelectChromeProfile { .. } | ActionCommand::LearnedClick { .. } | ActionCommand::DragBetween { .. } | ActionCommand::LocalFile { .. } | ActionCommand::DrawPicture { .. } | ActionCommand::EditPicture {..}
        | ActionCommand::OpenFolder { .. }
        | ActionCommand::FocusWindow { .. } => RiskAssessment {
            level: RiskLevel::Caution,
            reason: "Opening or switching the foreground application".into(),
        },
        ActionCommand::FillTable { headers, rows, .. } => {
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
            for cell in headers.iter().chain(rows.iter().flat_map(|r| r.iter())) {
                let lower = cell.to_ascii_lowercase();
                for pat in dangerous_patterns {
                    if lower.contains(pat) {
                        return RiskAssessment {
                            level: RiskLevel::HighRisk,
                            reason: format!(
                                "Table cell contains sensitive pattern \"{}\"",
                                pat.trim()
                            ),
                        };
                    }
                }
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Populating structured table in active window".to_string(),
            }
        }

        ActionCommand::OpenUrl { .. } => RiskAssessment {
            level: RiskLevel::Caution,
            reason: "Opening HTTPS address in browser".into(),
        },
        ActionCommand::CloseTab | ActionCommand::CloseWindow { .. } => RiskAssessment {
            level: RiskLevel::Caution,
            reason: "Closing verified tab or application window".into(),
        },
        ActionCommand::NewTab => {
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Animated cursor click on tab or window button".into(),
            }
        }
        ActionCommand::NewTabSearch { query } | ActionCommand::BrowserSearch { query } | ActionCommand::OpenSearchResult { query, .. } => {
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
        ActionCommand::ClickTarget { name }
        | ActionCommand::RightClickTarget { name }
        | ActionCommand::DoubleClickTarget { name } => {
            let target_name = matched_element.map_or(name.as_str(), |el| el.name.as_str());
            let lower = targets::words(target_name);
            if let Some(verb) = find_risky_click_verb(&lower) {
                return RiskAssessment {
                    level: RiskLevel::HighRisk,
                    reason: format!(
                        "UI element \"{}\" contains high-risk action \"{}\"",
                        target_name, verb
                    ),
                };
            }
            if matched_element.is_some() {
                if let Some(verb) = find_risky_click_verb(&name.to_ascii_lowercase()) {
                    return RiskAssessment {
                        level: RiskLevel::HighRisk,
                        reason: format!(
                            "UI target \"{}\" contains high-risk action \"{}\"",
                            name, verb
                        ),
                    };
                }
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Clicking native accessibility control".to_string(),
            }
        }
        ActionCommand::ClickElement { .. }
        | ActionCommand::RightClickElement { .. }
        | ActionCommand::DoubleClickElement { .. } => {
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
        ActionCommand::ManageWindow { .. } => RiskAssessment {
            level: RiskLevel::Safe,
            reason: "Non-destructive window arrangement".to_string(),
        },
        ActionCommand::Zoom { .. } => RiskAssessment {
            level: RiskLevel::Safe,
            reason: "Non-destructive view zoom".to_string(),
        },
        ActionCommand::DomClick { label, .. } => {
            if let Some(l) = label.as_deref() {
                if let Some(verb) = find_risky_click_verb(&l.to_ascii_lowercase()) {
                    return RiskAssessment {
                        level: RiskLevel::HighRisk,
                        reason: format!("DOM click label contains high-risk action \"{}\"", verb),
                    };
                }
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Click interactive DOM element".to_string(),
            }
        }
        ActionCommand::DomType { submit:Some(true), .. } => RiskAssessment {
            level: RiskLevel::HighRisk, reason: "Send this form to the current website?".into()
        },
        ActionCommand::DomType { text, .. } => {
            let low = text.to_ascii_lowercase();
            let sensitive = ["password", "passwd", "cvv", "credit card", "ssn", "api_key", "sk-", "bearer "]
                .iter()
                .any(|p| low.contains(p));
            if sensitive {
                return RiskAssessment {
                    level: RiskLevel::HighRisk,
                    reason: "DOM typing contains potentially sensitive text".to_string(),
                };
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Type text into DOM element".to_string(),
            }
        }
        ActionCommand::DomSelect { .. } => RiskAssessment {
            level: RiskLevel::Caution,
            reason: "Select option in DOM element".to_string(),
        },
        ActionCommand::Drag {
            from_label,
            to_label,
            ..
        } => {
            let combined = format!(
                "{} {}",
                from_label.as_deref().unwrap_or(""),
                to_label.as_deref().unwrap_or("")
            );
            if let Some(verb) = find_risky_click_verb(&combined) {
                return RiskAssessment {
                    level: RiskLevel::HighRisk,
                    reason: format!("Drag target contains high-risk action \"{}\"", verb),
                };
            }
            RiskAssessment {
                level: RiskLevel::Caution,
                reason: "Drag on desktop".to_string(),
            }
        }
    }
}

fn contains_phrase(text: &str, phrase: &str) -> bool {
    let hay = text.as_bytes();
    let needle = phrase.as_bytes();
    if needle.is_empty() || needle.len() > hay.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric();
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if &hay[i..i + needle.len()] == needle {
            let left_ok = i == 0 || !is_word(hay[i - 1]);
            let right_ok = i + needle.len() == hay.len() || !is_word(hay[i + needle.len()]);
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn find_risky_click_verb(text: &str) -> Option<&'static str> {
    let low = targets::words(text);
    let risky = [
        "confirm order",
        "place order",
        "confirm purchase",
        "wipe",
        "allow access",
        "shut down",
        "checkout",
        "uninstall",
        "purchase",
        "transfer",
        "delete",
        "remove",
        "erase",
        "submit",
        "restart",
        "send",
        "pay",
        "buy",
    ];
    for kw in risky {
        if contains_phrase(&low, kw) {
            return Some(kw);
        }
    }
    if contains_phrase(&low, "format") {
        let mut stripped = low.clone();
        for benign in [
            "format painter",
            "format cells",
            "conditional formatting",
            "number format",
            "format shape",
            "format options",
            "text format",
            "font format",
        ] {
            stripped = stripped.replace(benign, " ");
        }
        if contains_phrase(&stripped, "format") {
            return Some("format");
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
        for keys in [vec!["cmd"," r "],vec!["meta","r"],vec![" delete "],vec!["ctrl","shift"," del "],vec!["control","shift","w"]] {
            let cmd=ActionCommand::Hotkey{keys:keys.into_iter().map(String::from).collect(),window_id:None};
            assert_eq!(assess_risk(&cmd,"Browser",None).level,RiskLevel::HighRisk);
        }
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
        let cmd = ActionCommand::ClickElement { element_id: 4, snapshot_id: None };
        assert_eq!(
            assess_risk(&cmd, "Gmail - Chrome", Some(&el)).level,
            RiskLevel::HighRisk
        );
        assert_eq!(
            assess_risk(&ActionCommand::DomInspect, "Chrome", None).level,
            RiskLevel::Safe
        );
        assert_eq!(
            assess_risk(&ActionCommand::DomClick { node_id: 3, snapshot_id: None, label: Some("Delete item".into()) }, "Chrome", None).level,
            RiskLevel::HighRisk
        );
        assert_eq!(
            assess_risk(&ActionCommand::DomClick { node_id: 3, snapshot_id: None, label: Some("Search".into()) }, "Chrome", None).level,
            RiskLevel::Caution
        );
        assert_eq!(
            assess_risk(&ActionCommand::DomType { node_id: 5, text: "password123".into(), snapshot_id: None, submit: None }, "Chrome", None).level,
            RiskLevel::HighRisk
        );
        assert_eq!(
            assess_risk(&ActionCommand::DomSelect { node_id: 6, value: "EUR".into(), snapshot_id: None }, "Chrome", None).level,
            RiskLevel::Caution
        );
        // Whole-word risky verb & benign UI formatting exclusions
        assert_eq!(find_risky_click_verb("format painter"), None);
        assert_eq!(find_risky_click_verb("format cells"), None);
        assert_eq!(find_risky_click_verb("number format"), None);
        assert_eq!(find_risky_click_verb("display settings"), None); // substring "pay" / "display"
        assert_eq!(find_risky_click_verb("format drive D:"), Some("format"));
        assert_eq!(find_risky_click_verb("place order"), Some("place order"));
        assert_eq!(find_risky_click_verb("wire transfer"), Some("transfer"));
        assert_eq!(find_risky_click_verb("checkout now"), Some("checkout"));
        // VisualClick is Caution on benign labels, HighRisk on sensitive/destructive labels
        assert_eq!(
            assess_risk(&ActionCommand::VisualClick { x: 500.0, y: 300.0, label: "OK".into() }, "AutoCAD", None).level,
            RiskLevel::Caution
        );
        assert_eq!(
            assess_risk(&ActionCommand::VisualClick { x: 500.0, y: 300.0, label: "Delete Layer".into() }, "AutoCAD", None).level,
            RiskLevel::HighRisk
        );
        assert_eq!(
            assess_risk(&ActionCommand::VisualClick { x: 500.0, y: 300.0, label: "Password field".into() }, "App", None).level,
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

    #[test]
    fn test_windows_super_hotkey_and_excel_range_risk() {
        for key in ["windows", "super", "win", "lwin"] {
            let cmd = ActionCommand::Hotkey {
                keys: vec![key.into(), "r".into()],
                window_id: None,
            };
            assert_eq!(assess_risk(&cmd, "Desktop", None).level, RiskLevel::HighRisk, "{key}");
        }
        assert_eq!(
            assess_risk(
                &ActionCommand::ExcelClearRange { range: "A1:A100".into(), window_id: None },
                "Book1 - Excel",
                None
            ).level,
            RiskLevel::HighRisk
        );
        assert_eq!(
            assess_risk(
                &ActionCommand::ExcelSelectRange { range: "D1".into(), window_id: None },
                "Book1 - Excel",
                None
            ).level,
            RiskLevel::Caution
        );
        assert_eq!(
            assess_risk(
                &ActionCommand::ManageWindow {
                    op: "fit".into(),
                    dx: None,
                    dy: None,
                    x: None,
                    y: None,
                    width: None,
                    height: None,
                    window_id: None,
                    title: None,
                },
                "FilmCraft",
                None
            ).level,
            RiskLevel::Safe
        );
        assert_eq!(
            assess_risk(
                &ActionCommand::Zoom {
                    direction: "in".into(),
                    steps: Some(2),
                    window_id: None,
                },
                "Chrome",
                None
            ).level,
            RiskLevel::Safe
        );
    }
}
    #[cfg(test)]
    #[test]
    fn audit_submit_must_require_confirmation() {
        let cmd = ActionCommand::DomType {
            node_id: 1,
            text: "Sample".into(),
            submit: Some(true),
            snapshot_id: Some("dom:1".into()),
        };
        assert!(assess_risk(&cmd, "Demo - Google Chrome", None).level == RiskLevel::HighRisk);
    }

