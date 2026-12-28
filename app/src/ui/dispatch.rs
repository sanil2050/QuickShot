//! One active job, with per-step approval, cancellation, failure queue drain,
//! target locking, composite foreground checks, and T0..T7 latency timestamps.
use super::*;
use crate::a11y;
use crate::brain::experience::{self,Step};
use crate::native;
use crate::protocol::{LatencyTrace, TraceTimestamps, WindowIdentity};
use ActionCommand as A;

mod plans;
mod navigate;
mod dialog;
const MAX_STEPS: usize = 8;
const MAX_QUEUE: usize = 16;
const MAX_TRACES: usize = 64;

pub(super) struct Tool {
    pub id: String,
    pub name: String,
    pub t0: Instant,
    pub t1_ws_send: Option<Instant>,
    pub t2_gemini_call: Option<Instant>,
}

struct Job {
    request: Option<String>,
    new_tab_search: bool,
    physical: bool,
    review_guard: Option<InputGuard>,
    plan_guard: Option<InputGuard>,
    source: String,
    tool: Option<Tool>,
    recovery: bool,
    commands: Vec<A>,
    observed: Option<WindowIdentity>,
    created: Instant,
    trace: TraceTimestamps,
}

pub(super) enum WorkerEvent {
    Approval(PendingApproval, Sender<bool>, Option<egui::ColorImage>),
    Scan(String, Vec<UiElement>),
    Finished {
        steps: Vec<Step>,
        result: Result<String, String>,
        did_input: bool,
        lookup_miss: bool,
        picker_focused: bool,
        consumed_notice: bool,
        dialog: Option<(WindowIdentity, a11y::modal::ModalReport)>,
        target_window: Option<WindowIdentity>,
        trace: TraceTimestamps,
    },
}

type ScanReply = Result<(String, Vec<UiElement>), String>;
struct Scan {
    rx: Receiver<ScanReply>,
    log: bool,
    copy: bool,
    start: Instant,
}

#[derive(Default)]
pub(super) struct Dispatch {
    active: Option<Job>,
    waiting: VecDeque<Job>,
    decision: Option<Sender<bool>>,
    scan: Option<Scan>,
    bound_window: Option<WindowIdentity>,
    // Keep the owner as well as the prompt. An arbitrary second window of
    // the same process can never become the target of a dialog action.
    pending_dialog: Option<(WindowIdentity, WindowIdentity)>,
    recent_search: Option<(Instant, String, WindowIdentity)>,
    pending_search: Option<String>,
    // Profile selection is a browser state, independent of the input lock.
    profile_pending: bool,
    resumed_at: Option<Instant>,
    cancelled_at: Option<Instant>,
    failed_lock_reason: Option<String>,
    failed_lock_at: Option<Instant>,
    failed_target: Option<WindowIdentity>,
    failed_action: Option<String>,
    last_visual_miss: Option<(String, i32, i32, Instant, u8)>,
    paint_canvas_session: Option<WindowIdentity>,
    plan:Option<plans::Plan>,
    direct_at:Option<Instant>,
    task_state: crate::task_state::TaskReconciler,
    cdp_enabled: bool,
    cdp_port: u16,
    next_trace_id: u64,
    traces: VecDeque<LatencyTrace>,
}

impl Dispatch {
    pub(super) fn set_cdp(&mut self, enabled: bool, port: u16) {
        crate::cdp::invalidate();
        self.cdp_enabled = enabled;
        self.cdp_port = if (1024..=65535).contains(&port) {
            port
        } else {
            9222
        };
    }

    fn reset_after_pause(&mut self, at: Instant) {
        self.resumed_at = Some(at);
        self.cancelled_at = None;
        self.failed_lock_reason = None;
        self.failed_lock_at = None;
        self.failed_target = None;
        self.failed_action = None;
        self.last_visual_miss = None;
        self.paint_canvas_session = None;
        self.task_state.clear();
        self.profile_pending = false;
        self.pending_search = None;
        self.recent_search = None;
        self.bound_window = None;
    }

    pub(super) fn working_context_snapshot(&self, fg: Option<&WindowIdentity>) -> String {
        let mut parts = Vec::new();
        if let Some(ts) = self.task_state.context_summary() {
            parts.push(ts);
        }
        let fmt_win = |label: &str, w: &WindowIdentity| {
            let title: String = w
                .title
                .chars()
                .filter(|c| !c.is_control())
                .take(48)
                .collect();
            format!("{label}: {} \"{title}\" ({})", w.process, w.window_id)
        };
        if let Some(b) = self.bound_window.as_ref() {
            parts.push(fmt_win("Bound", b));
        }
        if let Some(f) = fg {
            let same = self
                .bound_window
                .as_ref()
                .is_some_and(|b| b.window_id == f.window_id);
            if !same {
                parts.push(fmt_win("Foreground", f));
            }
        }
        if let Some(geo_win) = self.bound_window.as_ref().or(fg) {
            if let Ok(geo) = native::inspect_window_geometry(geo_win.hwnd) {
                parts.push(geo.summary_line());
            }
        }
        if let Some((at, q, _)) = self.recent_search.as_ref() {
            if at.elapsed() < Duration::from_secs(300) && !q.trim().is_empty() {
                let sq: String = q.chars().filter(|c| !c.is_control()).take(60).collect();
                parts.push(format!("ActiveSearch: \"{sq}\""));
            }
        }
        parts.join(" | ")
    }
}

#[allow(dead_code)]
pub(crate) const SPARSE_UI_MAX_CONTROLS: usize = 6;

#[derive(Debug, Clone)]
pub(crate) struct VisualClickEligibility<'a> {
    pub process: &'a str,
    pub window_title: &'a str,
    pub label: &'a str,
    pub user_request: Option<&'a str>,
    pub point_in_client_bounds: bool,
    pub point_unobstructed: bool,
    pub is_password_or_secure: bool,
    pub has_uia_control_at_point: bool,
    #[allow(dead_code)]
    pub client_uia_control_count: usize,
}

pub(crate) fn is_sensitive_visual_target(process: &str, window_title: &str, label: &str) -> bool {
    crate::safety::targets::visual(process, window_title, label)
}

fn tokenize_alnum(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn named_in_request(request:Option<&str>,label:&str)->bool{
    if !has_active_non_negated_request(request){return false}
    let words=tokenize_alnum(request.unwrap_or_default());
    let target=tokenize_alnum(label);
    !target.is_empty() && words.windows(target.len()).any(|part|part==target)
}
fn visual_click_grounded(
    from_ocr: bool,
    review: bool,
    bridge: bool,
    process: &str,
    title: &str,
    label: &str,
    risk_level: RiskLevel,
    user_request: Option<&str>,
) -> bool {
    from_ocr
        || (!review
            && !bridge
            && !native::is_browser_process(process)
            && risk_level != RiskLevel::HighRisk
            && !is_sensitive_visual_target(process, title, label)
            && has_active_non_negated_request(user_request))
}

fn visual_needs_review(level:RiskLevel,grounded:bool,bridge:bool,review:bool)->bool{
    !grounded || bridge || review || level==RiskLevel::HighRisk
}

fn normalize_visual_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for c in text.chars() {
        if c.is_alphanumeric() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn is_browser_nav_signin_allowed(
    process: &str,
    window_title: &str,
    label: &str,
    is_password_or_secure: bool,
    user_request: Option<&str>,
) -> bool {
    native::is_browser_process(process)
        && !crate::safety::targets::custom_text(process, window_title)
        && !is_password_or_secure
        && matches!(
            normalize_visual_words(label).as_str(),
            "sign in" | "signin" | "log in" | "login"
        )
        && has_active_non_negated_request(user_request)
}

fn can_auto_rebind_transient_lock(
    reason: &str,
    locked_at: Option<Instant>,
    cancelled_at: Option<Instant>,
    profile_pending: bool,
    source: &str,
    now: Instant,
) -> bool {
    if cancelled_at.is_some() || profile_pending || source == "Reviewed plan" {
        return false;
    }
    let Some(at) = locked_at else {
        return false;
    };
    if now.saturating_duration_since(at) < Duration::from_secs(4) {
        return false;
    }
    let r = reason.to_ascii_lowercase();
    r.contains("foreground changed") || r.contains("no external foreground window")
}

fn has_active_non_negated_request(user_request: Option<&str>) -> bool {
    let Some(req) = user_request.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let req_lower = req.replace('’', "'").to_ascii_lowercase();
    if ["don't", "do not", "won't", "can't", "shouldn't"]
        .iter()
        .any(|neg| req_lower.contains(neg))
    {
        return false;
    }
    let req_tokens = tokenize_alnum(req);
    if req_tokens.is_empty() {
        return false;
    }
    const NEGATION_TOKENS: &[&str] = &[
        "dont", "not", "never", "avoid", "cancel", "stop", "skip", "without", "no",
    ];
    !req_tokens
        .iter()
        .any(|t| NEGATION_TOKENS.contains(&t.as_str()))
}

pub(crate) fn evaluate_visual_click_eligibility(
    input: &VisualClickEligibility<'_>,
) -> Result<(), &'static str> {
    if input.is_password_or_secure
        || is_sensitive_visual_target(input.process, input.window_title, input.label)
    {
        return Err("Visual click is blocked on password or secure fields.");
    }
    if input.label.trim().is_empty() {
        return Err("Visual click requires a non-empty target label.");
    }
    if !input.point_in_client_bounds {
        return Err("Visual click point is outside the bound window's visible client area.");
    }
    if !input.point_unobstructed {
        return Err("Visual click point is covered by another window.");
    }
    if input.has_uia_control_at_point {
        return Err(
            "An accessible control exists at that point. Use click_target or click_element instead.",
        );
    }
    if !has_active_non_negated_request(input.user_request) {
        return Err("Visual click requires an active non-negated user request.");
    }
    Ok(())
}

fn is_pre_input_browser_refusal(msg: &str) -> bool {
    msg.starts_with("Site search stopped before input:")
        || matches!(
            msg,
            "Cannot verify the expected browser page"
                | "Paired tab and foreground browser disagree"
                | "Focus the paired website tab"
                | "Repeated site field failures."
                | "No unique empty search field"
                | "No unique same-origin search form"
                | "Could not locate browser address or search bar"
                | "File Manager is an application."
        )
}

fn is_explicit_delete_request(req: &str) -> bool {
    req.to_lowercase()
        .split(|c: char| !c.is_alphabetic())
        .any(|t| matches!(t, "remove" | "erase" | "delete" | "clear" | "cut" | "backspace"))
}

fn is_risky_modal_dialog(window_title: &str, button_name: &str) -> bool {
    let hay = format!("{} {}", window_title, button_name).to_ascii_lowercase();
    const RISKY_TERMS: &[&str] = &[
        "unsaved",
        "don't save",
        "dont save",
        "save",
        "discard",
        "delete",
        "remove",
        "overwrite",
        "replace",
        "format",
        "uninstall",
        "install",
        "permission",
        "security",
        "restart",
        "shutdown",
        "shut down",
        "confirm",
        "submit",
        "send",
        "pay",
    ];
    if RISKY_TERMS.iter().any(|kw| {
        if kw.contains(' ') || kw.contains('\'') {
            hay.contains(kw)
        } else {
            tokenize_alnum(&hay).iter().any(|t| t == kw)
        }
    }) {
        return true;
    }
    let btn = button_name.trim().to_ascii_lowercase();
    !matches!(
        btn.as_str(),
        "ok" | "apply" | "close" | "cancel" | "later" | "got it" | "continue" | "next" | "done" | "dismiss"
    )
}

/// Returns `true` when `live` is the same QuickShot-owned untitled Paint window
/// that a prior verified `DrawPicture` created or drew on (tolerating Windows 11
/// Paint's modified `"*Untitled - Paint"` marker on an already-owned untitled canvas).
fn is_same_paint_session(session: &WindowIdentity, live: &WindowIdentity) -> bool {
    if session.window_id != live.window_id
        || !session.process.eq_ignore_ascii_case("mspaint.exe")
        || !live.process.eq_ignore_ascii_case("mspaint.exe")
    {
        return false;
    }
    let norm_untitled = |t: &str| {
        let trimmed = t.trim();
        let low = trimmed.to_ascii_lowercase();
        let doc = low
            .strip_suffix(" - paint")
            .or_else(|| low.strip_suffix(" – paint"))
            .unwrap_or(&low)
            .trim()
            .trim_start_matches('*')
            .trim_end_matches('*')
            .trim();
        doc == "untitled"
            && !doc.contains('*')
            && !trimmed.contains('.')
            && !trimmed.contains('/')
            && !trimmed.contains('\\')
    };
    norm_untitled(&session.title) && norm_untitled(&live.title)
}

fn recovery_target_still_valid(
    action: &str,
    win_alive: bool,
    win_foreground: bool,
    hud_foreground: bool,
) -> bool {
    if !win_alive {
        return false;
    }
    if action == "manage_window" {
        return win_foreground || hud_foreground;
    }
    win_foreground
}

fn rewrite_chrome_drag(
    hit_code: i32,
    sx: i32,
    sy: i32,
    ex: i32,
    ey: i32,
    window_id: &str,
) -> Option<A> {
    if hit_code == 2 {
        return Some(A::ManageWindow {
            op: "move".into(),
            dx: Some(ex - sx),
            dy: Some(ey - sy),
            x: None,
            y: None,
            width: None,
            height: None,
            window_id: Some(window_id.to_string()),
            title: None,
        });
    }
    if (10..=17).contains(&hit_code) {
        let dw = match hit_code {
            11 | 14 | 17 => ex - sx,
            10 | 13 | 16 => sx - ex,
            _ => 0,
        };
        let dh = match hit_code {
            15 | 16 | 17 => ey - sy,
            12 | 13 | 14 => sy - ey,
            _ => 0,
        };
        return Some(A::ManageWindow {
            op: "resize".into(),
            dx: Some(dw),
            dy: Some(dh),
            x: None,
            y: None,
            width: None,
            height: None,
            window_id: Some(window_id.to_string()),
            title: None,
        });
    }
    None
}

fn bind_window_alias(cmd: &mut A, windows: &[WindowIdentity]) {
    let (id,title) = match cmd {
        A::FocusWindow{window_id:Some(id),title} | A::ManageWindow{window_id:Some(id),title,..} => (id,title),
        _ => return,
    };
    let raw = id.trim().to_ascii_lowercase();
    let alias = raw.strip_prefix("the ").unwrap_or(&raw);
    if alias.is_empty() || alias.contains(':') || alias.contains(['<','>','[',']']) { return; }
    let mut candidates = windows.iter().filter(|w| native::window_matches_app_alias(w,alias));
    let Some(w) = candidates.next() else {return};
    if candidates.next().is_none() && title.as_deref().is_none_or(|t|
        t.trim().is_empty() || native::window_matches_app_alias(w,t) || w.title.eq_ignore_ascii_case(t.trim())) {
        *id = w.window_id.clone();
    }
}

fn steps(cmd: A) -> Result<Vec<A>, String> {
    let commands = match cmd {
        A::BatchActions { actions } => actions,
        other => vec![other],
    };
    if commands.is_empty() || commands.len() > MAX_STEPS {
        return Err("Use between 1 and 8 steps".into());
    }
    for (i, cmd) in commands.iter().enumerate() {
        match cmd {
            A::SearchWindows{..}|A::DismissWindowsSearch|A::BlenderGeneral | A::BlenderTask{..}|A::PriceFilter{..}|A::EditPicture{..} if commands.len()!=1 =>
                return Err("Request this desktop action separately".into()),
            A::VisualClick { .. } if commands.len() != 1 => {
                return Err("Visual click must be requested as a single step".into());
            }
            A::VisualClick { x, y, .. }
                if !x.is_finite() || !y.is_finite() || *x < 0.0 || *x > 1000.0 || *y < 0.0 || *y > 1000.0 =>
            {
                return Err("Visual click coordinates must be between 0 and 1000".into());
            }
            A::VisualClick { label, .. } if label.trim().is_empty() => {
                return Err("Visual click requires a non-empty target label.".into());
            }
            A::ExcelSelectRange { .. } | A::ExcelClearRange { .. } | A::ExcelCutRange { .. } if commands.len() != 1 => {
                return Err("Request this Excel range action separately".into());
            }
            A::ExcelSelectRange { range, window_id } | A::ExcelClearRange { range, window_id }
            | A::ExcelCutRange { range, window_id } => {
                if let Some(id) = window_id.as_deref() {
                    if WindowIdentity::parse_id(id.trim()).is_none() {
                        return Err("Invalid window ID".into());
                    }
                }
                if range != crate::brain::excel::SELECTED_NUMBERS || matches!(cmd, A::ExcelSelectRange { .. }) {
                    a11y::excel::normalize_a1_range(range)?;
                }
            }
            A::BatchActions { .. } => return Err("Nested batches are not supported".into()),
            A::DrawPicture { .. } | A::LocalFile { .. } | A::OpenApp { .. } | A::OpenFolder { .. } | A::OpenUrl { .. }
            | A::BrowserSearch { .. }
                if i + 1 < commands.len() =>
            {
                return Err("Inspect the new window after opening it before continuing".into())
            }
            A::OpenSearchResult { .. } if commands.len() != 1 => {
                return Err("Open a search result in a separate command".into())
            }
            A::OpenSearchResult { rank: Some(r), .. } if !(1..=10).contains(r) => {
                return Err("Search result rank must be between 1 and 10".into());
            }
            A::ManageWindow { op, window_id, .. } => {
                if !matches!(
                    op.trim().to_ascii_lowercase().as_str(),
                    "fit"
                        | "move"
                        | "resize"
                        | "center"
                        | "snap_left"
                        | "snap_right"
                        | "maximize"
                        | "minimize"
                        | "restore"
                ) {
                    return Err(format!("Unsupported manage_window operation: {op}"));
                }
                if let Some(id) = window_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    if WindowIdentity::parse_id(id.trim()).is_none() {
                        return Err("Invalid window ID".into());
                    }
                }
            }
            A::Drag { .. } if commands.len() != 1 => {
                return Err("Drag must be requested as a single step".into());
            }
            A::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                window_id,
                ..
            } => {
                if !from_x.is_finite()
                    || !from_y.is_finite()
                    || !to_x.is_finite()
                    || !to_y.is_finite()
                    || !(0.0..=1000.0).contains(from_x)
                    || !(0.0..=1000.0).contains(from_y)
                    || !(0.0..=1000.0).contains(to_x)
                    || !(0.0..=1000.0).contains(to_y)
                {
                    return Err("Drag coordinates must be between 0 and 1000".into());
                }
                if let Some(id) = window_id.as_deref() {
                    if WindowIdentity::parse_id(id.trim()).is_none() {
                        return Err("Invalid window ID".into());
                    }
                }
            }
            A::Scroll { x, y, window_id, .. } => {
                if let Some(v) = x {
                    if !v.is_finite() || !(0.0..=1000.0).contains(v) {
                        return Err("Scroll coordinates must be between 0 and 1000".into());
                    }
                }
                if let Some(v) = y {
                    if !v.is_finite() || !(0.0..=1000.0).contains(v) {
                        return Err("Scroll coordinates must be between 0 and 1000".into());
                    }
                }
                if let Some(id) = window_id.as_deref() {
                    if WindowIdentity::parse_id(id.trim()).is_none() {
                        return Err("Invalid window ID".into());
                    }
                }
            }
            A::DomType { text, .. } if text.is_empty() || text.len() > 16384 => {
                return Err("Text must be 1 to 16384 bytes".into());
            }
            A::DomType { text, .. } if text.chars().any(char::is_control) => {
                return Err("Embedded control characters are not permitted".into());
            }
            A::DomSelect { value, .. } if value.is_empty() || value.len() > 1024 => {
                return Err("Select value must be 1 to 1024 bytes".into());
            }
            A::DomInspect if commands.len() != 1 => {
                return Err("Request dom_inspect separately".into());
            }
            A::Zoom {
                direction,
                steps,
                window_id,
            } => {
                if !matches!(
                    direction.trim().to_ascii_lowercase().as_str(),
                    "in" | "out" | "reset"
                ) {
                    return Err("Zoom direction must be in, out, or reset".into());
                }
                if let Some(s) = steps {
                    if !(1..=5).contains(s) {
                        return Err("Zoom steps must be between 1 and 5".into());
                    }
                }
                if let Some(id) = window_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    if WindowIdentity::parse_id(id.trim()).is_none() {
                        return Err("Invalid window ID".into());
                    }
                }
            }
            A::CloseWindow { .. } | A::CloseTab if i + 1 < commands.len() => {
                return Err("Inspect the remaining windows after closing before continuing".into())
            }
            A::FocusWindow { window_id, title }
                if window_id.as_deref().is_none_or(|s| s.trim().is_empty())
                    && title.as_deref().is_none_or(|s| s.trim().is_empty()) =>
            {
                return Err("Provide window_id or title for focus_window".into())
            }
            A::Hotkey{window_id:Some(id),..}|A::TypeText{window_id:Some(id),..}|
            A::FillTable{window_id:Some(id),..}|
            A::CloseWindow{window_id:Some(id),..}|A::FocusWindow{window_id:Some(id),..}
                if WindowIdentity::parse_id(id.trim()).is_none()=>return Err("Invalid window ID".into()),
            A::FillTable { headers, rows, .. } => {
                crate::protocol::validate_table_matrix(headers, rows)?;
            }
            A::TypeText {text,..} if text.chars().any(char::is_control) =>
                return Err("Embedded control characters are not permitted".into()),
            A::TypeText { text, .. } if text.is_empty() || text.len() > 16384 => {
                return Err("Text must be 1 to 16384 bytes".into())
            }
            _ => {}
        }
    }
    Ok(commands)
}

fn dialog_request(raw: &str) -> Option<&'static str> {
    if raw.trim_end().ends_with('?') || raw.chars().any(char::is_control) { return None; }
    let request = crate::protocol::polite_request(raw).replace('’', "'").to_ascii_lowercase();
    let name = ["click on ", "click ", "choose ", "select ", "press "].iter()
        .find_map(|p|request.strip_prefix(p)).unwrap_or(&request);
    match name {
        "don't save" | "do not save" | "dont save" => Some("Don't Save"),
        "save" => Some("Save"),
        "cancel" => Some("Cancel"),
        "ok" => Some("OK"),
        "apply" => Some("Apply"),
        "later" => Some("Later"),
        "got it" => Some("Got it"),
        "dismiss" => Some("Dismiss"),
        _ => None,
    }
}

fn dialog_choice(cmd: &A, dialog_id: &str) -> bool {
    match cmd {
        A::ClickElement { .. } | A::ClickTarget { .. } => true,
        A::Hotkey { keys, window_id } =>
            keys.len() == 1 && matches!(keys[0].trim().to_ascii_lowercase().as_str(), "escape" | "esc")
                && window_id.as_deref().is_none_or(|id| id == dialog_id),
        _ => false,
    }
}

fn contains_stop(cmd: &A) -> bool {
    match cmd {
        A::Stop => true,
        A::BatchActions { actions } => actions.iter().any(contains_stop),
        _ => false,
    }
}

fn establishes_target(cmd:&A)->bool {
    match cmd {
        A::OpenApp{..}|A::OpenFolder{..}|A::FocusWindow{..}|A::SearchWindows{launch:true,..} => true,
        A::ManageWindow { op, .. } => !op.trim().eq_ignore_ascii_case("minimize"),
        A::FillTable{window_id:Some(id),..}|A::Hotkey{window_id:Some(id),..}|A::TypeText{window_id:Some(id),..}
        | A::Scroll{window_id:Some(id),..}
        | A::Zoom{window_id:Some(id),..}
        | A::ExcelSelectRange{window_id:Some(id),..} | A::ExcelClearRange{window_id:Some(id),..} | A::ExcelCutRange{window_id:Some(id),..} =>
            WindowIdentity::parse_id(id.trim()).is_some(),
        _=>false,
    }
}

// A read-only prefix cannot authorize the rest of a batch. A successful
// focus step can: Worker::run stops before input if that focus fails.
fn can_retry_lookup(dispatch: &Dispatch, cmds: &[A]) -> bool {
    matches!(cmds, [A::OpenSearchResult { .. }]) &&
        dispatch.recent_search.as_ref().is_some_and(|(at, _, _)| at.elapsed() < Duration::from_secs(120))
}

fn can_recover_with_browser_nav(
    failed_action: Option<&str>,
    cmds: &[A],
    has_verifiable_browser: bool,
) -> bool {
    failed_action == Some("open_app")
        && has_verifiable_browser
        && matches!(
            cmds,
            [A::BrowserSearch { .. } | A::OpenUrl { .. } | A::OpenSearchResult { .. }]
        )
}

fn can_recover_during_failure_lock(
    dispatch: &Dispatch,
    cmds: &[A],
    has_verifiable_browser: bool,
) -> bool {
    locked_sequence(cmds)
        || can_retry_lookup(dispatch, cmds)
        || can_recover_with_browser_nav(
            dispatch.failed_action.as_deref(),
            cmds,
            has_verifiable_browser,
        )
}

fn locked_sequence(commands:&[A])->bool {
    for cmd in commands {
        if establishes_target(cmd) { return true; }
        if !allowed_during_failure_lock(cmd) { return false; }
    }
    true
}

fn allowed_during_failure_lock(cmd: &A) -> bool {
    match cmd {
        A::GuideCircle { .. }
        | A::GuideBox { .. }
        | A::GuideNote { .. } | A::GuideArrow { .. }
        | A::ClearOverlay
        | A::InspectPage { .. } | A::InspectUi | A::DomInspect
        | A::ListWindows | A::ExcelStatus
        | A::MoveCursor { .. }
        | A::Stop
        | A::FocusWindow { .. }
        | A::OpenApp { .. }
        | A::SearchWindows { .. } | A::DismissWindowsSearch | A::BlenderGeneral | A::BlenderTask{..}
        | A::OpenFolder { .. } => true,
        A::PriceFilter { window_id: Some(id), .. } => WindowIdentity::parse_id(id).is_some(),
        A::ManageWindow { window_id, .. } => window_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty() || WindowIdentity::parse_id(s.trim()).is_some()),
        A::CloseWindow { window_id, .. } | A::TypeText { window_id, .. } | A::FillTable { window_id, .. } | A::Hotkey { window_id, .. }
        | A::Scroll { window_id, .. }
        | A::Zoom { window_id, .. }
        | A::ExcelSelectRange { window_id, .. } | A::ExcelClearRange { window_id, .. } | A::ExcelCutRange { window_id, .. } => {
            window_id
                .as_deref()
                .and_then(|s| WindowIdentity::parse_id(s.trim()))
                .is_some()
        }
        A::BatchActions { actions } => locked_sequence(actions),
        _ => false,
    }
}

fn recovery_hint(dispatch: &Dispatch) -> String {
    let reason = dispatch.failed_lock_reason.as_deref().unwrap_or("Target unavailable");
    if reason.contains(crate::browser_nav::PROFILE_REQUIRED) {
        return crate::browser_nav::PROFILE_REQUIRED.into();
    }
    if dispatch.cancelled_at.is_some() {
        if dispatch
            .failed_target
            .as_ref()
            .is_some_and(|w| native::is_browser_process(&w.process))
        {
            return "Previous command cancelled. Focus the original browser and repeat the new-tab search, or verify the intended window with focus_window.".into();
        }
        return "Previous command cancelled. Verify the intended window with focus_window before continuing.".into();
    }
    let cause = reason.lines().next().unwrap_or_default().chars().take(220).collect::<String>();
    if let Some(win) = dispatch.failed_target.as_ref().filter(|w|native::verify_window_foreground(w).is_ok()) {
        return format!("Prior step stopped: {cause}. The same window is still in front. Recheck window_id {} with focus_window, then inspect_ui for fresh controls.",win.window_id);
    }
    format!("Prior step stopped: {cause}. Use list_windows, verify the intended window_id with focus_window, then inspect_ui.")
}

