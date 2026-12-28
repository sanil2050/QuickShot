//! Local learning and optional, user-reviewed remote advice. No provider can dispatch input.
pub(crate) mod agentnet;
pub(crate) mod edits;
pub(crate) mod discovery;
pub(crate) mod excel;
pub(crate) mod memory;
pub(crate) mod experience;
pub(crate) use memory::{redact_desktop_context, redact_text, resolved_launch};
pub(crate) mod methods;
pub(crate) mod routes;
pub(crate) mod provider;
pub(crate) mod vault;
fn wipe(s: &mut String) {
    unsafe {
        for byte in s.as_bytes_mut() {
            std::ptr::write_volatile(byte, 0)
        }
    }
    s.clear();
}
pub(crate) mod workflow;
use crate::protocol::ActionCommand as A;
use egui::{Color32, Frame, RichText, Stroke, TextEdit, Ui};
pub use memory::{begin, finish, prepare_click, sent, validate_click};
use memory::{book, dir};
use provider::Settings;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::Path,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct BrainPrefs {
    discovery: Option<bool>,
    context: bool,
    review: bool,
}

fn load_prefs_from(path: &Path) -> BrainPrefs {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_prefs_to(path: &Path, prefs: &BrainPrefs) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(prefs) {
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn effective_review(saved_review: bool, provider_configured: bool) -> bool {
    saved_review && provider_configured
}

const BLUE: Color32 = Color32::from_rgb(133, 174, 255);
fn card() -> Frame {
    Frame::none()
        .fill(Color32::from_rgb(28, 34, 43))
        .rounding(12.)
        .stroke(Stroke::new(1_f32, Color32::from_rgb(58, 71, 88)))
        .inner_margin(16.)
}
fn field(ui: &mut Ui, name: &str, v: &mut String, hint: &str, secret: bool) -> bool {
    ui.label(RichText::new(name).small().color(BLUE));
    let resp = ui.add(
        TextEdit::singleline(v)
            .hint_text(hint)
            .password(secret)
            .desired_width(f32::INFINITY),
    );
    ui.ctx()
        .accesskit_node_builder(resp.id, |node| node.set_name(name));
    resp.changed()
}
fn valid_app_target(raw: &str) -> Option<String> {
    let app = raw.trim();
    if app.is_empty()
        || app.len() > 64
        || app.contains("..")
        || app.starts_with('.')
        || app.ends_with('.')
        || app.starts_with('-')
        || app.ends_with('-')
        || !app
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " .-+".contains(c))
    {
        return None;
    }
    if crate::app_catalog::blocked_name(app) {
        return None;
    }
    let lower = app.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    if matches!(
        stem,
        "cmd"
            | "powershell"
            | "pwsh"
            | "bash"
            | "sh"
            | "wsl"
            | "python"
            | "pythonw"
            | "py"
            | "mintty"
            | "git-bash"
            | "git bash"
            | "windowsterminal"
            | "wscript"
            | "cscript"
            | "mshta"
            | "regedit"
            | "reg"
            | "rundll32"
            | "msiexec"
            | "schtasks"
            | "certutil"
            | "bitsadmin"
            | "curl"
            | "wget"
            | "conhost"
            | "wt"
            | "terminal"
    ) {
        return None;
    }
    Some(app.to_string())
}

fn manage_window_cmd(op: &str, title: Option<String>) -> A {
    A::ManageWindow {
        op: op.into(),
        dx: None,
        dy: None,
        x: None,
        y: None,
        width: None,
        height: None,
        window_id: None,
        title,
    }
}

fn safe_suggestion(s: &str) -> Option<A> {
    let last_line = s.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    let cmd = last_line.strip_prefix("SUGGEST ")?.trim();
    if cmd.is_empty() || cmd.len() > 200 || cmd.chars().any(char::is_control) {
        return None;
    }
    let lower = cmd.to_ascii_lowercase();
    if cmd.contains([
        ';', '&', '|', '`', '$', '>', '<', '(', ')', '{', '}', '\\', '/', '"', '\'', '~', '*',
        '?', '!', '=', ':',
    ]) || lower.contains("http")
        || lower.contains("www.")
        || lower.contains("file:")
    {
        return None;
    }
    match lower.as_str() {
        "open it" => return Some(A::OpenSearchResult {
            query: String::new(),
            rank: None,
        }),
        "open first link" | "open first result" => return Some(A::OpenSearchResult {
            query: String::new(),
            rank: Some(1),
        }),
        "list windows" => return Some(A::ListWindows),
        "inspect ui" => return Some(A::InspectUi),
        "new tab" => return Some(A::NewTab),
        "close tab" => return Some(A::CloseTab),
        "dismiss windows search" => return Some(A::DismissWindowsSearch),
        "fit window" | "fit to screen" => return Some(manage_window_cmd("fit", None)),
        "center window" => return Some(manage_window_cmd("center", None)),
        "snap left" | "snap window left" => return Some(manage_window_cmd("snap_left", None)),
        "snap right" | "snap window right" => return Some(manage_window_cmd("snap_right", None)),
        "maximize window" => return Some(manage_window_cmd("maximize", None)),
        "minimize window" => return Some(manage_window_cmd("minimize", None)),
        "restore window" => return Some(manage_window_cmd("restore", None)),
        _ => {}
    }
    for (prefix, op) in [
        ("fit ", "fit"),
        ("center ", "center"),
        ("maximize ", "maximize"),
        ("minimize ", "minimize"),
        ("restore ", "restore"),
    ] {
        if lower.starts_with(prefix) {
            let rest = &cmd[prefix.len()..];
            return Some(manage_window_cmd(op, Some(valid_app_target(rest)?)));
        }
    }
    if let Some(rest) = cmd.strip_prefix("open ").or_else(|| cmd.strip_prefix("Open ")) {
        return Some(A::OpenApp {
            app: valid_app_target(rest)?,
        });
    }
    if let Some(rest) = cmd.strip_prefix("focus ").or_else(|| cmd.strip_prefix("Focus ")) {
        return Some(A::FocusWindow {
            title: Some(valid_app_target(rest)?),
            window_id: None,
        });
    }
    if let Some(rest) = cmd.strip_prefix("close ").or_else(|| cmd.strip_prefix("Close ")) {
        return Some(A::CloseWindow {
            title: Some(valid_app_target(rest)?),
            window_id: None,
        });
    }
    if let Some(rest) = cmd.strip_prefix("search ").or_else(|| cmd.strip_prefix("Search ")) {
        let q = rest.trim();
        if q.is_empty()
            || q.len() > 160
            || !q.chars().all(|c| c.is_alphanumeric() || " -".contains(c))
        {
            return None;
        }
        return Some(A::BrowserSearch { query: q.into() });
    }
    None
}

fn visible_window_processes() -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for win in crate::native::list_windows().unwrap_or_default() {
        let proc_name = memory::clean(&win.process);
        if !proc_name.is_empty() && seen.insert(proc_name.clone()) {
            out.push(proc_name);
            if out.len() >= 20 {
                break;
            }
        }
    }
    out
}

