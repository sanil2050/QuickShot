//! Demonstrations are local only. Hooks enqueue bounded events, never call UIA.
use super::{dir, vault};
use crate::{
    a11y, native,
    protocol::{ActionCommand as A, WindowIdentity},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender, TryRecvError},
        Mutex,
    },
    time::{Duration, Instant},
};
use windows::Win32::UI::WindowsAndMessaging::*;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOST: AtomicBool = AtomicBool::new(false);
static HOVER: AtomicU64 = AtomicU64::new(0);
static BUS: Mutex<Option<SyncSender<Event>>> = Mutex::new(None);
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}
struct Event {
    hwnd: isize,
    msg: u32,
    x: i32,
    y: i32,
    at: Instant,
}
pub fn manual() {
    pointer(0, 0, 0)
}
pub fn pointer(msg: u32, x: i32, y: i32) {
    if !active() {
        return;
    }
    if msg == WM_MOUSEMOVE {
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        if now.saturating_sub(HOVER.load(Ordering::Relaxed)) < 65 {
            return;
        }
        HOVER.store(now, Ordering::Relaxed);
    }
    let evt = Event {
        // Resolve window identity on the recorder worker, never in WH_MOUSE_LL.
        hwnd: if msg==0 {a11y::foreground_hwnd()} else {0},
        msg,
        x,
        y,
        at: Instant::now(),
    };
    if let Ok(bus) = BUS.try_lock() {
        if let Some(tx) = bus.as_ref() {
            if tx.try_send(evt).is_err() && msg != WM_MOUSEMOVE {
                LOST.store(true, Ordering::Release)
            }
        }
    } else if msg != WM_MOUSEMOVE {
        LOST.store(true, Ordering::Release)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum Step {
    Control {
        role: String,
        label: String,
        kind: u8,
    },
    Drag {
        from: String,
        to: String,
    },
    Manual(String),
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Item {
    app: String,
    slot: usize,
    step: Step,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Flow {
    name: String,
    steps: Vec<Item>,
    #[serde(default)]
    confirmed: u32,
    #[serde(default)]
    corrections: u32,
    #[serde(default)]
    stopped_at: Option<usize>,
}
impl Flow {
    fn relevance(&self, q: &str) -> Option<i64> {
        let name = self.name.to_lowercase();
        let q = q.trim().to_lowercase();
        let mut score = 0i64;
        if !q.is_empty() {
            if name == q {
                return Some(i64::MAX);
            }
            for word in q.split_whitespace().take(12) {
                if name.contains(word){score+=100;}
                else if self.steps.iter().any(|s|s.app.to_lowercase().contains(word)){score+=40;}
                else if self.steps.iter().any(|s|matches!(&s.step,Step::Control{label,..} if label.to_lowercase().contains(word))){score+=10;}
                else{return None}
            }
        }
        Some(score + (self.confirmed.min(12) as i64 * 2) - (self.corrections.min(12) as i64 * 3))
    }
}
impl Item {
    fn description(&self) -> String {
        let action = match &self.step {
            Step::Manual(note) => format!("Manual · {note}"),
            Step::Control { role, label, kind } => format!(
                "{} {role} · {label}",
                match kind {
                    2 => "Double click",
                    3 => "Right click",
                    _ => "Click",
                }
            ),
            Step::Drag { from, to } => format!("Drag {from} → {to}"),
        };
        format!("{} · window {} · {action}", self.app, self.slot + 1)
    }
    fn command(&self) -> Option<A> {
        match &self.step {
            Step::Manual(_) => None,
            Step::Control { role, label, kind } => Some(A::LearnedClick {
                role: role.clone(),
                name: label.clone(),
                kind: *kind,
            }),
            Step::Drag { from, to } => Some(A::DragBetween {
                from: from.clone(),
                to: to.clone(),
            }),
        }
    }
}
type Hit = (String, String);
fn root_at(x: i32, y: i32) -> isize {
    unsafe {
        GetAncestor(
            WindowFromPoint(windows::Win32::Foundation::POINT { x, y }),
            GA_ROOT,
        )
        .0 as isize
    }
}
fn hit(w: &WindowIdentity, e: &Event) -> Option<Hit> {
    if e.at.elapsed() > Duration::from_millis(350) || native::verify_window_alive(w).is_err() {
        return None;
    }
    let h = a11y::observe_control(w, e.x, e.y)?;
    if !matches!(
        h.role.as_str(),
        "Button"
            | "MenuItem"
            | "TabItem"
            | "CheckBox"
            | "RadioButton"
            | "SplitButton"
            | "TreeItem"
            | "ListItem"
            | "Hyperlink"
    ) || h.name.len() > 96
        || h.name.is_empty()
        || h.name.contains(['\\', '/', ':', '@', '\n'])
        || h.name.starts_with('(')
    {
        return None;
    }
    Some((h.role, h.name))
}
fn observe(scope: Vec<WindowIdentity>, rx: Receiver<Event>, tx: SyncSender<(Instant, Item)>) {
    let mut hover: Option<(Event, Hit)> = None;
    let mut down: Option<(Event, Option<Hit>)> = None;
    let mut last = None;
    let mut sample = None;
    let mut previous: Option<(Event, Hit)> = None;
    loop {
        // Wait until the real cursor settles. A sampled move may precede the
        // final pixel by several frames and crossing a label must not teach it.
        let mut e = match rx.recv_timeout(Duration::from_millis(95)) {
            Ok(e) => e,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => {
                if !active() {
                    break;
                }
                let Some(hwnd) = sample.take() else { continue };
                let mut p = windows::Win32::Foundation::POINT::default();
                if down.is_some()
                    || unsafe { GetCursorPos(&mut p) }.is_err()
                    || root_at(p.x, p.y) != hwnd
                {
                    continue;
                }
                let event = Event {
                    hwnd,
                    msg: WM_MOUSEMOVE,
                    x: p.x,
                    y: p.y,
                    at: Instant::now(),
                };
                if let Some(w) = scope.iter().find(|w| w.hwnd == hwnd) {
                    hover = hit(w, &event).map(|h| (event, h));
                }
                continue;
            }
        };
        if e.msg!=0 {e.hwnd=root_at(e.x,e.y);}
        if !matches!(e.msg,WM_LBUTTONDOWN|WM_MOUSEMOVE) || previous.as_ref().is_some_and(|(p,_)|
            e.hwnd!=p.hwnd || p.x.abs_diff(e.x)>5 || p.y.abs_diff(e.y)>5 ||
            e.at.saturating_duration_since(p.at)>=Duration::from_millis(400)){
            previous=None;
        }
        let Some(slot) = scope.iter().position(|w| w.hwnd == e.hwnd) else {
            if e.msg == WM_LBUTTONUP || e.msg == WM_LBUTTONDOWN {
                down = None;
                hover = None;
                sample = None;
            }
            continue;
        };
        let win = &scope[slot];
        if native::verify_window_alive(win).is_err() {
            down = None;
            hover = None;
            previous = None;
            continue;
        }
        let at = e.at;
        let send = |step| {
            tx.try_send((
                at,
                Item {
                    app: win.process.clone(),
                    slot,
                    step,
                },
            ))
            .is_ok()
        };
        let near = |old: &Event| {
            old.hwnd == e.hwnd && (old.x - e.x).abs() <= 5 && (old.y - e.y).abs() <= 5
        };
        if e.msg == WM_MOUSEMOVE {
            if down.is_none() {
                sample = Some(e.hwnd);
                hover = None;
            }
            continue;
        }
        sample = None;
        if matches!(e.msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN) {
            let found = hover
                .take()
                .filter(|(p, _)| {
                    near(p) && e.at.saturating_duration_since(p.at) < Duration::from_secs(2)
                })
                .map(|(_, h)| h)
                .or_else(|| {
                    if e.msg != WM_LBUTTONDOWN {
                        return None;
                    }
                    previous
                        .take()
                        .filter(|(p, _)| {
                            near(p)
                                && at.saturating_duration_since(p.at) < Duration::from_millis(400)
                        })
                        .map(|(_, h)| h)
                });
            if e.msg == WM_LBUTTONDOWN {
                down = Some((e, found));
                continue;
            }
            if !send(match found {
                Some((role, label)) => Step::Control {
                    role,
                    label,
                    kind: 3,
                },
                None => Step::Manual("Right click".into()),
            }) {
                break;
            }
            last = None;
            continue;
        }
        if e.msg == WM_LBUTTONUP {
            let Some((start, found)) = down.take() else {
                continue;
            };
            if near(&start) {
                previous = found.clone().map(|h| {
                    (
                        Event {
                            hwnd: e.hwnd,
                            msg: e.msg,
                            x: e.x,
                            y: e.y,
                            at,
                        },
                        h,
                    )
                });
            }
            let step = match found {
                Some((role, label)) if near(&start) => Step::Control {
                    role,
                    label,
                    kind: 1,
                },
                Some((_, from)) if start.hwnd == e.hwnd => match hit(win, &e) {
                    Some((_, to)) if from != to => Step::Drag { from, to },
                    _ => Step::Manual("Complete the drag".into()),
                },
                _ => Step::Manual("Interact with the unnamed or private control".into()),
            };
            if !send(step) {
                break;
            }
            last = None;
        } else {
            let reason = if e.msg == 0 {
                "Keyboard step (enter manually)"
            } else {
                "Scroll or navigate manually"
            };
            if last != Some((slot, reason)) && !send(Step::Manual(reason.into())) {
                break;
            }
            last = Some((slot, reason));
            hover = None;
        }
    }
}

#[derive(Default)]
pub struct Studio {
    request_app: Option<String>,
    pub ready: bool,
    windows: Vec<WindowIdentity>,
    selected: Vec<WindowIdentity>,
    history: Vec<Flow>,
    search: String,
    awaiting_feedback: bool,
    can_confirm: bool,
    attempted: usize,
    loaded: bool,
    enumerated: bool,
    readonly: bool,
    name: String,
    draft: Vec<Item>,
    status: String,
    rx: Option<Receiver<(Instant, Item)>>,
    start: Option<Instant>,
    next: usize,
    pending: usize,
    choice: Option<WindowIdentity>,
    last_click: Option<Instant>,
}
impl Studio {
    fn persist(&self) -> Result<(), String> {
        if self.readonly {
            return Err("Could not decrypt the existing library. Saving is disabled.".into());
        }
        let bytes = serde_json::to_vec(&self.history).map_err(|_| "Cannot encode workflows")?;
        let data = vault::protect(bytes, true)?;
        fs::create_dir_all(dir()).map_err(|_| "Cannot open Brain")?;
        let tmp = dir().join("workflows.tmp");
        fs::write(&tmp, data)
            .and_then(|_| fs::rename(tmp, dir().join("workflows.dpapi")))
            .map_err(|_| "Cannot save workflow library".into())
    }
    fn load(&mut self) {
        self.loaded = true;
        match fs::read(dir().join("workflows.dpapi")) {
            Ok(data) => match vault::protect(data, false).ok().and_then(|mut v| {
                let data = serde_json::from_slice(&v).ok();
                v.fill(0);
                data
            }) {
                Some(flows) => self.history = flows,
                None => self.readonly = true,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => self.readonly = true,
        }
    }
    fn refresh(&mut self) {
        self.enumerated = true;
        self.windows = native::list_windows().unwrap_or_default();
        self.selected
            .retain(|v| self.windows.iter().any(|w| w.window_id == v.window_id));
        self.choice = None;
    }
    fn begin(&mut self) {
        let (tx, rx) = sync_channel(96);
        let (out, input) = sync_channel(128);
        let scope = self.selected.clone();
        if std::thread::Builder::new()
            .name("workflow-observer".into())
            .spawn(move || observe(scope, rx, out))
            .is_err()
        {
            self.status = "Could not start observer".into();
            return;
        }
        *BUS.lock().unwrap() = Some(tx);
        self.rx = Some(input);
        self.start = Some(Instant::now());
        self.last_click = None;
        self.next = 0;
        self.status = "Recording selected windows. Pause over a control before clicking.".into();
        LOST.store(false, Ordering::Release);
        ACTIVE.store(true, Ordering::Release);
    }
    pub fn stop(&mut self) {
        if ACTIVE.swap(false, Ordering::AcqRel) {
            BUS.lock().unwrap().take();
            self.start = None;
            self.status = "Recording stopped. Review and name your steps before saving.".into();
        }
    }
    pub fn poll(&mut self) {
        if crate::safety::is_takeover_triggered()
            || self
                .start
                .is_some_and(|t| t.elapsed() > Duration::from_secs(300))
            || self.draft.len() >= 120
        {
            self.stop()
        }
        while let Some(rx) = self.rx.as_ref() {
            let (at, item) = match rx.try_recv() {
                Ok(i) => i,
                Err(TryRecvError::Empty) => break,
                Err(_) => {
                    self.stop();
                    self.rx = None;
                    break;
                }
            };
            if self.draft.len() >= 120 {
                self.stop();
                break;
            }
            if let Step::Control {
                role,
                label,
                kind: 1,
            } = &item.step
            {
                if self
                    .last_click
                    .is_some_and(|t| at.saturating_duration_since(t) < Duration::from_millis(425))
                {
                    if let Some(old) = self.draft.last_mut().filter(|v| v.slot == item.slot) {
                        if let Step::Control {
                            role: r,
                            label: l,
                            kind: k,
                        } = &mut old.step
                        {
                            if r == role && l == label && *k == 1 {
                                *k = 2;
                                self.last_click = None;
                                continue;
                            }
                        }
                    }
                }
                self.last_click = Some(at);
            } else {
                self.last_click = None
            }
            self.draft.push(item)
        }
        if LOST.swap(false, Ordering::AcqRel) {
            self.stop();
            self.status = "An event was missed. Check your draft before replay.".into()
        }
    }
    pub fn adapt(&mut self, title: String, app: String, steps: Vec<String>) {
        if !self.loaded {
            self.load()
        }
        if self.rx.is_some() || self.pending > 0 || !self.draft.is_empty() {
            self.status = "Close the existing draft before adapting a guide.".into();
            return;
        }
        self.name = title;
        self.draft = steps
            .into_iter()
            .map(|note| Item {
                app: app.clone(),
                slot: 0,
                step: Step::Manual(note),
            })
            .collect();
        self.next = 0;
        self.choice = None;
        self.awaiting_feedback = false;
        self.status =
            "Manual checklist only. Edit each step for your application and save locally.".into();
    }
    pub fn exact_saved(&mut self, text: &str, process: &str) -> bool {
        if !self.loaded {
            self.load()
        }
        let matched = self.history.iter().any(|f| {
            f.name.trim().eq_ignore_ascii_case(text.trim())
                && f.steps
                    .first()
                    .is_some_and(|s| s.app.eq_ignore_ascii_case(process))
        });
        self.request_app = matched.then(|| process.to_string());
        matched
    }
    fn rate(&mut self, success: bool) {
        let Some(i) = self
            .history
            .iter()
            .position(|f| f.name.eq_ignore_ascii_case(self.name.trim()) && f.steps == self.draft)
        else {
            self.status = "Save the reviewed version before rating it.".into();
            return;
        };
        let old = self.history[i].clone();
        let flow = &mut self.history[i];
        if success {
            flow.confirmed = flow.confirmed.saturating_add(1);
            flow.stopped_at = None;
        } else {
            flow.corrections = flow.corrections.saturating_add(1);
            flow.stopped_at = Some(self.attempted);
        }
        if let Err(e) = self.persist() {
            self.history[i] = old;
            self.status = e;
            return;
        }
        self.awaiting_feedback = false;
        if !success {
            self.next = self.attempted;
        }
        self.status = if success {
            "Confirmed locally. This method ranks higher in similar searches."
        } else {
            "Marked for correction. Edit the control or make it a manual step before retrying."
        }
        .into();
    }
    pub fn review(&mut self, name: &str) {
        let requested = self.request_app.take();
        if !self.loaded {
            self.load()
        }
        if self.rx.is_some() || self.pending > 0 || !self.draft.is_empty() {
            self.status = "Finish the current recording or close the draft first.".into();
            return;
        }
        self.refresh();
        self.search = name.trim().to_string();
        if let Some(flow) = self
            .history
            .iter()
            .filter(|f| f.name.eq_ignore_ascii_case(name.trim()))
            .find(|f| {
                let current = native::foreground_identity();
                let app = requested
                    .as_ref()
                    .map(|a| a.as_str())
                    .or_else(|| current.as_ref().map(|w| w.process.as_str()));
                app.is_some_and(|p| f.steps.first().is_some_and(|s| s.app.eq_ignore_ascii_case(p)))
            })
        {
            self.draft = flow.steps.clone();
            self.name = flow.name.clone();
            self.next = 0;
            self.status = "Check the sequence and select the target window.".into();
        } else {
            self.status = "Select a saved workflow below.".into()
        }
    }
    pub fn replaying(&self) -> bool {
        self.pending > 0
    }
    pub fn completed(&mut self, ok: bool) {
        if self.pending == 0 {
            return;
        }
        self.awaiting_feedback = true;
        self.can_confirm = ok;
        self.attempted = self.next;
        if ok {
            self.next += self.pending;
            self.status = "Input sent. Verify the result before continuing.".into()
        } else {
            self.status = "Stopped. Review the application and select the next safe step.".into()
        }
        self.choice = None;
        self.pending = 0;
    }
    pub fn render(&mut self, ui: &mut egui::Ui) -> Option<A> {
        if !self.loaded {
            self.load()
        }
        if !self.enumerated {
            self.refresh()
        }
        ui.heading("Teach QuickShot");
        ui.label("Choose windows, then demonstrate. Hover briefly before each click. Control labels may contain private data. No screenshots, typed text or clipboard contents are saved. Recordings stay on this PC.");
        ui.small("Recording ends after five minutes or 120 steps. Return here to stop. Keyboard and unsupported actions become manual steps.");
        if self.readonly {
            ui.colored_label(
                egui::Color32::LIGHT_RED,
                "Workflow library unavailable. Existing data protected.",
            );
        }
        ui.label(&self.status);
        if self.rx.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(60));
            if ui
                .button(format!("Stop recording · {} steps", self.draft.len()))
                .clicked()
            {
                self.stop()
            }
            return None;
        }
        if self.pending > 0 {
            ui.label("Replay in progress");
            return None;
        }
        if ui.button("Refresh open windows").clicked() {
            self.refresh()
        }
        if self.draft.is_empty() {
            for w in &self.windows {
                let mut selected = self.selected.iter().any(|v| v.window_id == w.window_id);
                if ui
                    .checkbox(&mut selected, format!("{} · {}", w.process, w.title))
                    .changed()
                {
                    self.selected.retain(|v| v.window_id != w.window_id);
                    if selected {
                        self.selected.push(w.clone())
                    }
                }
            }
            if !self.ready {
                ui.label(
                    "Resume Live, disconnect Gemini and finish pending actions before recording.",
                );
            }
            if ui
                .add_enabled(
                    self.ready && !self.selected.is_empty(),
                    egui::Button::new("Start recording"),
                )
                .clicked()
            {
                self.begin();
                return None;
            }
            ui.separator();
            ui.heading("Saved workflows");
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .char_limit(100)
                    .hint_text("Search task, app or control locally"),
            );
            let mut order = self
                .history
                .iter()
                .enumerate()
                .filter_map(|(i, f)| f.relevance(&self.search).map(|s| (i, s)))
                .collect::<Vec<_>>();
            order.sort_by_key(|&(_, score)| std::cmp::Reverse(score));
            if order.is_empty() && !self.search.is_empty() {
                ui.label("No local match. Clear the search or teach this task.");
            }
            let mut remove = None;
            for (i, _) in order {
                let flow = &self.history[i];
                ui.horizontal(|ui| {
                    if ui
                        .button(format!("Review {} · {} steps", flow.name, flow.steps.len()))
                        .clicked()
                    {
                        self.draft = flow.steps.clone();
                        self.name = flow.name.clone();
                        self.next = 0;
                        self.choice = None;
                    }
                    ui.small(format!(
                        "{} confirmed · {} corrections",
                        flow.confirmed, flow.corrections
                    ));
                    if let Some(n) = flow.stopped_at {
                        ui.label(format!("Review group starting at step {}", n + 1));
                    }
                    if ui.button("Delete").clicked() {
                        remove = Some(i)
                    }
                });
            }
            if let Some(i) = remove {
                let old = self.history.remove(i);
                if let Err(e) = self.persist() {
                    self.history.insert(i, old);
                    self.status = e
                }
            }
            return None;
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.name)
                .hint_text("Name this workflow")
                .char_limit(64),
        );
        ui.horizontal(|ui| {
            let same=|v:&Flow|v.name.eq_ignore_ascii_case(self.name.trim()) && v.steps.first().zip(self.draft.first()).is_some_and(|(a,b)|a.app.eq_ignore_ascii_case(&b.app));
            let exists=self.history.iter().any(same);
            if ui
                .add_enabled(
                    !self.readonly && !self.name.trim().is_empty(),
                    egui::Button::new(if exists {
                        "Update saved workflow"
                    } else {
                        "Save encrypted workflow"
                    }),
                )
                .clicked()
            {
                let old = self.history.clone();
                self.history.retain(|v| !same(v));
                let prior = old
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(self.name.trim()) && f.steps == self.draft);
                self.history.push(Flow {
                    name: self.name.trim().into(),
                    steps: self.draft.clone(),
                    confirmed: prior.map_or(0, |f| f.confirmed),
                    corrections: prior.map_or(0, |f| f.corrections),
                    stopped_at: prior.and_then(|f| f.stopped_at),
                });
                match self.persist() {
                    Ok(()) => self.status = "Saved locally".into(),
                    Err(e) => {
                        self.history = old;
                        self.status = e
                    }
                }
            }
            if ui.button("Close draft").clicked() {
                self.draft.clear();
                self.awaiting_feedback = false;
                self.name.clear();
                self.next = 0;
                self.choice = None;
            }
        });
        if self.awaiting_feedback {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(self.can_confirm, egui::Button::new("Result verified"))
                    .clicked()
                {
                    self.rate(true)
                }
                if ui.button("Needs correction").clicked() {
                    self.rate(false)
                }
                if ui.button("Skip feedback").clicked() {
                    self.awaiting_feedback = false
                }
            });
        }
        if let Some(step) = self
            .history
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(self.name.trim()) && f.steps == self.draft)
            .and_then(|f| f.stopped_at)
        {
            ui.label(format!(
                "Previous correction starts at step {}. Check its control label before running.",
                step + 1
            ));
        }
        let mut remove = None;
        for (i, item) in self.draft.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(
                            i == self.next,
                            format!("{}. {}", i + 1, item.description()),
                        )
                        .clicked()
                    {
                        self.next = i;
                        self.choice = None
                    }
                    if ui.small_button("Remove").clicked() {
                        remove = Some(i)
                    }
                    if ui.small_button("Manual").clicked() {
                        item.step = Step::Manual("Complete this step yourself".into())
                    }
                });
                if let Step::Control { label, .. } = &mut item.step {
                    ui.collapsing("Correct exact control label", |ui| {
                        ui.add(egui::TextEdit::singleline(label).char_limit(96));
                    });
                }
                if let Step::Manual(note) = &mut item.step {
                    ui.add(egui::TextEdit::singleline(note).char_limit(160));
                }
            });
        }
        if let Some(i) = remove {
            self.draft.remove(i);
            self.next = 0;
            self.choice = None;
            return None;
        }
        let Some(item) = self.draft.get(self.next) else {
            ui.label("End of workflow");
            return None;
        };
        ui.separator();
        ui.label(format!("Next · {}", item.description()));
        if item.command().is_none() {
            if ui.button("I completed this manual step").clicked() {
                self.attempted = self.next;
                self.awaiting_feedback = true;
                self.can_confirm = true;
                self.next += 1;
                self.choice = None
            }
            return None;
        }
        ui.label("Choose the intended window for this group. Review all actions before running.");
        for w in self
            .windows
            .iter()
            .filter(|w| w.process.eq_ignore_ascii_case(&item.app))
        {
            if ui
                .selectable_label(
                    self.choice
                        .as_ref()
                        .is_some_and(|v| v.window_id == w.window_id),
                    &w.title,
                )
                .clicked()
            {
                self.choice = Some(w.clone())
            }
        }
        let win = self
            .choice
            .as_ref()
            .filter(|w| w.process.eq_ignore_ascii_case(&item.app))?;
        let mut actions = vec![A::FocusWindow {
            window_id: Some(win.window_id.clone()),
            title: None,
        }];
        for it in self.draft.iter().skip(self.next).take(7) {
            if it.slot != item.slot || it.app != item.app {
                break;
            }
            let Some(cmd) = it.command() else { break };
            actions.push(cmd);
        }
        let n = actions.len() - 1;
        if ui.button(format!("Run step {}", self.next + 1)).clicked() {
            actions.truncate(2)
        } else if n == 1
            || !ui
                .button(format!(
                    "Run reviewed steps {}–{}",
                    self.next + 1,
                    self.next + n
                ))
                .clicked()
        {
            return None;
        }
        self.pending = actions.len() - 1;
        Some(A::BatchActions { actions })
    }
}
impl Drop for Studio {
    fn drop(&mut self) {
        self.stop()
    }
}

#[cfg(test)]
mod learning_tests {
    use super::*;
    #[test]
    fn migrate_and_rank() {
        let mut f: Flow = serde_json::from_str(r#"{"name":"Review order","steps":[]}"#).unwrap();
        assert_eq!(f.relevance("review"), Some(100));
        f.confirmed = 2;
        assert_eq!(f.relevance("review"), Some(104));
        f.corrections = 1;
        assert_eq!(f.relevance("review"), Some(101));
        assert!(f.relevance("unknown").is_none());
    }
}
