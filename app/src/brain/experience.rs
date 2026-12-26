//! Task-scoped context and bounded, structured evidence about tool use.
//! Persistent records contain no goals, control names, titles, arguments or window IDs.
use super::memory;
use crate::protocol::{ActionCommand as A, WindowIdentity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{hash_map::DefaultHasher, VecDeque},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RECENT: usize = 32;
const HISTORY: usize = 512;
const LESSONS: usize = 256;
const TTL: Duration = Duration::from_secs(600);
const FILE: &str = "tool_memory_v1.json";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn key(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}
fn scope(w: &WindowIdentity) -> u64 {
    key((&w.window_id, &w.title))
}

const APPS: &[&str] = &[
    "mspaint.exe",
    "chrome.exe",
    "msedge.exe",
    "excel.exe",
    "winword.exe",
    "powerpnt.exe",
    "explorer.exe",
    "blender.exe",
    "firefox.exe",
    "notepad.exe",
    "calc.exe",
    "calculatorapp.exe",
    "code.exe",
    "unbound",
];
fn app_key(process: &str) -> String {
    let lower = process.trim().to_ascii_lowercase();
    if APPS.contains(&lower.as_str()) {
        lower
    } else if lower.ends_with(".exe") && !lower.contains(['/', '\\', ':']) {
        format!("app-{:016x}", key(lower))
    } else {
        "unbound".into()
    }
}
fn valid_app(s: &str) -> bool {
    APPS.contains(&s)
        || s.strip_prefix("app-")
            .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

// Only code-defined tool names may reach model context, including after a disk reload.
const TOOLS: &[&str] = &[
    "click",
    "visual_click",
    "double_click",
    "right_click",
    "move_cursor",
    "type_text",
    "excel_clear_last",
    "excel_select_range",
    "excel_clear_range",
    "excel_cut_range",
    "clear_last_text",
    "excel_select_blank",
    "excel_status",
    "select_chrome_profile",
    "fill_table",
    "hotkey",
    "scroll",
    "click_element",
    "right_click_element",
    "double_click_element",
    "click_target",
    "right_click_target",
    "double_click_target",
    "list_windows",
    "open_app",
    "search_windows",
    "dismiss_windows_search",
    "blender_general",
    "apply_price_filter",
    "drag_between",
    "drag",
    "edit_picture",
    "draw_picture",
    "local_file",
    "open_folder",
    "focus_window",
    "manage_window",
    "zoom",
    "open_url",
    "new_tab",
    "close_tab",
    "close_window",
    "browser_search",
    "open_search_result",
    "batch_actions",
    "guide_circle",
    "guide_box",
    "guide_note",
    "guide_arrow",
    "clear_overlay",
    "inspect_ui",
    "inspect_page",
    "dom_inspect",
    "dom_click",
    "dom_type",
    "dom_select",
    "stop",
    "consult_brain",
    "recall_memory",
    "excel_series",
    "flipkart_search",
    "other",
];
fn tool(raw: &str) -> String {
    if TOOLS.contains(&raw) {
        raw.into()
    } else if raw.starts_with("batch(") {
        "batch_actions".into()
    } else {
        "other".into()
    }
}
fn read_only(t: &str) -> bool {
    matches!(
        t,
        "consult_brain"
            | "recall_memory"
            | "inspect_ui"
            | "inspect_page"
            | "dom_inspect"
            | "list_windows"
            | "excel_status"
    )
}
fn family(t: &str) -> &'static str {
    match t {
        "draw_picture" | "edit_picture" => "drawing",
        "fill_table" | "excel_series" | "excel_select_range" | "excel_clear_last"
        | "excel_clear_range" | "excel_cut_range" | "excel_select_blank" => "spreadsheet",
        "open_url"
        | "open_search_result"
        | "apply_price_filter"
        | "browser_search"
        | "select_chrome_profile"
        | "new_tab"
        | "close_tab"
        | "flipkart_search"
        | "dom_inspect"
        | "dom_click"
        | "dom_type"
        | "dom_select" => "browsing",
        "open_folder" | "local_file" => "files",
        "open_app"
        | "focus_window"
        | "manage_window"
        | "zoom"
        | "close_window"
        | "search_windows"
        | "dismiss_windows_search" => "window",
        "type_text" | "clear_last_text" => "text",
        _ => "controls",
    }
}

// Session-only descriptions. Never retain a model-supplied label or text.
pub fn detail(cmd: &A) -> String {
    match cmd {
        A::DrawPicture { subject, .. } => match subject.trim().to_ascii_lowercase().as_str() {
            "car" | "a car" => "car",
            "circle" | "a circle" => "circle",
            "rectangle" | "a rectangle" => "rectangle",
            "house" => "house",
            "face" | "smiley" | "sad face" => "face",
            "heart" => "heart",
            "arrow" | "up arrow" | "down arrow" | "right arrow" | "left arrow" => "arrow",
            "right arrow inside" | "left arrow inside" | "up arrow inside"
            | "down arrow inside" => "inside arrow",
            _ => "custom strokes",
        }
        .into(),
        A::EditPicture {
            ids, replacement, ..
        } => format!(
            "{} {}",
            if ids.is_empty() {
                "wheels"
            } else {
                "selected strokes"
            },
            match replacement.as_str() {
                "circle" => "circle",
                "rectangle" => "rectangle",
                "erase" => "erase",
                _ => "edit",
            }
        ),
        A::PriceFilter { min, max, .. } => format!("range {min}-{max}"),
        A::FillTable { headers, rows, .. } => format!(
            "{} rows, {} columns",
            rows.len() + usize::from(!headers.is_empty()),
            rows.iter()
                .map(Vec::len)
                .max()
                .unwrap_or(0)
                .max(headers.len())
        ),
        A::ExcelSelectRange { range, .. }
        | A::ExcelClearRange { range, .. }
        | A::ExcelCutRange { range, .. } => crate::a11y::excel::normalize_a1_range(range)
            .ok()
            .unwrap_or_default(),
        A::Scroll { delta_y, .. } => if *delta_y < 0 { "down" } else { "up" }.into(),
        A::Zoom {
            direction, steps, ..
        } => {
            let dir = match direction.trim().to_ascii_lowercase().as_str() {
                "in" => "in",
                "out" => "out",
                "reset" => "reset",
                _ => return String::new(),
            };
            let n = steps.unwrap_or(1).clamp(1, 5);
            if dir == "reset" || n == 1 {
                dir.into()
            } else {
                format!("{dir} {n}x")
            }
        }
        _ => String::new(),
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, Eq, PartialEq)]
enum Status {
    Verified,
    Observed,
    Unverified,
    Failed,
    Blocked,
    Cancelled,
    Guide,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, Eq, PartialEq)]