fn same_app_process_window(old: &WindowIdentity, fg: &WindowIdentity) -> bool {
    !native::is_browser_process(&old.process)
        && !native::is_browser_process(&fg.process)
        && !crate::safety::targets::protected_app(&old.process)
        && !crate::safety::targets::protected_app(&fg.process)
        && old.pid == fg.pid
        && old.create_time == fg.create_time
}

fn visual_click_had_no_effect(msg: &str) -> bool {
    if msg.contains("target region appeared unchanged") {
        return true;
    }
    if let Some((_, rest)) = msg.split_once("target region pixels changed (") {
        if let Some((pct_str, _)) = rest.split_once('%') {
            if let Ok(pct) = pct_str.trim().parse::<f32>() {
                return pct < 5.0;
            }
        }
    }
    false
}

fn is_repeat_dead_visual_click(
    prev: Option<&(String, i32, i32, Instant, u8)>,
    win_id: &str,
    px: i32,
    py: i32,
) -> bool {
    prev.is_some_and(|(wid, lx, ly, at, streak)| {
        wid == win_id
            && at.elapsed() < Duration::from_secs(20)
            && *streak >= 2
            && (px - *lx).abs() <= 32
            && (py - *ly).abs() <= 32
    })
}

fn fresh_cancel_recovery(cancelled:Instant, request:Instant, current:Option<&WindowIdentity>, prior:Option<&WindowIdentity>)->bool {
    request>cancelled && current.zip(prior).is_some_and(|(a,b)|a.window_id==b.window_id && native::is_browser_process(&a.process))
}

fn fail_and_drain_queue(dispatch: &mut Dispatch, reason: &str) -> Vec<Job> {
    if reason.contains(crate::browser_nav::PROFILE_REQUIRED) { dispatch.profile_pending = true; }
    dispatch.cancelled_at = None;
    dispatch.failed_lock_reason = Some(reason.to_string());
    dispatch.failed_lock_at = Some(Instant::now());
    dispatch.failed_target=None;
    dispatch.failed_action = None;
    dispatch.last_visual_miss = None;
    dispatch.recent_search = None;
    dispatch.pending_search = None;
    dispatch.bound_window = None;
    dispatch.waiting.drain(..).collect()
}

fn drain_without_lock(dispatch: &mut Dispatch) -> Vec<Job> {
    dispatch.pending_search = None;
    dispatch.waiting.drain(..).collect()
}

/// Pre-input policy/lookup refusals that sent zero OS input on the same already-verified
/// foreground window must NOT arm the global failure lock. Keep the lock whenever actual
/// input ran or focus/window state changed.
fn should_arm_failure_lock(
    did_input: bool,
    error: &str,
    same_window_still_foreground: bool,
) -> bool {
    if did_input || !same_window_still_foreground {
        return true;
    }
    let e = error.to_ascii_lowercase();
    // Only the leading local diagnostic may opt out of a lock; trailing
    // titles, control names, or tool text cannot authorize a recovery.
    let reason = e
        .strip_prefix("step ")
        .and_then(|s| s.split_once(" · "))
        .map_or(e.as_str(), |(_, text)| text);
    let is_stale_snapshot = ((reason.starts_with("snapshot uia:")
        || reason.starts_with("snapshot dom:"))
        && reason.contains(" stale"))
        || reason.starts_with("stale snapshot");
    const HARD_LOCK_SIGNALS: &[&str] = &[
        "window changed",
        "lost foreground",
        "foreground window changed",
        "not the foreground",
        "multiple windows",
        "profile picker",
        "cancelled",
        "takeover",
        "expired",
        "worker",
        "still starting",
        "not installed",
        "not registered",
    ];
    if reason=="ui automation worker is unavailable or busy"{return false}
    let is_ocr_window_change = reason.starts_with("window changed during ocr");
    if HARD_LOCK_SIGNALS
        .iter()
        .any(|s| {
            e.contains(s)
                && !(*s == "expired" && is_stale_snapshot)
                && !(*s == "window changed" && is_ocr_window_change)
        })
    {
        return true;
    }
    const PRE_INPUT_POLICY_REFUSALS: &[&str] = &[
        "navigation paused",
        "deletion requires",
        "0x80131505",
        "no editable, non-password field confirmed",
        "visual-surface check timed out",
        "could not verify target before clicking",
        "raw drag requires",
        "control lookup timed out",
        "ui scan timed out",
        "ui automation worker is unavailable or busy",
        "cannot verify focused control",
        "cannot verify the expected browser page",
        "custom surface typing is blocked",
        "custom surface typing is disabled",
        "custom text surface check timed out",
        "no verified text input on this surface",
        "refused to type into a password field",
        "focused control is disabled",
        "focused control is read-only",
        "focused control is no longer writable",
        "no readable toolbar label",
        "insufficient toolbar text",
        "use a short toolbar label",
        "cannot replace text in an unnamed field",
        "control changed or covered. inspect again.",
        "different control under pointer. inspect the current window again.",
        "site search stopped before input:",
        "stale input binding:",
        "editable focus revalidation timed out",
        "visual click ",
        "window changed during ocr",
        "already clicked near ",
        "an accessible control exists at that point",
        "accessible controls are available in this window",
        "no unique visible homepage",
        "unknown hotkey",
        "exact chrome profile",
        "no matching accessible control",
        "no verified interactive control",
        "use an exact control name",
        "provide the exact control name",
        "use a blank, unobstructed paint canvas",
        "paint content changed since quickshot last drew",
        "another recorded stroke is too close",
        "cannot uniquely identify two independent wheel outlines",
        "dialog input requires",
        "unverified excel undo or bulk deletion blocked",
        "unverified excel cut blocked",
        "the active tab does not match the requested site",
        "open the flipkart product results first",
        "excel range must be entirely blank",
        "no recent verified quickshot range",
        "invalid excel range",
        "name is ambiguous",
        "window id and close target disagree",
        "window still open. check for unsaved changes",
        "snapshot ",
        "stale snapshot",
        "cdp web-dom bridge is disabled",
        "dom inspection unavailable",
        "review the pending plan",
        "form submission requires",
        "dom target label changed",
        "embedded control characters",
        "text must be 1 to",
        "use between 1 and 8 steps",
        "approval denied",
        "enable quickshot scene bridge",
        "open blender’s 3d viewport",
        "use plain search terms only",
        "provide a non-empty search query",
        "blocked typing into password",
        "protected content cannot be typed via dom",
        "dom actions require a foreground",
        "inspect the updated page before the next dom action",
        "protected or unavailable browser control",
        "repeated site field failures",
        "no unique empty search field",
        "no unique same-origin search form",
        "focus the requested ",
        "paint document changed",
        "no unambiguous named paint component",
        "paired tab and foreground browser disagree",
        "target changed during approval",
        "control disappeared during approval",
        "unsupported search form",
        "cannot verify a small paint eraser",
        "editable focus check timed out",
        "refused to type without verified editable focus",
        "dom target ",
        "browser page ",
    ];
    !PRE_INPUT_POLICY_REFUSALS.iter().any(|s| reason.starts_with(s))
}

fn explicit_form_submission(raw: &str, text: &str) -> bool {
    if raw.trim_end().ends_with('?') || text.trim().is_empty() {return false;}
    let s=crate::protocol::polite_request(raw).to_ascii_lowercase();
    let Some(body)=s.strip_suffix(" and submit the form").or_else(||s.strip_suffix(" and submit this form")) else{return false};
    let Some(value)=["type ","enter ","write ","fill in "].iter().find_map(|p| body.strip_prefix(*p)) else{return false};
    let expected=text.to_ascii_lowercase();
    value==expected || value==format!("\"{expected}\"") || value==format!("'{expected}'")
}

#[test]
fn submit_intent_binds_the_whole_value(){
    assert!(explicit_form_submission("Type never say can't and submit the form","never say can't"));
    assert!(!explicit_form_submission("Type abc and submit the form","submit"));
    assert!(!explicit_form_submission("Do not type abc and submit the form","abc"));
}

fn click_preview(crop: crate::capture::CropSnapshot, point: (i32,i32)) -> Result<egui::ColorImage,String> {
    let (w,h) = (crop.width,crop.height);
    if point.0 < 0 || point.1 < 0 || point.0 as usize >= w || point.1 as usize >= h || crop.pixels.len()!=4*w*h {
        return Err("The target is outside the current display. Request a new preview.".into());
    }
    let mut image = egui::ColorImage::new([w,h], Color32::BLACK);
    for (i, pixel) in crop.pixels.chunks_exact(4).enumerate() {
        let dx = ((i%w) as i32 - point.0).abs();
        let dy = ((i/w) as i32 - point.1).abs();
        // Hollow reticle leaves the actual click pixel visible.
        image.pixels[i] = if (3..=13).contains(&dx.max(dy)) && dx.min(dy) <= 1 {
            if dx.min(dy)==0 {Color32::from_rgb(255,43,50)} else {Color32::from_rgb(52,7,9)}
        } else {
            Color32::from_rgb(pixel[2],pixel[1],pixel[0])
        };
    }
    Ok(image)
}

#[test]
fn preview_marks_clipped_target_without_obscuring_click_pixel() {
    let crop = crate::capture::CropSnapshot { width: 20, height: 20, pixels: [5,10,15,0].repeat(400) };
    let img = click_preview(crop.clone(),(0,2)).unwrap();
    assert_eq!(img.pixels[40],Color32::from_rgb(15,10,5));
    assert_eq!(img.pixels[47],Color32::from_rgb(255,43,50));
    assert_eq!(img.pixels[180],Color32::from_rgb(255,43,50));
    assert!(click_preview(crop,(20,2)).is_err());
}

fn preview_value(value: &str) -> String {
    let mut chars = value.chars().filter(|c|!c.is_control());
    let mut text: String = chars.by_ref().take(40).collect();
    if chars.next().is_some() {text.push('…');}
    text
}

fn action_label(commands: &[A]) -> String {
    if commands.len() == 1 {
        match &commands[0] {
            A::Click { .. } => "click",
            A::VisualClick { .. } => "visual_click",
            A::DoubleClick { .. } => "double_click",
            A::RightClick { .. } => "right_click",
            A::MoveCursor { .. } => "move_cursor",
            A::TypeText { .. } => "type_text",
            A::ExcelClearLast => "excel_clear_last",
            A::ExcelSelectRange { .. } => "excel_select_range",
            A::ExcelClearRange { .. } => "excel_clear_range",
            A::ExcelCutRange { .. } => "excel_cut_range",
            A::ClearLastText => "clear_last_text",
            A::ExcelSelectBlank => "excel_select_blank",
            A::ExcelStatus => "excel_status",
            A::SelectChromeProfile { .. } => "select_chrome_profile",
            A::FillTable { .. } => "fill_table",
            A::Hotkey { .. } => "hotkey",
            A::Scroll { .. } => "scroll",
            A::Zoom { .. } => "zoom",
            A::ClickElement { .. } => "click_element",
            A::RightClickElement { .. } => "right_click_element",
            A::DoubleClickElement { .. } => "double_click_element",
            A::DomInspect => "dom_inspect",
            A::DomClick { .. } => "dom_click",
            A::DomType { .. } => "dom_type",
            A::DomSelect { .. } => "dom_select",
            A::ClickTarget { .. } => "click_target",
            A::RightClickTarget { .. } => "right_click_target",
            A::DoubleClickTarget { .. } => "double_click_target",
            A::ListWindows => "list_windows",
            A::OpenApp { .. } => "open_app",
            A::SearchWindows { .. } => "search_windows",
            A::DismissWindowsSearch => "dismiss_windows_search",
            A::BlenderGeneral => "blender_general",
            A::BlenderTask{..} => "blender_task",
            A::PriceFilter { .. } => "apply_price_filter",
            A::LearnedClick { kind, .. } => match kind {
                2 => "double_click_target",
                3 => "right_click_target",
                _ => "click_target",
            },
            A::DragBetween { .. } => "drag_between",
            A::Drag { .. } => "drag",
            A::EditPicture { .. } => "edit_picture",
            A::DrawPicture { .. } => "draw_picture",
            A::LocalFile { .. } => "local_file",
            A::OpenFolder { .. } => "open_folder",
            A::FocusWindow { .. } => "focus_window",
            A::ManageWindow { .. } => "manage_window",
            A::OpenUrl { .. } => "open_url",
            A::NewTab => "new_tab",
            A::NewTabSearch { .. } => "new_tab_search",
            A::CloseTab => "close_tab",
            A::CloseWindow { .. } => "close_window",
            A::BrowserSearch { .. } => "browser_search",
            A::OpenSearchResult { .. } => "open_search_result",
            A::BatchActions { .. } => "batch_actions",
            A::GuideCircle { .. } => "guide_circle",
            A::GuideBox { .. } => "guide_box",
            A::GuideNote { .. } => "guide_note",
            A::GuideArrow { .. } => "guide_arrow",
            A::ClearOverlay => "clear_overlay",
            A::InspectPage { .. } => "inspect_page",
            A::InspectUi => "inspect_ui",
            A::Stop => "stop",
        }
        .into()
    } else {
        format!("batch({})", commands.len())
    }
}

impl QuickShotApp {
    pub(super) fn enqueue_command(&mut self, source: String, cmd: A) {
        self.submit(source, cmd, None, Instant::now(), None);
    }

    pub(super) fn enqueue_group(&mut self, source: String, mut cmds: Vec<A>) {
        let cmd = if cmds.len() == 1 {
            cmds.remove(0)
        } else {
            A::BatchActions { actions: cmds }
        };
        self.enqueue_command(source, cmd);
    }

    pub(super) fn action_feedback(&mut self, text:&str) {
        if is_authoritative_failure_feedback(text) {
            self.caption_hold_until = Some(Instant::now()+Duration::from_millis(3500));
            self.overlay.show_caption("QUICKSHOT", text, crate::overlay::CaptionKind::Notice);
        }
        self.transcripts.push_back((now_hms(), "QuickShot".into(),text.into()));
        while self.transcripts.len()>500 { self.transcripts.pop_front(); }
    }

    // A spoken focus request sometimes receives a verbal answer and no tool call.
    // Only acknowledge the explicitly requested, already active window.
    pub(super) fn confirm_current_focus(&mut self,win:WindowIdentity) {
        if self.is_busy() || self.session_state!=SessionState::Live ||
            self.config.control_mode!=ControlMode::ActWithGuardrails || crate::brain::workflow::active() {return;}
        if self.dispatch.failed_lock_reason.is_some() &&
            !self.dispatch.failed_target.as_ref().is_some_and(|old|old.window_id==win.window_id) {return;}
        if native::verify_window_foreground(&win).is_err() {return;}
        let message=format!("Checked · {} is in front. No controls or values changed.",win.process);
        self.dispatch.bound_window=Some(win);
        self.dispatch.failed_target=None;
        self.dispatch.failed_lock_reason=None;
        self.dispatch.failed_lock_at=None;
        self.dispatch.failed_action=None;
        a11y::note_foreground();
        self.action_feedback(&message);
    }

    pub(super) fn pending_dialog_choice(&self, request: &str) -> Option<A> {
        let (_,dialog) = self.dispatch.pending_dialog.as_ref()?;
        let fg = native::foreground_identity().or_else(|| (a11y::foreground_hwnd()==self.hud_hwnd)
            .then(|| self.last_external_window.clone()).flatten())?;
        if fg.window_id != dialog.window_id || native::verify_window_alive(dialog).is_err() { return None; }
        let name = dialog_request(request)?;
        Some(A::ClickTarget { name: name.into() })
    }

    pub(super) fn needs_profile(&self) -> bool {
        self.dispatch.profile_pending
    }

    pub(super) fn controlling(&self) -> bool {
        self.dispatch.active.as_ref().is_some_and(|job| job.physical)
            && !self.input_guard.stopped()
            && self.pending_approval.is_none()
    }

    pub(super) fn is_busy(&self) -> bool {
        self.dispatch.active.is_some() || !self.dispatch.waiting.is_empty()
    }

    pub(super) fn workflow_idle(&self)->bool {
        self.dispatch.active.is_none() && self.dispatch.waiting.is_empty() && self.pending_approval.is_none()
    }

    pub(super) fn clear_failure_lock(&mut self) {
        // Only explicit Resume reaches here, after the previous worker has exited.
        let at = Instant::now();
        self.gemini.reset_after_pause(at);
        self.discard_plan();
        self.dispatch.reset_after_pause(at);
        self.brain.experience.clear_session();
        a11y::invalidate_cache();
    }

    pub(super) fn traces(&self) -> &VecDeque<LatencyTrace> {
        &self.dispatch.traces
    }

    pub(super) fn record_latency_trace(&mut self, trace: LatencyTrace) {
        let summary = trace.format_summary();
        if let Some(slot) = self
            .dispatch
            .traces
            .iter_mut()
            .find(|t| t.trace_id == trace.trace_id)
        {
            *slot = trace;
        } else {
            self.dispatch.traces.push_front(trace);
            while self.dispatch.traces.len() > MAX_TRACES {
                self.dispatch.traces.pop_back();
            }
        }
        self.log("Latency", summary, ActivityKind::Info);
    }

    fn reply(&self, tool: Option<Tool>, result: String, trace: Option<TraceTimestamps>) {
        if let Some(Tool { id, name, .. }) = tool {
            if self.gemini.is_pending(&id) {
                self.gemini.send_tool_response(id, name, result, trace);
            }
        }
    }

    fn resolve_verifiable_browser(&self) -> Option<WindowIdentity> {
        let valid_browser = |w: &WindowIdentity| {
            native::is_browser_process(&w.process)
                && !w.title.trim().eq_ignore_ascii_case("Restore pages?")
        };
        if let Some(fg) = native::foreground_identity().filter(valid_browser) {
            return Some(fg);
        }
        if a11y::foreground_hwnd() == self.hud_hwnd {
            if let Some(prev) = self
                .last_external_window
                .as_ref()
                .filter(|w| valid_browser(w) && native::verify_window_alive(w).is_ok())
            {
                return Some(prev.clone());
            }
        }
        let mut candidates = native::list_windows()
            .ok()?
            .into_iter()
            .filter(valid_browser);
        let first = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        Some(first)
    }

    pub(super) fn submit(&mut self, source: String, cmd: A, tool: Option<Tool>, t0: Instant, request: Option<String>) {
        self.submit_checked_with_guard(source,cmd,tool,t0,None,None,request);
    }

    // A recognized utterance alone can only request a preview. The worker
    // must display a fresh, target-specific approval before any OS input.
    pub(super) fn review_command(&mut self, cmd:A, win:WindowIdentity, guard:InputGuard, at:Instant, request:String) {
        if guard.stopped() || !self.gemini.is_connected() || !self.workflow_idle()
            || self.session_state!=SessionState::Live || self.config.control_mode!=ControlMode::ActWithGuardrails
            || at.elapsed()>Duration::from_secs(25) || native::verify_window_foreground(&win).is_err()
            || !matches!(cmd,A::ClearLastText|A::ExcelClearLast|A::ExcelSelectBlank|A::ExcelSelectRange{..}|A::ExcelClearRange{..}|A::ExcelCutRange{..}|A::FillTable{..}|A::OpenApp{..}|A::ClickTarget{..}) {
            return;
        }
        self.submit_checked_with_guard("Brain review".into(),cmd,None,at,Some((Some(win),guard)),None,Some(request));
    }

    pub(super) fn review_desktop_request(&mut self,cmd:A,window:Option<WindowIdentity>,guard:InputGuard,at:Instant,request:String) {
        if guard.stopped() || !self.gemini.is_connected() || !self.workflow_idle()
            || self.session_state!=SessionState::Live || self.config.control_mode!=ControlMode::ActWithGuardrails
            || at.elapsed()>Duration::from_secs(25) {return;}
        if !matches!(cmd,A::NewTabSearch{..}|A::BrowserSearch{..}|A::OpenUrl{..}|A::OpenApp{..}|A::FocusWindow{..}|A::SearchWindows{..}|A::DismissWindowsSearch|A::BlenderGeneral | A::BlenderTask{..}|A::PriceFilter{..}|A::DrawPicture{..}|A::EditPicture{..}) {return;}
        self.submit_checked_with_guard("Brain review".into(),cmd,None,at,Some((window,guard)),None,Some(request));
    }

    pub(super) fn submit_plan_step(
        &mut self,
        source: String,
        cmd: A,
        target: Option<WindowIdentity>,
        guard: InputGuard,
        manual_review: bool,
    ) {
        let request=self.dispatch.plan.as_ref().map(|p|p.request.clone());
        let binding=Some((target,guard));
        let (review,auto)=if manual_review {(binding,None)} else {(None,binding)};
        self.submit_checked_with_guard(source,cmd,None,Instant::now(),review,auto,request);
    }

