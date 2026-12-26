use crate::{
    native,
    protocol::{ActionCommand as A, WindowIdentity},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

pub fn dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData/Local")))
        .unwrap_or_else(|| PathBuf::from(r"\\?\NUL"))
        .join("QuickShot")
        .join("Brain")
}
pub const FILES:[(&str,&str);4]=[
    ("mistakes.md","Failures and user-confirmed wrong clicks. A failed step does not imply that every preceding click was wrong."),
    ("successful_actions.md","Completed steps. Input accepted means that the application outcome was not independently verified."),
    ("app_knowledge.md","Local app knowledge. Reinspect the current layout before input. Coordinates are observations, never commands."),
    ("safety_rules.md","Live window and control checks, approval, Stop and takeover always take priority. Do not replay saved points. User-confirmed misses are blocked for the matching app, layout and action. Editing notes cannot change the built-in guards.")
];
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub ms: u64,
    pub action: String,
    pub app: String,
    pub outcome: String,
    pub clicks: Vec<Click>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Click {
    pub app: String,
    pub action: String,
    pub button: String,
    pub mode: String,
    pub dpi: u32,
    pub screen: [i32; 2],
    pub bounds: [i32; 4],
    pub pixel: [i32; 2],
    pub relative: [i32; 2],
    pub per_mille: [i32; 2],
}
fn actions_same_click_family(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let is_double = |s: &str| s.starts_with("double_click");
    if is_double(a) || is_double(b) {
        return is_double(a) && is_double(b);
    }
    let is_single_click = |s: &str| {
        matches!(
            s,
            "workflow_click"
                | "click"
                | "click_target"
                | "click_element"
                | "right_click"
                | "right_click_target"
                | "right_click_element"
        )
    };
    is_single_click(a) && is_single_click(b)
}
impl Click {
    pub fn matches(&self, b: &Click) -> bool {
        let b_bounds = b.bounds;
        self.app == b.app
            && actions_same_click_family(&self.action, &b.action)
            && self.mode == b.mode
            && self.button == b.button
            && self.dpi == b.dpi
            && self.bounds[2..]
                .iter()
                .zip(&b.bounds[2..])
                .all(|(a, b)| a.abs_diff(*b) <= 8)
            && self.screen == b.screen
            && self
                .relative
                .iter()
                .zip(b.relative)
                .enumerate().all(|(axis,(a,b))| a.abs_diff(b)<=2+self.bounds[axis+2].abs_diff(b_bounds[axis+2]))
    }
    fn set_point(&mut self, (x, y): (i32, i32)) {
        self.pixel = [x, y];
        self.relative = [x - self.bounds[0], y - self.bounds[1]];
        self.per_mille = [
            self.relative[0] * 1000 / self.bounds[2],
            self.relative[1] * 1000 / self.bounds[3],
        ];
    }
}
#[derive(Default, Debug, Clone)]
pub(crate) struct FailureContext {
    pub action: String,
    pub app: String,
    pub outcome: String,
    pub error_redacted: String,
    pub foreground_process: String,
}
#[derive(Default)]
pub struct Book {
    pub recent: Vec<Entry>,
    pub blocked: Vec<Click>,
    pub error: String,
    pub(crate) last_failure: Option<FailureContext>,
    readonly: bool,
    history_required: bool,
}
static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
pub fn book() -> std::sync::MutexGuard<'static, Book> {
    BOOK.get_or_init(|| Mutex::new(Book::load()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
pub(crate) fn last_failure() -> Option<FailureContext> {
    book().last_failure.clone()
}
fn append(file: &str, line: &str) -> std::io::Result<()> {
    let path = dir().join(file);
    if fs::metadata(&path).is_ok_and(|m| m.len() > 4 * 1024 * 1024) {
        fs::rename(&path, path.with_extension("previous.md"))?;
    }
    writeln!(
        OpenOptions::new().append(true).create(true).open(path)?,
        "{line}"
    )
}
impl Book {
    fn load() -> Self {
        let mut b = Book::default();
        if fs::create_dir_all(dir()).is_err() {
            b.readonly = true;
            b.error = "Cannot create Brain folder".into();
            return b;
        }
        for (file, title) in FILES {
            if !dir().join(file).exists() {
                let _ = append(
                    file,
                    &format!(
                        "# {}\n\n{title}\n",
                        file.trim_end_matches(".md").replace('_', " ")
                    ),
                );
            }
        }
        match fs::read(dir().join("blocked.json")) { Ok(s)=>{
            match serde_json::from_slice(&s) {
                Ok(list) => b.blocked = list,
                Err(_) => b.error = "Cannot read blocked.json".into(),
            }
        }
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
        Err(_)=>b.error="Cannot read blocked.json".into(),
        }
        b.readonly=!b.error.is_empty();
        b.history_required=b.readonly;
        for file in ["mistakes.md", "successful_actions.md", "clicks.md"] {
            if let Ok(s) = fs::read_to_string(dir().join(file)) {
                b.recent.extend(
                    s.lines()
                        .rev()
                        .filter_map(|l| serde_json::from_str::<Entry>(l.strip_prefix("- ")?).ok())
                        .take(60),
                )
            }
        }
        b.recent.sort_by_key(|r| r.ms);
        b.recent.reverse();
        b.recent.truncate(60);
        b
    }
    fn ensure_history(&mut self)->Result<(),String>{
        if !self.readonly {return Ok(())}
        // Retry only after an earlier storage failure. Missing previously corrupt
        // data is not evidence that the user intended to remove all blocks.
        fs::create_dir_all(dir()).map_err(|_| "Brain folder unavailable. Check storage permissions.")?;
        match fs::read(dir().join("blocked.json")) {
            Ok(raw)=>self.blocked=serde_json::from_slice(&raw)
                .map_err(|_|"Invalid blocked.json. Repair or restore the click history.")?,
            Err(e) if e.kind()==std::io::ErrorKind::NotFound && !self.history_required=>{},
            Err(_)=>return Err("Cannot read click history. Check file access or restore blocked.json.".into()),
        }
        self.readonly = false;
        self.error.clear();
        Ok(())
    }
    pub fn toggle(&mut self, c: &Click) {
        if let Err(e) = self.ensure_history() {
            self.error = e;
            return;
        }
        let old = self.blocked.clone();
        let blocked = self.blocked.iter().any(|v| v.matches(c));
        if blocked {
            self.blocked.retain(|v| !v.matches(c))
        } else {
            self.blocked.push(c.clone())
        }
        let record = Entry {
            ms: now(),
            app: c.app.clone(),
            action: c.action.clone(),
            outcome: if blocked {
                "unblocked"
            } else {
                "wrong click confirmed"
            }
            .into(),
            clicks: vec![c.clone()],
        };
        let tmp = dir().join("blocked.tmp");
        if fs::write(&tmp, serde_json::to_vec(&self.blocked).unwrap())
            .and_then(|_| fs::rename(tmp, dir().join("blocked.json")))
            .is_err()
        {
            self.blocked = old;
            self.error = "Could not persist blocked points".into();
            return;
        }
        self.record(record, if blocked { "clicks.md" } else { "mistakes.md" });
    }
    fn record(&mut self, r: Entry, file: &str) {
        if append(file, &format!("- {}", serde_json::to_string(&r).unwrap())).is_err() {
            self.error = "Could not write action history".into()
        }
        if !self
            .recent
            .iter()
            .any(|e| e.action == r.action && e.app == r.app && e.outcome == r.outcome)
        {
            let _ = append(
                "app_knowledge.md",
                &format!("- {} / {} / {}", r.app, r.action, r.outcome),
            );
        }
        self.recent.insert(0, r);
        self.recent.truncate(60);
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
#[derive(Default)]
struct StepState {
    entry: Entry,
    unresolved: bool,
}
thread_local! {static STEP:RefCell<StepState>=RefCell::new(StepState::default());}
pub(crate) fn clean(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._-".contains(*c))
        .take(72)
        .collect::<String>()
        .trim()
        .to_ascii_lowercase()
}
fn is_sentinel_app(cleaned: &str) -> bool {
    cleaned.is_empty()
        || matches!(
            cleaned,
            "app not installed"
                | "not installed"
                | "not found"
                | "not registered"
                | "unresolved app"
                | "unknown"
                | "none"
        )
        || cleaned.contains("not installed")
        || cleaned.contains("not registered")
}
fn looks_like_secret_token(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("sk-")
        || lower.starts_with("aiza")
        || lower.starts_with("gsk_")
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
        || lower.starts_with("ya29.")
        || lower.starts_with("ak_")
    {
        return true;
    }
    for prefix in [
        "api_key=",
        "apikey=",
        "token=",
        "secret=",
        "password=",
        "key=",
        "api_key:",
        "apikey:",
        "token:",
        "secret:",
        "password:",
        "key:",
        "x-api-key:",
        "api-key:",
        "x-goog-api-key:",
        "authorization:",
    ] {
        if lower.starts_with(prefix) && lower.len() > prefix.len() {
            return true;
        }
    }
    let trimmed = tok.trim_matches(|c: char| ",.;:!?()[]{}".contains(c));
    if trimmed.len() >= 24
        && !trimmed.to_ascii_lowercase().ends_with(".exe")
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+-/=".contains(&b))
        && trimmed.bytes().any(|b| b.is_ascii_digit())
        && trimmed.bytes().any(|b| b.is_ascii_alphabetic())
    {
        return true;
    }
    false
}
fn looks_like_window_id(tok: &str) -> bool {
    let trimmed = tok.trim_matches(|c: char| ",.;:!?()[]{}".contains(c));
    let mut parts = trimmed.split(':');
    matches!(parts.next(), Some("w"))
        && parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_hexdigit()))
        && parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_hexdigit()))
        && parts.next().is_none()
}
fn looks_like_url(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower.contains("://")
        || lower.starts_with("www.")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("file:")
}
fn looks_like_path(tok: &str) -> bool {
    let b = tok.as_bytes();
    let win_drive = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/');
    let unc = tok.starts_with(r"\\");
    let unix = tok.starts_with("/Users/")
        || tok.starts_with("/home/")
        || tok.starts_with("/etc/")
        || tok.starts_with("/var/")
        || tok.starts_with("~/");
    win_drive || unc || unix
}
fn strip_quoted_spans(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let close = match c {
            '"' => Some('"'),
            '\'' => Some('\''),
            '\u{201c}' => Some('\u{201d}'),
            _ => None,
        };
        if let Some(end) = close {
            // Preserve apostrophes inside contractions like don't / user's.
            let prev_alnum = out.chars().last().is_some_and(|p| p.is_alphanumeric());
            if c == '\'' && prev_alnum {
                out.push(c);
                continue;
            }
            let mut found_end = false;
            let mut skipped = String::new();
            for next in chars.by_ref() {
                if next == end {
                    found_end = true;
                    break;
                }
                skipped.push(next);
            }
            if found_end {
                out.push_str("[redacted]");
            } else {
                out.push(c);
                out.push_str(&skipped);
            }
        } else {
            out.push(c);
        }
    }
    out
}
/// Redact URLs, file paths, API keys/tokens, quoted text/titles, and raw window IDs.
pub(crate) fn redact_text(raw: &str, max_chars: usize) -> String {
    let no_quotes = strip_quoted_spans(raw);
    let mut out = Vec::new();
    let mut redact_next = false;
    for tok in no_quotes.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if redact_next {
            if matches!(lower.as_str(), "bearer" | "basic" | "token" | "digest") {
                out.push(tok.to_string());
                // Keep redact_next = true so the credential right after the scheme is redacted.
            } else {
                out.push("[redacted-key]".to_string());
                redact_next = false;
            }
            continue;
        }
        if matches!(
            lower.trim_end_matches(':'),
            "bearer"
                | "basic"
                | "token"
                | "authorization"
                | "x-api-key"
                | "api-key"
                | "x-goog-api-key"
        ) {
            out.push(tok.to_string());
            redact_next = true;
            continue;
        }
        if looks_like_url(tok) {
            out.push("[redacted-url]".to_string());
        } else if looks_like_path(tok) {
            out.push("[redacted-path]".to_string());
        } else if looks_like_secret_token(tok) {
            out.push("[redacted-key]".to_string());
        } else if looks_like_window_id(tok) {
            out.push("[window-id]".to_string());
        } else {
            out.push(tok.to_string());
        }
    }
    let joined = out.join(" ");
    joined
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}
fn is_geometry_token(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower.starts_with("bounds=")
        || lower.starts_with("work_area=")
        || lower.starts_with("fits_screen=")
        || lower.starts_with("overflow=")
        || lower.starts_with("state=")
        || lower.starts_with("resizable=")
        || lower.starts_with("snapshot_id=")
        || lower.starts_with("snap=")
        || lower.starts_with("[taskstate")
        || lower.starts_with("done=")
}
/// Redact sensitive tokens, file paths, and URL query strings for the local Live
/// desktop working-context snapshot while preserving window IDs, geometry tokens, and benign titles.
pub(crate) fn redact_desktop_context(raw: &str, max_chars: usize) -> String {
    let mut out = Vec::new();
    let mut redact_next = false;
    for tok in raw.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if redact_next {
            if matches!(lower.as_str(), "bearer" | "basic" | "token" | "digest") {
                out.push(tok.to_string());
            } else {
                out.push("[redacted-key]".to_string());
                redact_next = false;
            }
            continue;
        }
        if is_geometry_token(tok) {
            out.push(tok.to_string());
            continue;
        }
        if matches!(
            lower.trim_end_matches(':'),
            "bearer"
                | "basic"
                | "token"
                | "authorization"
                | "x-api-key"
                | "api-key"
                | "x-goog-api-key"
        ) {
            out.push(tok.to_string());
            redact_next = true;
            continue;
        }
        if looks_like_url(tok) {
            if tok.contains('@') {
                out.push("[redacted-url]".to_string());
            } else if let Some(idx) = tok.find(['?', '#']) {
                out.push(format!("{}?[redacted]", &tok[..idx]));
            } else {
                out.push(tok.to_string());
            }
        } else if looks_like_path(tok) {
            out.push("[redacted-path]".to_string());
        } else if looks_like_secret_token(tok) {
            out.push("[redacted-key]".to_string());
        } else {
            out.push(tok.to_string());
        }
    }
    out.join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}