fn format_failure_context(
    failure: Option<&memory::FailureContext>,
    visible_processes: &[String],
    active_goal: Option<&str>,
    recent: &str,
) -> String {
    let goal = active_goal
        .map(|g| memory::redact_text(g, 200))
        .filter(|g| !g.is_empty());
    let payload = serde_json::json!({
        "failed_action": failure.map(|f| f.action.as_str()).unwrap_or("unknown"),
        "target_app": failure.map(|f| f.app.as_str()).unwrap_or("unknown"),
        "foreground_process": failure
            .map(|f| f.foreground_process.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("unbound"),
        "outcome": failure.map(|f| f.outcome.as_str()).unwrap_or("action failed"),
        "error": failure
            .map(|f| memory::redact_text(&f.error_redacted, 240))
            .unwrap_or_default(),
        "visible_processes": visible_processes,
        "active_goal": goal,
        "recent_outcomes": recent,
    });
    payload.to_string()
}

fn format_advisory(response: &str) -> Option<String> {
    let mut lines: Vec<&str> = response
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > 1 && lines.last().is_some_and(|l| l.starts_with("SUGGEST ")) {
        lines.pop();
    }
    let body = lines
        .into_iter()
        .map(|l| l.strip_prefix("SUGGEST ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join(" ");
    let safe = memory::redact_text(&body, 560);
    let trimmed = safe.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
pub struct Brain {
    pub(crate) experience:experience::Experience,
    pub(crate) flows: workflow::Studio,
    guides: agentnet::Library,
    cfg: Settings,
    gemini_fallback_key: String,
    discovery_enabled: bool,
    discovery_job: Option<discovery::Job>,
    raw: String,
    account: String,
    question: String,
    response: String,
    status: String,
    pending: Option<(u64, Receiver<Result<String, String>>)>,
    pending_is_review: bool,
    art: Option<String>,
    pending_is_plan: bool,
    pending_plan: Option<crate::inference::PlanProposal>,
    queued_review: Option<String>,
    active_goal: Option<String>,
    advisory: Option<String>,
    next_req_id: u64,
    suggest: Option<A>,
    started: Instant,
    sync: bool,
    sync_note: String,
    sync_job: Option<Receiver<Result<String, String>>>,
    allow_suggestion: bool,
    context: bool,
    review: bool,
    sub: usize,
    note: String,
    review_count: usize,
}
impl Brain {
    pub fn new() -> Self {
        drop(book());
        let (cfg, status) = match vault::load() {
            Ok(c) => (c, "Local history active".into()),
            Err(e) => (Settings::default(), e),
        };
        let prefs = load_prefs_from(&dir().join("prefs.json"));
        let review = effective_review(prefs.review, cfg.is_configured());
        Self {
            experience:experience::Experience::load(),
            flows: Default::default(),
            guides: Default::default(),
            sync: false,
            sync_note: String::new(),
            sync_job: None,
            cfg,
            gemini_fallback_key: String::new(),
            discovery_enabled: prefs.discovery.unwrap_or(true),
            discovery_job: None,
            status,
            raw: String::new(),
            account: String::new(),
            question: String::new(),
            response: String::new(),
            pending: None,
            pending_is_review: false,
            art:None,
            pending_is_plan: false,
            pending_plan: None,
            queued_review: None,
            active_goal: None,
            advisory: None,
            next_req_id: 1,
            suggest: None,
            started: Instant::now(),
            allow_suggestion: false,
            context: prefs.context,
            review,
            sub: 0,
            note: String::new(),
            review_count: 12,
        }
    }
    fn save_prefs(&self) {
        save_prefs_to(
            &dir().join("prefs.json"),
            &BrainPrefs {
                discovery: Some(self.discovery_enabled),
                context: self.context,
                review: self.review,
            },
        );
    }
    pub fn set_goal(&mut self, goal: Option<String>) {
        self.active_goal = goal.and_then(|g| {
            let safe = memory::redact_text(&g, 200);
            (!safe.is_empty()).then_some(safe)
        });
    }
    pub fn take_advisory(&mut self) -> Option<String> {
        self.advisory.take()
    }
    #[allow(dead_code)]
    pub fn is_configured(&self) -> bool {
        self.cfg.is_configured()
    }
    pub fn set_gemini_fallback(&mut self, api_key: &str) {
        wipe(&mut self.gemini_fallback_key);
        let trimmed = api_key.trim();
        if !trimmed.is_empty() {
            self.gemini_fallback_key = trimmed.to_string();
        }
    }
    pub fn is_planner_ready(&self) -> bool {
        self.cfg.is_configured() || !self.gemini_fallback_key.trim().is_empty()
    }
    fn effective_planner_cfg(&self) -> Option<Settings> {
        if self.cfg.is_configured() {
            return Some(self.cfg.clone());
        }
        let key = self.gemini_fallback_key.trim();
        if key.is_empty() {
            return None;
        }
        let mut s = Settings::default();
        s.endpoint =
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
                .into();
        s.model = "gemini-2.5-flash".into();
        s.auth = "x-goog-api-key".into();
        s.key = key.into();
        Some(s)
    }
    #[allow(dead_code)]
    pub fn pending_plan(&self) -> Option<&crate::inference::PlanProposal> {
        self.pending_plan.as_ref()
    }
    pub fn take_plan(&mut self) -> Option<crate::inference::PlanProposal> {
        self.pending_plan.take()
    }
    /// Request a decoupled multi-step plan from the configured Brain model.
    /// Plans are strictly proposals stored in `pending_plan` and NEVER auto-execute.
    pub fn request_art(&mut self,kind:&str,goal:&str,ctx:&egui::Context)->Result<(),String>{
        let Some(cfg) = self.effective_planner_cfg() else {
            return Err("Check Brain connection or finish the current request.".into());
        };
        if self.pending.is_some(){return Err("Check Brain connection or finish the current request.".into())}
        self.art=Some(kind.into());
        self.pending_plan=None;
        self.spawn_request_with_cfg(cfg,"plan",crate::creative::prompt(kind,goal),String::new(),None,ctx);
        Ok(())
    }
    #[allow(dead_code)]
    pub fn request_plan(
        &mut self,
        goal: String,
        task_state: Option<String>,
        context: String,
        snapshot: Option<String>,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        self.request_plan_with_image(goal, task_state, context, snapshot, None, ctx)
    }
    pub fn request_plan_with_image(
        &mut self,
        goal: String,
        task_state: Option<String>,
        context: String,
        snapshot: Option<String>,
        screenshot_b64: Option<String>,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        let Some(cfg) = self.effective_planner_cfg() else {
            return Err("Configure a Brain model or Gemini API key before requesting a plan".into());
        };
        let goal = memory::redact_text(&goal, 400);
        let goal_trimmed = goal.trim();
        if goal_trimmed.is_empty() {
            return Err("Enter a goal for the planner".into());
        }
        if self.pending.is_some() {
            return Err("Brain is already processing a request".into());
        }
        let prompt = crate::inference::build_planner_prompt(
            goal_trimmed,
            task_state.as_deref(),
            &context,
            snapshot.as_deref(),
        );
        self.sub = 0;
        self.pending_plan = None;
        self.art = None;
        self.spawn_request_with_cfg(cfg, "plan", prompt, String::new(), screenshot_b64, ctx);
        Ok(())
    }
    fn build_review_context(&self) -> String {
        let failure = memory::last_failure();
        let processes = visible_window_processes();
        let recent = self.experience.current_hint();
        format_failure_context(
            failure.as_ref(),
            &processes,
            self.active_goal.as_deref(),
            &recent,
        )
    }
    fn spawn_request(&mut self, which: &str, text: String, context: String, ctx: &egui::Context) {
        let cfg = self.cfg.clone();
        self.spawn_request_with_cfg(cfg, which, text, context, None, ctx);
    }
    fn spawn_request_with_cfg(
        &mut self,
        cfg: Settings,
        which: &str,
        text: String,
        context: String,
        screenshot_b64: Option<String>,
        ctx: &egui::Context,
    ) {
        self.allow_suggestion = which == "ask" || which == "review";
        self.pending_is_review = which == "review";
        self.pending_is_plan = which == "plan";
        self.suggest = None;
        self.status = "Waiting for provider…".into();
        self.response.clear();
        self.started = Instant::now();
        let req_id = self.next_req_id;
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        let (tx, rx) = mpsc::channel();
        self.pending = Some((req_id, rx));
        let which = which.to_owned();
        let wake = ctx.clone();
        thread::spawn(move || {
            let r = match which.as_str() {
                "plan" => cfg.complete_with_image(text, screenshot_b64, false),
                "save" => cfg.remember(&text),
                "find" => cfg.search(&text).map(|s| {
                    if s.is_empty() {
                        "No matching memories".into()
                    } else {
                        s
                    }
                }),
                _ => cfg.ask(&text, &context),
            };
            let _ = tx.send(r);
            wake.request_repaint();
        });
    }
    fn start_review(&mut self, context: String, ctx: &egui::Context) {
        let prompt = "Explain the latest failed action using the structured context. Suggest one safe recovery step without guessing coordinates, URLs, paths or shell commands.".to_string();
        self.spawn_request("review", prompt, context, ctx);
    }
    fn start(&mut self, what: &str, ctx: &egui::Context) {
        if self.pending.is_some() {
            return;
        }
        if what == "review" {
            let context = self.build_review_context();
            self.start_review(context, ctx);
            return;
        }
        let text = if what == "save" {
            self.note.trim()
        } else {
            self.question.trim()
        }
        .to_string();
        if text.is_empty() {
            self.status = "Enter a question or note".into();
            return;
        }
        let mut context = if self.context {
            self.experience.assistant_context(&text)
        } else {
            String::new()
        };
        if what == "ask" {
            if let Some(hint) = agentnet::hint(&text, None) {
                context.push_str(&hint);
            }
        }
        self.spawn_request(what, text, context, ctx);
    }
    pub fn sync_outcome(&mut self, ctx: &egui::Context) {
        if !self.sync {
            return;
        }
        let text = {
            let b = book();
            let Some(r) = b.recent.first() else { return };
            format!(
                "QuickShot desktop observation. App {}. Action {}. Outcome {}.",
                r.app, r.action, r.outcome
            )
        };
        if self.sync_job.is_some() {
            self.sync_note = "Mem0 busy. Latest observation kept locally.".into();
            return;
        }
        let cfg = self.cfg.clone();
        let (tx, rx) = mpsc::channel();
        self.sync_job = Some(rx);
        self.sync_note = "Sending outcome to Mem0…".into();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(cfg.remember(&text));
            ctx.request_repaint();
        });
    }
    pub fn planning(&self)->bool{self.pending_is_plan}
    pub fn discard_plan(&mut self){
        self.art=None;
        if self.pending_is_plan {self.pending.take(); self.pending_is_plan=false;}
        self.pending_plan=None;
    }
    pub fn cancel_pending(&mut self) {
        self.art=None;
        if let Some(job)=&self.discovery_job { job.request.guard.cancel(); }
        let had_pending = self.pending.take().is_some();
        let had_queued = self.queued_review.take().is_some();
        let had_plan = self.pending_plan.take().is_some();
        let had_work = had_pending || had_queued || had_plan;
        self.advisory = None;
        self.pending_is_review = false;
        self.pending_is_plan = false;
        if had_work {
            self.suggest = None;
            self.allow_suggestion = false;
            self.status = "Request cancelled".into();
        }
    }
    pub fn review_failure(&mut self, ctx: &egui::Context) {
        if !self.review || !self.cfg.is_configured() {
            return;
        }
        let review_ctx = self.build_review_context();
        if self.pending.is_some() {
            // Single-slot replace-older queue so overlapping failures are never silently dropped.
            self.queued_review = Some(review_ctx);
        } else {
            self.start_review(review_ctx, ctx);
        }
    }
    pub fn guide(&mut self,q:&str){
        self.sub=4;
        self.guides.search(q);
    }
    pub fn workflow_review(&mut self,name:&str){
        self.sub=3;
        self.flows.review(name);
    }
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.flows.poll();
        if let Some(rx) = &self.sync_job {
            match rx.try_recv() {
                Ok(result) => {
                    self.sync_note = result.unwrap_or_else(|e| e);
                    self.sync_job = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.sync_note = "Memory sync stopped".into();
                    self.sync_job = None;
                }
                _ => {}
            }
        }
        let Some((req_id, rx)) = &self.pending else {
            if self.review && self.cfg.is_configured() {
                if let Some(next_ctx) = self.queued_review.take() {
                    self.start_review(next_ctx, ctx);
                }
            } else {
                self.queued_review = None;
            }
            return;
        };
        let req_id = *req_id;
        let response = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("Brain worker stopped".into()),
        };
        if self.pending.as_ref().is_some_and(|(id, _)| *id != req_id) {
            return;
        }
        self.pending = None;
        let was_review = self.pending_is_review;
        let was_plan = self.pending_is_plan;
        self.pending_is_review = false;
        self.pending_is_plan = false;
        match response {
            Ok(s) => {
                let elapsed = self.started.elapsed().as_millis();
                if was_plan {
                    let parsed=match self.art.take(){Some(kind)=>crate::creative::parse(&kind,&s),None=>crate::inference::parse_plan_proposal(&s)};
                    match parsed {
                        Ok(proposal) => {
                            self.status = format!(
                                "Plan ready ({} step{}) in {} ms — review before running",
                                proposal.steps.len(),
                                if proposal.steps.len() == 1 { "" } else { "s" },
                                elapsed
                            );
                            self.response = proposal.rationale.clone();
                            self.pending_plan = Some(proposal);
                        }
                        Err(err) => {
                            self.status = format!("Plan rejected: {err}");
                            self.pending_plan = None;
                            self.response = "The provider returned an unusable proposal.".into();
                        }
                    }
                } else {
                    self.status = format!("Response received in {} ms", elapsed);
                    if self.allow_suggestion {
                        self.suggest = safe_suggestion(&s)
                    }
                    if was_review {
                        self.advisory = format_advisory(&s);
                    }
                    self.response = s;
                }
            }
            Err(e) => self.status = e,
        }
        if self.review && self.cfg.is_configured() {
            if let Some(next_ctx) = self.queued_review.take() {
                self.start_review(next_ctx, ctx);
            }
        } else {
            self.queued_review = None;
        }
    }
    pub fn ask_text(&mut self, q: &str, ctx: &egui::Context) {
        self.sub = 0;
        self.question = q.into();
        self.start("ask", ctx);
    }
    fn settings(&mut self, ui: &mut Ui) {
        ui.heading("Model connection");
        if let Some(other) = &self.cfg.alternate {
            let name = if provider::cloudflare_chat(&other.endpoint) {
                "Cloudflare"
            } else if other.endpoint == provider::GROQ_CHAT {
                "Groq"
            } else {
                "alternate provider"
            };
            if ui.add_enabled(self.pending.is_none(), egui::Button::new(format!("Switch to {name} · {}", other.model))).clicked() {
                self.cfg.switch_provider();
                self.response.clear();
                self.suggest = None;
                self.review = false;
                self.save_prefs();
                self.status = "Provider switched. Save encrypted settings to keep the change after restart.".into();
            }
        }
        ui.label("Import a JSON POST request. QuickShot uses the endpoint, model, authentication type and reasoning effort. Example prompts and header values are discarded.");
        ui.horizontal(|ui| {
            if ui.button("Cloudflare example").clicked() {
                self.raw = provider::SAMPLE.into()
            }
            if ui.button("Import cURL").clicked() {
                self.cancel_pending();
                self.status = match self.cfg.import(&self.raw, &self.account) {
                    Ok(()) => {
                        wipe(&mut self.raw);
                        self.review = false;
                        self.save_prefs();
                        "Imported. Check the destination before entering your key.".into()
                    }
                    Err(e) => e,
                };
            }
        });
        field(
            ui,
            "Cloudflare account ID, if using the example",
            &mut self.account,
            "Account ID",
            false,
        );
        let curl_resp = ui.add(
            TextEdit::multiline(&mut self.raw)
                .password(true)
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .hint_text(
                    "Paste cURL here. The text is masked. Use placeholders and enter keys below.",
                ),
        );
        ui.ctx()
            .accesskit_node_builder(curl_resp.id, |node| node.set_name("cURL request input"));
        if field(
            ui,
            "Model endpoint",
            &mut self.cfg.endpoint,
            "https://…/v1/chat/completions",
            false,
        ) {
            self.cancel_pending();
            wipe(&mut self.cfg.key);
            self.review = false;
            self.save_prefs();
            self.suggest = None;
        }
        if provider::cloudflare_chat(&self.cfg.endpoint) {
            let selected = provider::CF_PRESETS.iter()
                .find(|(_, id)| *id == self.cfg.model)
                .map_or("Custom model", |(name, _)| *name);
            ui.horizontal_wrapped(|ui| {
                ui.label("Workers AI");
                egui::ComboBox::from_id_salt("brain_cloudflare_model")
                    .selected_text(selected)
                    .width(225.)
                    .show_ui(ui, |ui| {
                        for &(name, id) in provider::CF_PRESETS {
                            if ui.selectable_label(self.cfg.model == id, name).clicked() && self.cfg.model != id {
                                self.cancel_pending();
                                self.cfg.model = id.into();
                                self.response.clear();
                                self.suggest = None;
                                self.review = false;
                                self.save_prefs();
                                self.status = "Model selected. Save encrypted settings to keep it after restart.".into();
                            }
                        }
                    });
            });
            ui.small("Free-tier models share a daily allowance. DeepSeek requires paid access.");
        }
        if field(
            ui,
            "Model ID",
            &mut self.cfg.model,
            "Model supplied by your provider",
            false,
        ) && self.cfg.endpoint.contains(":generateContent")
        {
            self.status = "For Gemini also update the model in the endpoint URL.".into();
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Authentication");
            let prev_auth = self.cfg.auth.clone();
            egui::ComboBox::from_id_salt("brain_auth")
                .selected_text(&self.cfg.auth)
                .show_ui(ui, |ui| {
                    for s in ["Bearer", "Token", "x-api-key", "api-key", "x-goog-api-key"] {
                        ui.selectable_value(&mut self.cfg.auth, s.to_string(), s);
                    }
                });
            if self.cfg.auth != prev_auth {
                self.cancel_pending();
                wipe(&mut self.cfg.key);
                self.review = false;
                self.save_prefs();
                self.suggest = None;
            }
        });
        field(
            ui,
            "Model API key",
            &mut self.cfg.key,
            "Optional for a local server",
            true,
        );
        field(
            ui,
            "Reasoning effort, optional",
            &mut self.cfg.effort,
            "Leave blank for provider default",
            false,
        );
        ui.small("Chat Completions, Responses, Anthropic Messages, Gemini generateContent and Ollama. Use HTTPS or local loopback HTTP.");
        ui.separator();
        ui.heading("Mem0");
        ui.label("Use the Mem0 repository’s REST server or Mem0 Cloud. Send notes manually or opt into background summaries for this session.");
        ui.horizontal(|ui| {
            for (name, url) in [
                ("Self-hosted", "http://127.0.0.1:8888"),
                ("Cloud", "https://api.mem0.ai"),
            ] {
                if ui.button(name).clicked() && self.cfg.mem_url != url {
                    self.cfg.mem_url = url.into();
                    self.cancel_pending();
                    wipe(&mut self.cfg.mem_key);
                    self.sync = false;
                    self.cfg.recall = false;
                }
            }
        });
        if field(
            ui,
            "Mem0 base URL",
            &mut self.cfg.mem_url,
            "http://127.0.0.1:8888",
            false,
        ) {
            self.cancel_pending();
            wipe(&mut self.cfg.mem_key);
            self.sync = false;
            self.cfg.recall = false;
        }
        field(
            ui,
            "Mem0 key",
            &mut self.cfg.mem_key,
            "Separate from the model key",
            true,
        );
        field(
            ui,
            "Private memory namespace",
            &mut self.cfg.user,
            "Unique Mem0 user ID",
            false,
        );
        ui.checkbox(
            &mut self.sync,
            "Send the last step of each action to Mem0 this session (app, type, outcome only)",
        );
        if !self.sync_note.is_empty() {
            ui.label(&self.sync_note);
        }
        ui.checkbox(
            &mut self.cfg.recall,
            "Send questions to Mem0 and include matching memories in model requests",
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("Save encrypted settings").clicked() {
                self.status = vault::save(&self.cfg)
                    .map(|_| "Saved with Windows account encryption".into())
                    .unwrap_or_else(|e| e);
            }
            if ui.button("Forget saved keys").clicked() {
                self.cancel_pending();
                wipe(&mut self.cfg.key);
                self.cancel_pending();
                wipe(&mut self.cfg.mem_key);
                if let Some(other) = &mut self.cfg.alternate {
                    wipe(&mut other.key);
                }
                self.sync = false;
                self.review = false;
                self.save_prefs();
                self.cfg.recall = false;
                self.status = vault::save(&self.cfg)
                    .map(|_| "Saved keys removed".into())
                    .unwrap_or_else(|e| e);
            }
        });
    }
    fn history(&mut self, ui: &mut Ui) {
        ui.heading("Control discovery");
        ui.label("QuickShot learns when a deeper accessibility scan finds a unique control. It never replays a click from a shared method.");
        if ui.button("Export shareable methods").clicked() {
            self.status = methods::export().unwrap_or_else(|_|"Could not export methods".into());
        }
        ui.label(methods::summary());
        ui.heading("Action history");
        ui.label("Only mark a click if it hit the wrong target. Matching clicks are blocked for that app, button, action, DPI and window size. Resizing requires fresh inspection.");
        let mut b = book();
        if !b.error.is_empty() {
            ui.colored_label(Color32::LIGHT_RED, &b.error);
        }
        let mut toggle = None;
        let mut share = None;
        ui.collapsing(format!("Blocked locations ({})", b.blocked.len()), |ui| {
            for c in &b.blocked {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} · {} · {:?} · {:?}",
                        c.app, c.action, c.bounds, c.relative
                    ));
                    if ui.button("Unblock").clicked() {
                        toggle = Some(c.clone())
                    }
                });
            }
        });
        if b.recent.is_empty() {
            ui.label("No actions recorded yet.");
        }
        for r in b.recent.iter().take(self.review_count) {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong(&r.app);
                ui.label(&r.action);
                ui.colored_label(BLUE, &r.outcome);
                if ui.small_button("Draft Mem0 note").clicked() {
                    share = Some(format!(
                        "QuickShot in {} · {} · {}",
                        r.app, r.action, r.outcome
                    ))
                }
            });
            for c in &r.clicks {
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(format!(
                        "{} · {} · {} · {}×{} · {} DPI · screen {:?} · local {:?}",
                        c.app,
                        c.button,
                        c.mode,
                        c.bounds[2],
                        c.bounds[3],
                        c.dpi,
                        c.pixel,
                        c.relative
                    ));
                    let blocked = b.blocked.iter().any(|w| w.matches(c));
                    if ui
                        .small_button(if blocked { "Unblock" } else { "Mark wrong" })
                        .clicked()
                    {
                        toggle = Some(c.clone())
                    }
                });
            }
        }
        if let Some(c) = toggle {
            let was_blocked = b.blocked.iter().any(|v|v.matches(&c));
            b.toggle(&c);
            let newly_blocked = !was_blocked && b.blocked.iter().any(|v|v.matches(&c));
            drop(b);
            if newly_blocked {self.experience.mark_wrong(&c.app,&c.action);}
            return;
        }
        if let Some(s) = share {
            self.note = s;
            self.sub = 0;
            self.status = "Review the note before sending it to Mem0".into()
        }
        if self.review_count < b.recent.len() && ui.button("Show more").clicked() {
            self.review_count += 12
        }
    }
    pub fn render(&mut self, ui: &mut Ui) -> Option<A> {
        let mut run = None;
        ui.set_width(ui.available_width().clamp(360., 1120.));
        ui.horizontal_wrapped(|ui| {
            ui.heading("Brain");
            ui.separator();
            for (i, name) in ["Assistant", "History", "Connections", "Workflows", "AgentNet", "Memory"].iter().enumerate() {
                ui.selectable_value(&mut self.sub, i, *name);
            }
            if ui.button("Open memory folder").clicked() {
                if std::process::Command::new("explorer.exe")
                    .arg(dir())
                    .spawn()
                    .is_err()
                {
                    self.status = "Could not open the memory folder".into()
                }
            }
        });
        if self.sub!=3 {self.flows.stop();}
        ui.add_space(8.);
        ui.colored_label(BLUE, &self.status);
        if let Some(warn) = crate::browser_nav::site::last_storage_warning() {
            ui.colored_label(
                Color32::from_rgb(245, 185, 92),
                format!("Site storage warning: {warn}"),
            );
        }
        ui.add_space(8.);
        card().show(ui,|ui|{
            ui.set_width(ui.available_width());
            match self.sub{
                1=>self.history(ui),
                2=>self.settings(ui),
                5=>self.experience.render(ui),
                3=>run=self.flows.render(ui),
                4=>if let Some((title,app,steps))=self.guides.render(ui){
                    self.flows.adapt(title,app,steps);
                    self.sub=3;
                },
                _=>{
                    ui.heading("Ask Brain");
                    ui.label(if self.cfg.model.is_empty(){"Set up a model in Connections. Local learning already works offline.".to_string()}else{format!("{}  ·  {}",self.cfg.model,self.cfg.endpoint)});
                    let q_resp = ui.add(TextEdit::multiline(&mut self.question).desired_width(f32::INFINITY).desired_rows(3).hint_text("What went wrong? Or ask for a safe next action…"));
                    ui.ctx().accesskit_node_builder(q_resp.id, |node| node.set_name("Brain question input"));
                    if ui.checkbox(&mut self.context,"Include current task and saved tool history for this app").changed() {
                        self.save_prefs();
                    }
                    let configured = self.cfg.is_configured();
                    if ui.checkbox(&mut self.discovery_enabled,"Use Brain for app tool discovery when Live needs help").changed() {
                        if !self.discovery_enabled {self.cancel_pending();}
                        self.save_prefs();
                    }
                    ui.small("Shares a redacted task, app process and filtered tool labels with your configured model. Fallback clicks require your approval.");
                    if !configured && self.review {
                        self.review = false;
                        self.save_prefs();
                    }
                    if ui
                        .add_enabled(
                            configured,
                            egui::Checkbox::new(
                                &mut self.review,
                                "Automatically review failures with the configured model and share advisory hints with Live",
                            ),
                        )
                        .changed()
                    {
                        self.save_prefs();
                    }
                    ui.horizontal_wrapped(|ui|{
                        if self.pending.is_some(){
                            ui.spinner();
                            if ui.button("Cancel").clicked(){self.cancel_pending();}
                            ui.ctx().request_repaint_after(Duration::from_millis(100));
                        }
                        ui.add_enabled_ui(self.pending.is_none(),|ui|{
                            if ui.button("Ask model").clicked(){self.start("ask",ui.ctx())}
                            if ui.button("Search Mem0").clicked(){self.start("find",ui.ctx())}
                        });
                    });
                    if !self.response.is_empty(){
                        ui.separator();ui.label(RichText::new("Response").color(BLUE));ui.label(&self.response);
                        if let Some(cmd)=&self.suggest{
                            if ui.button(format!("Review and run · {}",cmd.summary())).clicked(){run=self.suggest.take()}
                        }
                    }
                    ui.separator();
                    ui.heading("Save a memory");
                    let n_resp = ui.add(TextEdit::multiline(&mut self.note).desired_width(f32::INFINITY).desired_rows(2).hint_text("Write a note or create a draft from History"));
                    ui.ctx().accesskit_node_builder(n_resp.id, |node| node.set_name("Mem0 memory note input"));
                    if ui.add_enabled(self.pending.is_none(),egui::Button::new("Send note to Mem0")).clicked(){self.start("save",ui.ctx())}
                    ui.small("Discovery excludes screenshots, editable field values and click coordinates. A model suggestion never runs on its own.");
                }
            }
        });
        run
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        wipe(&mut self.gemini_fallback_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_suggestion_allows_supported_commands_and_rejects_unsafe_ones() {
        assert!(matches!(
            safe_suggestion("Try opening Blender.\nSUGGEST open blender"),
            Some(A::OpenApp { ref app }) if app == "blender"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST open paint.net"),
            Some(A::OpenApp { ref app }) if app == "paint.net"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST focus Excel"),
            Some(A::FocusWindow { title: Some(ref t), window_id: None }) if t == "Excel"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST close Notepad"),
            Some(A::CloseWindow { title: Some(ref t), window_id: None }) if t == "Notepad"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST search rust borrow checker"),
            Some(A::BrowserSearch { ref query }) if query == "rust borrow checker"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST open it"),
            Some(A::OpenSearchResult { rank: None, .. })
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST open first link"),
            Some(A::OpenSearchResult { rank: Some(1), .. })
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST list windows"),
            Some(A::ListWindows)
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST inspect ui"),
            Some(A::InspectUi)
        ));
        assert!(matches!(safe_suggestion("SUGGEST new tab"), Some(A::NewTab)));
        assert!(matches!(
            safe_suggestion("SUGGEST close tab"),
            Some(A::CloseTab)
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST dismiss windows search"),
            Some(A::DismissWindowsSearch)
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST fit window"),
            Some(A::ManageWindow { ref op, title: None, .. }) if op == "fit"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST fit to screen"),
            Some(A::ManageWindow { ref op, title: None, .. }) if op == "fit"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST center window"),
            Some(A::ManageWindow { ref op, title: None, .. }) if op == "center"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST maximize FilmCraft"),
            Some(A::ManageWindow { ref op, title: Some(ref t), .. }) if op == "maximize" && t == "FilmCraft"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST minimize Blender"),
            Some(A::ManageWindow { ref op, title: Some(ref t), .. }) if op == "minimize" && t == "Blender"
        ));
        assert!(matches!(
            safe_suggestion("SUGGEST restore Excel"),
            Some(A::ManageWindow { ref op, title: Some(ref t), .. }) if op == "restore" && t == "Excel"
        ));

        // Reject shell binaries, interpreters, terminals, shell metacharacters, paths, URLs, and keystroke injection.
        for bad in [
            "SUGGEST open powershell",
            "SUGGEST maximize powershell",
            "SUGGEST fit C:\\Windows\\cmd.exe",
            "SUGGEST open cmd.exe",
            "SUGGEST open wsl",
            "SUGGEST open python",
            "SUGGEST open pythonw",
            "SUGGEST open py",
            "SUGGEST open mintty",
            "SUGGEST open git bash",
            "SUGGEST open git-bash",
            "SUGGEST open windows terminal",
            "SUGGEST open wt",
            "SUGGEST open notepad && calc",
            "SUGGEST open C:\\Windows\\System32\\notepad.exe",
            "SUGGEST open ../secret",
            "SUGGEST open https://example.com",
            "SUGGEST search https://example.com/q",
            "SUGGEST type hello world",
            "SUGGEST hotkey ctrl+c",
            "SUGGEST click 500 500",
            "SUGGEST run whoami",
        ] {
            assert!(safe_suggestion(bad).is_none(), "must reject: {bad}");
        }
    }

    #[test]
    fn brain_prefs_default_off_and_persist_safely() {
        let tmp = std::env::temp_dir().join(format!(
            "quickshot_brain_prefs_{}_{}.json",
            std::process::id(),
            rand::random::<u64>()
        ));
        let _ = fs::remove_file(&tmp);
        assert_eq!(load_prefs_from(&tmp), BrainPrefs::default());
        assert!(!effective_review(false, true));
        assert!(!effective_review(true, false));
        assert!(effective_review(true, true));

        let saved = BrainPrefs {
            discovery: Some(false),
            context: true,
            review: true,
        };
        save_prefs_to(&tmp, &saved);
        assert_eq!(load_prefs_from(&tmp), saved);
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn mock_planner_uses_clean_json_request_without_advice_or_memory_fanout(){
        use std::io::{Read,Write};
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cfg=Settings::default();
        cfg.endpoint=format!("http://{}/v1/chat/completions",listener.local_addr().unwrap());
        cfg.model="fixture".into();
        cfg.recall=true;
        let server=std::thread::spawn(move||{
            let(mut socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut raw=Vec::new();
            let mut buf=[0;4096];
            loop{
                let n=socket.read(&mut buf).unwrap();assert!(n>0 && raw.len()<64000);
                raw.extend_from_slice(&buf[..n]);
                if let Some((headers,body))=String::from_utf8_lossy(&raw).split_once("\r\n\r\n"){
                    let len=headers.to_ascii_lowercase().lines().find_map(|l|l.strip_prefix("content-length:").and_then(|n|n.trim().parse::<usize>().ok())).unwrap();
                    if body.len()>=len{
                        assert!(body.contains("decoupled multi-step planner"));
                        assert!(!body.contains("SUGGEST"));
                        break;
                    }
                }
            }
            let content=serde_json::json!({"steps":[{"command":{"action":"inspect_ui"}}]}).to_string();
            let response=serde_json::json!({"choices":[{"message":{"content":content}}]}).to_string();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}",response.len(),response).unwrap();
        });
        let prompt=crate::inference::build_planner_prompt("inspect the app",None,"",None);
        let raw=cfg.complete(prompt,false).unwrap();
        assert_eq!(crate::inference::parse_plan_proposal(&raw).unwrap().steps[0].command,A::InspectUi);
        server.join().unwrap();
    }
    #[test]
    fn failure_context_and_advisory_redact_private_data() {
        let fail = memory::FailureContext {
            action: "click_target".into(),
            app: "blender.exe".into(),
            outcome: "control unavailable".into(),
            error_redacted: memory::redact_text(
                "No matching accessible control in \"Secret.blend\" https://private.example/a Bearer sk-1234567890abcdefghijklmno",
                240,
            ),
            foreground_process: "blender.exe".into(),
        };
        let ctx_json = format_failure_context(
            Some(&fail),
            &["blender.exe".into(), "explorer.exe".into()],
            Some("Open \"My Project\" at C:\\Users\\Alice\\file.blend"),
            "blender.exe / click_target / control unavailable",
        );
        assert!(ctx_json.contains("click_target"));
        assert!(ctx_json.contains("blender.exe"));
        assert!(ctx_json.contains("explorer.exe"));
        assert!(!ctx_json.contains("Secret.blend"));
        assert!(!ctx_json.contains("private.example"));
        assert!(!ctx_json.contains("sk-1234567890"));
        assert!(!ctx_json.contains("My Project"));
        assert!(!ctx_json.contains("Alice"));

        let adv = format_advisory(
            "Blender splash has no UIA controls; check \"Private\" at https://x.example with Bearer sk-999999999999999999999999.\nSUGGEST inspect ui",
        )
        .unwrap();
        assert!(!adv.contains("SUGGEST"));
        assert!(!adv.contains("Private"));
        assert!(!adv.contains("x.example"));
        assert!(!adv.contains("sk-9999999999"));
        assert!(adv.len() <= 560);
    }

    #[test]
    fn overlapping_reviews_replace_older_and_cancel_clears_queue() {
        let mut cfg = Settings::default();
        cfg.endpoint = "https://api.example.com/v1/chat/completions".into();
        cfg.model = "test-model".into();
        let mut b = Brain {
            experience:Default::default(),
            flows: Default::default(),
            guides: Default::default(),
            cfg,
            gemini_fallback_key: String::new(),
            discovery_enabled: false,
            discovery_job: None,
            status: String::new(),
            raw: String::new(),
            account: String::new(),
            question: String::new(),
            response: String::new(),
            pending: Some((1, mpsc::channel().1)),
            pending_is_review: true,
            art:None,
            pending_is_plan: false,
            pending_plan: Some(crate::inference::PlanProposal {
                rationale: "Inspect then click".into(),
                steps: vec![crate::inference::PlannedStep {
                    description: "Inspect UI".into(),
                    command: A::InspectUi,
                }],
                needs_replan: false,
            }),
            queued_review: Some("older-failure".into()),
            active_goal: None,
            advisory: Some("stale-advice".into()),
            next_req_id: 2,
            suggest: None,
            started: Instant::now(),
            sync: false,
            sync_note: String::new(),
            sync_job: None,
            allow_suggestion: true,
            context: false,
            review: true,
            sub: 0,
            note: String::new(),
            review_count: 12,
        };
        let ctx = egui::Context::default();
        b.review_failure(&ctx);
        assert!(b.queued_review.as_deref().is_some_and(|s| s != "older-failure"));

        b.cancel_pending();
        assert!(b.pending.is_none());
        assert!(b.queued_review.is_none());
        assert!(b.advisory.is_none());
        assert!(b.pending_plan().is_none());
        assert!(b.take_plan().is_none());
    }

    #[test]
    fn request_plan_requires_configured_provider_and_non_empty_goal() {
        let mut b = Brain {
            experience: Default::default(),
            flows: Default::default(),
            guides: Default::default(),
            cfg: Settings::default(),
            gemini_fallback_key: String::new(),
            discovery_enabled: true,
            discovery_job: None,
            status: String::new(),
            raw: String::new(),
            account: String::new(),
            question: String::new(),
            response: String::new(),
            pending: None,
            pending_is_review: false,
            art:None,
            pending_is_plan: false,
            pending_plan: None,
            queued_review: None,
            active_goal: None,
            advisory: None,
            next_req_id: 1,
            suggest: None,
            started: Instant::now(),
            sync: false,
            sync_note: String::new(),
            sync_job: None,
            allow_suggestion: false,
            context: false,
            review: false,
            sub: 0,
            note: String::new(),
            review_count: 12,
        };
        let ctx = egui::Context::default();
        assert!(!b.is_configured());
        assert!(!b.is_planner_ready());
        assert!(b
            .request_plan("Fill form".into(), None, String::new(), None, &ctx)
            .is_err());
        b.set_gemini_fallback("test-fallback-key");
        assert!(!b.is_configured());
        assert!(b.is_planner_ready());
        let eff = b.effective_planner_cfg().unwrap();
        assert_eq!(eff.model, "gemini-2.5-flash");
        assert_eq!(eff.auth, "x-goog-api-key");
        assert!(eff.endpoint.ends_with(":generateContent"));
        b.set_gemini_fallback("");
        assert!(!b.is_planner_ready());

        b.cfg.endpoint = "https://api.example.com/v1/chat/completions".into();
        b.cfg.model = "test-model".into();
        assert!(b.is_configured());
        assert!(b.is_planner_ready());
        assert!(b
            .request_plan("   ".into(), None, String::new(), None, &ctx)
            .is_err());
    }
}