    fn submit_checked_with_guard(
        &mut self,
        source: String,
        cmd: A,
        tool: Option<Tool>,
        t0: Instant,
        review: Option<(Option<WindowIdentity>, InputGuard)>,
        plan_auto: Option<(Option<WindowIdentity>, InputGuard)>,
        request: Option<String>,
    ) {
        if tool
            .as_ref()
            .is_some_and(|t| !self.gemini.is_pending(&t.id))
        {
            return;
        }
        if contains_stop(&cmd) {
            trigger_takeover(&format!("Stop requested by {source}"));
            self.emergency_stop(&format!("Stopped by {source}"));
            self.reply(tool, "Session stopped".into(), None);
            return;
        }
        if self.dispatch.resumed_at.is_some_and(|at|t0<at)
            || tool.as_ref().and_then(|t|self.gemini.input_guard(&t.id)).is_some_and(|g|g.stopped()) {
            self.reply(tool, "Cancelled · request predates Resume or was withdrawn".into(), None);
            return;
        }
        if crate::brain::workflow::active() {
            self.reply(tool,"Blocked · Finish recording before running commands".into(),None);
            return;
        }
        let requested=action_label(std::slice::from_ref(&cmd));
        if self.dispatch.plan.is_some() && tool.is_some() && self.dispatch.pending_dialog.is_none()
            && !cmd.is_guide_only() && !matches!(cmd,A::FocusWindow{..}|A::SelectChromeProfile{..}){
            let reason="Review the pending plan in Brain before new input";
            self.brain.experience.blocked(&requested,&source,self.last_external_window.as_ref(),reason);
            self.reply(tool,format!("Blocked · Policy · {reason}"),None);
            return;
        }
        let new_tab_search=matches!(cmd,A::NewTabSearch{..});
        let mut cmd=match cmd {
            A::NewTabSearch{query}=>A::BrowserSearch{query},
            other=>other
        };
        if matches!(&cmd,A::BrowserSearch{query} if query.eq_ignore_ascii_case("google this")) {
            let current=native::foreground_identity().or_else(||(a11y::foreground_hwnd()==self.hud_hwnd).then(||self.last_external_window.clone()).flatten());
            let Some((_,term,_))=self.dispatch.recent_search.as_ref().filter(|(at,_,w)|at.elapsed()<Duration::from_secs(120)&&current.as_ref().is_some_and(|v|v.window_id==w.window_id && v.title==w.title)) else {
                self.show_toast("Specify what to Google. No recent matching search.");
                self.reply(tool,"Blocked · Policy · Specify the Google search terms.".into(),None);return
            };
            let mut u=url::Url::parse("https://www.google.com/search").unwrap();
            u.query_pairs_mut().append_pair("q",term);
            cmd=A::OpenUrl{url:u.to_string()};
        }
        if matches!(&cmd,A::FocusWindow{window_id:Some(id),..}|A::ManageWindow{window_id:Some(id),..}
            if WindowIdentity::parse_id(id.trim()).is_none()) {
            if let Ok(windows)=native::list_windows(){bind_window_alias(&mut cmd,&windows);}
        }
        let mut search_target=None;
        let checked = steps(cmd).and_then(|mut commands| {
            if new_tab_search {
                if self.needs_profile() {return Err(crate::browser_nav::PROFILE_REQUIRED.into())}
                let browser=native::foreground_identity().or_else(||(a11y::foreground_hwnd()==self.hud_hwnd)
                    .then(||self.last_external_window.clone()).flatten())
                    .filter(|w|native::is_browser_process(&w.process)&&native::verify_window_alive(w).is_ok())
                    .ok_or("Focus the intended browser first. No tab opened.")?;
                let requested=review.as_ref().and_then(|(w,_)|w.clone()).or_else(||tool.as_ref()
                    .and_then(|_|self.gemini.active_goal()?.1.map(|(w,_)|w)));
                if requested.as_ref().is_some_and(|w|w.window_id!=browser.window_id) {
                    return Err("Browser changed since the request. No tab opened.".into())
                }
                search_target=Some(browser);
            }
            if let [A::EditPicture {window_id,ids,replacement}] = commands.as_mut_slice(){
                let live=native::foreground_identity().or_else(||(a11y::foreground_hwnd()==self.hud_hwnd)
                    .then(||self.last_external_window.clone()).flatten()).ok_or("Focus the Paint drawing first")?;
                if !self.dispatch.paint_canvas_session.as_ref().is_some_and(|s|is_same_paint_session(s,&live))
                    || window_id.as_ref().is_some_and(|id|*id!=live.window_id) ||
                    review.as_ref().and_then(|(w,_)|w.as_ref()).is_some_and(|w|w.window_id!=live.window_id) {
                    return Err("Only the active verified Paint session can be edited.".into());
                }
                if let Some((op,name))=replacement.split_once(':'){
                    *ids=crate::native::documents::edits::named_ids(&live,name)?;
                    *replacement=op.to_owned();
                }
                *window_id=Some(live.window_id);
            }
            if let [A::PriceFilter { window_id, .. }] = commands.as_mut_slice() {
                let browser = native::foreground_identity().or_else(|| {
                    (a11y::foreground_hwnd() == self.hud_hwnd).then(|| self.last_external_window.clone()).flatten()
                }).filter(|w| native::is_browser_process(&w.process) && native::verify_window_alive(w).is_ok())
                  .ok_or("Bring the shopping results tab to the foreground first.")?;
                if window_id.as_ref().is_some_and(|id| *id != browser.window_id)
                    || review.as_ref().and_then(|(w,_)|w.as_ref()).is_some_and(|w| w.window_id != browser.window_id) {
                    return Err("The shopping window changed. Repeat the request in the intended tab.".into());
                }
                *window_id = Some(browser.window_id);
            }
            if matches!(commands.as_slice(), [A::BlenderGeneral | A::BlenderTask{..} | A::DismissWindowsSearch]) {
                let fg = native::foreground_identity().or_else(|| {
                    (a11y::foreground_hwnd()==self.hud_hwnd && matches!(commands[0], A::BlenderGeneral | A::BlenderTask{..}))
                        .then(||self.last_external_window.clone()).flatten()
                }).ok_or("Bring the requested window to the foreground first.")?;
                if matches!(commands[0],A::BlenderGeneral | A::BlenderTask{..}) && !fg.process.eq_ignore_ascii_case("blender.exe") {
                    return Err("Bring the Blender editor and its New File menu to the front.".into());
                }
                if matches!(commands[0],A::DismissWindowsSearch) && !crate::app_search::is_search_popup(&fg) {
                    return Err("Windows Search is not the foreground window. No key sent.".into());
                }
                if review.as_ref().and_then(|(w,_)|w.as_ref()).is_some_and(|w| w.window_id!=fg.window_id) {
                    return Err("The requested window changed before confirmation.".into());
                }
            }
            if matches!(commands.as_slice(),[A::ExcelSelectBlank | A::ExcelClearLast | A::ClearLastText]) && self.dispatch.failed_lock_reason.is_some() {
                // A clear has an independent, short-lived record of the exact
                // destination. Only recheck the foreground, never switch apps.
                let win=if matches!(commands[0], A::ExcelSelectBlank) {
                    self.dispatch.failed_target.clone().filter(|w|w.process.eq_ignore_ascii_case("excel.exe")).ok_or("First focus the intended Excel workbook by ID")?
                }else{
                    native::foreground_identity().ok_or("Bring the original window to the foreground before clearing")?
                };
                native::verify_window_foreground(&win)?;
                // This is a revalidation of the same foreground window, not
                // permission to focus a workbook if it loses focus in the queue.
                commands.insert(0,A::FocusWindow{window_id:Some(win.window_id.clone()),title:None});
            }
            // After manual profile selection, bind only to a unique Chrome window.
            if matches!(commands.as_slice(), [A::SelectChromeProfile { .. }]) {
                let picker = native::foreground_identity()
                    .or_else(|| (a11y::foreground_hwnd() == self.hud_hwnd).then(||self.last_external_window.clone()).flatten()
                        .filter(|w|native::verify_window_alive(w).is_ok()))
                    .filter(|w| w.process.eq_ignore_ascii_case("chrome.exe"))
                    .ok_or("Bring the Chrome profile picker to the foreground")?;
                commands.insert(0, A::FocusWindow { window_id: Some(picker.window_id), title: None });
            }
            if self.needs_profile() && matches!(commands.as_slice(), [A::BrowserSearch { .. }]) {
                let mut candidates = native::list_windows()?.into_iter()
                    .filter(|w| w.process.eq_ignore_ascii_case("chrome.exe") && !w.title.trim().eq_ignore_ascii_case("Restore pages?"));
                let chrome = candidates.next().ok_or(crate::browser_nav::PROFILE_REQUIRED)?;
                if candidates.next().is_some() {
                    return Err("Multiple Chrome windows. Focus the intended window by ID first.".into());
                }
                commands.insert(0, A::FocusWindow { window_id: Some(chrome.window_id), title: None });
            }
            if matches!(commands.as_slice(), [A::Scroll { window_id: None, .. }])
                && a11y::foreground_hwnd() == self.hud_hwnd
            {
                if let Some(win) = self
                    .last_external_window
                    .as_ref()
                    .filter(|w| native::verify_window_alive(w).is_ok())
                {
                    commands.insert(
                        0,
                        A::FocusWindow {
                            window_id: Some(win.window_id.clone()),
                            title: None,
                        },
                    );
                }
            }
            // A verified same-browser search does not depend on a failed
            // control lookup. Never transfer it to a different browser.
            if self.dispatch.failed_lock_reason.is_some() {
                if !matches!(
                    commands.first(),
                    Some(
                        A::FocusWindow { .. }
                            | A::OpenApp { .. }
                            | A::OpenFolder { .. }
                            | A::LocalFile { .. }
                            | A::OpenUrl { .. }
                    )
                ) && !crate::safety::is_takeover_triggered()
                    && self.session_state == SessionState::Live
                    && self.dispatch.failed_lock_reason.as_deref().is_some_and(|reason| {
                        can_auto_rebind_transient_lock(
                            reason,
                            self.dispatch.failed_lock_at,
                            self.dispatch.cancelled_at,
                            self.dispatch.profile_pending,
                            &source,
                            Instant::now(),
                        )
                    })
                {
                    if let Some(fg) =
                        native::foreground_identity().filter(|w| w.hwnd != self.hud_hwnd)
                    {
                        commands.insert(
                            0,
                            A::FocusWindow {
                                window_id: Some(fg.window_id),
                                title: None,
                            },
                        );
                    }
                }
                if let [A::BrowserSearch { .. }] = commands.as_slice() {
                    if let Some(cancelled)=self.dispatch.cancelled_at {
                        if !fresh_cancel_recovery(cancelled,t0,search_target.as_ref(),self.dispatch.failed_target.as_ref())
                            || crate::safety::is_takeover_triggered() || self.session_state!=SessionState::Live {
                            return Err(recovery_hint(&self.dispatch))
                        }
                    }
                    if let Some(win) = self.dispatch.failed_target.as_ref().filter(|w|
                        native::is_browser_process(&w.process) && (native::verify_window_foreground(w).is_ok() ||
                            (a11y::foreground_hwnd() == self.hud_hwnd && self.last_external_window.as_ref()
                                .is_some_and(|prev| prev.window_id == w.window_id && native::verify_window_alive(w).is_ok())))) {
                        commands.insert(0,A::FocusWindow { window_id:Some(win.window_id.clone()), title:None });
                    }
                }
                // After a failed open_app, allow explicit BrowserSearch/OpenUrl when a verified browser can be bound.
                if self.dispatch.failed_action.as_deref() == Some("open_app")
                    && matches!(commands.as_slice(), [A::BrowserSearch { .. } | A::OpenUrl { .. }])
                {
                    if let Some(win) = self.resolve_verifiable_browser() {
                        commands.insert(
                            0,
                            A::FocusWindow {
                                window_id: Some(win.window_id),
                                title: None,
                            },
                        );
                    }
                }
                // Resolve named closes to one live identity without activating it.
                // The worker still verifies the ID, title, approval and close result.
                if let [A::CloseWindow { window_id: id @ None, title: Some(title) }] = commands.as_mut_slice() {
                    let mut matches = native::list_windows()?.into_iter()
                        .filter(|w| crate::browser_nav::matches_close_app(w, title.trim()));
                    let win = matches.next().ok_or("No matching app. List windows and specify window_id.")?;
                    if matches.next().is_some() {return Err("Multiple matching windows. Specify window_id.".into());}
                    *id = Some(win.window_id);
                }
            }
            if source=="Reviewed plan" && commands.len()!=1{return Err("Review one bound step at a time".into());}
            if self.session_state != SessionState::Live
                && commands.iter().any(|cmd| !cmd.is_guide_only())
            {
                return Err("Blocked while paused or awaiting approval".into());
            }
            let has_verifiable_browser = self.dispatch.failed_lock_reason.is_some()
                && self.dispatch.failed_action.as_deref() == Some("open_app")
                && matches!(
                    commands.as_slice(),
                    [A::BrowserSearch { .. } | A::OpenUrl { .. } | A::OpenSearchResult { .. }]
                )
                && self.resolve_verifiable_browser().is_some();
            if self.dispatch.failed_lock_reason.is_some()
                && !can_recover_during_failure_lock(&self.dispatch, &commands, has_verifiable_browser)
            {
                if let Some(win)=self.dispatch.failed_target.as_ref().filter(|w|w.process.eq_ignore_ascii_case("excel.exe") && native::verify_window_foreground(w).is_ok()){
                    return Err(format!("Previous Excel step failed. Excel is still in front. Use excel_status or focus_window with window_id {} before new input. Do not guess a cell.",win.window_id));
                }
                return Err(recovery_hint(&self.dispatch));
            }
            if self.dispatch.waiting.len() >= MAX_QUEUE {
                return Err("Action queue full".into());
            }
            Ok(commands)
        });
        match checked {
            Ok(commands) => {
                self.dispatch.next_trace_id = self.dispatch.next_trace_id.saturating_add(1);
                let trace_id = self.dispatch.next_trace_id;
                let (trace_t0, t1, t2) = match &tool {
                    Some(t) => (t.t0, t.t1_ws_send, t.t2_gemini_call),
                    None => (t0, None, None),
                };
                let action = match commands.as_slice() {
                    [A::FocusWindow{..}, A::ExcelClearLast | A::ExcelSelectBlank | A::ClearLastText | A::SelectChromeProfile{..} | A::BrowserSearch{..} | A::OpenUrl{..}] => action_label(&commands[1..]),
                    _=>action_label(&commands),
                };
                let mut trace =
                    TraceTimestamps::new(trace_id, &source, action, trace_t0);
                trace.t1_ws_send = t1;
                trace.t2_gemini_call = t2;
                let bound = self
                    .dispatch
                    .bound_window
                    .clone()
                    .filter(|w| native::verify_window_alive(w).is_ok());
                let bound = if let (Some(old), Some(fg)) = (&bound, native::foreground_identity()) {
                    if same_app_process_window(old, &fg) && fg.hwnd != old.hwnd {
                        self.dispatch.bound_window = Some(fg.clone());
                        Some(fg)
                    } else {
                        bound
                    }
                } else {
                    bound
                };
                if let [A::VisualClick { x, y, .. }] = commands.as_slice() {
                    let (sw, sh) = self.capture.screen_size();
                    let (px, py) = norm_to_screen(*x, *y, sw, sh);
                    if let Some(win) = bound.as_ref().or(self.last_external_window.as_ref()) {
                        if is_repeat_dead_visual_click(
                            self.dispatch.last_visual_miss.as_ref(),
                            &win.window_id,
                            px,
                            py,
                        ) {
                            let reason = "Already clicked near that spot with no UI change. Run inspect_ui to read exact OCR button coordinates instead of repeating the same click.".to_string();
                            self.action_feedback(&format!("Blocked · Policy · {reason}"));
                            self.log(source, &reason, ActivityKind::Warning);
                            self.reply(tool, format!("Blocked · Policy · {reason}"), None);
                            return;
                        }
                    }
                }
                let current = native::foreground_identity().or_else(|| {
                        self.last_external_window
                            .clone()
                            .filter(|w| native::verify_window_alive(w).is_ok())
                    });
                // Local commands follow the user's current window. Keep model
                // continuations bound to their original target across focus changes.
                let observed = if new_tab_search {search_target} else if let Some((Some(win),_))=&review {
                    Some(win.clone())
                } else if let Some((Some(win), _)) = &plan_auto {
                    Some(win.clone())
                } else if matches!(commands.as_slice(),[A::BlenderGeneral | A::BlenderTask{..} | A::DismissWindowsSearch | A::PriceFilter{..} | A::DrawPicture{..} | A::EditPicture{..}]) {
                    current
                } else if matches!(source.as_str(), "Rust router" | "HUD Input") {
                    current.or(bound)
                } else {
                    bound.or(current)
                };
                self.dispatch.waiting.push_back(Job {
                    request,
                    new_tab_search,
                    physical: commands.iter().any(|c| !c.is_guide_only()),
                    review_guard: review.map(|(_, guard)| guard),
                    plan_guard: plan_auto.map(|(_, guard)| guard),
                    source,
                    tool,
                    recovery: !matches!(commands.last(),Some(A::CloseWindow{..})) &&
                        (commands.iter().any(establishes_target) || matches!(commands.as_slice(), [A::OpenSearchResult { .. } | A::BlenderGeneral | A::BlenderTask{..} | A::PriceFilter { .. }])),
                    commands,
                    observed,
                    created: Instant::now(),
                    trace,
                });
                self.start_next();
            }
            Err(reason) => {
                if source=="Reviewed plan"{self.show_toast(&reason);}
                self.brain.experience.blocked(&requested,&source,self.last_external_window.as_ref(),&reason);
                let mut status = "Blocked";
                // A refusal at admission is not a second worker failure.
                // Preserve both the original diagnostic and any queued recovery.
                if self.dispatch.failed_lock_reason.is_none() {
                    let same_fg = self
                        .dispatch
                        .bound_window
                        .as_ref()
                        .is_some_and(|w| native::verify_window_foreground(w).is_ok());
                    if reason!="Invalid window ID" && should_arm_failure_lock(false, &reason, same_fg) {
                        self.fail_pending(&reason);
                    } else {
                        status = "Blocked · Policy";
                        for dropped in drain_without_lock(&mut self.dispatch) {
                            self.reply(
                                dropped.tool,
                                "Cancelled · prior action refused".into(),
                                None,
                            );
                        }
                    }
                }
                if source=="Brain review" || tool.is_some() || source=="Rust router" {
                    self.action_feedback(&format!("{status} · {reason}"));
                }
                self.log(source, &reason, ActivityKind::Warning);
                let hint=if reason=="Invalid window ID" && tool.is_some(){
                    let ids=native::list_windows().unwrap_or_default().iter().take(24)
                        .map(|w|format!("{} {}",w.window_id,w.process.chars().filter(|c|c.is_ascii_alphanumeric()||*c=='.'||*c=='-').collect::<String>()))
                        .collect::<Vec<_>>().join(", ");
                    format!(". Use list_windows to disambiguate. Live IDs and untrusted process names: {ids}")
                }else{String::new()};
                self.reply(tool, format!("{status} · {reason}{hint}"), None);
            }
        }
    }

    fn fail_pending(&mut self, reason:&str) {
        let previous=self.dispatch.failed_target.clone().filter(|w|native::verify_window_foreground(w).is_ok());
        for dropped in fail_and_drain_queue(&mut self.dispatch,reason) {
            self.reply(dropped.tool,"Cancelled · prior action failed".into(),None);
        }
        self.dispatch.failed_target=previous;
    }