pub fn begin(cmd: &A, action: &str, win: Option<&WindowIdentity>) {
    let (app, unresolved) = match cmd {
        A::OpenApp { app } => native::known_app_process_hint(app)
            .and_then(|n| n.first())
            .map(|v| (clean(v), false))
            .or_else(|| native::builtin_process(app).map(|v| (clean(v), false)))
            .or_else(|| crate::app_catalog::cached_process_name(app).map(|v| (clean(&v), false)))
            .unwrap_or_else(|| {
                let requested = clean(app);
                if is_sentinel_app(&requested) {
                    ("unresolved app".into(), true)
                } else {
                    (requested, true)
                }
            }),
        A::EditPicture { .. } | A::DrawPicture { .. } => ("mspaint.exe".into(), false),
        A::ExcelSelectRange { .. } | A::ExcelClearRange { .. } | A::ExcelCutRange { .. } => (
            win.map(|w| clean(&w.process))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "excel.exe".into()),
            false,
        ),
        A::ManageWindow { title, .. } => (
            win.map(|w| clean(&w.process))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    title
                        .as_deref()
                        .map(clean)
                        .filter(|s| !is_sentinel_app(s))
                })
                .unwrap_or_else(|| "unbound".into()),
            false,
        ),
        A::DomInspect
        | A::DomClick { .. }
        | A::DomType { .. }
        | A::DomSelect { .. } => (
            win.map(|w| clean(&w.process))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unbound".into()),
            false,
        ),
        _ => (
            win.map(|w| clean(&w.process))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unbound".into()),
            false,
        ),
    };
    STEP.with(|s| {
        *s.borrow_mut() = StepState {
            entry: Entry {
                action: action.into(),
                app,
                ..Default::default()
            },
            unresolved,
        }
    });
}
pub(crate) fn resolved_launch(process: &str) {
    let cleaned = clean(process);
    if is_sentinel_app(&cleaned) {
        return;
    }
    STEP.with(|s| {
        let mut st = s.borrow_mut();
        if st.entry.action == "open_app" {
            st.entry.app = cleaned;
            st.unresolved = false;
        }
    })
}
pub(super) fn issue(reason: &str) -> &'static str {
    let s = reason.to_ascii_lowercase();
    for (needle, label) in [
        ("profile", "profile selection needed"),
        ("previously", "blocked wrong click"),
        ("covered", "covered target"),
        ("takeover", "takeover"),
        ("cancel", "cancelled"),
        ("ambiguous", "ambiguous target"),
        ("multiple", "multiple targets"),
        ("excel range must be entirely blank", "Excel destination occupied"),
        ("excel values or types changed", "Excel last write modified"),
        ("no recent verified quickshot range", "Excel undo unavailable"),
        ("state_unchanged", "state unchanged"),
        ("still present", "state unchanged"),
        ("unavailable or busy", "ui automation busy"),
        ("editable", "editable field unavailable"),
        ("cell addresses", "Excel cell identity mismatch"),
        ("excel", "Excel verification failed"),
        ("address bar", "address bar unavailable"),
        ("search", "search unavailable"),
        ("redirect", "unverified redirect"),
        ("tab", "tab changed"),
        ("approval", "approval declined or expired"),
        ("password or secure", "secure field blocked"),
        ("visual click", "visual click blocked"),
        ("accessible control exists", "accessible control available"),
        ("accessible controls are available", "accessible control available"),
        ("still starting", "timeout"),
        ("timed out", "timeout"),
        ("timeout", "timeout"),
        ("stale", "stale snapshot"),
        ("not resizable", "window not resizable"),
        ("minimum size", "window size limit"),
        ("fits_screen=false", "window overflow"),
        ("control", "control unavailable"),
        ("focus", "focus changed"),
        ("window", "window changed"),
        ("not installed", "app not installed"),
        ("not registered", "app not installed"),
    ] {
        if (needle != "tab" && s.contains(needle))
            || (needle == "tab" && s.split(|c: char| !c.is_alphanumeric()).any(|w| w == "tab"))
        {
            return label;
        }
    }
    "action failed"
}
pub fn finish(error: Option<&str>, verified: bool, win: Option<&WindowIdentity>) {
    let st = STEP.with(|s| s.take());
    let mut r = st.entry;
    r.ms = now();
    // Preserve the same registered identity on failure and success, including
    // packaged apps that execute inside a differently named host process.
    if error.is_none() && (r.action != "open_app" || st.unresolved || r.app == "unresolved app") {
        if let Some(w) = win {
            let p = clean(&w.process);
            if !p.is_empty() {
                r.app = p;
            }
        }
    }
    r.outcome = error
        .map(issue)
        .unwrap_or(if verified {
            "verified"
        } else {
            "input accepted"
        })
        .into();
    let file = if error.is_some() {
        "mistakes.md"
    } else if verified {
        "successful_actions.md"
    } else {
        "clicks.md"
    };
    if (verified || error.is_some()) && !error.is_some_and(|e|["cancel","denied","takeover","expired","declined"].iter().any(|w|e.to_ascii_lowercase().contains(w))) {
        super::methods::feedback(&r.app, &r.action, error.is_none());
    }
    let mut b = book();
    if let Some(err) = error {
        b.last_failure = Some(FailureContext {
            action: r.action.clone(),
            app: r.app.clone(),
            outcome: r.outcome.clone(),
            error_redacted: redact_text(err, 240),
            foreground_process: win.map(|w| clean(&w.process)).unwrap_or_default(),
        });
    }
    b.record(r, file);
}
pub fn validate_click(expected: isize, (x, y): (i32, i32)) -> Result<(), String> {
    unsafe {
        let root = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
        let mut class = [0u16; 64];
        let n = GetClassNameW(root, &mut class);
        if root.0 as isize == expected
            && String::from_utf16_lossy(&class[..n.max(0) as usize]) == "Shell_TrayWnd"
            && native::window_identity(root)
                .is_some_and(|w| w.process.eq_ignore_ascii_case("explorer.exe"))
        {
            return Ok(());
        }
    }
    crate::a11y::validate_point(expected, x, y)
}
pub fn prepare_click(expected: isize, p: (i32, i32), right: bool) -> Result<Click, String> {
    validate_click(expected, p)?;
    check_action_memory(expected,p,right)
}
// UIA pattern operations perform their own control and popup validation.
pub(crate) fn check_action_memory(expected:isize,p:(i32,i32),right:bool)->Result<Click,String>{
    let h = HWND(expected as *mut _);
    let win = native::window_identity(h).ok_or("Click window unavailable")?;
    let mut rect = RECT::default();
    let (screen, dpi, maximized, origin) = unsafe {
        GetWindowRect(h, &mut rect).map_err(|_| "Cannot inspect target window")?;
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let screen = if GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            [
                (mi.rcMonitor.right - mi.rcMonitor.left).max(1),
                (mi.rcMonitor.bottom - mi.rcMonitor.top).max(1),
            ]
        } else {
            [GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)]
        };
        (
            screen,
            GetDpiForWindow(h),
            IsZoomed(h).as_bool(),
            (mi.rcMonitor.left, mi.rcMonitor.top),
        )
    };
    let w = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if w <= 0 || height <= 0 {
        return Err("Invalid target bounds".into());
    }
    let mode = if maximized {
        "maximized"
    } else if (rect.left, rect.top) == origin && [w, height] == screen {
        "fullscreen"
    } else {
        "windowed"
    };
    let mut c = Click {
        app: clean(&win.process),
        action: STEP.with(|s| s.borrow().entry.action.clone()),
        button: if right { "right" } else { "left" }.into(),
        mode: mode.into(),
        dpi,
        screen,
        bounds: [rect.left, rect.top, w, height],
        pixel: [0; 2],
        relative: [0; 2],
        per_mille: [0; 2],
    };
    c.set_point(p);
    let mut history = book();
    history.ensure_history()?;
    if history.blocked.iter().any(|b| b.matches(&c)) {
        return Err("Previously marked wrong for this app and layout. Review in Brain.".into());
    }
    drop(history);
    native::verify_window_alive(&win)?;
    Ok(c)
}
pub fn sent(mut click: Click, point: (i32, i32)) {
    click.set_point(point);
    STEP.with(|s| s.borrow_mut().entry.clicks.push(click))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn builtin_launch_identity_is_known_before_input() {
        for (name, expected) in [("paint","mspaint.exe"),("File Manager","explorer.exe"),
            ("calculator","calculatorapp.exe"),("notepad","notepad.exe")] {
            begin(&A::OpenApp{app:name.into()}, "open_app", None);
            assert_eq!(STEP.with(|step| step.take().entry).app, expected);
        }
    }

    #[test]
    fn issue_classifies_control_before_window_and_missing_app() {
        assert_eq!(
            issue("No matching accessible control. Inspect the foreground window."),
            "control unavailable"
        );
        assert_eq!(
            issue("No matching accessible control. Focus the target window and inspect again."),
            "control unavailable"
        );
        assert_eq!(
            issue("No verified interactive control at the requested point"),
            "control unavailable"
        );
        assert_eq!(
            issue("Different control under pointer. Inspect the current window again."),
            "control unavailable"
        );
        assert_eq!(
            issue("Stopped · Step 1/1 · No matching accessible control. Inspect the foreground window."),
            "control unavailable"
        );
        assert_eq!(
            issue("Visual click is not allowed in browser windows. Use inspect_ui or browser tools."),
            "visual click blocked"
        );
        assert_eq!(
            issue("Visual click is blocked on password or secure fields."),
            "secure field blocked"
        );
        assert_eq!(
            issue("Visual click point is covered by another window."),
            "covered target"
        );
        assert_eq!(
            issue("An accessible control exists at that point. Use click_target or click_element instead."),
            "accessible control available"
        );
        assert_eq!(
            issue("Accessible controls are available in this window. Use inspect_ui and click_target instead."),
            "accessible control available"
        );
        assert_eq!(
            issue("Foreground window changed before input."),
            "window changed"
        );
        assert_eq!(
            issue("Paint.NET is not registered as an installed application."),
            "app not installed"
        );
        assert_eq!(
            issue("Blender is still starting — its window did not appear within 20 seconds."),
            "timeout"
        );
        assert_eq!(
            issue("Windows did not grant focus to blender.exe after retries"),
            "focus changed"
        );
        assert_eq!(
            issue("Last QuickShot values at A1:A100 are still present"),
            "state unchanged"
        );
        assert_eq!(
            issue("state_unchanged: selection did not change"),
            "state unchanged"
        );
        assert_eq!(
            issue("UI inspection timed out while reading foreground window"),
            "timeout"
        );
        assert_eq!(
            issue("UI Automation worker is unavailable or busy"),
            "ui automation busy"
        );
    }

    #[test]
    fn excel_range_actions_map_to_excel_process() {
        begin(
            &A::ExcelSelectRange {
                range: "D1".into(),
                window_id: None,
            },
            "excel_select_range",
            None,
        );
        let sel = STEP.with(|step| step.take().entry);
        assert_eq!(sel.app, "excel.exe");
        assert_eq!(sel.action, "excel_select_range");

        begin(
            &A::ExcelClearRange {
                range: "A1:A10".into(),
                window_id: None,
            },
            "excel_clear_range",
            None,
        );
        let clr = STEP.with(|step| step.take().entry);
        assert_eq!(clr.app, "excel.exe");
        assert_eq!(clr.action, "excel_clear_range");
    }

    #[test]
    fn unresolved_open_app_preserves_requested_name_and_ignores_sentinel() {
        begin(
            &A::OpenApp {
                app: "NonExistentApp99".into(),
            },
            "open_app",
            None,
        );
        resolved_launch("app not installed");
        let st = STEP.with(|step| step.take());
        assert_eq!(st.entry.app, "nonexistentapp99");
        assert!(st.unresolved);
    }

    #[test]
    fn redact_text_strips_secrets_urls_paths_quotes_and_window_ids() {
        let raw = "Failed in \"Secret Title\" on https://example.com/private?a=1 \
                   with Bearer sk-1234567890abcdefghijklmnop path C:\\Users\\Alice\\doc.txt \
                   window w:1a2b:4420:9f8e";
        let out = redact_text(raw, 400);
        assert!(!out.contains("Secret Title"));
        assert!(!out.contains("example.com"));
        assert!(!out.contains("sk-1234567890"));
        assert!(!out.contains("Alice"));
        assert!(!out.contains("w:1a2b:4420:9f8e"));
        assert!(out.contains("[redacted]"));
        assert!(out.contains("[redacted-url]"));
        assert!(out.contains("[redacted-key]"));
        assert!(out.contains("[redacted-path]"));
        assert!(out.contains("[window-id]"));
        assert_eq!(
            redact_text("No matching accessible control. Inspect the foreground window.", 200),
            "No matching accessible control. Inspect the foreground window."
        );
        let auth = redact_text(
            "Header Authorization: Basic dXNlcjpwYXNz and api_key:secret123 token:xyz987",
            200,
        );
        assert!(!auth.contains("dXNlcjpwYXNz"));
        assert!(!auth.contains("secret123"));
        assert!(!auth.contains("xyz987"));
        assert!(auth.contains("[redacted-key]"));
    }

    #[test]
    fn redact_desktop_context_keeps_window_ids_and_strips_queries_paths_and_keys() {
        let raw = "Bound w:1a2b:4420:9f8e chrome.exe Australia - Wikipedia \
                   https://en.wikipedia.org/wiki/Australia?session=abc123 \
                   file C:\\Users\\Alice\\notes.docx Bearer sk-1234567890abcdefghijklmnop";
        let out = redact_desktop_context(raw, 400);
        assert!(out.contains("w:1a2b:4420:9f8e"));
        assert!(out.contains("chrome.exe"));
        assert!(out.contains("Australia - Wikipedia"));
        assert!(out.contains("https://en.wikipedia.org/wiki/Australia?[redacted]"));
        assert!(!out.contains("session=abc123"));
        assert!(!out.contains("Alice"));
        assert!(!out.contains("sk-1234567890"));

        let geom = redact_desktop_context(
            "Bound w:2a:99:1f filmcraft.exe bounds=-1920x0+2200x1100 work_area=-1920x0+1920x1040 state=normal fits_screen=false overflow=right:280,bottom:60 resizable=true Bearer sk-999999999999999999999999",
            400,
        );
        assert!(geom.contains("bounds=-1920x0+2200x1100"));
        assert!(geom.contains("work_area=-1920x0+1920x1040"));
        assert!(geom.contains("state=normal"));
        assert!(geom.contains("fits_screen=false"));
        assert!(geom.contains("overflow=right:280,bottom:60"));
        assert!(geom.contains("resizable=true"));
        assert!(!geom.contains("sk-9999999999"));

        let task_ctx = redact_desktop_context(
            "[TaskState goal=\"Fill form\" done=1/3 next=\"Click submit\" snap=\"dom:4\"] snapshot_id=uia:12 Bearer sk-888888888888888888888888",
            400,
        );
        assert!(task_ctx.contains("[TaskState"));
        assert!(task_ctx.contains("done=1/3"));
        assert!(task_ctx.contains("snap=\"dom:4\"]"));
        assert!(task_ctx.contains("snapshot_id=uia:12"));
        assert!(!task_ctx.contains("sk-8888888888"));
    }

    #[test]
    fn dom_actions_and_stale_snapshot_classify_cleanly() {
        let win = WindowIdentity {
            window_id: "w:10:20:30".into(),
            hwnd: 16,
            pid: 20,
            create_time: 30,
            process: "chrome.exe".into(),
            title: "Docs".into(),
            is_foreground: true,
        };
        begin(&A::DomInspect, "dom_inspect", Some(&win));
        assert_eq!(STEP.with(|s| s.take().entry).app, "chrome.exe");
        begin(
            &A::DomClick {
                node_id: 7,
                snapshot_id: Some("dom:1".into()),
                label: Some("Next".into()),
            },
            "dom_click",
            Some(&win),
        );
        assert_eq!(STEP.with(|s| s.take().entry).action, "dom_click");
        begin(
            &A::DomType {
                node_id: 8,
                text: "hello".into(),
                snapshot_id: Some("dom:1".into()),
                submit: Some(false),
            },
            "dom_type",
            Some(&win),
        );
        assert_eq!(STEP.with(|s| s.take().entry).action, "dom_type");
        begin(
            &A::DomSelect {
                node_id: 9,
                value: "US".into(),
                snapshot_id: Some("dom:1".into()),
            },
            "dom_select",
            Some(&win),
        );
        assert_eq!(STEP.with(|s| s.take().entry).action, "dom_select");
        assert_eq!(
            issue("Snapshot uia:4 stale: window title changed. Re-run inspect_ui."),
            "stale snapshot"
        );
        assert_eq!(
            issue("Snapshot dom:2 stale: element missing. Re-run dom_inspect."),
            "stale snapshot"
        );
    }

    #[test]
    fn manage_window_maps_target_and_classifies_geometry_issues() {
        begin(
            &A::ManageWindow {
                op: "fit".into(),
                dx: None,
                dy: None,
                x: None,
                y: None,
                width: None,
                height: None,
                window_id: None,
                title: Some("FilmCraft".into()),
            },
            "manage_window",
            None,
        );
        let entry = STEP.with(|step| step.take().entry);
        assert_eq!(entry.app, "filmcraft");
        assert_eq!(entry.action, "manage_window");
        assert_eq!(
            issue("Window is not resizable by the application."),
            "window not resizable"
        );
        assert_eq!(
            issue("Window still overflows work area (fits_screen=false)"),
            "window overflow"
        );
    }

    #[test]
    fn zoom_maps_to_bound_window_process() {
        let win = WindowIdentity {
            window_id: "w:10:20:30".into(),
            hwnd: 16,
            pid: 20,
            create_time: 30,
            process: "chrome.exe".into(),
            title: "Docs".into(),
            is_foreground: true,
        };
        begin(
            &A::Zoom {
                direction: "in".into(),
                steps: Some(1),
                window_id: Some(win.window_id.clone()),
            },
            "zoom",
            Some(&win),
        );
        let entry = STEP.with(|step| step.take().entry);
        assert_eq!(entry.app, "chrome.exe");
        assert_eq!(entry.action, "zoom");
    }

    fn mk(action: &str, button: &str) -> Click {
        Click {
            app: "app.exe".into(),
            action: action.into(),
            button: button.into(),
            mode: "windowed".into(),
            dpi: 120,
            screen: [1920, 1080],
            bounds: [100, 100, 700, 480],
            pixel: [250, 220],
            relative: [150, 120],
            per_mille: [214, 250],
        }
    }

    #[test]
    fn click_matching_groups_single_clicks_without_colliding_double_click() {
        let mut nearby = mk("workflow_click", "left");
        nearby.bounds[2] += 1;
        nearby.relative[0] += 1;
        assert!(mk("click_element", "left").matches(&nearby));
        assert_ne!(issue("table is not writable"), "tab changed");
        assert_ne!(issue("executable is unavailable"), "tab changed");
        assert!(mk("click_target", "left").matches(&mk("click_element", "left")));
        assert!(mk("click_target", "left").matches(&mk("click", "left")));
        assert!(!mk("click_target", "left").matches(&mk("double_click_target", "left")));
        assert!(mk("double_click_target", "left").matches(&mk("double_click_element", "left")));
        assert!(!mk("click_target", "left").matches(&mk("right_click_target", "right")));
    }
}