enum Issue {
    WrongTarget,
    Focus,
    Control,
    Ambiguous,
    Canvas,
    Protected,
    Timeout,
    Changed,
    Missing,
    Other,
}
fn issue(message: &str) -> Issue {
    let s = message.to_ascii_lowercase();
    if s.contains("wrong click confirmed") {
        return Issue::WrongTarget;
    }
    if s.contains("canvas") || s.contains("paint content") {
        return Issue::Canvas;
    }
    match memory::issue(message) {
        "focus changed" | "window changed" | "tab changed" => Issue::Focus,
        "control unavailable"
        | "covered target"
        | "editable field unavailable"
        | "address bar unavailable" => Issue::Control,
        "ambiguous target" | "multiple targets" => Issue::Ambiguous,
        "secure field blocked" | "blocked wrong click" | "visual click blocked" => Issue::Protected,
        "timeout" | "ui automation busy" => Issue::Timeout,
        "state unchanged" | "Excel last write modified" | "Excel destination occupied" => {
            Issue::Changed
        }
        "app not installed" | "search unavailable" => Issue::Missing,
        _ => Issue::Other,
    }
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug)]
enum Via {
    Correction,
    Live,
    Local,
    Brain,
    Browser,
    Workflow,
    Legacy,
}
fn via(s: &str) -> Via {
    match s {
        "Gemini Live API" => Via::Live,
        "Brain review" | "Brain" | "Reviewed plan" => Via::Brain,
        "Workflow replay" => Via::Workflow,
        _ if s.starts_with("Browser ") => Via::Browser,
        _ => Via::Local,
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    when: u64,
    app: String,
    tool: String,
    via: Via,
    status: Status,
    problem: Option<Issue>,
    duration_ms: u32,
}
impl Event {
    fn valid(&self) -> bool {
        valid_app(&self.app) && TOOLS.contains(&self.tool.as_str())
    }
    fn summary(&self) -> String {
        let mut text = format!("{} {:?}", self.tool, self.status);
        if let Some(p) = self.problem {
            text.push_str(&format!(" ({p:?})"));
        }
        text
    }
}
pub struct Step {
    at: Instant,
    window: Option<u64>,
    detail: String,
    event: Event,
}
impl Step {
    pub fn new(
        action: &str,
        source: &str,
        window: Option<&WindowIdentity>,
        detail: String,
        start: Instant,
    ) -> Self {
        Self {
            at: start,
            window: window.map(scope),
            detail,
            event: Event {
                when: now(),
                app: window
                    .map(|w| app_key(&w.process))
                    .unwrap_or_else(|| "unbound".into()),
                tool: tool(action),
                via: via(source),
                status: Status::Unverified,
                problem: None,
                duration_ms: start.elapsed().as_millis().min(u32::MAX as u128) as u32,
            },
        }
    }
    pub(crate) fn completed(&self)->bool{
        matches!(self.event.status,Status::Verified|Status::Observed)
    }
    pub fn outcome(&mut self, error: Option<&str>, verified: bool, guide: bool) {
        if let Some(reason) = error {
            let lower = reason.to_ascii_lowercase();
            self.event.status = if [
                "cancel",
                "takeover",
                "declined",
                "denied",
                "expired",
                "interrupted",
            ]
            .iter()
            .any(|s| lower.contains(s))
            {
                Status::Cancelled
            } else if lower.contains("blocked") || lower.contains("requires approval") {
                Status::Blocked
            } else {
                Status::Failed
            };
            self.event.problem = Some(issue(reason));
        } else {
            self.event.status = if read_only(&self.event.tool) {
                Status::Observed
            } else if guide {
                Status::Guide
            } else if verified {
                Status::Verified
            } else {
                Status::Unverified
            };
        }
    }
    pub fn unbind(&mut self, process: Option<&str>) {
        self.window = None;
        self.event.app = process.map(app_key).unwrap_or_else(|| "unbound".into());
    }
    fn summary(&self) -> String {
        let mut s = self.event.summary();
        if !self.detail.is_empty() {
            s.push_str(&format!(" [{}]", self.detail));
        }
        s
    }
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Lesson {
    app: String,
    tool: String,
    verified: u32,
    failed: u32,
    // Only transitions between separately verified steps in the same window.
    previous: Option<String>,
    last_issue: Option<Issue>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    paused: bool,
    history: VecDeque<Event>,
    lessons: VecDeque<Lesson>,
}
impl Store {
    fn validate(self) -> Result<Self, String> {
        if self.history.len() > HISTORY
            || self.lessons.len() > LESSONS
            || self.history.iter().any(|e| !e.valid())
            || self.lessons.iter().any(|s| {
                !valid_app(&s.app)
                    || !TOOLS.contains(&s.tool.as_str())
                    || s.previous
                        .as_ref()
                        .is_some_and(|p| !TOOLS.contains(&p.as_str()))
            })
        {
            return Err("Invalid tool memory. Saved file preserved.".into());
        }
        Ok(self)
    }
    fn record(&mut self, e: Event, previous: Option<&str>) {
        if self.paused {
            return;
        }
        if e.app != "unbound"
            && !read_only(&e.tool)
            && e.tool != "other"
            && matches!(e.status, Status::Verified | Status::Failed)
        {
            // A confirmed miss invalidates sequence suggestions involving that
            // tool. The independent blocked-points list still enforces safety.
            if e.problem == Some(Issue::WrongTarget) {
                self.lessons.retain(|s| {
                    s.app != e.app
                        || s.previous.is_none()
                        || (s.tool != e.tool && s.previous.as_deref() != Some(e.tool.as_str()))
                });
            }
            let prior = previous.filter(|p| {
                *p != e.tool && e.status == Status::Verified && family(p) == family(&e.tool)
            });
            for prev in std::iter::once(None).chain(prior.map(Some)) {
                let idx = self.lessons.iter().position(|s| {
                    s.app == e.app && s.tool == e.tool && s.previous.as_deref() == prev
                });
                let mut score =
                    idx.and_then(|i| self.lessons.remove(i))
                        .unwrap_or_else(|| Lesson {
                            app: e.app.clone(),
                            tool: e.tool.clone(),
                            previous: prev.map(str::to_owned),
                            ..Default::default()
                        });
                if e.status == Status::Verified {
                    score.verified = score.verified.saturating_add(1);
                    score.last_issue = None;
                } else {
                    score.failed = score.failed.saturating_add(1);
                    score.last_issue = e.problem;
                }
                self.lessons.push_front(score);
                self.lessons.truncate(LESSONS);
            }
        }
        self.history.push_front(e);
        self.history.truncate(HISTORY);
    }

    fn load(path: &Path) -> Result<Self, String> {
        let info = fs::metadata(path).map_err(|_| "Cannot open saved tool memory")?;
        if info.len() > 512 * 1024 {
            return Err("Saved tool memory too large. File preserved.".into());
        }
        let raw = fs::read(path).map_err(|_| "Cannot read saved tool memory")?;
        serde_json::from_slice::<Self>(&raw)
            .map_err(|_| "Unreadable tool memory. Saved file preserved.")?
            .validate()
    }
    fn save(&self, path: &Path) -> Result<(), String> {
        let parent = path.parent().ok_or("No memory folder")?;
        fs::create_dir_all(parent).map_err(|_| "Cannot create memory folder")?;
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec(self).map_err(|_| "Cannot encode tool memory")?;
        fs::write(&temp, bytes)
            .and_then(|_| fs::rename(&temp, path))
            .map_err(|_| "Cannot save tool memory. Check the Brain folder.".into())
    }
    fn seed(&mut self, entries: &[memory::Entry]) {
        for old in entries.iter().rev() {
            if !TOOLS.contains(&old.action.as_str()) || !old.app.ends_with(".exe") {
                continue;
            }
            // Legacy logs may have been edited. Import only known positive
            // outcomes as evidence, never replay text or click coordinates.
            let status = match old.outcome.as_str() {
                "verified" if read_only(&old.action) => Status::Observed,
                "verified" => Status::Verified,
                "unblocked" => continue,
                "input accepted" => Status::Unverified,
                "cancelled" | "takeover" | "approval declined or expired" => Status::Cancelled,
                _ => Status::Failed,
            };
            self.record(
                Event {
                    when: old.ms / 1000,
                    app: app_key(&old.app),
                    tool: old.action.clone(),
                    via: Via::Legacy,
                    status,
                    problem: (status == Status::Failed).then(|| issue(&old.outcome)),
                    duration_ms: 0,
                },
                None,
            );
        }
    }
}

// One coalescing disk worker. No file I/O on the capture, audio, or input loops.
struct Writer {
    pending: Arc<Mutex<Option<Store>>>,
    error: Arc<Mutex<Option<String>>>,
    wake: Option<mpsc::SyncSender<()>>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Writer {
    fn start(path: PathBuf) -> Result<Self, String> {
        let pending = Arc::new(Mutex::new(None::<Store>));
        let error = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let (slot, err) = (pending.clone(), error.clone());
        let handle = std::thread::Builder::new()
            .name("brain-history".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let snapshot = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(data) = snapshot {
                        *err.lock().unwrap_or_else(|e| e.into_inner()) = data.save(&path).err();
                    }
                }
            })
            .map_err(|_| "Could not start the memory writer")?;
        Ok(Self {
            pending,
            error,
            wake: Some(tx),
            handle: Some(handle),
        })
    }
    fn queue(&self, s: &Store) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
        if let Some(tx) = &self.wake {
            let _ = tx.try_send(());
        }
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.wake.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Default)]
pub struct Experience {
    recent: VecDeque<Step>,
    saved: Store,
    writer: Option<Writer>,
    error: Option<String>,
    learn_since: Option<Instant>,
    boundary: Option<Instant>,
    current: Option<(String, u64)>,
    confirm_clear: bool,
    show_all: bool,
    goal: Option<(u64, Instant, String)>,
    last_retry: Option<Instant>,
}