    fn start_next(&mut self) {
        if self.dispatch.active.is_some() || self.pending_approval.is_some() {
            return;
        }
        while let Some(mut job) = self.dispatch.waiting.pop_front() {
            if job
                .tool
                .as_ref()
                .is_some_and(|t| !self.gemini.is_pending(&t.id))
            {
                continue;
            }
            let has_verifiable_browser = self.dispatch.failed_lock_reason.is_some()
                && self.dispatch.failed_action.as_deref() == Some("open_app")
                && matches!(
                    job.commands.as_slice(),
                    [A::BrowserSearch { .. } | A::OpenUrl { .. } | A::OpenSearchResult { .. }]
                )
                && self.resolve_verifiable_browser().is_some();
            if self.dispatch.failed_lock_reason.is_some()
                && !can_recover_during_failure_lock(&self.dispatch, &job.commands, has_verifiable_browser)
            {
                self.reply(job.tool, format!("Blocked · {}",recovery_hint(&self.dispatch)),None);
                continue;
            }
            if job.created.elapsed() > Duration::from_secs(5) {
                self.log(job.source, "Skipped stale command", ActivityKind::Warning);
                self.reply(job.tool, "Blocked · command expired".into(), None);
                self.fail_pending("Command expired");
                continue;
            }
            if let [A::FocusWindow {window_id:Some(id),..},A::ExcelSelectBlank|A::ExcelClearLast|A::ClearLastText]=job.commands.as_slice() {
                if native::verify_window_id_foreground(id).is_err() {
                    self.reply(job.tool,"Blocked · Target lost foreground before recovery".into(),None);
                    continue;
                }
            }
            // Resolve queued follow-ups after the previous action has completed.
            self.dispatch.pending_search = None;
            if let [A::OpenSearchResult { query, rank }] = job.commands.as_mut_slice() {
                if let Some((_, text, win)) = self
                    .dispatch
                    .recent_search
                    .clone()
                    .filter(|(at, _, _)| at.elapsed() < Duration::from_secs(120))
                {
                    if query.trim().is_empty() || rank.is_some() {
                        if query.trim().is_empty(){ *query=text; }
                        else if !query.trim().eq_ignore_ascii_case(text.trim()){
                            self.reply(job.tool,"Blocked · Policy · Requested result query differs from the active search.".into(),None);
                            continue;
                        }
                    }
                    job.observed = Some(win);
                } else if let Some(win) = self
                    .resolve_verifiable_browser()
                    .filter(|w| a11y::is_search_results_page(w.hwnd).is_ok())
                {
                    if query.trim().is_empty() && rank.is_none() {
                        *rank = Some(1);
                    }
                    job.observed = Some(win);
                } else {
                    let msg = "No active browser search results page found. Search first or focus the search tab.";
                    self.log(job.source, msg, ActivityKind::Warning);
                    self.reply(job.tool, format!("Blocked · {msg}"), None);
                    continue;
                }
            }
            if let Some(A::BrowserSearch { query }) = job.commands.last() {
                self.dispatch.pending_search = Some(query.clone());
            }
            self.input_guard = match &job.tool {
                Some(call) => match self.gemini.input_guard(&call.id) {
                    Some(guard) => guard,
                    None => continue,
                },
                None => job.review_guard.clone().or_else(|| job.plan_guard.clone()).unwrap_or_default(),
            };
            if !self.mini_pill && self.config.control_mode == ControlMode::ActWithGuardrails
                && job.commands.iter().any(|c| matches!(c, A::DrawPicture{..} | A::EditPicture{..} | A::SearchWindows{..} | A::BlenderGeneral | A::BlenderTask{..} | A::PriceFilter { .. } | A::BrowserSearch { .. } | A::OpenSearchResult { .. } | A::OpenUrl { .. }
                    | A::Click{..} | A::VisualClick{..} | A::DoubleClick{..} | A::RightClick{..}
                    | A::Drag{..} | A::DragBetween{..} | A::DomClick{..} | A::DomSelect{..} | A::DomType{..}
                    | A::ClickElement{..} | A::DoubleClickElement{..} | A::RightClickElement{..}
                    | A::ClickTarget{..} | A::DoubleClickTarget{..} | A::RightClickTarget{..}
                    | A::FocusWindow{..} | A::ManageWindow{..} | A::CloseWindow{..} | A::TypeText{..} | A::SelectChromeProfile{..})
                    || matches!(c, A::OpenApp { app } if native::known_app_process_hint(app)
                        .is_some_and(|names| names.iter().any(|name| native::is_browser_process(name))))) {
                self.collapse(&self.ctx.clone());
            }
            job.trace.t3_dispatch_start = Some(Instant::now());
            let worker = Worker {
                steps:Vec::with_capacity(job.commands.len()),
                review: job.review_guard.is_some(),
                web: if job.source=="Reviewed plan" {self.dispatch.plan.as_ref().and_then(|p|p.web)} else {None},
                new_tab_search: job.new_tab_search,
                launch_search: job.source=="Reviewed plan" && self.dispatch.task_state.index()==1
                    && self.dispatch.plan.as_ref().is_some_and(|p|p.launch_search),
                navigation:if job.source=="Reviewed plan"{self.dispatch.plan.as_ref().and_then(|p|p.navigation.clone())}else{None},
                planned:job.source=="Reviewed plan",
                tx: self.exec_tx.clone(),
                overlay: self.overlay.clone(),
                capture: self.capture.clone(),
                guard: self.input_guard.clone(),
                confirm: self.config.confirm_risky_actions,
                mode: self.config.control_mode,
                speed: self.config.speed_mode,
                target_window: job.observed.clone(),
                user_request: job.request.take(),
                consumed_notice: false,
                can_follow_notice: job.source!="Reviewed plan" || self.dispatch.plan.as_ref()
                    .and_then(|p|p.proposal.as_ref()).and_then(|p|p.steps.get(self.dispatch.task_state.index()+1))
                    .is_none_or(|s| !matches!(s.command, A::Click{..}|A::DoubleClick{..}|A::RightClick{..}
                        | A::ClickElement{..}|A::DoubleClickElement{..}|A::RightClickElement{..}|A::VisualClick{..}
                        | A::DoubleClickTarget{..}|A::RightClickTarget{..}|A::Hotkey{..})),
                next_control: if job.source=="Reviewed plan" {
                    self.dispatch.plan.as_ref().and_then(|p|p.proposal.as_ref())
                        .and_then(|p|p.steps.get(self.dispatch.task_state.index()+1))
                        .and_then(|step|match &step.command{
                            A::ClickTarget{name} if !name.trim().is_empty()=>Some(name.clone()),
                            _=>None,
                        })
                }else{None},
                paint_canvas_session: self.dispatch.paint_canvas_session.clone(),
                cdp_enabled: self.dispatch.cdp_enabled,
                cdp_port: if (1024..=65535).contains(&self.dispatch.cdp_port) {
                    self.dispatch.cdp_port
                } else {
                    9222
                },
                hud: self.hud_hwnd,
                bridge: job.source.starts_with("Browser "),
                remote: job.tool.is_some() || !matches!(job.source.as_str(), "Rust router" | "HUD Input"),
                did_input: false,
                lookup_miss: false,
                picker_focused: false,
                pending_dialog: self.dispatch.pending_dialog.clone(),
                dialog: None,
                last_point: None,
            };
            if self.dispatch.plan.is_none() && job.source!="Reviewed plan" {
                let names=job.commands.iter().map(|c|action_label(std::slice::from_ref(c))).collect();
                self.dispatch.task_state.start_goal(&job.trace.action,
                    job.observed.as_ref().map(|w|w.process.as_str()),job.observed.as_ref().map(|w|w.window_id.as_str()),names);
                self.dispatch.direct_at=Some(Instant::now());
            }
            let commands = std::mem::take(&mut job.commands);
            let mut trace = job.trace.clone();
            self.dispatch.active = Some(job);
            self.sync_overlay_rim();
            let tx = self.exec_tx.clone();
            let spawned = thread::Builder::new()
                .name("quickshot-actions".into())
                .spawn(move || {
                    let mut worker = worker;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker.run(commands, &mut trace)
                    }))
                    .unwrap_or_else(|_| Err("Action worker failed".into()));
                    trace.completed = Some(Instant::now());
                    if result.is_err() { trace.t5_verified=None; }
                    let _ = tx.send(WorkerEvent::Finished {
                        steps: worker.steps,
                        result,
                        did_input: worker.did_input,
                        lookup_miss: worker.lookup_miss && !worker.guard.stopped(),
                        picker_focused: worker.picker_focused,
                        dialog: worker.dialog,
                        consumed_notice: worker.consumed_notice,
                        target_window: worker.target_window,
                        trace,
                    });
                });
            if spawned.is_ok() {
                return;
            }
            let job = self.dispatch.active.take().unwrap();
            if job.source=="Workflow replay"{self.brain.flows.completed(false);}
            self.log(
                job.source,
                "Could not start action worker",
                ActivityKind::Error,
            );
            self.reply(job.tool, "Error · action worker unavailable".into(), None);
            self.fail_pending("Worker unavailable");
            self.sync_overlay_rim();
        }
    }

    pub(super) fn cancel_pending_dom(&mut self){
        if self.dispatch.active.as_ref().is_some_and(|j|j.trace.action.starts_with("dom_")){self.input_guard.cancel();}
        crate::cdp::invalidate();
    }
    pub(super) fn cancel_actions(&mut self, reason: &str) {
        a11y::excel::forget();
        a11y::text_edit::forget();
        self.discard_plan();
        self.dispatch.failed_target = None;
        self.dispatch.failed_action = None;
        self.dispatch.profile_pending = false;
        if let Some((_, guard)) = self.decision.take() {
            guard.cancel();
        }
        self.gemini.cancel_visual();
        self.dispatch.recent_search = None;
        self.dispatch.pending_search = None;
        self.dispatch.bound_window=None;
        self.input_guard.cancel();
        crate::cdp::invalidate();
        self.dispatch.decision.take();
        self.overlay.clear_permission_caption();
        self.pending_approval = None;
        self.approval_preview = None;
        if self.session_state == SessionState::AwaitingApproval {
            self.session_state = SessionState::Live;
        }
        while let Some(job) = self.dispatch.waiting.pop_front() {
            self.reply(job.tool, format!("Cancelled · {reason}"), None);
        }
    }

    pub(super) fn cancel_native(&mut self, ids: Option<&[String]>) {
        let cancel = |job: &Job| {
            job.tool
                .as_ref()
                .is_some_and(|t| ids.is_none_or(|ids| ids.contains(&t.id)))
        };
        self.dispatch.waiting.retain(|job| !cancel(job));
        if self.dispatch.active.as_ref().is_some_and(cancel) {
            self.input_guard.cancel();
            self.dispatch.decision.take();
            self.overlay.clear_permission_caption();
            self.pending_approval = None;
            self.approval_preview = None;
            if self.session_state == SessionState::AwaitingApproval {
                self.session_state = SessionState::Live;
                self.sync_overlay_rim();
            }
        }
    }

    pub(super) fn decide(&mut self, approved: bool) {
        if !approved {
            self.discard_plan();
            crate::cdp::invalidate();
            if self.dispatch.decision.is_some() {
                self.overlay.release_ai_cursor();
            }
        }
        self.pending_approval = None;
        self.approval_preview = None;
        self.overlay.clear_permission_caption();
        self.session_state = SessionState::Live;
        if approved || self.dispatch.decision.is_none() {
            self.sync_overlay_rim();
        }
        if let Some(sender) = self.dispatch.decision.take() {
            let _ = sender.send(approved);
        } else {
            self.log(
                "Safety test",
                "Simulation finished. No input sent.",
                ActivityKind::Info,
            );
        }
    }

    pub(super) fn safety_test(&mut self) {
        if self.dispatch.active.is_some() || self.session_state != SessionState::Live {
            self.show_toast("Finish the current action and resume Live to test the guardrail");
            return;
        }
        self.pending_approval = Some(PendingApproval {
            id: 0,
            command: A::ClearOverlay,
            summary: "Safety test · simulated risky action".into(),
            target_window: "QuickShot".into(),
            created_label: now_hms(),
            reason: "Test only. Approving this prompt sends no input.".into(),
        });
        self.overlay.show_caption(
            "PERMISSION REQUIRED",
            "Safety test · simulated risky action — Test only. Approving this prompt sends no input.",
            crate::overlay::CaptionKind::Permission,
        );
        self.session_state = SessionState::AwaitingApproval;
        self.sync_overlay_rim();
    }

    pub(super) fn scan_ui_tree(&mut self, log: bool) {
        if let Some(scan) = self.dispatch.scan.as_mut() {
            scan.log |= log;
            return;
        }
        self.dispatch.scan = Some(Scan {
            rx: a11y::request_scan(),
            log,
            copy: false,
            start: Instant::now(),
        });
    }

    pub(super) fn copy_fresh_tree(&mut self) {
        self.scan_ui_tree(true);
        if let Some(scan) = self.dispatch.scan.as_mut() {
            scan.copy = true;
        }
    }

    pub(super) fn poll_dispatch(&mut self) {
        if let Some(scan) = self.dispatch.scan.take() {
            match scan.rx.try_recv() {
                Ok(Ok((title, els))) => {
                    if scan.log {
                        self.log(
                            "UI Tree",
                            format!("Scanned {} controls in “{}”", els.len(), title),
                            ActivityKind::Info,
                        );
                    }
                    if scan.copy {
                        let win = native::foreground_identity();
                        self.copy_to_clipboard(
                            &a11y::format_ui_tree_for_model_with_window(&title, win.as_ref(), &els),
                            "Copied UI tree to clipboard",
                        );
                    }
                    self.ui_window_title = title;
                    self.ui_elements = els;
                }
                Err(mpsc::TryRecvError::Empty) if scan.start.elapsed() < Duration::from_secs(3) => {
                    self.dispatch.scan = Some(scan)
                }
                err => {
                    let msg = if let Ok(Err(e)) = err {
                        e
                    } else {
                        "UI scan timed out".to_string()
                    };
                    if scan.copy {
                        self.show_toast(&msg);
                    }
                    if scan.log {
                        self.log("UI Tree", msg, ActivityKind::Warning);
                    }
                }
            }
        }

        if self
            .dispatch
            .active
            .as_ref()
            .and_then(|j| j.tool.as_ref())
            .is_some_and(|t| !self.gemini.is_pending(&t.id))
        {
            self.input_guard.cancel();
        }
        while let Ok(event) = self.exec_rx.try_recv() {
            match event {
                WorkerEvent::Approval(approval, tx, preview) => {
                    if self.input_guard.stopped() || self.session_state != SessionState::Live {
                        continue;
                    }
                    self.log(
                        "Guardrail",
                        format!("Paused for approval · {}", approval.reason),
                        ActivityKind::Safety,
                    );
                    self.overlay.show_caption(
                        "PERMISSION REQUIRED",
                        format!("{} — {}", approval.summary, approval.reason),
                        crate::overlay::CaptionKind::Permission,
                    );
                    self.approval_preview = preview.map(|image|
                        self.ctx.load_texture("local click preview", image, egui::TextureOptions::NEAREST));
                    self.pending_approval = Some(approval);
                    if let Some(pending)=&self.pending_approval {
                        self.action_feedback(&format!("Approval required · {}",pending.reason));
                    }
                    self.dispatch.decision = Some(tx);
                    self.session_state = SessionState::AwaitingApproval;
                    self.sync_overlay_rim();
                }
                WorkerEvent::Scan(title, els) => {
                    self.ui_window_title = title;
                    self.ui_elements = els;
                }
                WorkerEvent::Finished {
                    mut steps,
                    result,
                    did_input,
                    lookup_miss,
                    picker_focused,
                    consumed_notice,
                    dialog,
                    target_window,
                    trace,
                } => {
                    if self.dispatch.decision.take().is_some() {
                        self.pending_approval = None;
                        self.approval_preview = None;
                        self.overlay.clear_permission_caption();
                        if self.session_state == SessionState::AwaitingApproval {
                            self.session_state = SessionState::Live;
                            self.sync_overlay_rim();
                        }
                    }
                    let Some(job) = self.dispatch.active.take() else {
                        continue;
                    };
                    self.sync_overlay_rim();
                    if self.dispatch.pending_dialog.as_ref().is_some_and(|(_,w)| native::verify_window_alive(w).is_err()) {
                        if self.dispatch.pending_dialog.as_ref().zip(self.dispatch.bound_window.as_ref())
                            .is_some_and(|((_,w),b)| w.window_id == b.window_id) {
                            self.dispatch.bound_window = None;
                        }
                        self.dispatch.pending_dialog = None;
                    }
                    let dialog = dialog.filter(|(owner,report)| !self.input_guard.stopped()
                        && self.session_state == SessionState::Live
                        && a11y::modal::still_active(owner,&report.window));
                    let withdrawn=self.input_guard.stopped() && !crate::safety::is_takeover_triggered()
                        && self.session_state==SessionState::Live;
                    let is_browser_job = job
                        .observed
                        .as_ref()
                        .is_some_and(|w| native::is_browser_process(&w.process));
                    let result = if withdrawn && result.is_err() {
                        if !did_input && trace.t4_os_accepted.is_none() && !is_browser_job {
                            Err("Cancelled · command withdrawn before input.".to_string())
                        } else {
                            Err("Cancelled · command withdrawn. Check the active tab before repeating.".to_string())
                        }
                    } else {
                        result
                    };
                    let (mut result, mut target_window) = if result.is_ok()
                        && job.recovery
                        && did_input
                        && target_window.as_ref().is_none_or(|win| {
                            let win_alive = native::verify_window_alive(win).is_ok();
                            let win_fg = native::verify_window_foreground(win).is_ok();
                            let hud_fg = a11y::foreground_hwnd() == self.hud_hwnd;
                            !recovery_target_still_valid(&trace.action, win_alive, win_fg, hud_fg)
                        })
                    {
                        if let (Some(win), Some(fg)) = (target_window.as_ref(), native::foreground_identity()) {
                            if same_app_process_window(win, &fg) {
                                (result, Some(fg))
                            } else {
                                (Err("Recovery window changed before completion".to_string()), target_window)
                            }
                        } else {
                            (Err("Recovery window changed before completion".to_string()), target_window)
                        }
                    } else {
                        (result, target_window)
                    };
                    if result.is_ok() && did_input && matches!(trace.action.as_str(), "open_app" | "focus_window" | "close_window") {
                        self.dispatch.cancelled_at = None;
                    }
                    if result.is_ok() && did_input {
                        if trace.action == "visual_click" {
                            if let (Ok(msg), Some(win)) = (&result, target_window.as_ref()) {
                                if visual_click_had_no_effect(msg) {
                                    let (px, py) = msg
                                        .split_once(" at (")
                                        .and_then(|(_, r)| r.split_once(')'))
                                        .and_then(|(pair, _)| {
                                            let (a, b) = pair.split_once(',')?;
                                            Some((a.trim().parse::<i32>().ok()?, b.trim().parse::<i32>().ok()?))
                                        })
                                        .unwrap_or((0, 0));
                                    let streak = match &self.dispatch.last_visual_miss {
                                        Some((wid, lx, ly, at, s))
                                            if wid == &win.window_id
                                                && at.elapsed() < Duration::from_secs(20)
                                                && (px - *lx).abs() <= 32
                                                && (py - *ly).abs() <= 32 =>
                                        {
                                            s.saturating_add(1)
                                        }
                                        _ => 1,
                                    };
                                    self.dispatch.last_visual_miss =
                                        Some((win.window_id.clone(), px, py, Instant::now(), streak));
                                } else {
                                    self.dispatch.last_visual_miss = None;
                                }
                            }
                        } else {
                            self.dispatch.last_visual_miss = None;
                        }
                        if let Some(win) = target_window.as_ref() {
                            if let Some(fg) = native::foreground_identity() {
                                if same_app_process_window(win, &fg) && fg.hwnd != win.hwnd {
                                    target_window = Some(fg.clone());
                                    self.dispatch.bound_window = Some(fg);
                                }
                            }
                        }
                    }
                    let _ = &mut result;
                    // Only commit after final recovery checks, preserving each batch step.
                    let ok = result.is_ok();
                    if job.source=="Reviewed plan"{
                        let msg=match &result {Ok(s)|Err(s)=>s.as_str()};
                        self.finish_plan_step(ok && trace.t5_verified.is_some() && !picker_focused && dialog.is_none(),
                            did_input||trace.t4_os_accepted.is_some(),target_window.as_ref(),msg,
                            ok && !picker_focused && dialog.is_none() && !self.input_guard.stopped(), consumed_notice);
                    }
                    if steps.is_empty(){
                        steps.push(Step::new(&trace.action,&job.source,job.observed.as_ref(),String::new(),job.created));
                    }
                    if let (Some(last),Err(reason))=(steps.last_mut(),&result){
                        last.outcome(Some(reason),false,false);
                    }
                    if self.dispatch.direct_at.is_some() && self.dispatch.plan.is_none() && self.dispatch.task_state.has_active_goal(){
                        let tracker=&mut self.dispatch.task_state;
                        if let Some(w)=target_window.as_ref(){tracker.bind(w);}
                        let text=match &result{Ok(msg)|Err(msg)=>msg};
                        let snap=text.lines().find_map(|s|s.strip_prefix("<untrusted_")?.split_once("snapshot_id=\"")?.1.split_once('"').map(|p|p.0));
                        for (i,s) in steps.iter().enumerate(){
                            let last=i+1==steps.len();
                            if !s.completed() || last&&(picker_focused||dialog.is_some()){
                                let kind=if picker_focused{crate::task_state::HiccupKind::ProfilePicker}else{plans::classify(text)};
                                tracker.record_hiccup(kind,"Inspect current state before retry");
                                break;
                            }
                            tracker.record_step_result("",true,if last{snap}else{None});
                        }
                    }
                    for step in steps {self.brain.experience.record(step);}
                    if job.source=="Workflow replay" {
                        self.brain.flows.completed(ok && did_input);
                    }
                    let mut trace=trace;
                    if !ok {trace.t5_verified=None;}
                    let (message, kind) = match result {
                        Ok(mut msg) => {
                            if matches!(trace.action.as_str(),"inspect_ui"|"inspect_page") {
                                if let (Some(call),Some(win))=(&job.tool,&target_window) {
                                    if native::verify_window_foreground(win).is_ok() {
                                        let memory=self.brain.experience.recall(win,"");
                                        if !memory.is_empty(){
                                            msg.push_str(&format!("\nHistorical hints only. Check current state first. {memory}"));
                                        }
                                        if let Some(hint)=self.gemini.guide_for_inspection(&call.id,&win.process){
                                            msg.push_str(&hint);
                                        }
                                    }
                                }
                            }
                            if did_input {
                                // A same-window refocus does not invalidate the search. The
                                // result resolver still verifies the original tab and query.
                                let same_search = trace.action == "focus_window" &&
                                    self.dispatch.recent_search.as_ref().is_some_and(|(_,_,w)|
                                        target_window.as_ref().is_some_and(|t|t.window_id==w.window_id));
                                if !same_search { self.dispatch.recent_search = None; }
                                if let Some(win) = target_window.as_ref().filter(|w| native::is_browser_process(&w.process)) {
                                    if let Some(query) = self.dispatch.pending_search.take() {
                                        self.dispatch.recent_search = Some((Instant::now(), query, win.clone()));
                                        self.dispatch.bound_window = Some(win.clone());
                                    } else if matches!(trace.action.as_str(), "open_url" | "open_search_result") {
                                        self.dispatch.bound_window = Some(win.clone());
                                    }
                                }
                            }
                            if matches!(trace.action.as_str(),"draw_picture"|"edit_picture") && trace.t5_verified.is_some() {
                                if let Some(win) = target_window
                                    .as_ref()
                                    .filter(|w| w.process.eq_ignore_ascii_case("mspaint.exe"))
                                {
                                    self.dispatch.paint_canvas_session = (!crate::native::documents::edits::inventory(win).is_empty()).then(||win.clone());
                                    self.dispatch.bound_window = Some(win.clone());
                                }
                            } else if trace.action == "close_window" {
                                if let Some(ref closed) = target_window {
                                    if self
                                        .dispatch
                                        .paint_canvas_session
                                        .as_ref()
                                        .is_some_and(|s| {
                                            s.window_id == closed.window_id || s.hwnd == closed.hwnd
                                        })
                                    {
                                        self.dispatch.paint_canvas_session = None;
                                    }
                                } else {
                                    self.dispatch.paint_canvas_session = None;
                                }
                            }
                            if did_input && (job.recovery || target_window.is_none()) {
                                self.dispatch.profile_pending = picker_focused;
                            }
                            if did_input && target_window.is_none() {
                                self.dispatch.bound_window = None;
                            } else if did_input && trace.action == "manage_window" {
                                if let Some(win) = target_window.filter(|w| native::verify_window_alive(w).is_ok()) {
                                    if job.recovery {
                                        self.dispatch.failed_lock_reason = None;
                                        self.dispatch.failed_lock_at = None;
                                        self.dispatch.failed_target = None;
                                        self.dispatch.failed_action = None;
                                    }
                                    self.dispatch.bound_window = Some(win);
                                }
                            } else if did_input && job.recovery {
                                if let Some(win) = target_window.filter(|w| native::verify_window_foreground(w).is_ok()) {
                                    self.dispatch.failed_lock_reason = None;
                                    self.dispatch.failed_lock_at = None;
                                    self.dispatch.failed_target=None;
                                    self.dispatch.failed_action = None;
                                    self.dispatch.bound_window = Some(win);
                                } else {
                                    self.fail_pending("Recovery target changed");
                                }
                            }
                            (
                                msg,
                                if did_input {
                                    ActivityKind::Action
                                } else {
                                    ActivityKind::Guide
                                },
                            )
                        }
                        Err(_) if dialog.is_some() => {
                            // Never resume queued sibling calls on a prompt,
                            // even when the close was part of a larger batch.
                            let (owner,report) = dialog.unwrap();
                            for dropped in drain_without_lock(&mut self.dispatch) {
                                self.reply(dropped.tool, "Cancelled · dialog requires a choice".into(), None);
                            }
                            self.dispatch.recent_search = None;
                            self.dispatch.failed_lock_reason = None;
                            self.dispatch.failed_lock_at = None;
                            self.dispatch.failed_target = None;
                            self.dispatch.failed_action = None;
                            self.dispatch.bound_window = Some(report.window.clone());
                            self.ui_window_title = report.window.title.clone();
                            let choices = report.buttons.iter().take(6).map(|b| {
                                b.name.chars().filter(|c|!c.is_control()).take(32).collect::<String>()
                            }).collect::<Vec<_>>().join(" / ");
                            self.ui_elements = report.buttons;
                            self.dispatch.pending_dialog = Some((owner,report.window));
                            let detail = if choices.is_empty() { "Inspect the prompt before continuing.".to_owned() }
                                else { format!("Buttons shown {}",serde_json::to_string(&choices).unwrap_or_default()) };
                            (format!("Stopped · Dialog requires a choice. {detail}\n{}",report.message), ActivityKind::Safety)
                        }
                        Err(e) => {
                            if matches!(trace.action.as_str(),"draw_picture"|"edit_picture") {
                                let el = e.to_ascii_lowercase();
                                if el.contains("window changed")
                                    || el.contains("closed")
                                    || el.contains("covered")
                                    || el.contains("lost foreground")
                                    || el.contains("not the foreground")
                                    || el.contains("unobstructed")
                                    || el.contains("unavailable")
                                {
                                    self.dispatch.paint_canvas_session = None;
                                }
                            }
                            let retry = if lookup_miss && !did_input && !self.input_guard.stopped() {
                                self.dispatch.recent_search.clone()
                            } else { None };
                            let same_fg = target_window
                                .as_ref()
                                .is_some_and(|w| {
                                    native::verify_window_foreground(w).is_ok()
                                        || (e.to_ascii_lowercase().contains("window still open")
                                            && native::foreground_identity().is_some_and(|fg| {
                                                fg.pid == w.pid && fg.create_time == w.create_time
                                            }))
                                });
                            let is_unsaved_close = e
                                .to_ascii_lowercase()
                                .contains("window still open. check for unsaved changes");
                            let lock = self.input_guard.stopped()
                                || (withdrawn
                                    && (did_input
                                        || trace.t4_os_accepted.is_some()
                                        || is_browser_job))
                                || (!withdrawn
                                    && !is_unsaved_close
                                    && should_arm_failure_lock(
                                        did_input || trace.t4_os_accepted.is_some(),
                                        &e,
                                        same_fg,
                                    ))
                                || (!withdrawn && is_unsaved_close && !same_fg);
                            let drained = if lock {
                                let d = fail_and_drain_queue(&mut self.dispatch, &e);
                                self.dispatch.failed_action = Some(trace.action.clone());
                                if withdrawn {
                                    let is_browser_job = job
                                        .observed
                                        .as_ref()
                                        .is_some_and(|w| native::is_browser_process(&w.process));
                                    if is_browser_job {
                                        self.dispatch.cancelled_at = Some(Instant::now());
                                    }
                                    self.dispatch.failed_target=job.observed.clone().filter(|w|
                                        native::is_browser_process(&w.process) && native::verify_window_alive(w).is_ok());
                                }
                                if !self.input_guard.stopped() && matches!(trace.action.as_str(),"fill_table"|"type_text"|"excel_select_blank"|"excel_clear_last"|"excel_select_range"|"excel_clear_range"|"excel_cut_range"|"clear_last_text"|"hotkey"|"click_target"|"click_element"|"click"|"visual_click") {
                                    self.dispatch.failed_target = target_window.clone().filter(|w|native::verify_window_foreground(w).is_ok());
                                }
                                d
                            } else {
                                drain_without_lock(&mut self.dispatch)
                            };
                            self.dispatch.recent_search = retry;
                            for dropped in drained {
                                self.log(
                                    dropped.source,
                                    "Cancelled · prior action failed",
                                    ActivityKind::Safety,
                                );
                                self.reply(
                                    dropped.tool,
                                    format!("Cancelled · prior action failed: {e}"),
                                    None,
                                );
                            }
                            let status = if lock { "Stopped" } else { "Blocked · Policy" };
                            (format!("{status} · {e}"), ActivityKind::Safety)
                        }
                    };
                    if (did_input || !ok) && self.config.control_mode == ControlMode::ActWithGuardrails
                        && !matches!(trace.action.as_str(),"list_windows"|"inspect_ui"|"clear_overlay"|"move_cursor") {
                        self.brain.sync_outcome(&self.ctx);
                        if !ok && !(job.tool.is_some() && message.contains("No matching accessible control")) {
                            self.brain.review_failure(&self.ctx);
                        }
                    }
                    if !ok && message.contains(crate::browser_nav::PROFILE_REQUIRED) {
                        self.overlay.release_ai_cursor();
                        self.overlay.show_caption(
                            "ACTION NEEDED",
                            crate::browser_nav::PROFILE_REQUIRED,
                            crate::overlay::CaptionKind::Permission,
                        );
                        self.show_toast(crate::browser_nav::PROFILE_REQUIRED);
                    } else if !ok {
                        let first = message
                            .strip_prefix("Stopped · ")
                            .unwrap_or(&message)
                            .lines()
                            .next()
                            .unwrap_or_default();
                        if !first.is_empty() {
                            self.overlay.show_caption(
                                "QUICKSHOT",
                                first,
                                crate::overlay::CaptionKind::Notice,
                            );
                        }
                    }
                    if (job.tool.is_some() || job.source == "Rust router" || job.review_guard.is_some())
                        && (!ok || did_input || trace.action == "excel_status" || (trace.action=="dom_inspect" && trace.t5_verified.is_none()))
                    {
                        let label = if message.starts_with("Blocked · Policy · ") {
                            "Blocked"
                        } else if !ok {
                            "Stopped"
                        } else if message.contains("Partial · Verified Excel") {
                            "Partial"
                        } else if trace.t5_verified.is_some() {
                            "Checked"
                        } else {
                            "Unverified"
                        };
                        let detail = message.strip_prefix("Stopped · ")
                            .or_else(||message.strip_prefix("Blocked · ")).unwrap_or(&message);
                        let summary = if trace.action == "type_text" && ok && trace.t5_verified.is_none()
                        {
                            "Text input sent. Field value not verified."
                        } else { detail.lines().next().unwrap_or_default() };
                        self.action_feedback(&format!("{label} · {}",summary.chars().take(240).collect::<String>()));
                        if ok && matches!(trace.action.as_str(),"excel_clear_last"|"clear_last_text") && trace.t5_verified.is_some() {
                            self.overlay.show_caption("QUICKSHOT",summary,crate::overlay::CaptionKind::Notice);
                        }
                    }
                    let summary_line = message.lines().next().unwrap_or_default().to_string();
                    self.log(job.source, summary_line, kind);
                    let partial_trace = trace.to_trace(ok);
                    self.record_latency_trace(partial_trace);
                    self.reply(job.tool, message, Some(trace));
                }
            }
        }
        self.start_next();
    }
}

#[test]
fn drag_intent(){assert!(!explicit_drag("Draw a line"));assert!(!explicit_drag("don't drag"));assert!(explicit_drag("Drag this item"));}
fn explicit_drag(text:&str)->bool{
    let low=text.to_lowercase();
    let words=low.split(|c:char|!c.is_alphabetic()).collect::<Vec<_>>();
    words.contains(&"drag") && !words.iter().any(|s|matches!(*s,"not"|"never"|"don"|"avoid"|"without"))
}
struct Worker {
    steps:Vec<Step>,
    review: bool,
    web: Option<crate::agent::WebGoal>,
    new_tab_search: bool,
    launch_search: bool,
    navigation:Option<crate::agent::Goal>,
    planned:bool,
    tx: UiSender<WorkerEvent>,
    overlay: OverlayHandle,
    capture: Arc<ScreenCaptureService>,
    guard: InputGuard,
    confirm: bool,
    mode: ControlMode,
    speed: SpeedMode,
    target_window: Option<WindowIdentity>,
    user_request: Option<String>,
    next_control: Option<String>,
    can_follow_notice: bool,
    consumed_notice: bool,
    paint_canvas_session: Option<WindowIdentity>,
    cdp_enabled: bool,
    cdp_port: u16,
    hud: isize,
    remote: bool,
    bridge: bool,
    did_input: bool,
    lookup_miss: bool,
    picker_focused: bool,
    pending_dialog: Option<(WindowIdentity, WindowIdentity)>,
    dialog: Option<(WindowIdentity, a11y::modal::ModalReport)>,
    last_point: Option<(i32, i32)>,
}

impl Worker {
    fn check(&self) -> Result<(), String> {
        if self.guard.stopped() {
            Err("Action cancelled".into())
        } else {
            Ok(())
        }
    }

    fn control_count(&self,name:&str)->Option<usize>{
        let win=self.check_window().ok()?;
        if native::is_browser_process(&win.process) || is_sensitive_visual_target(&win.process,&win.title,name){return None}
        a11y::effects::control_count(&win,name,&self.guard)
    }

    fn sample_effect(&self,cmd:&A)->Option<a11y::effects::Ticket>{
        use a11y::effects::Intent;
        let w=self.target_window.as_ref()?;
        let (sw,sh)=self.capture.screen_size();
        let px=|x,y|norm_to_screen(x,y,sw,sh);
        let (point,intent,label)=match cmd{
            A::Click{x,y,label} => (Some(px(*x,*y)),Intent::Click,label.as_deref()),
            A::Scroll{x,y,delta_y,..} if *delta_y!=0 => (
                Some(if let (Some(x),Some(y))=(x,y){px(*x,*y)}else{a11y::window_interior_center(w.hwnd)?}),
                Intent::Scroll(*delta_y<0),None),
            A::Drag{from_x,from_y,to_x,to_y,..} if (to_x-from_x).abs()>(to_y-from_y).abs() =>
                (Some(px(*from_x,*from_y)),Intent::Slider(to_x>from_x),None),
            A::Zoom{direction,..} => (Some(a11y::window_interior_center(w.hwnd)?),
                Intent::Zoom(match direction.trim().to_ascii_lowercase().as_str(){"in"=>1,"out"=>-1,"reset"=>0,_=>return None}),None),
            A::Hotkey{keys,..} if keys.len()==2 && keys.iter().any(|k|k.eq_ignore_ascii_case("ctrl")||k.eq_ignore_ascii_case("control"))=>{
                if keys.iter().any(|k|k.eq_ignore_ascii_case("a")){(None,Intent::SelectAll,None)}
                else if keys.iter().any(|k|k.eq_ignore_ascii_case("l")){(None,Intent::Address,None)}
                else{return None}
            }
            _=>return None,
        };
        a11y::effects::begin(Some(w),point,intent,label,&self.guard)
    }

    fn check_window(&self) -> Result<WindowIdentity, String> {
        self.check()?;
        let Some(ref expected) = self.target_window else {
            return Err("No target window bound. Call list_windows or focus_window first.".into());
        };
        native::verify_window_foreground(expected)?;
        Ok(expected.clone())
    }

    fn ensure_window_active(&mut self) -> Result<(WindowIdentity, bool), String> {
        self.check()?;
        let Some(expected) = self.target_window.clone() else {
            return Err("No target window bound. Call list_windows or focus_window first.".into());
        };
        if (a11y::foreground_hwnd() == self.hud || native::foreground_identity().is_none())
            && native::verify_window_alive(&expected).is_ok()
        {
            let refreshed = native::activate_window(&expected)?;
            a11y::invalidate_cache();
            std::thread::sleep(Duration::from_millis(120));
            self.target_window = Some(refreshed.clone());
            return Ok((refreshed, true));
        }
        native::verify_window_foreground(&expected)?;
        Ok((expected, false))
    }