impl Experience {
    pub fn load() -> Self {
        let mut x = Self::default();
        let _ = x.load_from(memory::dir().join(FILE));
        x
    }
    fn load_from(&mut self, path: PathBuf) -> bool {
        let empty = matches!(path.try_exists(), Ok(false));
        if empty {
            self.saved.seed(&memory::book().recent);
        } else {
            match Store::load(&path) {
                Ok(saved) => self.saved = saved,
                Err(e) => {
                    self.error = Some(e);
                    return false;
                }
            }
        }
        match Writer::start(path) {
            Ok(w) => {
                self.writer = Some(w);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
                return false;
            }
        }
        if empty {
            self.save();
        }
        true
    }
    pub fn retry_load(&mut self) -> bool {
        if self.writer.is_some() && self.error.is_none() {
            return true;
        }
        self.last_retry = Some(Instant::now());
        self.load_from(memory::dir().join(FILE))
    }
    fn save(&self) {
        if let Some(writer) = &self.writer {
            writer.queue(&self.saved);
        }
    }
    pub fn clear_session(&mut self) {
        self.recent.clear();
        self.goal = None;
        self.boundary = Some(Instant::now());
    }
    pub fn observe_window(&mut self, w: Option<&WindowIdentity>) {
        if self.writer.is_none()
            && self.error.is_some()
            && self
                .last_retry
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            self.retry_load();
        }
        self.current = w.map(|w| (app_key(&w.process), scope(w)));
        self.recent.retain(|s| s.at.elapsed() < TTL);
        if self
            .goal
            .as_ref()
            .is_some_and(|(_, at, _)| at.elapsed() >= TTL)
        {
            self.goal = None;
        }
    }
    pub fn note_goal(&mut self, w: &WindowIdentity, goal: &str, at: Instant) {
        if at.elapsed() >= TTL
            || self.boundary.is_some_and(|b| at < b)
            || self.goal.as_ref().is_some_and(|(_, last, _)| *last >= at)
        {
            return;
        }
        // Only fixed domain keywords are retained in RAM. No transcript excerpts.
        let tags = goal_tags(goal);
        if !tags.is_empty() {
            self.goal = Some((scope(w), at, tags));
        }
    }
    pub fn record(&mut self, s: Step) {
        if self.boundary.is_some_and(|at| s.at < at) {
            return;
        }
        let previous = self
            .recent
            .front()
            .filter(|p| {
                self.learn_since.is_none_or(|t| p.at >= t)
                    && p.window.is_some()
                    && p.window == s.window
                    && p.event.app == s.event.app
                    && p.event.status == Status::Verified
                    && p.at.elapsed() < Duration::from_secs(90)
            })
            .map(|s| s.event.tool.as_str());
        if !self.saved.paused && self.error.is_none() && self.learn_since.is_none_or(|t| s.at >= t)
        {
            self.saved.record(s.event.clone(), previous);
            self.save();
        }
        self.recent.push_front(s);
        self.recent.truncate(RECENT);
    }
    pub(super) fn mark_wrong(&mut self, process: &str, action: &str) {
        let mut correction = Step::new(action, "", None, String::new(), Instant::now());
        correction.unbind(Some(process));
        correction.event.via = Via::Correction;
        correction.outcome(Some("wrong click confirmed"), false, false);
        self.record(correction);
    }
    pub fn blocked(&mut self, name: &str, source: &str, w: Option<&WindowIdentity>, error: &str) {
        let mut s = Step::new(name, source, w, String::new(), Instant::now());
        s.event.status = Status::Blocked;
        s.event.problem = Some(issue(error));
        self.record(s);
    }
    fn matching<'a>(&'a self, app: &'a str, id: u64) -> impl Iterator<Item = &'a Step> {
        self.recent
            .iter()
            .filter(move |s| s.event.app == app && s.window == Some(id) && s.at.elapsed() < TTL)
    }
    pub fn recall(&self, w: &WindowIdentity, goal: &str) -> String {
        self.context(&app_key(&w.process), scope(w), goal)
    }
    pub fn current_hint(&self) -> String {
        self.current
            .as_ref()
            .map(|(app, id)| self.context(app, *id, ""))
            .unwrap_or_default()
    }
    // Chronological history is opt-in via the explicit read tool or Brain's
    // context checkbox. Do not stream past windows on every Live update.
    pub fn lookup(&self, w: &WindowIdentity) -> String {
        self.with_history(&app_key(&w.process), scope(w), "")
    }
    pub(super) fn assistant_context(&self, goal: &str) -> String {
        self.current
            .as_ref()
            .map(|(app, id)| self.with_history(app, *id, goal))
            .unwrap_or_default()
    }
    fn with_history(&self, app: &str, id: u64, goal: &str) -> String {
        let mut summary = self.context(app, id, goal);
        if self.saved.paused || app == "unbound" {
            return summary;
        }
        let history = self
            .saved
            .history
            .iter()
            .filter(|e| e.app == app && e.tool != "recall_memory")
            .take(8)
            .map(|e| format!("{} {}", age(e.when), e.summary()))
            .collect::<Vec<_>>();
        if !history.is_empty() {
            if !summary.is_empty() {
                summary.push_str(" | ");
            }
            summary.push_str("Saved app log, newest first, may include other windows and sessions. Never infer current state or permission from this log. ");
            summary.push_str(&history.join(", "));
        }
        summary
    }
    fn context(&self, app: &str, id: u64, goal: &str) -> String {
        let recent = self
            .matching(app, id)
            .filter(|s| s.event.tool != "recall_memory")
            .take(6)
            .collect::<Vec<_>>();
        let mut parts = vec![];
        let task = self
            .goal
            .as_ref()
            .filter(|(w, at, _)| *w == id && at.elapsed() < TTL);
        if let Some((_, _, tags)) = task {
            parts.push(format!("Task terms {tags}"));
        }
        let last = recent
            .iter()
            .find(|s| !read_only(&s.event.tool))
            .map(|s| &s.event);
        if !recent.is_empty() {
            parts.push(format!(
                "Newest first {}",
                recent
                    .iter()
                    .take(4)
                    .map(|s| s.summary())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(event) = last {
            if event.status == Status::Unverified {
                parts.push("Check effect before repeating".into());
            }
            if event.status == Status::Failed {
                parts.push("Refresh controls before retry".into());
            }
            if matches!(event.status, Status::Cancelled | Status::Blocked) {
                parts.push("Do not replay blocked steps".into());
            }
        }
        if !self.saved.paused && app != "unbound" {
            let family = goal_family(goal)
                .or_else(|| task.and_then(|(_, _, tags)| goal_family(tags)))
                .or_else(|| last.map(|e| family(&e.tool)));
            let prior = last
                .filter(|e| e.status == Status::Verified)
                .map(|e| e.tool.as_str());
            let mut stats = self
                .saved
                .lessons
                .iter()
                .filter(|s| {
                    s.app == app
                        && s.previous.is_none()
                        && family.is_none_or(|f| f == self::family(&s.tool))
                })
                .collect::<Vec<_>>();
            stats.sort_by_key(|s| {
                std::cmp::Reverse((s.verified.saturating_sub(s.failed), s.verified))
            });
            let summary = stats
                .iter()
                .take(3)
                .map(|s| {
                    let issue = s
                        .last_issue
                        .map(|i| format!(" (last: {i:?})"))
                        .unwrap_or_default();
                    format!(
                        "{} {} verified/{} failed{}",
                        s.tool, s.verified, s.failed, issue
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            if !summary.is_empty() {
                parts.push(format!("App history {summary}"));
            }
            if let Some(pair) = self.saved.lessons.iter().find(|s| {
                s.app == app
                    && family.is_none_or(|f| f == self::family(&s.tool))
                    && prior.is_some()
                    && s.previous.as_deref() == prior
                    && s.verified >= 2
            }) {
                parts.push(format!(
                    "Previously followed by {} ({} times)",
                    pair.tool, pair.verified
                ));
            }
        }
        parts.join(" | ")
    }
}

fn goal_tags(raw: &str) -> String {
    let mut tags = vec![];
    for token in raw.split(|c: char| !c.is_alphabetic()).take(48) {
        let t = token.to_ascii_lowercase();
        if matches!(
            t.as_str(),
            "draw"
                | "edit"
                | "erase"
                | "eraser"
                | "pencil"
                | "brush"
                | "arrow"
                | "rectangle"
                | "car"
                | "tires"
                | "tyres"
                | "wheels"
                | "circle"
                | "round"
                | "circular"
                | "shape"
                | "color"
                | "crop"
                | "rotate"
                | "resize"
                | "filter"
                | "price"
                | "search"
                | "browser"
                | "tab"
                | "folder"
                | "file"
                | "open"
                | "close"
                | "select"
                | "apply"
                | "copy"
                | "cut"
                | "remove"
                | "replace"
                | "clear"
                | "table"
                | "sheet"
                | "cells"
                | "cell"
                | "format"
                | "range"
                | "sort"
                | "column"
                | "text"
                | "paste"
                | "undo"
                | "zoom"
                | "toolbar"
                | "menu"
        ) && !tags.contains(&t)
        {
            tags.push(t);
        }
        if tags.len() == 6 {
            break;
        }
    }
    tags.join(" ")
}
fn goal_family(goal: &str) -> Option<&'static str> {
    let tags = goal_tags(goal);
    let has = |v: &[&str]| tags.split_whitespace().any(|s| v.contains(&s));
    if has(&[
        "draw",
        "erase",
        "eraser",
        "car",
        "tires",
        "tyres",
        "wheels",
        "circular",
        "brush",
        "circle",
        "arrow",
        "rectangle",
    ]) {
        Some("drawing")
    } else if has(&["table", "sheet", "cells", "cell", "range", "column"]) {
        Some("spreadsheet")
    } else if has(&["price", "browser", "tab", "search"]) {
        Some("browsing")
    } else if has(&["file", "folder"]) {
        Some("files")
    } else {
        None
    }
}

fn age(when: u64) -> String {
    let secs = now().saturating_sub(when);
    match secs {
        0..=59 => format!("{secs}s ago"),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

impl Experience {
    pub(super) fn render(&mut self, ui: &mut egui::Ui) {
        let app = self
            .current
            .as_ref()
            .map(|(app, _)| app.as_str())
            .unwrap_or("unbound")
            .to_string();
        ui.horizontal_wrapped(|ui| {
            ui.heading("Current task");
            ui.separator();
            ui.strong(&app);
            if ui.button("Clear short-term memory").clicked() {
                self.clear_session();
            }
        });
        ui.small("Last 32 steps in RAM · 10 minutes · cleared on Stop or disconnect. Only this window’s recent steps are recalled.");
        if let Some((_, id)) = self.current.as_ref() {
            if let Some((_, _, goal)) = self.goal.as_ref().filter(|(w, _, _)| w == id) {
                ui.label(format!("Task terms · {goal}"));
            }
            let mut rows = self.matching(&app, *id).peekable();
            if rows.peek().is_none() {
                ui.weak("No steps in this window yet.");
            }
            for s in rows.take(5) {
                ui.label(format!("{}   {}", age(s.event.when), s.summary()));
            }
        }
        ui.add_space(6.);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.heading("Long-term memory");
            let mut enabled = !self.saved.paused;
            if ui
                .add_enabled(
                    self.error.is_none(),
                    egui::Checkbox::new(&mut enabled, "Save and recall tool history"),
                )
                .changed()
            {
                self.saved.paused = !enabled;
                self.learn_since = Some(Instant::now());
                self.save();
            }
        });
        ui.small("Stored on this PC. Live and Brain can receive relevant summaries. Verified changes teach methods. Read-only checks, unverified inputs and cancelled actions never count as successes.");
        let mut do_retry = false;
        if let Some(e) = self.error.as_ref() {
            let can_retry = self.writer.is_none();
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(egui::Color32::LIGHT_RED, e);
                if can_retry && ui.small_button("Retry load").clicked() {
                    do_retry = true;
                }
            });
        }
        if do_retry {
            self.retry_load();
        }
        if let Some(w) = &self.writer {
            if let Some(e) = w.error.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                ui.colored_label(egui::Color32::LIGHT_RED, e);
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.show_all, false, "Current app");
            ui.selectable_value(&mut self.show_all, true, "All apps");
        });
        let matching = |a: &str| self.show_all || a == app;
        let mut found = false;
        for score in self
            .saved
            .lessons
            .iter()
            .filter(|s| matching(&s.app))
            .take(10)
        {
            if let Some(prev) = &score.previous {
                if score.verified < 2 {
                    continue;
                }
                ui.label(format!(
                    "{} · {} → {} · {} verified sequences",
                    score.app, prev, score.tool, score.verified
                ));
            } else {
                let issue = score
                    .last_issue
                    .map(|i| format!(" · last issue {i:?}"))
                    .unwrap_or_default();
                ui.label(format!(
                    "{} · {} · {} verified · {} failed{}",
                    score.app, score.tool, score.verified, score.failed, issue
                ));
            }
            found = true;
        }
        if !found {
            ui.weak("No verified methods or failures yet.");
        }
        ui.add_space(6.);
        ui.separator();
        let count = self
            .saved
            .history
            .iter()
            .filter(|e| matching(&e.app))
            .count();
        ui.heading(format!("Tools used · {count}"));
        ui.small("Newest first. Up to 512 entries. Observed means read-only. Legacy entries come from earlier action logs.");
        egui::ScrollArea::vertical()
            .id_salt("tool-timeline")
            .max_height(260.)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for event in self.saved.history.iter().filter(|e| matching(&e.app)) {
                    let color = match event.status {
                        Status::Verified => egui::Color32::from_rgb(100, 220, 158),
                        Status::Failed | Status::Blocked => egui::Color32::LIGHT_RED,
                        Status::Unverified => egui::Color32::from_rgb(247, 200, 114),
                        _ => egui::Color32::from_gray(195),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.weak(age(event.when));
                        ui.label(&event.app);
                        ui.colored_label(color, event.summary());
                        ui.weak(format!("{:?}", event.via));
                        if event.duration_ms > 0 {
                            ui.weak(format!("{} ms", event.duration_ms));
                        }
                    });
                }
            });
        ui.add_space(6.);
        ui.small("Clearing this store leaves original History logs, blocked locations, credentials, workflows and remote memories unchanged.");
        if self.confirm_clear {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Confirm clear for all apps").clicked() {
                    self.saved.history.clear();
                    self.saved.lessons.clear();
                    self.clear_session();
                    self.save();
                    self.confirm_clear = false;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_clear = false;
                }
            });
        } else if ui
            .add_enabled(
                self.error.is_none(),
                egui::Button::new("Clear tool history and lessons…"),
            )
            .clicked()
        {
            self.confirm_clear = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn window() -> WindowIdentity {
        WindowIdentity {
            window_id: "w:11:22:33".into(),
            hwnd: 17,
            pid: 22,
            create_time: 51,
            process: "mspaint.exe".into(),
            title: "Private appointment".into(),
            is_foreground: true,
        }
    }
    fn step(w: &WindowIdentity, t: &str) -> Step {
        Step::new(t, "Rust router", Some(w), String::new(), Instant::now())
    }
    fn verified(x: &mut Experience, w: &WindowIdentity, t: &str) {
        let mut action = step(w, t);
        action.outcome(None, true, false);
        x.record(action);
    }

    #[test]
    fn recent_context_is_local_and_does_not_reappear_after_clear() {
        let mut x = Experience::default();
        let mut w = window();
        let at = Instant::now();
        x.note_goal(&w, "draw a car for Alice", at);
        let mut drawing = step(&w, "draw_picture");
        drawing.detail = "car".into();
        drawing.outcome(None, true, false);
        x.record(drawing);
        x.observe_window(Some(&w));
        let memo = x.current_hint();
        assert!(memo.contains("Task terms draw car") && memo.contains("Verified [car]"));
        assert!(!memo.contains("Alice"));
        w.title = "Another canvas".into();
        let other = x.recall(&w, "");
        assert!(!other.contains("car") && other.contains("1 verified"));
        w = window();
        w.window_id = "w:99:22:33".into();
        assert!(!x.recall(&w, "").contains("Newest first"));
        w = window();
        let delayed = step(&w, "edit_picture");
        x.clear_session();
        x.record(delayed);
        x.note_goal(&w, "draw car", at);
        assert!(!x.current_hint().contains("car") && x.recent.is_empty());
        assert_eq!(x.saved.history.len(), 1);
        let disk = serde_json::to_string(&x.saved).unwrap();
        for private in ["Alice", "car", "Private appointment", "w:11:22:33"] {
            assert!(!disk.contains(private));
        }
    }

    #[test]
    fn unverified_clicks_denials_and_inspections_do_not_teach_success() {
        let mut x = Experience::default();
        let w = window();
        for (t, err, ok, guide, status) in [
            ("inspect_ui", None, true, false, Status::Observed),
            ("recall_memory", None, false, false, Status::Observed),
            ("click", None, false, false, Status::Unverified),
            ("click", None, true, true, Status::Guide),
            (
                "click",
                Some("Cancelled by takeover"),
                true,
                false,
                Status::Cancelled,
            ),
            (
                "click",
                Some("Blocked by policy"),
                false,
                false,
                Status::Blocked,
            ),
        ] {
            let mut action = step(&w, t);
            action.outcome(err, ok, guide);
            assert_eq!(action.event.status, status);
            x.record(action);
        }
        assert!(x.saved.lessons.is_empty());
        let mut action = step(&w, "click_target");
        action.outcome(
            Some("No matching accessible control in Alice's app"),
            true,
            false,
        );
        x.record(action);
        assert_eq!(x.saved.lessons.len(), 1);
        let s = x.recall(&w, "");
        assert!(
            s.contains("0 verified/1 failed")
                && s.contains("Control")
                && s.contains("Refresh controls")
        );
        assert!(!s.contains("Alice"));
    }

    #[test]
    fn only_repeated_verified_same_window_sequences_inform_followups() {
        let w = window();
        let mut other = w.clone();
        other.title = "Changed".into();
        let mut x = Experience::default();
        verified(&mut x, &other, "draw_picture");
        verified(&mut x, &w, "edit_picture");
        verified(&mut x, &w, "draw_picture");
        verified(&mut x, &w, "edit_picture");
        verified(&mut x, &w, "draw_picture");
        assert!(!x
            .recall(&w, "")
            .contains("Previously followed by edit_picture"));
        verified(&mut x, &w, "edit_picture");
        verified(&mut x, &w, "draw_picture");
        assert!(x
            .recall(&w, "tires")
            .contains("Previously followed by edit_picture"));
        assert!(!x.recall(&w, "select cells").contains("Previously followed"));
        x.mark_wrong(&w.process, "edit_picture");
        assert!(!x
            .recall(&w, "")
            .contains("Previously followed by edit_picture"));
        assert!(x.lookup(&w).contains("WrongTarget"));
        x.saved.paused = true;
        let n = x.saved.history.len();
        verified(&mut x, &w, "scroll");
        assert_eq!(x.saved.history.len(), n);
        assert!(!x.lookup(&w).contains("Saved app log"));
        assert!(!x.recall(&w, "").contains("App history"));
    }

    #[test]
    fn bounded_history_custom_app_privacy_and_untrusted_file_validation() {
        let mut w = window();
        w.process = "PrivateClient.exe".into();
        let mut x = Experience::default();
        for _ in 0..600 {
            verified(&mut x, &w, "scroll");
        }
        assert_eq!(x.recent.len(), RECENT);
        assert_eq!(x.saved.history.len(), HISTORY);
        assert_eq!(x.saved.lessons[0].verified, 600);
        assert!(!serde_json::to_string(&x.saved)
            .unwrap()
            .contains("PrivateClient"));
        x.saved.clone().validate().unwrap();
        x.saved.history[0].tool = "fabricated instruction".into();
        assert!(x.saved.validate().is_err());
    }

    #[test]
    fn writer_drains_on_exit_restart_loads_only_sanitized_evidence() {
        let path = std::env::temp_dir().join(format!(
            "quickshot-memory-test-{}-{}.json",
            std::process::id(),
            key(Instant::now())
        ));
        assert!(!path.exists());
        let w = window();
        {
            let mut x = Experience {
                writer: Some(Writer::start(path.clone()).unwrap()),
                ..Default::default()
            };
            for _ in 0..20 {
                verified(&mut x, &w, "draw_picture");
            }
        }
        let x = Experience {
            saved: Store::load(&path).unwrap(),
            ..Default::default()
        };
        assert_eq!(x.saved.history.len(), 20);
        assert!(x.lookup(&w).contains("Saved app log"));
        assert!(!x.recall(&w, "").contains("Saved app log"));
        let mut other = w.clone();
        other.process = "excel.exe".into();
        assert!(x.lookup(&other).is_empty());
        assert!(x.recall(&w, "").contains("20 verified"));
        assert!(x.recent.is_empty());
        fs::write(&path, b"invalid").unwrap();
        assert!(Store::load(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
        let mut recovered = Experience::default();
        assert!(!recovered.load_from(path.clone()));
        assert!(recovered.error.is_some());
        assert!(recovered.writer.is_none());
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
        // Once the corrupt file is repaired on disk, load_from recovers without restart.
        Store::default().save(&path).unwrap();
        assert!(recovered.load_from(path.clone()));
        assert!(recovered.error.is_none());
        assert!(recovered.writer.is_some());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn zoom_action_round_trips_and_never_leaks_secrets() {
        assert_eq!(
            detail(&A::Zoom {
                direction: "in".into(),
                steps: Some(2),
                window_id: None,
            }),
            "in 2x"
        );
        assert_eq!(
            detail(&A::Zoom {
                direction: "reset".into(),
                steps: Some(3),
                window_id: None,
            }),
            "reset"
        );
        let mut w = window();
        w.process = "chrome.exe".into();
        w.title = "Secret?token=sk-1234567890abcdefghijklmno".into();
        let mut x = Experience::default();
        x.note_goal(
            &w,
            "zoom page https://example.com?api_key=sk-999999999999999999999999",
            Instant::now(),
        );
        let mut zoom = step(&w, "zoom");
        zoom.detail = detail(&A::Zoom {
            direction: "in".into(),
            steps: Some(1),
            window_id: None,
        });
        zoom.outcome(None, true, false);
        x.record(zoom);
        let memo = x.recall(&w, "zoom");
        assert!(memo.contains("zoom"));
        assert!(memo.contains("1 verified"));
        let disk = serde_json::to_string(&x.saved).unwrap();
        for secret in ["sk-1234567890", "sk-9999999999", "api_key", "example.com"] {
            assert!(!memo.contains(secret));
            assert!(!disk.contains(secret));
        }
    }
}