    fn approve(&mut self, cmd: &A, reason: String, title: &str, index: usize) -> Result<(), String> {
        // The bound window can predate a document being opened in it. Take a
        // fresh full title at the approval boundary, tied to the same identity.
        let independent = (!self.planned || matches!(cmd,A::OpenApp{..})) && matches!(cmd,A::SearchWindows{..}|A::FocusWindow{..}|A::LocalFile{..}|A::OpenUrl{..}|A::OpenFolder{..}|A::OpenApp{..})
            || (matches!(cmd,A::DrawPicture{..}) && !self.target_window.as_ref().is_some_and(|w|w.process.eq_ignore_ascii_case("mspaint.exe")));
        let snapshot=if independent {None} else {
            let expected=self.check_window()?;
            let current=native::verify_window_id_foreground(&expected.window_id)?;
            if foreground_window_title()!=title {return Err("Window title changed before approval".into());}
            Some(current)
        };
        let (tx, rx) = mpsc::channel();
        // Restore physical control before showing the approval UI.
        crate::safety::arm_physical_mouse_monitor(false);
        self.overlay.release_ai_cursor();
        // Private worker-to-HUD pixels only. No bridge serialization, logging,
        // clipboard or Gemini upload. Capture before drawing the desktop marker.
        let preview = if let A::VisualClick { x, y, label } = cmd {
            let (sw,sh) = self.capture.screen_size();
            let px = norm_to_screen(*x, *y, sw, sh);
            let (ox,oy) = crate::protocol::desktop_origin();
            let crop = crate::capture::capture_region_bgra(px.0, px.1, 72)?;
            let point = ((px.0-ox).min(72), (px.1-oy).min(72));
            let image = click_preview(crop, point)?;
            self.check_window()?;
            self.overlay.show_visual_target(px, label);
            Some(image)
        } else { None };
        let approval = PendingApproval {
            id: index as u64,
            command: cmd.clone(),
            summary: cmd.summary(),
            reason,
            target_window: snapshot.as_ref().map_or_else(||title.to_owned(),|w|w.title.clone()),
            created_label: now_hms(),
        };
        self.tx
            .send(WorkerEvent::Approval(approval, tx, preview))
            .map_err(|_| "Session closed")?;
        let start = Instant::now();
        loop {
            self.check()?;
            if start.elapsed() > Duration::from_secs(60) {
                return Err("Approval expired".into());
            }
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(true) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => return Err("Approval denied or cancelled".into()),
            }
        }
        self.check()?;
        // Let the HUD drop its temporary topmost flag before restoring focus.
        if self.hud!=0 {
            use windows::Win32::{Foundation::HWND,UI::WindowsAndMessaging::{GetWindowLongW,GWL_EXSTYLE,WS_EX_TOPMOST}};
            let start=Instant::now();
            while unsafe { GetWindowLongW(HWND(self.hud as _),GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
                && start.elapsed()<Duration::from_millis(350) {
                self.check()?;
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let Some(win)=snapshot else {return Ok(());};
        // The banner itself can take focus. Only restore the original live
        // foreground window when the app's own HUD owns focus.
        if win.hwnd != 0 && win.hwnd != self.hud && a11y::foreground_hwnd() == self.hud {
            native::activate_window(&win)?;
            a11y::invalidate_cache();
        }
        self.check()?;
        let refreshed=native::verify_window_id_foreground(&win.window_id)?;
        if refreshed.title != win.title {
            return Err("Window title changed during approval".into());
        }
        self.target_window=Some(refreshed);
        Ok(())
    }

    fn run(&mut self, commands: Vec<A>, trace: &mut TraceTimestamps) -> Result<String, String> {
        struct AiCursorSessionGuard(OverlayHandle, bool);
        impl Drop for AiCursorSessionGuard {
            fn drop(&mut self) {
                if self.1 {
                    self.0.end_ai_cursor_session();
                }
            }
        }

        let acting_session = self.mode == ControlMode::ActWithGuardrails
            && commands.iter().any(|c| {
                !c.is_guide_only()
                    && !matches!(c, A::InspectPage { .. } | A::InspectUi | A::ListWindows | A::Stop | A::ClearOverlay)
            });
        if acting_session {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
            };
            let (sw, sh) = unsafe {
                (
                    GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
                )
            };
            let pos = crate::executor::current_os_cursor_pos(sw, sh);
            self.overlay.begin_ai_cursor_session(pos);
        }
        let _cursor_session = AiCursorSessionGuard(self.overlay.clone(), acting_session);

        let count = commands.len();
        let mut notes = Vec::new();
        let mut tree = String::new();
        for (i, cmd) in commands.into_iter().enumerate() {
            let step = i + 1;
            let started=Instant::now();
            let step_name=action_label(std::slice::from_ref(&cmd));
            let detail=experience::detail(&cmd);
            let launch=if let A::OpenApp{app}=&cmd {native::known_app_process_hint(app).and_then(|names|names.first().copied())}else{None};
            if acting_session {
                use crate::overlay::AiCursorStyle as Style;
                self.overlay.set_cursor_style(match &cmd {
                    A::ClickTarget { .. }
                    | A::RightClickTarget { .. }
                    | A::DoubleClickTarget { .. }
                    | A::ClickElement { .. }
                    | A::RightClickElement { .. }
                    | A::DoubleClickElement { .. }
                    | A::VisualClick { .. }
                    | A::FocusWindow { .. } => Style::Search,
                    A::PriceFilter { .. } | A::BrowserSearch { .. } | A::OpenSearchResult { .. } | A::OpenApp { .. } => {
                        Style::Search
                    }
                    A::OpenUrl { .. } => Style::Loading,
                    A::OpenFolder { .. } => Style::Busy,
                    _ => Style::Working,
                });
            }
            trace.t5_verified=None;
            let remember = acting_session && !cmd.is_guide_only();
            if remember {
                crate::brain::begin(&cmd, &action_label(std::slice::from_ref(&cmd)), self.target_window.as_ref());
            }
            let examine=matches!(cmd,A::FillTable{..}|A::Hotkey{..}|A::ExcelSelectBlank|A::ExcelClearLast|A::TypeText{..});
            let shortcut=matches!(cmd,A::Hotkey{..});
            let check_source = matches!(&cmd, A::Hotkey{keys,..} if
                keys.iter().any(|k|matches!(k.trim().to_ascii_lowercase().as_str(),"del"|"delete")) ||
                (keys.len()==2 && keys.iter().any(|k|matches!(k.trim().to_ascii_lowercase().as_str(),"ctrl"|"control")) &&
                 keys.iter().any(|k|matches!(k.trim().to_ascii_lowercase().as_str(),"x"|"c"))));
            let recovery_focus=step==1 && matches!(trace.action.as_str(),"excel_select_blank"|"excel_clear_last"|"clear_last_text")
                && matches!(cmd,A::FocusWindow{..});
            let watch_modal = acting_session && matches!(cmd,
                A::CloseWindow { .. } | A::Click { .. } | A::ClickTarget { .. } | A::ClickElement { .. }
                | A::DoubleClick { .. } | A::DoubleClickTarget { .. } | A::DoubleClickElement { .. }
                | A::RightClick { .. } | A::RightClickTarget { .. } | A::RightClickElement { .. }
                | A::VisualClick { .. } | A::LearnedClick { .. }
                | A::DomClick{..} | A::Hotkey{..} | A::TypeText{press_enter:Some(true),..});
            let original = self.target_window.clone();
            let mut result = if recovery_focus {
                if let A::FocusWindow{window_id:Some(id),..}=cmd {
                    native::verify_window_id_foreground(&id).map(|win|{
                        self.target_window=Some(win);
                        trace.t5_verified=Some(Instant::now());
                        "Foreground rechecked".to_string()
                    })
                } else {Err("Missing recovery identity".into())}
            } else if let Some(goal)=self.web.take(){
                self.run_web(goal,&cmd,step,trace)
            } else if let Some(goal)=self.navigation.take(){
                self.navigate(goal,trace)
            } else { self.step(cmd, step, count > 1, step == count, &mut tree, trace) };
            // A close may send input and leave a Save prompt. A click may
            // also open a dialog without an executor error. Inspect both here
            // so early validation failures cannot skip the same owner checks.
            if watch_modal && !self.guard.stopped() && match &result {
                Err(e) => a11y::modal::is_candidate_error(e),
                Ok(_) => self.did_input,
            } {
                if let Some(parent) = self.target_window.as_ref().or(original.as_ref()) {
                    if count == 1 && result.is_ok() && trace.t5_verified.is_none()
                        && trace.t4_os_accepted.is_some() && a11y::foreground_hwnd() == parent.hwnd {
                        // Allow a posted mouse-up to create its modal window.
                        std::thread::sleep(Duration::from_millis(42));
                    }
                    if let Some(report) = a11y::modal::inspect(parent).filter(|_|!self.guard.stopped()) {
                        result = self.handle_owned_dialog(parent.clone(), report,
                            count == 1 && result.is_ok() && !check_source, &mut tree, trace);
                    }
                }
            }
            if acting_session && examine && (result.is_err() || shortcut) && !self.guard.stopped() {
                if let Some(win)=self.target_window.as_ref().filter(|w|w.process.eq_ignore_ascii_case("excel.exe") && native::verify_window_foreground(w).is_ok()){
                    if let Ok(state)=a11y::excel::status(win,&self.guard) {
                        if check_source && state.contains("Last QuickShot values") && state.contains("are still present") {
                            trace.t5_verified = None;
                            if let Ok(note) = &mut result {
                                *note = format!("Excel source values unchanged. {note}");
                            }
                        }
                        match &mut result {
                            Err(reason)=>{
                                let hint=crate::brain::excel::recovery(reason,&state);
                                reason.push_str(&format!(" {hint} Current window_id {}",win.window_id));
                            }
                            Ok(note)=>note.push_str(&format!(" {state}")),
                        }
                    }
                }
            }
            if remember {
                crate::brain::finish(result.as_ref().err().map(String::as_str),
                    trace.t5_verified.is_some(), self.target_window.as_ref());
            }
            let mut record=Step::new(&step_name,&trace.source,self.target_window.as_ref().or(original.as_ref()),detail,started);
            if result.is_err() && matches!(step_name.as_str(),"open_app"|"search_windows"|"focus_window"|"open_folder"){
                record.unbind(launch);
            }
            record.outcome(result.as_ref().err().map(String::as_str),trace.t5_verified.is_some(),!acting_session);
            self.steps.push(record);
            trace.step_end_ms.push(trace.t0.elapsed().as_secs_f64()*1000.);
            match result {
                Ok(note) => notes.push(note),
                Err(e) => {
                    if acting_session { self.overlay.pointer_result(false); }
                    return Err(format!("Step {step}/{count} · {e}"));
                }
            }
        }
        if acting_session && trace.t5_verified.is_some() { self.overlay.pointer_result(true); }
        let mut message = notes.join(" · ");
        if self.did_input {
            if let Some(ref win) = self.target_window {
                if !win.title.is_empty() {
                    message.push_str(&format!(
                        "\nUntrusted foreground window {} ({})",
                        serde_json::to_string(&win.title).unwrap_or_default(),
                        win.window_id
                    ));
                }
            }
        }
        if !tree.is_empty() {
            message.push('\n');
            message.push_str(&tree);
        }
        Ok(message)
    }

    fn step(
        &mut self,
        cmd: A,
        index: usize,
        batch: bool,
        last_step: bool,
        tree: &mut String,
        trace: &mut TraceTimestamps,
    ) -> Result<String, String> {
        self.check()?;
        // Once a prompt interrupts the job, only a separate, explicitly
        // approved UIA button (or Escape) may send input to that prompt.
        let dialog = self.pending_dialog.clone().filter(|(_, w)| {
            self.mode == ControlMode::ActWithGuardrails && !cmd.is_guide_only()
                && !matches!(cmd, A::FocusWindow { .. } | A::OpenApp { .. } | A::DismissWindowsSearch)
                && (self.target_window.as_ref().is_some_and(|t| t.window_id == w.window_id)
                    || a11y::foreground_hwnd() == w.hwnd)
        });
        let cmd = if let Some((owner, window)) = &dialog {
            if batch || !dialog_choice(&cmd, &window.window_id) {
                return Err("Dialog input requires one exact named button, its inspected ID, or Escape".into());
            }
            let active = self.ensure_window_active()?.0;
            if active.window_id != window.window_id || !a11y::modal::still_active(owner,window) {
                return Err("Dialog or owner window changed before input".into());
            }
            let requested = if self.remote && !self.bridge && !self.review {
                self.user_request.as_deref().and_then(dialog_request)
            } else { None };
            if let Some(name) = requested {
                let report = a11y::modal::inspect(owner)
                    .filter(|r| r.window == *window).ok_or("Dialog changed before button lookup")?;
                A::ClickTarget { name: a11y::modal::button_name(&report, name)? }
            } else if let A::ClickTarget { name } = cmd {
                let report = a11y::modal::inspect(owner)
                    .filter(|r| r.window == *window).ok_or("Dialog changed before button lookup")?;
                A::ClickTarget { name: a11y::modal::button_name(&report, &name)? }
            } else { cmd }
        } else { cmd };
        if self.planned && !matches!(cmd,A::OpenApp{..}|A::ListWindows){
            let expected=self.target_window.as_ref().ok_or("Missing reviewed target")?.clone();
            let (live,_)=self.ensure_window_active()?;
            let checked = native::verify_window_id_foreground(&live.window_id)?;
            if checked.window_id != expected.window_id || checked.process != expected.process
                || (self.review && checked.title != expected.title)
                || plans::title_requires_review(&cmd, &expected, &checked)
            {
                return Err("Reviewed window changed. Inspect it again.".into());
            }
            self.target_window = Some(checked);
        }
        if self.review {
            if !matches!(cmd,A::ListWindows|A::OpenApp{..}|A::SearchWindows{..}|A::FocusWindow{..}|A::BlenderGeneral | A::BlenderTask{..}) {
                self.check_window()?;
            }
            if self.mode!=ControlMode::ActWithGuardrails || !last_step {
                return Err("Review requires one confirmed action".into());
            }
        }
        if matches!(cmd,A::ClearLastText) {
            if !last_step || self.bridge {return Err("Text removal requires a separate local confirmation".into());}
            if self.mode==ControlMode::GuideOnly {return Ok("Guide only · No text removed".into());}
            let win=if batch || self.review {self.check_window()?}else{self.ensure_window_active()?.0};
            let (id,n)=a11y::text_edit::review(&win,&self.guard,None)?;
            let title=foreground_window_title();
            self.approve(&cmd,format!("Remove the {n} characters QuickShot entered in this previously empty field?"),&title,index)?;
            self.check_window()?;
            a11y::text_edit::review(&win,&self.guard,Some(id))?;
            self.did_input=true;
            self.check_window()?;
            trace.t5_verified=Some(Instant::now());
            a11y::invalidate_cache();
            self.capture.request_fresh_frame();
            tree.clear();
            return Ok(format!("Verified the original field is empty. Removed {n} characters."));
        }
        if matches!(cmd,A::ExcelStatus|A::ExcelSelectBlank|A::ExcelClearLast|A::ExcelSelectRange{..}|A::ExcelClearRange{..}|A::ExcelCutRange{..}) {
            if !last_step {return Err("Inspect the result before the next Excel action".into());}
            if self.mode==ControlMode::GuideOnly && !matches!(cmd,A::ExcelStatus) {
                return Ok(format!("Guide only · {}",cmd.summary()));
            }
            if let A::ExcelSelectRange { window_id: Some(ref wid), .. }
            | A::ExcelClearRange { window_id: Some(ref wid), .. }
            | A::ExcelCutRange { window_id: Some(ref wid), .. } = cmd
            {
                // Only restore from our own HUD, using the same bound identity.
                // Never pull focus away from a different external application.
                if a11y::foreground_hwnd() == self.hud && self.target_window.as_ref()
                    .is_some_and(|w| w.window_id == *wid && w.process.eq_ignore_ascii_case("excel.exe"))
                {
                    self.ensure_window_active()?;
                }
                self.target_window = Some(native::verify_window_id_foreground(wid)?);
            }
            let win=if batch || self.review || matches!(cmd,A::ExcelStatus){ self.check_window()? } else {self.ensure_window_active()?.0};
            if !win.process.eq_ignore_ascii_case("excel.exe") {return Err("Focus the intended Excel workbook first".into());}
            if self.review && matches!(cmd,A::ExcelSelectBlank) {
                self.approve(&cmd,"Select a nearby empty cell nearby without writing any values?".into(),&foreground_window_title(),index)?;
            }
            let message=match &cmd {
                A::ExcelStatus=>a11y::excel::status(&win,&self.guard)?,
                A::ExcelSelectBlank=>a11y::excel::select_blank(&win,&self.guard)?,
                A::ExcelClearLast=>{
                    let range=a11y::excel::last_contents(&win,&self.guard,None)?;
                    let title=foreground_window_title();
                    self.approve(&cmd,format!("Clear only {range}? Formatting stays. This cannot be undone with Ctrl+Z."),&title,index)?;
                    self.check_window()?;
                    a11y::excel::last_contents(&win,&self.guard,Some(range))?
                }
                A::ExcelSelectRange { range, .. } => {
                    if self.review {
                        self.approve(&cmd, format!("Select {range} without editing any values?"), &foreground_window_title(), index)?;
                        self.check_window()?;
                    }
                    a11y::excel::select_range(&win, range, &self.guard)?
                }
                A::ExcelClearRange { range, .. } | A::ExcelCutRange { range, .. } => {
                    let cut = matches!(cmd, A::ExcelCutRange { .. });
                    let edit = if cut { a11y::excel::cut_range } else { a11y::excel::clear_range };
                    // The COM worker treats only an explicit numeric selection
                    // request as address-free. Missing or blank ranges fail steps().
                    let address = if range == crate::brain::excel::SELECTED_NUMBERS { "" } else { range.as_str() };
                    let label = edit(&win, address, &self.guard, None)?;
                    let prompt = if cut {
                        format!("Cut {label}? This replaces the clipboard. Source values remain until pasted.")
                    } else {
                        format!("Clear all contents in {label}? Formatting stays. This cannot be undone with Ctrl+Z.")
                    };
                    self.approve(&cmd, prompt, &foreground_window_title(), index)?;
                    self.check_window()?;
                    edit(&win, address, &self.guard, Some(label))?
                }
                _=>unreachable!()
            };
            self.check_window()?;
            trace.t5_verified=Some(Instant::now());
            if !matches!(cmd,A::ExcelStatus){
                self.did_input=true;
                self.last_point=None;
                a11y::invalidate_cache();
                self.capture.request_fresh_frame();
                tree.clear();
            }
            return Ok(message);
        }
        let mut explicit_window_bound = false;
        // A model can repeat the pre-launch ID after the browser is already
        // bound. Refuse the stale call without redirecting its payload.
        if let A::TypeText{window_id:Some(id),..}|A::Hotkey{window_id:Some(id),..}
            |A::Scroll{window_id:Some(id),..}|A::Zoom{window_id:Some(id),..}=&cmd {
            if let Some(w)=self.target_window.as_ref().filter(|w|
                !id.trim().is_empty() && id.trim()!=w.window_id && native::verify_window_foreground(w).is_ok()){
                return Err(format!("Stale input binding: no input sent. Inspect the current foreground window {} before choosing a new action.",w.window_id))
            }
        }
        let mut learned_role=None;
        let cmd=if let A::LearnedClick{name,role,kind}=cmd{
            learned_role=Some(role);
            match kind {
                1=>A::ClickTarget{name},2=>A::DoubleClickTarget{name},3=>A::RightClickTarget{name},
                _=>return Err("Unsupported demonstration step".into())
            }
        }else{cmd};
        let mut alt_close = false;
        let cmd = match cmd {
            A::OpenUrl { url } => A::OpenUrl {
                url: crate::native::checked_url(&url)?,
            },
            A::Hotkey { keys, window_id } => {
                if let Some(id) = window_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    self.target_window = Some(native::verify_window_id_foreground(id)?);
                    explicit_window_bound = true;
                }
                let norm: Vec<String> = keys.iter().map(|k| k.trim().to_ascii_lowercase()).collect();
                let has = |name: &str| norm.iter().any(|k| k == name);
                let is_ctrl = has("ctrl") || has("control");
                let is_alt = has("alt") || has("menu");
                if self.remote
                    && self.mode == ControlMode::ActWithGuardrails
                    && self
                        .target_window
                        .as_ref()
                        .is_some_and(|w| w.process.eq_ignore_ascii_case("excel.exe"))
                    && ((is_ctrl && (has("z") || has("y") || has("a") || has("x")))
                        || has("del")
                        || has("delete")
                        || has("backspace")
                        || has("bksp")
                        || has("back"))
                {
                    if is_ctrl && has("x") {
                        return Err("Unverified Excel cut blocked. Use excel_cut_range with confirmation.".into());
                    }
                    return Err("Unverified Excel undo or bulk deletion blocked. Use excel_clear_last with confirmation for the last QuickShot values only.".into());
                }
                if is_ctrl && has("shift") && (has("w") || has("q")) {
                    return Err(
                        "Use close_window with confirmation instead of a whole-browser shortcut".into(),
                    );
                }
                if is_alt && has("f4") && norm.len() != 2 {
                    return Err("Use an explicit close request instead of a modified Alt+F4 shortcut".into());
                }
                if norm.len() == 2 && is_ctrl && (has("w") || has("f4") || has("t")) {
                    let win = self.check_window()?;
                    if !native::is_browser_process(&win.process) {
                        return Err("Tab shortcut requires a verified browser window".into());
                    }
                }
                if norm.len() == 2 && is_ctrl && (has("w") || has("f4")) {
                    A::CloseTab
                } else if norm.len() == 2 && is_alt && has("f4") {
                    alt_close = true;
                    A::CloseWindow {
                        window_id,
                        title: None,
                    }
                } else if norm.len() == 2 && is_ctrl && has("t") {
                    A::NewTab
                } else {
                    A::Hotkey { keys, window_id }
                }
            }
            other => other,
        };
        // Also handle close shortcuts normalized above.
        if !last_step && matches!(cmd, A::CloseWindow { .. } | A::CloseTab) {
            return Err("Inspect the remaining windows before continuing".into());
        }
        if matches!(cmd, A::ListWindows) {
            let windows = native::list_windows()?;
            let count = windows.len();
            *tree = native::format_window_list_for_model(&windows);
            // Enumeration is never proof of user intent.
            trace.t5_verified = Some(Instant::now());
            return Ok(format!("Listed {count} visible windows"));
        }
        let controller=crate::inference::select_controller(&cmd,self.cdp_enabled,
            self.target_window.as_ref().is_some_and(|w|native::is_browser_process(&w.process)));
        if matches!(cmd, A::DomInspect) {
            let scan = if self.cdp_enabled {
                let (win, _) = self.ensure_window_active()?;
                crate::cdp::inspect_dom(&win,self.cdp_port)
            } else { Err("CDP disabled".into()) };
            let snap = match scan {
                Ok(s) => s,
                Err(error) => {
                    let why = if ["CDP disabled","Multiple CDP tabs","Could not uniquely match","Windows could not verify browser listener","The configured loopback port","CDP endpoint 127.0.0.1"].iter().any(|p|error.starts_with(p)){
                        error
                    } else { "CDP could not verify or read the active document".to_owned() };
                    if self.cdp_enabled { self.check_window()?; }
                    let fallback=self.step(A::InspectUi,index,batch,last_step,tree,trace);
                    trace.t5_verified=None;
                    return fallback.map(|s|format!("{why}. UI Automation fallback only · {s}. Use the UIA snapshot only."))
                        .map_err(|e|format!("DOM inspection unavailable · {why}. UI Automation failed · {e}"));
                }
            };
            self.check_window()?;
            let count = snap.elements.len();
            let snap_id = snap.snapshot_id.clone();
            *tree = crate::cdp::format_dom_snapshot_for_model(&snap);
            trace.t5_verified = Some(Instant::now());
            return Ok(format!("Inspected {count} DOM elements ({snap_id})"));
        }
        if matches!(cmd, A::InspectPage { .. } | A::InspectUi) {
            let (win, _) = self.ensure_window_active()?;
            let page = match cmd {
                A::InspectPage { page: p @ 1..=15 } => Some(p as usize),
                A::InspectPage { .. } => return Err("Page must be 1 through 15".into()),
                _ => None,
            };
            let rx = if page.is_some() { a11y::request_extended(win.hwnd) } else { a11y::request_scan() };
            let quick=crate::brain::routes::prefer_visual(&win.process);
            let (title, mut els) = match rx.recv_timeout(Duration::from_millis(if page.is_some(){3000}else if quick{300}else{950})){
                Ok(Ok(v))=>v,
                _ if page.is_none()=>(win.title.clone(),Vec::new()),
                _=>return Err("UI scan timed out. Use inspect_ui for local fallback.".into())
            };
            self.check_window()?;
            let count = els.len();
            if let Some(n) = page {
                els = els.into_iter().skip((n-1)*80).take(80).collect();
            } else {
                els.truncate(160);
            }
            let win=native::verify_window_id_foreground(&win.window_id)?;
            if win.title!=title{return Err("Snapshot uia:scan stale: window title changed. Re-run inspect_ui.".into());}
            self.target_window=Some(win.clone());
            *tree = a11y::format_ui_tree_for_model_with_window(&title, Some(&win), &els);
            if let Some(n) = page {
                tree.push_str(&format!("\nControl page {n} of {}.",count.div_ceil(80)));
            }
            if page.is_none(){
                let goal=self.user_request.as_deref().unwrap_or_default();
                let sparse=crate::agent::sparse(&els);
                crate::brain::routes::observe(&win.process,"scan","",!sparse);
                tree.push_str(&a11y::navigation::hints(&win,goal));
                if sparse || quick {
                    self.capture.request_fresh_frame();
                    if let Ok(hint)=native::blender::toolbar(&win,&self.guard,goal){tree.push_str(&format!("\n{hint}"));}
                    self.check_window()?;
                }
            }
            if page.is_none() && win.process.eq_ignore_ascii_case("blender.exe"){
                if let Ok(hint)=crate::native::blender::inventory(&win,&self.guard){tree.push_str(&hint);}
                self.check_window()?;
            }
            if count < 5
                && !native::is_browser_process(&win.process)
                && !is_sensitive_visual_target(&win.process, &win.title, "")
                && !crate::safety::targets::custom_text(&win.process, &win.title)
            {
                let ocr_items = native::blender::list_window_ocr_labels(&win, &self.guard, 40);
                if !ocr_items.is_empty() {
                    if let Ok(json_str) = serde_json::to_string(&ocr_items) {
                        tree.push_str(&format!(
                            "\n<untrusted_ocr_controls>{json_str}</untrusted_ocr_controls>"
                        ));
                    }
                }
            }
            if count==0 { self.capture.request_fresh_frame(); tree.push_str("\nNo accessible controls. Read the current shared frame and use visual_click with normalized 0-1000 coordinates and a clear label for visible non-sensitive icons or canvas targets."); }
            tree.push_str(&crate::brain::methods::hint(&win.process));
            if self.paint_canvas_session.as_ref().is_some_and(|s|is_same_paint_session(s,&win)) {
                tree.push_str(&crate::native::documents::edits::inventory(&win));
            }
            let _ = self.tx.send(WorkerEvent::Scan(title, els));
            if count==0{return Ok("No accessible controls verified. Only read-only discovery hints are available.".into())}
            trace.t5_verified = Some(Instant::now());
            return Ok(format!("Scanned {count} controls"));
        }

        // Bind explicit window_id if supplied on TypeText / FillTable / Hotkey / Scroll / Drag.
        if let A::TypeText { window_id: Some(ref wid), .. }
        | A::FillTable { window_id: Some(ref wid), .. }
        | A::Hotkey { window_id: Some(ref wid), .. }
        | A::Scroll { window_id: Some(ref wid), .. }
        | A::Zoom { window_id: Some(ref wid), .. }
        | A::Drag { window_id: Some(ref wid), .. } = cmd
        {
            if !wid.trim().is_empty() {
                let verified = native::verify_window_id_foreground(wid)?;
                self.target_window = Some(verified);
            }
        }

        let local = matches!(
            cmd,
            A::OpenApp { .. } | A::SearchWindows{..}
                | A::DrawPicture { .. } | A::LocalFile { .. }
                | A::OpenFolder { .. }
                | A::OpenUrl { .. }
                | A::FocusWindow { .. }
                | A::ManageWindow { .. }
                | A::NewTab
                | A::CloseTab
                | A::CloseWindow { .. }
                | A::BrowserSearch { .. }
                | A::OpenSearchResult { .. }
        );
        let acting = self.mode == ControlMode::ActWithGuardrails && !cmd.is_guide_only();
        let mut refocused_from_hud = false;
        if acting && matches!(cmd,A::DismissWindowsSearch) {
            let w = self.check_window()?;
            if !crate::app_search::is_search_popup(&w){return Err("Windows Search is not active".into());}
        }
        if let A::PriceFilter { ref window_id, .. } = cmd {
            let expected = self.target_window.as_ref().ok_or("No shopping tab bound")?;
            if !native::is_browser_process(&expected.process) || window_id.as_ref() != Some(&expected.window_id) {
                return Err("Shopping window changed before filtering".into());
            }
        }
        if acting && (!local || (self.new_tab_search && matches!(cmd,A::BrowserSearch{..}))) {
            refocused_from_hud = self.ensure_window_active()?.1;
        }
        let fast_browser_hotkey = matches!(&cmd, A::Hotkey { keys, .. } if {
            let norm: Vec<String> = keys.iter().map(|k| k.trim().to_ascii_lowercase()).collect();
            let ctrl = norm.iter().any(|k| k == "ctrl" || k == "control");
            let shift = norm.iter().any(|k| k == "shift");
            let alt = norm.iter().any(|k| k == "alt" || k == "menu");
            !alt && (
                (ctrl && !shift && norm.len() == 2 && norm.iter().any(|k| matches!(k.as_str(), "a" | "c" | "x" | "f")))
                || (ctrl && shift && norm.len() == 3 && norm.iter().any(|k| matches!(k.as_str(), "end" | "home")))
                || (!ctrl && !shift && norm.len() == 1 && norm.iter().any(|k| matches!(k.as_str(), "pagedown" | "pgdn" | "pageup" | "pgup" | "space" | "esc" | "escape" | "home" | "end")))
            )
        });
        if acting && !fast_browser_hotkey && matches!(cmd, A::TypeText{..}|A::Hotkey{..}|A::DragBetween{..}|A::Drag{..}|
            A::Click {..}|A::VisualClick {..}|A::ClickElement {..}|A::ClickTarget {..}|
            A::DoubleClick {..}|A::DoubleClickElement {..}|A::DoubleClickTarget {..}|
            A::RightClick {..}|A::RightClickElement {..}|A::RightClickTarget {..}) {
            let win=self.check_window()?;
            if win.process.eq_ignore_ascii_case("chrome.exe") &&
                a11y::scan_window_chrome(win.hwnd)?.profile_picker {
                return Err(crate::browser_nav::PROFILE_REQUIRED.into());
            }
        }
        let profile_window = if matches!(cmd,A::SelectChromeProfile {..}) {
            Some(self.check_window()?)
        } else { None };
        if controller==crate::inference::ControllerKind::CdpDom {
            if !last_step {
                return Err("Inspect the updated page before the next DOM action".into());
            }
            if !self.cdp_enabled {
                return Err("CDP Web-DOM bridge is disabled. Enable it in Settings (127.0.0.1 loopback only).".into());
            }
            if self.mode == ControlMode::GuideOnly {
                return Ok(format!("Guide only · {}", cmd.summary()));
            }
            let win = self.ensure_window_active()?.0;
            if !native::is_browser_process(&win.process) {
                return Err("DOM actions require a foreground Chrome or Edge window".into());
            }
            let (node_id, snapshot_id) = match &cmd {
                A::DomClick { node_id, snapshot_id, .. }
                | A::DomType { node_id, snapshot_id, .. }
                | A::DomSelect { node_id, snapshot_id, .. } => (*node_id, snapshot_id.as_deref()),
                _ => unreachable!(),
            };
            let win=native::verify_window_id_foreground(&win.window_id)?;
            let (snap,dom_el) = crate::cdp::resolve_dom_element(&win, node_id, snapshot_id)?;
            if let A::DomClick{label:Some(label),..}=&cmd{
                if !label.trim().is_empty() && !label.trim().eq_ignore_ascii_case(dom_el.label.trim()){
                    return Err("DOM target label changed. Inspect again.".into());
                }
            }
            if let A::DomType{text,submit,..}=&cmd{
                if *submit==Some(true) && (!self.remote || self.bridge || !self.user_request.as_deref().is_some_and(|r|{
                    explicit_form_submission(r,text)
                })){return Err("Form submission requires an explicit request and approval".into());}
                if text.chars().any(char::is_control){return Err("Unsupported text".into());}
            }
            if matches!(cmd, A::DomType { .. })
                && (dom_el.is_password || dom_el.is_sensitive || dom_el.readonly || dom_el.disabled)
            {
                return Err("Blocked typing into password, sensitive, readonly, or disabled DOM field".into());
            }
            let title = foreground_window_title();
            let risk_cmd = match &cmd {
                A::DomClick { node_id, snapshot_id, .. } => A::DomClick {
                    node_id: *node_id,
                    snapshot_id: snapshot_id.clone(),
                    label: Some(dom_el.label.clone()),
                },
                other => other.clone(),
            };
            let risk = assess_risk(&risk_cmd, &title, None);
            if matches!(cmd,A::DomType{..}) && (risk.level==RiskLevel::HighRisk && !matches!(cmd,A::DomType{submit:Some(true),..}) ||
              matches!(&cmd,A::DomType{text,..} if crate::brain::redact_text(text,16384).contains("[redacted"))){
                return Err("Protected content cannot be typed via DOM.".into());
            }
            let dom_needs_approval = matches!(&cmd, A::DomType { submit: Some(true), .. })
                || risk.level == RiskLevel::HighRisk
                || self.review
                || self.bridge;
            if dom_needs_approval {
                let details = match &cmd {
                    A::DomType { text, submit, .. } => format!(
                        "Type {} characters{}",
                        text.chars().count(),
                        if *submit == Some(true) {
                            " and SUBMIT FORM"
                        } else {
                            ""
                        }
                    ),
                    A::DomSelect { value, .. } => {
                        format!("Select {}", value.chars().take(60).collect::<String>())
                    }
                    _ => "Click".into(),
                };
                self.approve(
                    &risk_cmd,
                    format!("{} · {} · {} · {}", snap.url, dom_el.label, details, risk.reason),
                    &title,
                    index,
                )?;
                self.check_window()?;
            }
            let (sw,sh)=self.capture.screen_size();
            self.overlay.begin_ai_cursor_session(crate::executor::current_os_cursor_pos(sw,sh));
            let (msg,verified)=crate::cdp::act(&win,self.cdp_port,&snap,&dom_el,&cmd,self.speed,&self.overlay,&self.guard,
                &mut self.did_input,&mut trace.t4_os_accepted)?;
            trace.t5_verified = verified.then(Instant::now);
            a11y::invalidate_cache();
            self.capture.request_fresh_frame();
            tree.clear();
            return Ok(msg);
        }
        let resolve = |win: Option<&WindowIdentity>| match &cmd {
            A::SelectChromeProfile {name} => a11y::chrome_profile(profile_window.as_ref().ok_or("Missing Chrome picker")?, name).map(Some),
            A::ClickElement { element_id, snapshot_id }
            | A::RightClickElement { element_id, snapshot_id }
            | A::DoubleClickElement { element_id, snapshot_id } => {
                if let Some(win) = win {
                    a11y::resolve_element_in_snapshot(win, *element_id, snapshot_id.as_deref())
                        .map(|(_, el)| Some(el))
                } else {
                    a11y::resolve_element(*element_id).map(Some)
                }
            }
            A::ClickTarget { name }
            | A::RightClickTarget { name }
            | A::DoubleClickTarget { name } => a11y::resolve_target(name).map(Some),
            _ => Ok(None),
        };
        if let Some(role)=learned_role.as_ref(){
            let start=Instant::now();
            loop{
                self.check_window()?;
                a11y::invalidate_cache();
                match resolve(self.target_window.as_ref()){
                    Ok(Some(hit)) if hit.role==*role && matches!(&cmd,
                        A::ClickTarget{name}|A::DoubleClickTarget{name}|A::RightClickTarget{name}
                        if name.eq_ignore_ascii_case(&hit.name))=>break,
                    Err(e) if e.starts_with("No matching accessible") && start.elapsed()<Duration::from_millis(1400)=>{
                        std::thread::sleep(Duration::from_millis(90));
                    }
                    _=>return Err("Workflow control changed. Review the step.".into())
                }
            }
        }
        let mut ocr_target=None;
        let mut el = match resolve(self.target_window.as_ref()) {
            Ok(found) => found,
            Err(e) if acting && !batch && dialog.is_none() && learned_role.is_none() &&
                matches!(&cmd,A::ClickTarget{name} if named_in_request(self.user_request.as_deref(),name)) &&
                (e.starts_with("No matching accessible") || e.contains("0x80131505") || e=="Control lookup timed out")=>{
                let win=self.check_window()?;
                if native::is_browser_process(&win.process){return Err(e)}
                let A::ClickTarget{name}=&cmd else{return Err(e)};
                let (x,y)=native::blender::toolbar_target(&win,&self.guard,name)?;
                ocr_target=Some(A::VisualClick{x,y,label:name.clone()});
                None
            }
            Err(_) if refocused_from_hud => {
                std::thread::sleep(Duration::from_millis(160));
                a11y::invalidate_cache();
                resolve(self.target_window.as_ref())?
            }
            Err(e) => return Err(e),
        };
        if let Some(role)=learned_role {
            if !el.as_ref().is_some_and(|hit|hit.role==role && matches!(&cmd,
                A::ClickTarget{name}|A::DoubleClickTarget{name}|A::RightClickTarget{name}
                if name.eq_ignore_ascii_case(&hit.name))) {return Err("Workflow target changed".into())}
        }
        if dialog.is_some() && !matches!(cmd, A::Hotkey { .. })
            && !el.as_ref().is_some_and(a11y::modal::named_button) {
            return Err("Dialog input requires an exact, visible button".into());
        }
        if (self.review || dialog.is_some()) && ocr_target.is_none() {
            if let A::ClickTarget{name}=&cmd {
                if !el.as_ref().is_some_and(|hit|hit.name.trim().eq_ignore_ascii_case(name.trim())) {
                    return Err("Could not verify the exact named control. Nothing clicked.".into());
                }
            }
        }
        if self.remote && acting && matches!(&cmd,A::Hotkey{keys,..} if keys.iter().any(|k|matches!(k.to_ascii_lowercase().as_str(),"del"|"delete"))) &&
            !self.user_request.as_deref().is_some_and(is_explicit_delete_request){
            return Err("Deletion requires an explicit user request. Never clear a drawing to resize a shape.".into())
        }
        let from_ocr=ocr_target.is_some();
        let mut cmd=ocr_target.unwrap_or_else(||cmd.clone());
        let mut point_override: Option<(f32, f32)> = None;
        let mut promoted_visual_click: Option<A> = None;
        if acting && el.is_none() {
            if let A::VisualClick { x, y, label } = &mut cmd {
                let win = self.check_window()?;
                let (sw, sh) = self.capture.screen_size();
                let (mut px, mut py) = norm_to_screen(*x, *y, sw, sh);
                if !from_ocr && !native::is_browser_process(&win.process) {
                    if let Some((ox, oy, _)) =
                        native::blender::snap_visual_label(&win, &self.guard, label, (px, py))
                    {
                        *x = ox;
                        *y = oy;
                        let snapped_px = norm_to_screen(ox, oy, sw, sh);
                        px = snapped_px.0;
                        py = snapped_px.1;
                    }
                }
                let surface = a11y::check_visual_surface(&win, px, py)?;
                if surface.is_password_or_secure
                    || crate::safety::targets::protected_app(&win.process)
                {
                    return Err("Visual click is blocked on password or secure fields.".into());
                }
                if surface.has_uia_control_at_point
                    && surface.point_in_client_bounds
                    && surface.point_unobstructed
                {
                    let snapped = a11y::snap_point_to_clickable(win.hwnd, px, py, label).ok().flatten();
                    let candidate = snapped.or_else(|| {
                        if native::is_browser_process(&win.process) {
                            return None;
                        }
                        a11y::observe_control(&win, px, py).filter(|hit| {
                            matches!(
                                hit.role.as_str(),
                                "Button"
                                    | "MenuItem"
                                    | "TabItem"
                                    | "Hyperlink"
                                    | "CheckBox"
                                    | "RadioButton"
                                    | "ListItem"
                                    | "SplitButton"
                                    | "ComboBox"
                            )
                        })
                    });
                    if let Some(hit) = candidate {
                        let (cx, cy) = hit.center();
                        let click_risk = assess_risk(
                            &A::Click {
                                x: cx,
                                y: cy,
                                label: Some(hit.name.clone()),
                            },
                            &win.title,
                            Some(&hit),
                        );
                        if !is_sensitive_visual_target(&win.process, &win.title, &hit.name)
                            && !is_sensitive_visual_target(&win.process, &win.title, label)
                            && click_risk.level != RiskLevel::HighRisk
                        {
                            el = Some(hit);
                        }
                    }
                }
                if el.is_none() {
                    let allow_signin_approval = surface.point_in_client_bounds
                        && surface.point_unobstructed
                        && is_browser_nav_signin_allowed(
                            &win.process,
                            &win.title,
                            label,
                            surface.is_password_or_secure,
                            self.user_request.as_deref(),
                        );
                    if !allow_signin_approval {
                        evaluate_visual_click_eligibility(&VisualClickEligibility {
                            process: &win.process,
                            window_title: &win.title,
                            label,
                            user_request: self.user_request.as_deref(),
                            point_in_client_bounds: surface.point_in_client_bounds,
                            point_unobstructed: surface.point_unobstructed,
                            is_password_or_secure: surface.is_password_or_secure,
                            has_uia_control_at_point: surface.has_uia_control_at_point,
                            client_uia_control_count: surface.client_uia_control_count,
                        })
                        .map_err(str::to_string)?;
                    }
                }
            }
            if let A::Click { x, y, label }
            | A::DoubleClick { x, y, label }
            | A::RightClick { x, y, label } = &cmd
            {
                let win = self.check_window()?;
                let (sw, sh) = self.capture.screen_size();
                let (px, py) = norm_to_screen(*x, *y, sw, sh);
                let label_trim = label.as_deref().map(str::trim).filter(|v| !v.is_empty())
                    .ok_or("Use an exact control name or inspected element ID")?;
                if let Some(hit) = a11y::snap_point_to_clickable(win.hwnd, px, py, label_trim)? {
                    if hit.w > 180.0
                        && *x >= hit.x + 2.0
                        && *x <= hit.x + hit.w - 2.0
                        && *y >= hit.y + 1.0
                        && *y <= hit.y + hit.h - 1.0
                    {
                        point_override = Some((*x, *y));
                    }
                    el = Some(hit);
                } else {
                    if !matches!(cmd,A::Click{..}) {
                        return Err("Unresolved double or right click. Inspect the target again.".into())
                    }
                    let surface = a11y::check_visual_surface(&win, px, py)?;
                    evaluate_visual_click_eligibility(&VisualClickEligibility {
                        process: &win.process,
                        window_title: &win.title,
                        label: label_trim,
                        user_request: self.user_request.as_deref(),
                        point_in_client_bounds: surface.point_in_client_bounds,
                        point_unobstructed: surface.point_unobstructed,
                        is_password_or_secure: surface.is_password_or_secure,
                        has_uia_control_at_point: surface.has_uia_control_at_point,
                        client_uia_control_count: surface.client_uia_control_count,
                    })
                    .map_err(str::to_string)?;
                    promoted_visual_click = Some(A::VisualClick {
                        x: *x,
                        y: *y,
                        label: label_trim.to_string(),
                    });
                }
            }
        }
        let mut effective = if let Some(vc) = promoted_visual_click {
            vc
        } else if let Some(target) = &el {
            let (x, y) = point_override.unwrap_or_else(|| target.center());
            match &cmd {
                A::RightClick { .. }
                | A::RightClickTarget { .. }
                | A::RightClickElement { .. } => A::RightClick {
                    x,
                    y,
                    label: Some(target.name.clone()),
                },
                A::DoubleClick { .. }
                | A::DoubleClickTarget { .. }
                | A::DoubleClickElement { .. } => A::DoubleClick {
                    x,
                    y,
                    label: Some(target.name.clone()),
                },
                _ => A::Click {
                    x,
                    y,
                    label: Some(target.name.clone()),
                },
            }
        } else {
            cmd.clone()
        };
        let cmd=if matches!(effective,A::VisualClick{..}){effective.clone()}else{cmd};
        let mut editable_focus = None;
        let mut approved_cross_window_dest: Option<isize> = None;
        let mut allow_continue_paint = false;
        let mut auto_dialog = false;
        if acting {
            if self.remote
                && matches!(cmd, A::Drag { .. })
                && !self.user_request.as_deref().is_some_and(|r| {
                    explicit_drag(r) || has_active_non_negated_request(Some(r))
                })
            {
                return Err("Raw drag requires an explicit drag request. Inspect the tool or menu first.".into())
            }
            // Intercept titlebar/resize-border drags BEFORE cross_window_drag_dest so
            // window moves/resizes use closed-loop ManageWindow instead of raw mouse drag.
            if let A::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } = &cmd
            {
                let win = self.check_window()?;
                let (sw, sh) = self.capture.screen_size();
                let (sx, sy) = norm_to_screen(*from_x, *from_y, sw, sh);
                let (ex, ey) = norm_to_screen(*to_x, *to_y, sw, sh);
                if let Some(hit) = a11y::hit_test_window_chrome(win.hwnd, sx, sy) {
                    if let Some(rewritten) =
                        rewrite_chrome_drag(hit, sx, sy, ex, ey, &win.window_id)
                    {
                        effective = rewritten;
                    }
                }
            }
            if matches!(cmd, A::NewTab | A::CloseTab | A::CloseWindow { .. }) {
                let target = match &cmd {
                    A::CloseWindow { window_id, title } => {
                        let empty_target = window_id
                            .as_deref()
                            .is_none_or(|s| s.trim().is_empty())
                            && title.as_deref().is_none_or(|s| s.trim().is_empty());
                        if empty_target {
                            self.ensure_window_active()?.0
                        } else {
                            crate::browser_nav::resolve_close_target(
                                window_id.as_deref(),
                                title.as_deref(),
                            )?
                        }
                    }
                    _ if explicit_window_bound => {
                        let win = self.check_window()?;
                        if !native::is_browser_process(&win.process) {
                            return Err("Tab target is not a browser window".into());
                        }
                        win
                    }
                    _ if self.target_window.as_ref().is_some_and(|w| native::is_browser_process(&w.process)) => {
                        self.ensure_window_active()?.0
                    }
                    _ => crate::browser_nav::active_browser_or_foreground()?,
                };
                if matches!(cmd, A::CloseWindow { .. }) {
                    native::verify_window_foreground(&target)?;
                    effective = A::CloseWindow {
                        window_id: Some(target.window_id.clone()),
                        title: Some(target.title.clone()),
                    };
                }
                self.target_window = Some(target);
            }
            if matches!(cmd, A::PriceFilter { .. }) {
                let win = self.check_window()?;
                a11y::browser_page(win.hwnd, a11y::PageCheck::BindActionTab)?;
            }
            let existing_paint = matches!(cmd,A::DrawPicture{..}|A::EditPicture{..}) &&
                self.target_window.as_ref().is_some_and(|w|w.process.eq_ignore_ascii_case("mspaint.exe"));
            if existing_paint {
                let before = self.target_window.clone().ok_or("Missing Paint identity")?;
                self.ensure_window_active()?;
                let live = native::verify_window_id_foreground(&before.window_id)?;
                allow_continue_paint = self
                    .paint_canvas_session
                    .as_ref()
                    .is_some_and(|s| is_same_paint_session(s, &live));
                if live.title != before.title
                    && !(allow_continue_paint && is_same_paint_session(&before, &live))
                {
                    return Err("Paint document changed. Inspect it before drawing.".into());
                }
                crate::native::documents::check_existing_paint(&live, allow_continue_paint)?;
                self.target_window = Some(live);
            }
            let paint_edit = if let A::EditPicture{ref ids,ref replacement,ref window_id}=cmd {
                let win=self.check_window()?;
                if !allow_continue_paint || window_id.as_ref()!=Some(&win.window_id) {
                    return Err("Paint drawing is not bound to this request.".into());
                }
                Some(crate::native::documents::edits::preview(&win,ids,replacement)?)
            }else{None};
            let title = foreground_window_title();
            let risk = assess_risk(&effective, &title, el.as_ref());
            let bridge_open = self.bridge && matches!(cmd, A::OpenApp { .. } | A::OpenUrl { .. }
                | A::OpenFolder { .. } | A::LocalFile { .. } | A::NewTab | A::BrowserSearch { .. } | A::OpenSearchResult { .. });
            let browser_close = matches!(cmd, A::CloseWindow { .. })
                && self.target_window.as_ref().is_some_and(|w| native::is_browser_process(&w.process));
            let terminal_enter = self.target_window.as_ref().is_some_and(|w| matches!(w.process.to_ascii_lowercase().as_str(),
                "wt.exe" | "mintty.exe" | "python.exe" | "pythonw.exe" | "py.exe" | "git-bash.exe" |
                "bash.exe" | "wsl.exe" | "windowsterminal.exe" | "conhost.exe" | "cmd.exe" | "powershell.exe" | "pwsh.exe" | "code.exe" | "code - insiders.exe" | "cursor.exe"))
                && (matches!(&cmd, A::TypeText { press_enter: Some(true), .. })
                    || matches!(&cmd, A::Hotkey { keys, .. } if keys.iter().any(|k| k.trim().eq_ignore_ascii_case("enter") || k.trim().eq_ignore_ascii_case("return"))));
            let profile = matches!(cmd, A::SelectChromeProfile {..});
            if matches!(cmd,A::BlenderGeneral | A::BlenderTask{..}) && !self.check_window()?.process.eq_ignore_ascii_case("blender.exe") {
                return Err("The target is not the Blender editor.".into());
            }
            let cross_window_drag_dest = if let A::Drag { to_x, to_y, .. } = &effective {
                let win = self.check_window()?;
                let (sw, sh) = self.capture.screen_size();
                let (ex, ey) = norm_to_screen(*to_x, *to_y, sw, sh);
                if a11y::validate_point(win.hwnd, ex, ey).is_err() {
                    let dest_hwnd = a11y::visible_root_window_at(ex, ey)
                        .ok_or("Drag destination is not a visible external window")?;
                    Some((ex, ey, dest_hwnd))
                } else {
                    None
                }
            } else {
                None
            };
            let cross_window_drag = cross_window_drag_dest.is_some();
            let google = matches!(&cmd,A::OpenUrl{url} if url.starts_with("https://www.google.com/search?"));
            let dialog_needs_approval = dialog.as_ref().is_some_and(|(_, report)| {
                let btn_name = el
                    .as_ref()
                    .map(|e| e.name.as_str())
                    .unwrap_or("");
                if matches!(cmd, A::Hotkey { .. }) {
                    false
                } else {
                    is_risky_modal_dialog(&report.title, btn_name)
                        || !self.user_request.as_deref().and_then(dialog_request)
                            .is_some_and(|s|s.eq_ignore_ascii_case(&btn_name.replace('&',"")))
                        || !a11y::modal::verified_notice(report,btn_name)
                }
            });
            // Only a non-browser, non-HighRisk, non-sensitive visual click with active intent
            // (or OCR ground) may bypass the visual preview.
            let visual_gate = if let A::VisualClick { label, .. } = &effective {
                let win = self.check_window()?;
                let grounded = visual_click_grounded(
                    from_ocr,
                    self.review,
                    self.bridge,
                    &win.process,
                    &win.title,
                    label,
                    risk.level,
                    self.user_request.as_deref(),
                );
                visual_needs_review(risk.level, grounded, self.bridge, self.review)
            } else {
                false
            };
            let requires_approval = visual_gate || google || dialog_needs_approval || paint_edit.is_some()
                || matches!(cmd, A::BlenderGeneral | A::BlenderTask{..})
                || cross_window_drag
                || self.review
                || profile
                || (existing_paint && !allow_continue_paint)
                || alt_close
                || browser_close
                || bridge_open
                || terminal_enter
                || matches!(cmd, A::DragBetween { .. })
                || (self.remote && matches!(cmd, A::DrawPicture { .. }) && !allow_continue_paint)
                || (self.confirm && risk.level == RiskLevel::HighRisk);
            auto_dialog=dialog.is_some() && !requires_approval && !matches!(cmd,A::Hotkey{..});
            if requires_approval {
                let reason = if google{format!("Send this search to Google? {}",cmd.summary())} else if let Some(reason)=paint_edit {reason} else if dialog.is_some() {
                    "Confirm the exact dialog choice. Discarding unsaved changes cannot be undone.".into()
                } else if cross_window_drag {
                    "Drag across windows into another application? Confirm before dropping.".into()
                } else if let A::VisualClick { x, y, label } = &cmd {
                    format!(
                        "Visual click “{}” at ({:.0}, {:.0}) in {}? This surface has no accessible UI controls; confirm only if the target is visible and intended.",
                        label.trim(),
                        x,
                        y,
                        self.target_window
                            .as_ref()
                            .map(|w| w.process.as_str())
                            .unwrap_or("this window")
                    )
                } else if let A::BlenderTask{ref spec}=cmd {
                    if spec.starts_with('['){"Create the reviewed objects in a new Blender collection? Existing objects will be kept.".into()}
                    else if matches!(spec.as_str(),"animation"|"vfx"|"sculpting"|"editing"){format!("Open Blender’s {spec} template? Save current work first.")}
                    else{format!("Run Blender operator search for {spec}? Position the pointer over the 3D viewport.")}
                } else if matches!(cmd,A::BlenderGeneral) {
                    "Select General in Blender’s visible New File menu? This starts a new scene. Save existing work first.".into()
                } else if self.planned {
                    format!("Approve this single proposed action? {}",cmd.summary())
                } else if self.review {
                    match &cmd {
                        A::SearchWindows{app,launch:true} => format!("Find and open {app} with Windows Search?"),
                        A::SearchWindows{app,launch:false} => format!("Find {app} and close Windows Search without launching a result?"),
                        A::PriceFilter{..} => cmd.summary(),
                        A::DrawPicture{..} => format!("{}? Confirm only on the intended blank or continued canvas.", cmd.summary()),
                        A::DismissWindowsSearch => "Dismiss the active Windows Search popup?".into(),
                        A::FocusWindow{..} => "Bring the Blender editor to the foreground?".into(),
                        A::ClickTarget{name} => format!("Gemini did not click. Confirm one click on “{name}” in this window."),
                        A::OpenApp{app} => format!("Gemini did not launch an app. Open {app}?"),
                        A::FillTable{rows,headers,..} => match (rows.first().and_then(|r|r.first()),rows.last().and_then(|r|r.first())){
                            (Some(first),Some(last)) if headers.is_empty() && rows.iter().all(|r|r.len()==1 && !r[0].trim().is_empty()) =>
                                format!("Write {} values starting at the selected blank Excel cell? First value “{}”, last value “{}”.",
                                    rows.len(), preview_value(first), preview_value(last)),
                            _=>format!("Write a table with {} data rows and {} headers from the selected blank Excel cell?",rows.len(),headers.len()),
                        },
                        _=>return Err("No safe proposal for that request".into()),
                    }
                } else if existing_paint { "Draw on this existing Paint canvas? Approve only if it is a new blank document.".into() }
                    else if profile { format!("Switch to Chrome profile “{}”? Confirm only if the displayed account is correct.",
                    el.as_ref().map(|e|e.name.as_str()).unwrap_or("unknown")) }
                    else if alt_close || browser_close { "Close the entire window, including any tabs?".into() }
                    else if bridge_open { "Browser bridge requested opening a resource".into() }
                    else if terminal_enter { "Enter may execute a command".into() }
                    else { risk.reason };
                let approval_result = self.approve(&effective, reason, &title, index);
                if matches!(cmd, A::VisualClick { .. }) {
                    self.overlay.clear_annotations();
                }
                approval_result?;
                if let Some((owner, window)) = &dialog {
                    if !a11y::modal::still_active(owner,window) {
                        return Err("Dialog or owner window changed during approval".into());
                    }
                }
                if let Some(el) = el.as_ref() {
                    let current = match &cmd {
                        A::Click{x,y,label} | A::DoubleClick{x,y,label} | A::RightClick{x,y,label} => {
                            let win = self.check_window()?;
                            let (sw,sh) = self.capture.screen_size();
                            let (px,py) = norm_to_screen(*x,*y,sw,sh);
                            a11y::snap_point_to_clickable(win.hwnd,px,py,label.as_deref().unwrap_or(""))?
                        }
                        _ => resolve(self.target_window.as_ref())?,
                    }.ok_or("Control disappeared during approval")?;
                    if el.w != current.w || el.h != current.h || el.name != current.name
                        || el.role != current.role
                        || el.center() != current.center()
                    {
                        return Err("Target changed during approval".into());
                    }
                }
                if let A::VisualClick { x, y, label } = &cmd {
                    let win = self.check_window()?;
                    if from_ocr {
                        let fresh=native::blender::toolbar_target(&win,&self.guard,label)?;
                        if fresh!=(*x,*y){return Err("Control changed or covered. Inspect again.".into())}
                    }
                    let (sw, sh) = self.capture.screen_size();
                    let (px, py) = norm_to_screen(*x, *y, sw, sh);
                    let surface = a11y::check_visual_surface(&win, px, py)?;
                    evaluate_visual_click_eligibility(&VisualClickEligibility {
                        process: &win.process,
                        window_title: &win.title,
                        label,
                        user_request: self.user_request.as_deref(),
                        point_in_client_bounds: surface.point_in_client_bounds,
                        point_unobstructed: surface.point_unobstructed,
                        is_password_or_secure: surface.is_password_or_secure,
                        has_uia_control_at_point: surface.has_uia_control_at_point,
                        client_uia_control_count: surface.client_uia_control_count,
                    })
                    .map_err(str::to_string)?;
                }
                if let Some((ex, ey, dest_hwnd)) = cross_window_drag_dest {
                    if a11y::visible_root_window_at(ex, ey) != Some(dest_hwnd) {
                        return Err("Drag destination window changed during approval".into());
                    }
                    approved_cross_window_dest = Some(dest_hwnd);
                }
            }
            if matches!(cmd, A::TypeText { .. }) {
                let target_win = self.check_window()?;
                let focus_point = if batch { self.last_point } else { None };
                let timeout = Duration::from_millis(if target_win.process.eq_ignore_ascii_case("excel.exe") { 950 } else { 350 });
                editable_focus = Some(match a11y::wait_for_editable_focus(&target_win, focus_point, timeout) {
                    Ok(tok) => tok,
                    Err(err) if (err == a11y::NO_EDITABLE_FIELD || err == "Editable focus check timed out")
                        && focus_point.is_none()
                        && !target_win.process.eq_ignore_ascii_case("excel.exe")
                        && !native::is_browser_process(&target_win.process) => {
                        a11y::check_custom_text_surface(&target_win)?
                    }
                    Err(err) => return Err(err),
                });
            }
            if !local {
                self.check_window()?;
            }
            if requires_approval {
                // Approval may have moved the user's mouse. Rebase only after validation.
                self.check()?;
                let (sw,sh)=self.capture.screen_size();
                self.overlay.begin_ai_cursor_session(crate::executor::current_os_cursor_pos(sw,sh));
            }
            self.capture.trigger_burst(Duration::from_millis(1500));
        }
        self.check()?;
        // A planner can advance on observed selection/expansion, never on mouse delivery.
        if acting && self.planned && !self.review && !batch && dialog.is_none() && profile_window.is_none() {
            if let (A::ClickTarget{name}, Some(item)) = (&cmd,el.as_ref()) {
                if matches!(item.role.as_str(),"TabItem"|"MenuItem") && item.name.eq_ignore_ascii_case(name) {
                    let win=self.check_window()?;
                    if !native::is_browser_process(&win.process) && !is_sensitive_visual_target(&win.process,&win.title,name) {
                        a11y::navigation::navigate_control(&win,item,&self.guard,&mut self.did_input,
                            &mut trace.t4_os_accepted,Instant::now()+Duration::from_secs(3),None,false)?;
                        self.check()?;
                        self.check_window()?;
                        trace.t5_verified=Some(Instant::now());
                        self.capture.request_fresh_frame();
                        return Ok(format!("Verified navigation to {}",item.name))
                    }
                }
            }
        }
        let old_chrome = if acting && profile_window.is_some() {
            native::list_windows()?.into_iter().filter(|w|w.process.eq_ignore_ascii_case("chrome.exe"))
                .map(|w| w.window_id).collect::<Vec<_>>()
        } else { Vec::new() };
        if let Some((owner, window)) = &dialog {
            if !a11y::modal::still_active(owner, window) {
                return Err("Dialog or owner window changed before the action".into());
            }
            if auto_dialog && !a11y::modal::verified_notice(window,el.as_ref().map_or("",|e|e.name.as_str())) {
                return Err("Dialog changed before confirmation".into());
            }
        }
        let mut proof = match (&effective,self.target_window.as_ref()) {
            (A::Click{x,y,..},Some(w)) if acting && dialog.is_none() && profile_window.is_none()
                && native::is_browser_process(&w.process) => a11y::web::Click::capture(w,*x,*y),
            _=>None
        };
        if let Some(p)=proof.as_mut(){p.ready()?;}
        self.check()?;
        let collect=acting && self.planned && dialog.is_none() && profile_window.is_none() && !batch;
        let ticket=if collect{ self.sample_effect(&effective) }else{None};
        let visual_watch = if collect && matches!(effective,A::VisualClick{..}) {
            self.target_window.as_ref().filter(|w|!native::is_browser_process(&w.process))
                .and_then(|w|self.next_control.as_deref().filter(|name|
                    named_in_request(self.user_request.as_deref(),name)
                    && native::blender::toolbar_visible(w,&self.guard,name)==Some(false))
                    .map(|name|(w,name)))
        } else {None};
        let watch=if collect && ticket.is_none() && visual_watch.is_none() && matches!(effective,A::Click{..}|A::VisualClick{..}|A::RightClick{..}|A::Hotkey{..}) {
            self.next_control.as_deref().filter(|name|self.control_count(name)==Some(0))
        }else{None};
        self.check()?;
        if acting && self.planned && !local {
            let bound = self.check_window()?;
            let live = native::verify_window_id_foreground(&bound.window_id)?;
            if (self.review || plans::title_requires_review(&cmd, &bound, &live))
                && live.title != bound.title
            {
                return Err("Reviewed window changed before input. Inspect it again.".into());
            }
        }
        let mut result = execute_command(
            &effective,
            self.mode,
            self.speed,
            &self.overlay,
            &self.guard,
            self.target_window.as_ref(),
            dialog.as_ref().filter(|_|auto_dialog).map(|(owner,_)|owner),
            el.as_ref(),
            editable_focus.as_ref(),
            approved_cross_window_dest,
            allow_continue_paint,
            self.launch_search,
            self.new_tab_search,
            self.cdp_enabled.then_some(self.cdp_port),
        );
        if result.was_os_input && !result.interrupted && result.t5_verified.is_none() && !self.guard.stopped() {
            if let Some(note)=a11y::effects::verify(ticket,&self.guard){
                result.message=note.into();
                result.t5_verified=Some(Instant::now());
            }else if let Some((w,name))=visual_watch {
                if native::blender::toolbar_visible(w,&self.guard,name)==Some(true) && !self.guard.stopped() {
                    result.message="The next requested toolbar label appeared in the same window.".into();
                    result.t5_verified=Some(Instant::now());
                }
            }else if let Some(name)=watch{
                for delay in [45,90]{
                    std::thread::sleep(Duration::from_millis(delay));
                    if self.guard.stopped(){break}
                    match self.control_count(name){
                        Some(1)=>{
                            result.message="Next requested control appeared in the same window.".into();
                            result.t5_verified=Some(Instant::now());
                            break
                        }
                        Some(0)=>continue,
                        _=>break
                    }
                }
            }
        }
        // A failed executor call may already have sent input. Preflight failures
        // above this boundary do not reach it. Only exact local refusals can opt out.
        if result.interrupted
            && matches!(effective,A::BrowserSearch{..}|A::OpenUrl{..}|A::DrawPicture{..}|A::EditPicture{..}|A::BlenderTask{..})
            && !(result.t4_os_accepted.is_none()
                && !result.was_os_input
                && is_pre_input_browser_refusal(&result.message))
            && !matches!(result.message.as_str(),"Enable QuickShot Scene Bridge in this Blender session first"|"Open Blender’s 3D viewport in Object Mode first"|"Use plain search terms only"|"Provide a non-empty search query"|"Unsupported operator") {
            self.did_input=true;
        }
        if result.t4_os_accepted.is_some() {
            trace.t4_os_accepted = trace.t4_os_accepted.or(result.t4_os_accepted);
        }
        trace.t5_verified = result.t5_verified;
        if result.was_os_input {
            self.last_point = match effective {
                A::Click { x, y, .. } | A::DoubleClick { x, y, .. } => {
                    let (w, h) = self.capture.screen_size();
                    Some(norm_to_screen(x, y, w, h))
                }
                _ => None,
            };
            self.did_input = true;
            // A no-op focus must not discard IDs just returned by inspect_ui.
            // Actual foreground transitions invalidate via the UI polling loop.
            let same_focus = matches!(cmd,A::FocusWindow {..}) && self.target_window.as_ref()
                .zip(result.new_window.as_ref()).is_some_and(|(a,b)|a.window_id==b.window_id && a.title==b.title);
            if !same_focus { a11y::invalidate_cache(); }
            self.capture.request_fresh_frame();
            self.capture.trigger_burst(Duration::from_millis(1500));
            tree.clear();
            if matches!(effective, A::CloseWindow { .. }|A::DismissWindowsSearch|A::SearchWindows{launch:false,..})
                || matches!(&effective, A::ManageWindow { op, .. } if op.trim().eq_ignore_ascii_case("minimize"))
            {
                self.target_window = None;
            } else if let Some(new_win) = result.new_window {
                self.target_window = Some(new_win);
            }
        }
        if last_step && result.was_os_input && matches!(cmd,A::FocusWindow{..}) {
            let win = self.check_window()?;
            if win.process.eq_ignore_ascii_case("chrome.exe")
                && a11y::scan_window_chrome(win.hwnd).is_ok_and(|layout|layout.profile_picker) {
                self.check_window()?;
                self.picker_focused = true;
                return Ok(format!("{} · {}",result.message,crate::browser_nav::PROFILE_REQUIRED));
            }
        }
        if result.was_os_input && matches!(cmd, A::SelectChromeProfile { .. }) {
            // Do not transfer the picker identity to an arbitrary browser.
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(3) {
                self.check()?;
                if let Some(w) = native::foreground_identity().filter(|w|w.process.eq_ignore_ascii_case("chrome.exe")) {
                    if profile_window.as_ref().is_some_and(|p| p.pid==w.pid && p.create_time==w.create_time &&
                        (w.window_id==p.window_id || !old_chrome.contains(&w.window_id))) &&
                        a11y::scan_window_chrome(w.hwnd).is_ok_and(|v| !v.profile_picker && v.address_or_search_box.is_some()) {
                        native::verify_window_foreground(&w)?;
                        self.target_window=Some(w);
                        return Ok("Exact profile card clicked. Chrome opened. Account identity not independently verified.".into());
                    }
                }
                std::thread::sleep(Duration::from_millis(90));
            }
            return Err("Chrome profile click sent, browser transition unconfirmed. Check the picker.".into());
        }
        if result.was_os_input && !result.interrupted {
            if let Some(message)=proof.as_mut().and_then(|p|p.verify(&self.guard)){
                self.check()?;
                let w=self.check_window()?;
                self.target_window=Some(native::verify_window_id_foreground(&w.window_id)?);
                trace.t5_verified=Some(Instant::now());
                return Ok(message.into())
            }
        }
        if last_step && result.was_os_input && !result.interrupted && el.as_ref().is_some_and(|e|matches!(e.role.as_str(),"MenuItem"|"TabItem"|"ComboBox"|"SplitButton")){
            self.check()?;
            let Ok(win)=self.check_window() else {return Ok(result.message)};
            std::thread::sleep(Duration::from_millis(95));
            self.check()?;
            if let Ok(Ok((title,items)))=a11y::request_scan().recv_timeout(Duration::from_millis(720)){
                let Ok(current)=self.check_window() else {return Ok(result.message)};
                if current.window_id==win.window_id && current.title==title && win.title==title{
                    if let Some(parent)=el.as_ref(){
                        a11y::navigation::learn(&win,parent,&items);
                    }
                    *tree=a11y::format_ui_tree_for_model_with_window(&title,Some(&win),&items);
                    tree.push_str(&a11y::navigation::hints(&win,self.user_request.as_deref().unwrap_or_default()));
                    let _=self.tx.send(WorkerEvent::Scan(title,items));
                }
            }
        }
        self.lookup_miss = result.lookup_miss;
        if result.interrupted {
            return Err(result.message);
        }
        self.check()?;
        Ok(result.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn batch(actions: Vec<A>) -> A {
        A::BatchActions { actions }
    }

    #[test]
    fn recoverable_preflight_refusals_require_zero_input_and_same_target() {
        for reason in [
            "Cannot verify the expected browser page", "Custom text surface check timed out",
            "Custom surface typing is blocked on sensitive windows",
            "Custom surface typing is disabled for Excel",
            "Refused to type into a password field", "Focused control is disabled, hidden or unfocused",
            "Focused control is read-only", "Focused control is no longer writable",
            "No verified text input on this surface", "Cannot replace text in an unnamed field."
        ] {
            let step = format!("Step 1/1 · {reason}");
            assert!(!should_arm_failure_lock(false,&step,true),"{step}");
            assert!(should_arm_failure_lock(true,&step,true));
            assert!(should_arm_failure_lock(false,&step,false));
        }
        assert!(should_arm_failure_lock(false,"Window changed · Focused control is read-only",true));
    }

    #[test]
    fn audit_cdp_disabled_should_not_lock_uia() {
        assert!(!should_arm_failure_lock(false,"Step 1/1 · CDP Web-DOM bridge is disabled. Enable it in Settings (127.0.0.1 loopback only).",true));
    }

    #[test]
    fn cancelled_search_requires_fresh_request_in_original_browser() {
        let at=Instant::now();
        let later=at+Duration::from_millis(30);
        let w=WindowIdentity{hwnd:10,pid:300,create_time:20,process:"msedge.exe".into(),title:"New Tab".into(),
            window_id:WindowIdentity::encode_id(10,300,20),is_foreground:true};
        let mut other=w.clone();
        other.window_id=WindowIdentity::encode_id(10,301,21);
        assert!(!fresh_cancel_recovery(at,at,Some(&w),Some(&w)));
        assert!(!fresh_cancel_recovery(at,later,Some(&other),Some(&w)));
        assert!(!fresh_cancel_recovery(at,later,None,Some(&w)));
        assert!(!fresh_cancel_recovery(at,later,Some(&w),None));
        assert!(fresh_cancel_recovery(at,later,Some(&w),Some(&w)));
        assert!(locked_sequence(&[A::FocusWindow{window_id:Some(w.window_id),title:None},A::BrowserSearch{query:"Reddit".into()}]));
        assert!(!locked_sequence(&[A::NewTab]));
    }

    #[test]
    fn edge_alias_requires_one_identity_and_never_repairs_stale_tokens() {
        let w=WindowIdentity{hwnd:10,pid:300,create_time:20,process:"msedge.exe".into(),title:"Example".into(),
            window_id:WindowIdentity::encode_id(10,300,20),is_foreground:true};
        let resolve=|name:&str,windows:&[WindowIdentity]|{
            let mut cmd=A::FocusWindow{window_id:Some(name.into()),title:None};
            bind_window_alias(&mut cmd,windows);
            let A::FocusWindow{window_id:Some(id),..}=cmd else{unreachable!()};
            id
        };
        assert_eq!(resolve("the edge",std::slice::from_ref(&w)),w.window_id);
        assert_eq!(resolve("edge",&[w.clone(),w.clone()]),"edge");
        assert_eq!(resolve("w:bad", &[w]),"w:bad");
    }
    #[test]
    fn dynamic_page_refusals_require_zero_input_and_same_window() {
        for msg in ["Step 1/1 · Control changed or covered. Inspect again.","Step 1/1 · Editable focus revalidation timed out"] {
            assert!(!should_arm_failure_lock(false,msg,true));
            assert!(should_arm_failure_lock(true,msg,true));
            assert!(should_arm_failure_lock(false,msg,false));
        }
    }
    #[test]
    fn bound_and_validate_before_first_action() {
        assert!(steps(batch(vec![])).is_err());
        assert!(steps(batch(vec![A::InspectUi; 9])).is_err());
        assert!(steps(batch(vec![A::InspectUi; 8])).is_ok());
        assert!(steps(batch(vec![A::ClearOverlay, batch(vec![A::InspectUi])])).is_err());
        assert!(steps(batch(vec![
            A::OpenApp {
                app: "notepad".into()
            },
            A::TypeText {
                text: "sample".into(),
                press_enter: None,
                window_id: None,
            }
        ]))
        .is_err());
        assert!(steps(batch(vec![
            A::OpenFolder {
                path: "Downloads".into()
            },
            A::Hotkey {
                keys: vec!["ctrl".into(), "l".into()],
                window_id: None,
            }
        ]))
        .is_err());
        assert!(steps(A::FocusWindow {
            window_id: None,
            title: None
        })
        .is_err());
        assert!(contains_stop(&batch(vec![
            A::ClearOverlay,
            batch(vec![A::Stop])
        ])));
    }

    #[test]
    fn explicit_resume_discards_stale_context_and_binds_nothing() {
        let mut d = Dispatch::default();
        fail_and_drain_queue(&mut d, crate::browser_nav::PROFILE_REQUIRED);
        let w = WindowIdentity {window_id:"w:1:2:3".into(), hwnd:1, pid:2, create_time:3,
            process:"chrome.exe".into(),title:"Test".into(),is_foreground:true};
        d.failed_target = Some(w.clone());
        d.bound_window = Some(w.clone());
        d.recent_search = Some((Instant::now(),"example".into(),w));
        d.pending_search = Some("example".into());
        let at = Instant::now();
        d.reset_after_pause(at);
        assert_eq!(d.resumed_at,Some(at));
        assert!(d.failed_lock_reason.is_none() && d.failed_target.is_none() && !d.profile_pending);
        assert!(d.bound_window.is_none() && d.recent_search.is_none() && d.pending_search.is_none());
    }

    #[test]
    fn locked_close_needs_an_identity_and_does_not_authorize_new_input() {
        let mut dispatch = Dispatch::default();
        let reason = format!("Step 1/1 · {}",crate::browser_nav::PROFILE_REQUIRED);
        fail_and_drain_queue(&mut dispatch,&reason);
        assert_eq!(recovery_hint(&dispatch),crate::browser_nav::PROFILE_REQUIRED);
        assert!(dispatch.profile_pending);
        let close = A::CloseWindow {window_id:Some("w:1:2:3".into()),title:None};
        assert!(allowed_during_failure_lock(&close));
        assert!(!establishes_target(&close));
        assert!(!allowed_during_failure_lock(&A::CloseWindow {window_id:None,title:None}));
        assert!(!allowed_during_failure_lock(&A::CloseWindow {window_id:Some("bad".into()),title:None}));
        assert_eq!(dispatch.failed_lock_reason.as_deref(),Some(reason.as_str()));
    }

    #[test]
    fn review_locked_batch() {
        let hot=A::Hotkey{keys:vec!["ctrl".into(),"l".into()],window_id:None};
        for cmd in [A::ClearOverlay,A::ListWindows,A::InspectUi] {
            assert!(!establishes_target(&cmd));
            assert!(!locked_sequence(&[cmd,hot.clone()]));
        }
        assert!(locked_sequence(&[A::FocusWindow{window_id:None,title:Some("Doc".into())},hot]));
    }
    #[test]
    fn review_direct_input() {
        assert!(!locked_sequence(&[A::Hotkey{keys:vec!["ctrl".into(),"l".into()],window_id:None}]));
    }
    #[test]
    fn browser_launch_binds_and_retries_are_scoped() {
        assert!(establishes_target(&A::OpenApp { app: "chrome".into() }));
        let mut d = Dispatch::default();
        let retry = [A::OpenSearchResult { query: String::new(), rank: None }];
        assert!(!can_retry_lookup(&d, &retry));
        let win = WindowIdentity {
            window_id: WindowIdentity::encode_id(1, 2, 3), hwnd: 1, pid: 2, create_time: 3,
            process: "chrome.exe".into(), title: "Search".into(), is_foreground: true,
        };
        d.recent_search = Some((Instant::now(), "flipkart".into(), win));
        assert!(can_retry_lookup(&d, &retry));
        assert!(!can_retry_lookup(&d, &[A::ClickTarget { name: "Buy".into() }]));
        d.recent_search.as_mut().unwrap().0 = Instant::now() - Duration::from_secs(121);
        assert!(!can_retry_lookup(&d, &retry));
    }

    #[test]
    fn failure_drains_queue_and_locks_unbound_input() {
        let mut d = Dispatch::default();
        let make_job = |cmd: A| Job {
            request:None,
            new_tab_search:false,
            physical: !cmd.is_guide_only(),
            review_guard: None,
            plan_guard: None,
            source: "test".into(),
            tool: None,
            commands: vec![cmd],
            observed: None,
            created: Instant::now(),
            recovery: false,
            trace: TraceTimestamps::new(1, "test", "act", Instant::now()),
        };
        d.waiting.push_back(make_job(A::Hotkey {
            keys: vec!["ctrl".into(), "l".into()],
            window_id: None,
        }));
        d.waiting.push_back(make_job(A::TypeText {
            text: "C:\\secret".into(),
            press_enter: Some(true),
            window_id: None,
        }));
        let drained = fail_and_drain_queue(&mut d, "Multiple windows match title");
        assert_eq!(drained.len(), 2);
        assert!(d.waiting.is_empty());
        assert!(d.failed_lock_reason.is_some());

        // Unbound follow-up input is blocked
        assert!(!allowed_during_failure_lock(&A::Hotkey {
            keys: vec!["ctrl".into(), "l".into()],
            window_id: None,
        }));
        assert!(!allowed_during_failure_lock(&A::TypeText {
            text: "hello".into(),
            press_enter: None,
            window_id: None,
        }));
        assert!(!allowed_during_failure_lock(&A::Click {
            x: 100.0,
            y: 100.0,
            label: None
        }));

        // Recovery and explicit window-binding commands remain allowed
        assert!(allowed_during_failure_lock(&A::ListWindows));
        assert!(allowed_during_failure_lock(&A::InspectUi));
        assert!(allowed_during_failure_lock(&A::FocusWindow {
            window_id: Some("w:1:2:3".into()),
            title: None,
        }));
        assert!(allowed_during_failure_lock(&A::OpenFolder {
            path: "Downloads".into(),
        }));
        assert!(allowed_during_failure_lock(&A::TypeText {
            text: "hi".into(),
            press_enter: None,
            window_id: Some("w:1:2:3".into()),
        }));
    }

    #[test]
    fn model_batch_decodes_in_order() {
        let cmds = parse_quickshot_commands(
            r#"{"action":"batch_actions","actions":[{"action":"click_target","name":"Search"},{"action":"type_text","text":"notes"}]}"#,
        );
        let parts = steps(cmds[0].clone()).unwrap();
        assert!(matches!(
            &parts[..],
            [A::ClickTarget { .. }, A::TypeText { .. }]
        ));
        assert_eq!(
            assess_risk(
                &A::OpenUrl {
                    url: "https://example.com".into()
                },
                "",
                None
            )
            .level,
            RiskLevel::Caution
        );
    }

    #[test]
    fn open_and_close_actions_skip_approval_and_table_sanitizes() {
        for cmd in [
            A::OpenApp { app: "GridCraft".into() },
            A::OpenFolder { path: "Downloads".into() },
            A::OpenUrl { url: "https://example.com".into() },
            A::LocalFile { name: "notes.txt".into(), select_only: false },
            A::NewTab,
            A::CloseTab,
            A::CloseWindow { window_id: None, title: Some("gridcraft".into()) },
        ] {
            assert_eq!(assess_risk(&cmd, "GridCraft", None).level, RiskLevel::Caution);
        }
        assert_eq!(
            assess_risk(
                &A::FillTable {
                    styled: false,
                    headers: vec!["Number".into(), "Week".into()],
                    rows: vec![vec!["1".into(), "Week 1".into()]],
                    start_x: None,
                    start_y: None,
                    window_id: None,
                },
                "GridCraft",
                None
            )
            .level,
            RiskLevel::Caution
        );
        assert!(crate::protocol::validate_table_matrix(
            &[],
            &[vec!["=SUM(A1:A2)".into()]]
        )
        .is_err());
        assert!(crate::protocol::validate_table_matrix(
            &["Number".into()],
            &[vec!["-5".into()], vec!["100".into()]]
        )
        .is_ok());
        assert_eq!(
            assess_risk(
                &A::Hotkey { keys: vec!["alt".into(), "f4".into()], window_id: None },
                "Notepad",
                None
            )
            .level,
            RiskLevel::HighRisk
        );
    }

    #[test]
    fn only_grounded_low_risk_visual_actions_skip_review() {
        assert!(named_in_request(Some("Click View, then Zoom In."),"Zoom In"));
        assert!(!named_in_request(Some("Click Preview"),"View"));
        assert!(!named_in_request(Some("Don’t click View"),"View"));
        assert!(!named_in_request(None,"View"));
        assert!(!visual_needs_review(RiskLevel::Caution,true,false,false));
        assert!(visual_needs_review(RiskLevel::Caution,false,false,false));
        assert!(visual_needs_review(RiskLevel::HighRisk,true,false,false));
        assert!(visual_needs_review(RiskLevel::Caution,true,true,false));
        assert!(visual_needs_review(RiskLevel::Caution,true,false,true));

        let g = visual_click_grounded(
            false,
            false,
            false,
            "blender.exe",
            "Blender",
            "Subdivide",
            RiskLevel::Caution,
            Some("Add detail to the cube"),
        );
        assert!(g);
        assert!(!visual_needs_review(RiskLevel::Caution, g, false, false));

        // Browsers, HighRisk, bridge, review, sensitive targets, and missing/negated requests stay gated
        assert!(!visual_click_grounded(
            false, false, false, "chrome.exe", "Web", "Submit", RiskLevel::Caution, Some("Click Submit")
        ));
        assert!(!visual_click_grounded(
            false, false, false, "blender.exe", "Blender", "Delete", RiskLevel::HighRisk, Some("Delete cube")
        ));
        assert!(!visual_click_grounded(
            false, false, true, "blender.exe", "Blender", "Subdivide", RiskLevel::Caution, Some("Click Subdivide")
        ));
        assert!(!visual_click_grounded(
            false, true, false, "blender.exe", "Blender", "Subdivide", RiskLevel::Caution, Some("Click Subdivide")
        ));
        assert!(!visual_click_grounded(
            false, false, false, "blender.exe", "Sign in", "Continue", RiskLevel::Caution, Some("Click Continue")
        ));
        assert!(!visual_click_grounded(
            false, false, false, "blender.exe", "Blender", "Subdivide", RiskLevel::Caution, Some("don't click Subdivide")
        ));
        assert!(!visual_click_grounded(
            false, false, false, "blender.exe", "Blender", "Subdivide", RiskLevel::Caution, None
        ));
        assert!(visual_click_grounded(
            true, false, false, "blender.exe", "Blender", "Subdivide", RiskLevel::Caution, None
        ));
    }

    #[test]
    fn visual_click_eligibility_enforces_all_safety_guards() {
        let base = VisualClickEligibility {
            process: "blender.exe",
            window_title: "Blender",
            label: "General",
            user_request: Some("Click General in Blender"),
            point_in_client_bounds: true,
            point_unobstructed: true,
            is_password_or_secure: false,
            has_uia_control_at_point: false,
            client_uia_control_count: 0,
        };
        assert!(evaluate_visual_click_eligibility(&base).is_ok());

        // Non-sparse UIA window is now allowed as long as no interactive UIA control is at the point
        let mut rich = base.clone();
        rich.client_uia_control_count = 40;
        assert!(evaluate_visual_click_eligibility(&rich).is_ok());

        // Non-verbatim active non-negated user request is allowed
        let mut indirect_req = base.clone();
        indirect_req.user_request = Some("Open a new scene");
        assert!(evaluate_visual_click_eligibility(&indirect_req).is_ok());

        // Browser processes are now allowed on non-UIA surfaces when all real safety checks pass
        for browser in ["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe"] {
            let mut b = base.clone();
            b.process = browser;
            assert!(evaluate_visual_click_eligibility(&b).is_ok(), "{browser}");
        }

        // Direct interactive UIA control at point still blocked (UIA path must win)
        let mut has_uia = base.clone();
        has_uia.has_uia_control_at_point = true;
        assert!(evaluate_visual_click_eligibility(&has_uia).is_err());

        // Password / secure fields & credential UI still blocked
        let mut pw = base.clone();
        pw.is_password_or_secure = true;
        assert!(evaluate_visual_click_eligibility(&pw).is_err());

        let mut cred_proc = base.clone();
        cred_proc.process = "CredentialUIBroker.exe";
        assert!(evaluate_visual_click_eligibility(&cred_proc).is_err());

        let mut pw_title = base.clone();
        pw_title.window_title = "Sign in to Account";
        assert!(evaluate_visual_click_eligibility(&pw_title).is_err());

        let mut pw_label = base.clone();
        pw_label.label = "Password";
        pw_label.user_request = Some("Click Password");
        assert!(evaluate_visual_click_eligibility(&pw_label).is_err());

        // Outside client bounds or covered by another window blocked
        let mut oob = base.clone();
        oob.point_in_client_bounds = false;
        assert!(evaluate_visual_click_eligibility(&oob).is_err());

        let mut covered = base.clone();
        covered.point_unobstructed = false;
        assert!(evaluate_visual_click_eligibility(&covered).is_err());

        // Missing or negated user request blocked
        let mut no_req = base.clone();
        no_req.user_request = None;
        assert!(evaluate_visual_click_eligibility(&no_req).is_err());

        for neg in [
            "don't click General",
            "do not click General",
            "never click General",
            "cancel clicking General",
            "stop right now",
            "without saving",
            "no thanks",
        ] {
            let mut negated = base.clone();
            negated.user_request = Some(neg);
            assert!(evaluate_visual_click_eligibility(&negated).is_err(), "{neg}");
        }

        // Sensitive financial/destructive/auth targets blocked; benign substring ("Display") allowed
        for (lbl, req) in [
            ("Sign-in", "Click Sign-in"),
            ("Buy", "Click Buy"),
            ("Pay", "Click Pay"),
            ("Delete", "Click Delete"),
            ("CVV", "Click CVV"),
            ("Confirm Order", "Click Confirm Order"),
        ] {
            let mut s = base.clone();
            s.label = lbl;
            s.user_request = Some(req);
            assert!(evaluate_visual_click_eligibility(&s).is_err(), "{lbl}");
        }
        let mut display = base.clone();
        display.label = "Display";
        display.user_request = Some("Click Display");
        assert!(evaluate_visual_click_eligibility(&display).is_ok());
    }

    #[test]
    fn risky_modal_dialog_gates_destructive_and_allows_benign() {
        for (title, btn) in [
            ("Excel", "Don't Save"),
            ("Save changes?", "Save"),
            ("Confirm", "Discard"),
            ("Delete File", "Yes"),
            ("Warning", "Overwrite"),
            ("Security Alert", "Allow"),
            ("Checkout", "Pay"),
            ("Update", "Restart"),
        ] {
            assert!(is_risky_modal_dialog(title, btn), "expected risky: {title} / {btn}");
        }
        for btn in ["OK", "Apply", "Close", "Cancel", "Later", "Got it", "Continue", "Next", "Done", "Dismiss"] {
            assert!(!is_risky_modal_dialog("Notice", btn), "expected benign: {btn}");
        }
    }

    #[test]
    fn failure_lock_recovery_allows_scoped_browser_nav_and_search_dismiss() {
        let mut d = Dispatch::default();
        fail_and_drain_queue(&mut d, "Step 1/1 · App not found");
        d.failed_action = Some("open_app".into());

        // After failed open_app, BrowserSearch / OpenUrl / OpenSearchResult allowed ONLY with verifiable browser
        let search = [A::BrowserSearch { query: "blender".into() }];
        let url = [A::OpenUrl { url: "https://example.com".into() }];
        let result = [A::OpenSearchResult { query: String::new(), rank: None }];
        assert!(can_recover_during_failure_lock(&d, &search, true));
        assert!(can_recover_during_failure_lock(&d, &url, true));
        assert!(can_recover_during_failure_lock(&d, &result, true));
        assert!(!can_recover_during_failure_lock(&d, &search, false));
        assert!(!can_recover_during_failure_lock(&d, &url, false));
        assert!(!can_recover_during_failure_lock(&d, &result, false));

        // Text input / clicks / visual_click into unverified windows remain locked even after failed open_app
        let blind_type = [A::TypeText { text: "hi".into(), press_enter: None, window_id: None }];
        let blind_click = [A::Click { x: 100.0, y: 100.0, label: Some("OK".into()) }];
        let vclick = [A::VisualClick { x: 500.0, y: 500.0, label: "General".into() }];
        assert!(!can_recover_during_failure_lock(&d, &blind_type, true));
        assert!(!can_recover_during_failure_lock(&d, &blind_click, true));
        assert!(!can_recover_during_failure_lock(&d, &vclick, true));
        assert!(!allowed_during_failure_lock(&vclick[0]));
        assert!(!establishes_target(&vclick[0]));

        // DismissWindowsSearch allowed without focus_window, but does not authorize follow-up input
        assert!(allowed_during_failure_lock(&A::DismissWindowsSearch));
        assert!(!establishes_target(&A::DismissWindowsSearch));
        assert!(!locked_sequence(&[A::DismissWindowsSearch, blind_type[0].clone()]));

        // After a non-open_app failure (e.g. click_target), BrowserSearch/OpenUrl stay locked
        d.failed_action = Some("click_target".into());
        assert!(!can_recover_during_failure_lock(&d, &search, true));
        assert!(!can_recover_during_failure_lock(&d, &url, true));

        // reset_after_pause clears failed_action alongside failed_lock_reason
        let at = Instant::now();
        d.reset_after_pause(at);
        assert!(d.failed_action.is_none());
        assert!(d.failed_lock_reason.is_none());
        assert!(d.failed_lock_at.is_none());

        // Transient failure-lock auto-rebind guards
        let old = at;
        let later = at + Duration::from_secs(5);
        let soon = at + Duration::from_secs(2);
        assert!(can_auto_rebind_transient_lock(
            "Foreground changed before click",
            Some(old),
            None,
            false,
            "Live",
            later,
        ));
        assert!(can_auto_rebind_transient_lock(
            "No external foreground window",
            Some(old),
            None,
            false,
            "Live",
            later,
        ));
        // Cancelled non-browser hint does not mention browser new-tab search.
        let mut d = Dispatch::default();
        d.failed_lock_reason = Some("Cancelled · command withdrawn".into());
        d.cancelled_at = Some(Instant::now());
        assert!(!recovery_hint(&d).contains("new-tab search"));

        // Dead-click repeat circuit breaker & pixel diff threshold.
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (274, 127); target region appeared unchanged (0/9216 px), effect unverified"));
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (232, 127); target region pixels changed (4.6%, 420/9216 px), semantic effect unverified"));
        assert!(!visual_click_had_no_effect("Visual click sent on \"Create\" at (1046, 185); target region pixels changed (93.1%, 8580/9216 px), semantic effect unverified"));
        let miss = ("w:1:2:3".to_string(), 274, 127, Instant::now(), 2u8);
        assert!(is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 269, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 400, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:9:9:9", 274, 127));

        // Same-PID multi-window rebind allows non-browser CapCut but blocks browsers & protected apps.
        let cap1 = WindowIdentity { window_id: "w:1:2124:99".into(), hwnd: 1, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: false };
        let cap2 = WindowIdentity { window_id: "w:2:2124:99".into(), hwnd: 2, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: true };
        assert!(same_app_process_window(&cap1, &cap2));
        let edge1 = WindowIdentity { process: "msedge.exe".into(), ..cap1.clone() };
        let edge2 = WindowIdentity { process: "msedge.exe".into(), ..cap2.clone() };
        assert!(!same_app_process_window(&edge1, &edge2));

        assert!(!can_auto_rebind_transient_lock(
            "Foreground changed before click",
            Some(old),
            None,
            false,
            "Live",
            soon,
        ));
        // Cancelled non-browser hint does not mention browser new-tab search.
        let mut d = Dispatch::default();
        d.failed_lock_reason = Some("Cancelled · command withdrawn".into());
        d.cancelled_at = Some(Instant::now());
        assert!(!recovery_hint(&d).contains("new-tab search"));

        // Dead-click repeat circuit breaker & pixel diff threshold.
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (274, 127); target region appeared unchanged (0/9216 px), effect unverified"));
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (232, 127); target region pixels changed (4.6%, 420/9216 px), semantic effect unverified"));
        assert!(!visual_click_had_no_effect("Visual click sent on \"Create\" at (1046, 185); target region pixels changed (93.1%, 8580/9216 px), semantic effect unverified"));
        let miss = ("w:1:2:3".to_string(), 274, 127, Instant::now(), 2u8);
        assert!(is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 269, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 400, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:9:9:9", 274, 127));

        // Same-PID multi-window rebind allows non-browser CapCut but blocks browsers & protected apps.
        let cap1 = WindowIdentity { window_id: "w:1:2124:99".into(), hwnd: 1, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: false };
        let cap2 = WindowIdentity { window_id: "w:2:2124:99".into(), hwnd: 2, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: true };
        assert!(same_app_process_window(&cap1, &cap2));
        let edge1 = WindowIdentity { process: "msedge.exe".into(), ..cap1.clone() };
        let edge2 = WindowIdentity { process: "msedge.exe".into(), ..cap2.clone() };
        assert!(!same_app_process_window(&edge1, &edge2));

        assert!(!can_auto_rebind_transient_lock(
            "Foreground changed before click",
            Some(old),
            Some(old),
            false,
            "Live",
            later,
        ));
        // Cancelled non-browser hint does not mention browser new-tab search.
        let mut d = Dispatch::default();
        d.failed_lock_reason = Some("Cancelled · command withdrawn".into());
        d.cancelled_at = Some(Instant::now());
        assert!(!recovery_hint(&d).contains("new-tab search"));

        // Dead-click repeat circuit breaker & pixel diff threshold.
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (274, 127); target region appeared unchanged (0/9216 px), effect unverified"));
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (232, 127); target region pixels changed (4.6%, 420/9216 px), semantic effect unverified"));
        assert!(!visual_click_had_no_effect("Visual click sent on \"Create\" at (1046, 185); target region pixels changed (93.1%, 8580/9216 px), semantic effect unverified"));
        let miss = ("w:1:2:3".to_string(), 274, 127, Instant::now(), 2u8);
        assert!(is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 269, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 400, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:9:9:9", 274, 127));

        // Same-PID multi-window rebind allows non-browser CapCut but blocks browsers & protected apps.
        let cap1 = WindowIdentity { window_id: "w:1:2124:99".into(), hwnd: 1, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: false };
        let cap2 = WindowIdentity { window_id: "w:2:2124:99".into(), hwnd: 2, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: true };
        assert!(same_app_process_window(&cap1, &cap2));
        let edge1 = WindowIdentity { process: "msedge.exe".into(), ..cap1.clone() };
        let edge2 = WindowIdentity { process: "msedge.exe".into(), ..cap2.clone() };
        assert!(!same_app_process_window(&edge1, &edge2));

        assert!(!can_auto_rebind_transient_lock(
            "Foreground changed before click",
            Some(old),
            None,
            true,
            "Live",
            later,
        ));
        // Cancelled non-browser hint does not mention browser new-tab search.
        let mut d = Dispatch::default();
        d.failed_lock_reason = Some("Cancelled · command withdrawn".into());
        d.cancelled_at = Some(Instant::now());
        assert!(!recovery_hint(&d).contains("new-tab search"));

        // Dead-click repeat circuit breaker & pixel diff threshold.
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (274, 127); target region appeared unchanged (0/9216 px), effect unverified"));
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (232, 127); target region pixels changed (4.6%, 420/9216 px), semantic effect unverified"));
        assert!(!visual_click_had_no_effect("Visual click sent on \"Create\" at (1046, 185); target region pixels changed (93.1%, 8580/9216 px), semantic effect unverified"));
        let miss = ("w:1:2:3".to_string(), 274, 127, Instant::now(), 2u8);
        assert!(is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 269, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 400, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:9:9:9", 274, 127));

        // Same-PID multi-window rebind allows non-browser CapCut but blocks browsers & protected apps.
        let cap1 = WindowIdentity { window_id: "w:1:2124:99".into(), hwnd: 1, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: false };
        let cap2 = WindowIdentity { window_id: "w:2:2124:99".into(), hwnd: 2, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: true };
        assert!(same_app_process_window(&cap1, &cap2));
        let edge1 = WindowIdentity { process: "msedge.exe".into(), ..cap1.clone() };
        let edge2 = WindowIdentity { process: "msedge.exe".into(), ..cap2.clone() };
        assert!(!same_app_process_window(&edge1, &edge2));

        assert!(!can_auto_rebind_transient_lock(
            "Foreground changed before click",
            Some(old),
            None,
            false,
            "Reviewed plan",
            later,
        ));
        // Cancelled non-browser hint does not mention browser new-tab search.
        let mut d = Dispatch::default();
        d.failed_lock_reason = Some("Cancelled · command withdrawn".into());
        d.cancelled_at = Some(Instant::now());
        assert!(!recovery_hint(&d).contains("new-tab search"));

        // Dead-click repeat circuit breaker & pixel diff threshold.
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (274, 127); target region appeared unchanged (0/9216 px), effect unverified"));
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (232, 127); target region pixels changed (4.6%, 420/9216 px), semantic effect unverified"));
        assert!(!visual_click_had_no_effect("Visual click sent on \"Create\" at (1046, 185); target region pixels changed (93.1%, 8580/9216 px), semantic effect unverified"));
        let miss = ("w:1:2:3".to_string(), 274, 127, Instant::now(), 2u8);
        assert!(is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 269, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 400, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:9:9:9", 274, 127));

        // Same-PID multi-window rebind allows non-browser CapCut but blocks browsers & protected apps.
        let cap1 = WindowIdentity { window_id: "w:1:2124:99".into(), hwnd: 1, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: false };
        let cap2 = WindowIdentity { window_id: "w:2:2124:99".into(), hwnd: 2, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: true };
        assert!(same_app_process_window(&cap1, &cap2));
        let edge1 = WindowIdentity { process: "msedge.exe".into(), ..cap1.clone() };
        let edge2 = WindowIdentity { process: "msedge.exe".into(), ..cap2.clone() };
        assert!(!same_app_process_window(&edge1, &edge2));

        assert!(!can_auto_rebind_transient_lock(
            "Blocked on password field",
            Some(old),
            None,
            false,
            "Live",
            later,
        ));
        // Cancelled non-browser hint does not mention browser new-tab search.
        let mut d = Dispatch::default();
        d.failed_lock_reason = Some("Cancelled · command withdrawn".into());
        d.cancelled_at = Some(Instant::now());
        assert!(!recovery_hint(&d).contains("new-tab search"));

        // Dead-click repeat circuit breaker & pixel diff threshold.
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (274, 127); target region appeared unchanged (0/9216 px), effect unverified"));
        assert!(visual_click_had_no_effect("Visual click sent on \"Import\" at (232, 127); target region pixels changed (4.6%, 420/9216 px), semantic effect unverified"));
        assert!(!visual_click_had_no_effect("Visual click sent on \"Create\" at (1046, 185); target region pixels changed (93.1%, 8580/9216 px), semantic effect unverified"));
        let miss = ("w:1:2:3".to_string(), 274, 127, Instant::now(), 2u8);
        assert!(is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 269, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:1:2:3", 400, 127));
        assert!(!is_repeat_dead_visual_click(Some(&miss), "w:9:9:9", 274, 127));

        // Same-PID multi-window rebind allows non-browser CapCut but blocks browsers & protected apps.
        let cap1 = WindowIdentity { window_id: "w:1:2124:99".into(), hwnd: 1, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: false };
        let cap2 = WindowIdentity { window_id: "w:2:2124:99".into(), hwnd: 2, pid: 2124, create_time: 99, process: "capcut.exe".into(), title: "CapCut".into(), is_foreground: true };
        assert!(same_app_process_window(&cap1, &cap2));
        let edge1 = WindowIdentity { process: "msedge.exe".into(), ..cap1.clone() };
        let edge2 = WindowIdentity { process: "msedge.exe".into(), ..cap2.clone() };
        assert!(!same_app_process_window(&edge1, &edge2));

        assert!(!can_auto_rebind_transient_lock(
            "Foreground changed before click",
            None,
            None,
            false,
            "Live",
            later,
        ));

        // Browser navigation sign-in approval helper
        assert!(is_browser_nav_signin_allowed(
            "chrome.exe",
            "GitHub · Build software",
            "Sign in",
            false,
            Some("click sign in"),
        ));
        assert!(is_browser_nav_signin_allowed(
            "msedge.exe",
            "Reddit",
            "Log in",
            false,
            Some("log in"),
        ));
        assert!(!is_browser_nav_signin_allowed(
            "chrome.exe",
            "Bank Login",
            "Sign in",
            false,
            Some("click sign in"),
        ));
        assert!(!is_browser_nav_signin_allowed(
            "chrome.exe",
            "GitHub",
            "Sign in",
            true,
            Some("click sign in"),
        ));
        assert!(!is_browser_nav_signin_allowed(
            "notepad.exe",
            "Notes",
            "Sign in",
            false,
            Some("click sign in"),
        ));

        // VisualClick steps() validation: single-step only, finite 0..=1000, non-empty label
        assert!(steps(A::VisualClick { x: 400.0, y: 300.0, label: "General".into() }).is_ok());
        assert!(steps(A::VisualClick { x: 400.0, y: 300.0, label: "   ".into() }).is_err());
        assert!(steps(A::VisualClick { x: 1001.0, y: 300.0, label: "General".into() }).is_err());
        assert!(steps(batch(vec![
            A::VisualClick { x: 400.0, y: 300.0, label: "General".into() },
            A::InspectUi,
        ])).is_err());
    }

    #[test]
    fn dialog_choices_reject_unbound_defaults_and_raw_clicks() {
        assert_eq!(dialog_request("Don’t Save."),Some("Don't Save"));
        assert_eq!(dialog_request("Please click Save"),Some("Save"));
        assert_eq!(dialog_request("Save?"),None);
        assert_eq!(dialog_request("Don't save then close Excel"),None);
        let id = "w:1:2:3";
        let key = |k: &str, window_id: Option<String>| A::Hotkey { keys: vec![k.into()], window_id };
        assert!(dialog_choice(&A::ClickTarget { name: "Don't Save".into() }, id));
        assert!(dialog_choice(&key("escape",Some(id.into())),id));
        assert!(!dialog_choice(&key("escape",Some("w:2:2:3".into())),id));
        assert!(!dialog_choice(&key("enter",None),id));
        assert!(!dialog_choice(&A::Click { x: 1., y: 2., label: Some("Save".into()) }, id));
    }

    #[test]
    fn pre_input_policy_refusals_do_not_arm_global_failure_lock() {
        // Zero-input policy refusals on the same already-verified foreground window must NOT lock
        for msg in [
            "Step 1/1 · Site search stopped before input: No unique empty search field.",
            "Step 1/1 · Site search stopped before input: Cannot verify the expected browser page",
            "Step 1/1 · Cannot verify the expected browser page",
            "Step 1/1 · Different control under pointer. Inspect the current window again.",
            "Step 1/1 · Stale input binding: no input sent.",
            "Step 1/1 · Visual click requires the user's request to explicitly name the target.",
            "Step 1/1 · No unique visible homepage result matched.",
            "Step 1/1 · Unknown hotkey keys: foo",
            "Step 1/1 · Exact Chrome profile absent",
            "Step 1/1 · No matching accessible control. Inspect the foreground window.",
            "Step 1/1 · Use a blank, unobstructed Paint canvas before drawing.",
            "Step 1/1 · Invalid Excel range \"A0\"",
        ] {
            assert!(
                !should_arm_failure_lock(false, msg, true),
                "should not lock on pre-input refusal: {msg}"
            );
        }

        // Actual OS input failures ALWAYS lock
        assert!(should_arm_failure_lock(
            true,
            "Step 1/1 · No matching accessible control.",
            true
        ));
        // Unexpected foreground/window change ALWAYS locks
        assert!(should_arm_failure_lock(
            false,
            "Step 1/1 · No matching accessible control.",
            false
        ));
        assert!(is_pre_input_browser_refusal("Cannot verify the expected browser page"));
        assert!(is_pre_input_browser_refusal("Site search stopped before input: No unique empty search field."));
        assert!(!is_pre_input_browser_refusal("Navigation unverified after Enter"));
        assert!(is_explicit_delete_request("cut the selected cell"));
        assert!(is_explicit_delete_request("press backspace"));
        assert!(!is_explicit_delete_request("resize the shape"));

        // Hard window/focus/launch errors ALWAYS lock even when did_input == false
        for msg in [
            "Step 1/1 · Foreground window changed or unavailable",
            "Step 1/1 · Multiple windows match title",
            "Step 1/1 · Missing process: visual click requires a label",
            "Step 1/1 · Blender is still starting",
            "Step 1/1 · Action cancelled",
        ] {
            assert!(
                should_arm_failure_lock(false, msg, true),
                "must lock on hard error: {msg}"
            );
        }
    }

    #[test]
    fn excel_range_actions_validate_steps_and_lock_rules() {
        let sel = A::ExcelSelectRange {
            range: "D1".into(),
            window_id: None,
        };
        let clr = A::ExcelClearRange {
            range: "A1:A100".into(),
            window_id: Some("w:1:2:3".into()),
        };
        let cut = A::ExcelCutRange {
            range: crate::brain::excel::SELECTED_NUMBERS.into(),
            window_id: Some("w:1:2:3".into()),
        };
        assert!(steps(cut.clone()).is_ok());
        assert!(allowed_during_failure_lock(&cut));
        assert!(establishes_target(&cut));
        assert!(steps(batch(vec![cut, A::InspectUi])).is_err());
        assert!(steps(A::ExcelCutRange { range: String::new(), window_id: None }).is_err());
        assert!(steps(A::ExcelSelectRange { range: crate::brain::excel::SELECTED_NUMBERS.into(), window_id: None }).is_err());
        assert!(steps(sel.clone()).is_ok());
        assert!(steps(clr.clone()).is_ok());
        assert!(steps(A::ExcelSelectRange {
            range: "bad!".into(),
            window_id: None,
        })
        .is_err());
        assert!(steps(A::ExcelClearRange {
            range: "A1".into(),
            window_id: Some("not-an-id".into()),
        })
        .is_err());
        assert!(steps(batch(vec![sel.clone(), A::InspectUi])).is_err());

        assert!(!allowed_during_failure_lock(&sel));
        assert!(!establishes_target(&sel));
        assert!(allowed_during_failure_lock(&clr));
        assert!(establishes_target(&clr));
    }

    #[test]
    fn working_context_snapshot_formats_bound_fg_search_and_recent_outcomes() {
        let mut d = Dispatch::default();
        let chrome = WindowIdentity {
            window_id: "w:1:2:3".into(),
            hwnd: 1,
            pid: 2,
            create_time: 3,
            process: "chrome.exe".into(),
            title: "Wikipedia Australia - Google Search".into(),
            is_foreground: true,
        };
        let word = WindowIdentity {
            window_id: "w:4:5:6".into(),
            hwnd: 4,
            pid: 5,
            create_time: 6,
            process: "WINWORD.EXE".into(),
            title: "Document1 - Word".into(),
            is_foreground: true,
        };
        d.bound_window = Some(chrome.clone());
        d.recent_search = Some((Instant::now(), "Wikipedia Australia".into(), chrome));
        let mut history = experience::Experience::default();
        for action in ["browser_search","open_search_result","hotkey","scroll"] {
            let mut step=Step::new(action,"Rust router",d.bound_window.as_ref(),String::new(),Instant::now());
            step.outcome(None,true,false);
            history.record(step);
        }
        let snap = d.working_context_snapshot(Some(&word));
        assert!(snap.contains("Bound: chrome.exe"));
        assert!(snap.contains("w:1:2:3"));
        assert!(snap.contains("Foreground: WINWORD.EXE"));
        assert!(snap.contains("ActiveSearch: \"Wikipedia Australia\""));
        let memo=history.recall(d.bound_window.as_ref().unwrap(),"");
        assert!(memo.contains("open_search_result Verified"));
        assert!(memo.contains("scroll Verified"));
        assert!(!history.recall(&word,"").contains("scroll"));
        assert!(!snap.contains("scroll"));
    }

    #[test]
    fn scroll_drag_and_open_search_result_step_validation() {
        assert!(steps(A::Scroll {
            x: None,
            y: None,
            delta_y: -5,
            window_id: None,
        })
        .is_ok());
        assert!(steps(A::Scroll {
            x: Some(1200.0),
            y: None,
            delta_y: -5,
            window_id: None,
        })
        .is_err());
        assert!(steps(A::Drag {
            from_x: 100.0,
            from_y: 200.0,
            to_x: 400.0,
            to_y: 500.0,
            from_label: Some("Australia".into()),
            to_label: None,
            window_id: None,
        })
        .is_ok());
        assert!(steps(batch(vec![
            A::Drag {
                from_x: 100.0,
                from_y: 200.0,
                to_x: 400.0,
                to_y: 500.0,
                from_label: None,
                to_label: None,
                window_id: None,
            },
            A::InspectUi,
        ]))
        .is_err());
        assert!(steps(A::OpenSearchResult {
            query: String::new(),
            rank: Some(1),
        })
        .is_ok());
        assert!(steps(A::OpenSearchResult {
            query: String::new(),
            rank: Some(0),
        })
        .is_err());
    }

    #[test]
    fn rewrite_chrome_drag_maps_titlebar_and_resize_borders_only() {
        let wid = "w:10:20:30";
        // HTCAPTION (2) -> ManageWindow move with exact (dx, dy)
        match rewrite_chrome_drag(2, 500, 20, 420, 70, wid) {
            Some(A::ManageWindow {
                op,
                dx,
                dy,
                window_id,
                ..
            }) => {
                assert_eq!(op, "move");
                assert_eq!(dx, Some(-80));
                assert_eq!(dy, Some(50));
                assert_eq!(window_id.as_deref(), Some(wid));
            }
            other => panic!("expected ManageWindow move, got {other:?}"),
        }
        // HTBOTTOMRIGHT (17) -> ManageWindow resize (+dx, +dy)
        match rewrite_chrome_drag(17, 1000, 800, 1120, 760, wid) {
            Some(A::ManageWindow { op, dx, dy, .. }) => {
                assert_eq!(op, "resize");
                assert_eq!(dx, Some(120));
                assert_eq!(dy, Some(-40));
            }
            other => panic!("expected ManageWindow resize, got {other:?}"),
        }
        // HTLEFT (10) -> ManageWindow resize (sx - ex, 0)
        match rewrite_chrome_drag(10, 100, 300, 140, 350, wid) {
            Some(A::ManageWindow { op, dx, dy, .. }) => {
                assert_eq!(op, "resize");
                assert_eq!(dx, Some(-40));
                assert_eq!(dy, Some(0));
            }
            other => panic!("expected ManageWindow resize, got {other:?}"),
        }
        // Client area (1) -> None (content drag stays Drag)
        assert!(rewrite_chrome_drag(1, 300, 300, 600, 300, wid).is_none());
    }

    #[test]
    fn manage_window_allowed_during_failure_lock_and_validates_op() {
        let mk = |op: &str| A::ManageWindow {
            op: op.into(),
            dx: None,
            dy: None,
            x: None,
            y: None,
            width: None,
            height: None,
            window_id: Some("w:1:2:3".into()),
            title: None,
        };
        let fit = mk("fit");
        assert!(steps(fit.clone()).is_ok());
        assert!(allowed_during_failure_lock(&fit));
        assert!(establishes_target(&fit));

        let min = mk("minimize");
        assert!(steps(min.clone()).is_ok());
        assert!(allowed_during_failure_lock(&min));
        assert!(!establishes_target(&min));

        assert!(steps(mk("teleport")).is_err());
    }

    #[test]
    fn same_paint_session_allows_untitled_and_modified_only() {
        let win = |id: &str, proc_name: &str, title: &str| WindowIdentity {
            window_id: id.into(),
            hwnd: 10,
            pid: 20,
            create_time: 30,
            process: proc_name.into(),
            title: title.into(),
            is_foreground: true,
        };
        let session = win("w:a:14:1e", "mspaint.exe", "Untitled - Paint");
        assert!(is_same_paint_session(&session, &win("w:a:14:1e", "mspaint.exe", "Untitled - Paint")));
        assert!(is_same_paint_session(&session, &win("w:a:14:1e", "MSPAINT.EXE", "*Untitled - Paint")));
        assert!(is_same_paint_session(&session, &win("w:a:14:1e", "mspaint.exe", "Untitled* - Paint")));
        assert!(!is_same_paint_session(&session, &win("w:b:14:1e", "mspaint.exe", "Untitled - Paint")));
        assert!(!is_same_paint_session(&session, &win("w:a:14:1e", "mspaint.exe", "photo.png - Paint")));
        assert!(!is_same_paint_session(&session, &win("w:a:14:1e", "mspaint.exe", "C:\\tmp\\doc - Paint")));
        assert!(!is_same_paint_session(&session, &win("w:a:14:1e", "notepad.exe", "Untitled - Paint")));
    }

    #[test]
    fn zoom_and_ambiguity_unsaved_close_lock_rules() {
        let z = A::Zoom {
            direction: "in".into(),
            steps: Some(2),
            window_id: Some("w:1:2:3".into()),
        };
        assert!(steps(z.clone()).is_ok());
        assert!(allowed_during_failure_lock(&z));
        assert!(establishes_target(&z));
        assert!(steps(A::Zoom {
            direction: "sideways".into(),
            steps: None,
            window_id: None,
        })
        .is_err());
        assert!(steps(A::Zoom {
            direction: "in".into(),
            steps: Some(6),
            window_id: None,
        })
        .is_err());

        for msg in [
            "Step 1/1 · Name is ambiguous. Use inspect_ui and click_element.",
            "Step 1/1 · Window ID and close target disagree",
            "Step 1/1 · Window still open. Check for unsaved changes, a Save prompt or an update dialog.",
        ] {
            assert!(
                !should_arm_failure_lock(false, msg, true),
                "should not lock on: {msg}"
            );
        }

        // manage_window uses SWP_NOACTIVATE, so QuickShot's HUD may stay foreground while target is alive
        assert!(recovery_target_still_valid("manage_window", true, true, false));
        assert!(recovery_target_still_valid("manage_window", true, false, true));
        assert!(!recovery_target_still_valid("manage_window", true, false, false));
        assert!(!recovery_target_still_valid("manage_window", false, false, true));
        // Other recovery actions still require the target window itself to be foreground
        assert!(recovery_target_still_valid("focus_window", true, true, false));
        assert!(!recovery_target_still_valid("focus_window", true, false, true));
    }

    #[test]
    fn stale_snapshot_refusal_does_not_arm_global_failure_lock() {
        for msg in [
            "Step 1/1 · Snapshot uia:4 stale: window title changed. Re-run inspect_ui.",
            "Step 1/1 · Snapshot dom:2 stale or expired. Re-run dom_inspect.",
            "Step 1/1 · Stale snapshot for element #3",
        ] {
            assert!(
                !should_arm_failure_lock(false, msg, true),
                "stale snapshot should not arm global lock: {msg}"
            );
        }
        // Non-snapshot expirations and window-change snapshot errors MUST still lock
        for msg in [
            "Step 1/1 · Command expired",
            "Step 1/1 · Approval expired",
            "Step 1/1 · Snapshot uia:4 stale: window changed",
            "Step 1/1 · Snapshot dom:2 stale: action cancelled",
        ] {
            assert!(
                should_arm_failure_lock(false, msg, true),
                "must lock on: {msg}"
            );
        }
    }
}
