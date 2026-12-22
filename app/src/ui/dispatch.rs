//! One active job, with per-step approval, cancellation, failure queue drain,
//! target locking, composite foreground checks, and T0..T7 latency timestamps.
use super::*;
use crate::a11y;
use crate::native;
use crate::protocol::{LatencyTrace, TraceTimestamps, WindowIdentity};
use ActionCommand as A;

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
    source: String,
    tool: Option<Tool>,
    recovery: bool,
    commands: Vec<A>,
    observed: Option<WindowIdentity>,
    created: Instant,
    trace: TraceTimestamps,
}

pub(super) enum WorkerEvent {
    Approval(PendingApproval, Sender<bool>),
    Scan(String, Vec<UiElement>),
    Finished {
        result: Result<String, String>,
        did_input: bool,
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
    failed_lock_reason: Option<String>,
    next_trace_id: u64,
    traces: VecDeque<LatencyTrace>,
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
            A::BatchActions { .. } => return Err("Nested batches are not supported".into()),
            A::OpenApp { .. } | A::OpenFolder { .. } | A::OpenUrl { .. }
                if i + 1 < commands.len() =>
            {
                return Err("Inspect the new window after opening it before continuing".into())
            }
            A::FocusWindow { window_id, title }
                if window_id.as_deref().is_none_or(|s| s.trim().is_empty())
                    && title.as_deref().is_none_or(|s| s.trim().is_empty()) =>
            {
                return Err("Provide window_id or title for focus_window".into())
            }
            A::TypeText { text, .. } if text.is_empty() || text.len() > 16384 => {
                return Err("Text must be 1 to 16384 bytes".into())
            }
            _ => {}
        }
    }
    Ok(commands)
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
        A::OpenApp{..}|A::OpenFolder{..}|A::FocusWindow{..}|A::BrowserSearch{..} => true,
        A::CloseWindow{window_id,title} =>
            window_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                || title.as_deref().is_some_and(|s| !s.trim().is_empty()),
        A::Hotkey{window_id:Some(id),..}|A::TypeText{window_id:Some(id),..} =>
            WindowIdentity::parse_id(id.trim()).is_some(),
        _=>false,
    }
}

// A read-only prefix cannot authorize the rest of a batch. A successful
// focus step can: Worker::run stops before input if that focus fails.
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
        | A::GuideArrow { .. }
        | A::ClearOverlay
        | A::InspectUi
        | A::ListWindows
        | A::MoveCursor { .. }
        | A::Stop
        | A::FocusWindow { .. }
        | A::OpenApp { .. }
        | A::OpenFolder { .. }
        | A::OpenUrl { .. }
        | A::BrowserSearch { .. }
        | A::NewTab
        | A::CloseTab
        | A::CloseWindow { .. } => true,
        A::TypeText { window_id, .. } | A::Hotkey { window_id, .. } => {
            window_id.as_deref().is_some_and(|s| !s.trim().is_empty())
        }
        A::BatchActions { actions } => locked_sequence(actions),
        _ => false,
    }
}

fn fail_and_drain_queue(dispatch: &mut Dispatch, reason: &str) -> Vec<Job> {
    dispatch.failed_lock_reason = Some(reason.to_string());
    dispatch.bound_window = None;
    dispatch.waiting.drain(..).collect()
}

fn action_label(commands: &[A]) -> String {
    if commands.len() == 1 {
        match &commands[0] {
            A::Click { .. } => "click",
            A::DoubleClick { .. } => "double_click",
            A::RightClick { .. } => "right_click",
            A::MoveCursor { .. } => "move_cursor",
            A::TypeText { .. } => "type_text",
            A::Hotkey { .. } => "hotkey",
            A::Scroll { .. } => "scroll",
            A::ClickElement { .. } => "click_element",
            A::ClickTarget { .. } => "click_target",
            A::ListWindows => "list_windows",
            A::OpenApp { .. } => "open_app",
            A::OpenFolder { .. } => "open_folder",
            A::FocusWindow { .. } => "focus_window",
            A::OpenUrl { .. } => "open_url",
            A::NewTab => "new_tab",
            A::CloseTab => "close_tab",
            A::CloseWindow { .. } => "close_window",
            A::BrowserSearch { .. } => "browser_search",
            A::BatchActions { .. } => "batch_actions",
            A::GuideCircle { .. } => "guide_circle",
            A::GuideBox { .. } => "guide_box",
            A::GuideArrow { .. } => "guide_arrow",
            A::ClearOverlay => "clear_overlay",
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
        self.submit(source, cmd, None, Instant::now());
    }

    pub(super) fn enqueue_group(&mut self, source: String, mut cmds: Vec<A>) {
        let cmd = if cmds.len() == 1 {
            cmds.remove(0)
        } else {
            A::BatchActions { actions: cmds }
        };
        self.enqueue_command(source, cmd);
    }

    pub(super) fn is_busy(&self) -> bool {
        self.dispatch.active.is_some() || !self.dispatch.waiting.is_empty()
    }

    pub(super) fn clear_failure_lock(&mut self) {
        self.dispatch.failed_lock_reason = None;
        self.dispatch.bound_window = None;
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

    pub(super) fn submit(&mut self, source: String, cmd: A, tool: Option<Tool>, t0: Instant) {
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
        let checked = steps(cmd).and_then(|commands| {
            if self.session_state != SessionState::Live
                && commands.iter().any(|cmd| !cmd.is_guide_only())
            {
                return Err("Blocked while paused or awaiting approval".into());
            }
            if self.dispatch.failed_lock_reason.is_some()
                && !locked_sequence(&commands)
            {
                return Err(
                    "Blocked · previous target/focus failed. Focus a unique window or supply a verified window_id before sending input."
                        .into(),
                );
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
                let mut trace =
                    TraceTimestamps::new(trace_id, &source, action_label(&commands), trace_t0);
                trace.t1_ws_send = t1;
                trace.t2_gemini_call = t2;
                let observed = self
                    .dispatch
                    .bound_window
                    .clone()
                    .or_else(native::foreground_identity);
                self.dispatch.waiting.push_back(Job {
                    source,
                    tool,
                    recovery: commands.iter().any(establishes_target),
                    commands,
                    observed,
                    created: Instant::now(),
                    trace,
                });
                self.start_next();
            }
            Err(reason) => {
                self.fail_pending(&reason);
                self.log(source, &reason, ActivityKind::Warning);
                self.reply(tool, format!("Blocked · {reason}"), None);
            }
        }
    }

    fn fail_pending(&mut self, reason:&str) {
        for dropped in fail_and_drain_queue(&mut self.dispatch,reason) {
            self.reply(dropped.tool,"Cancelled · prior action failed".into(),None);
        }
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
            if self.dispatch.failed_lock_reason.is_some() && !locked_sequence(&job.commands) {
                self.reply(job.tool, "Blocked · target recovery required".into(),None);
                continue;
            }
            if job.created.elapsed() > Duration::from_secs(5) {
                self.log(job.source, "Skipped stale command", ActivityKind::Warning);
                self.reply(job.tool, "Blocked · command expired".into(), None);
                self.fail_pending("Command expired");
                continue;
            }
            self.input_guard = match &job.tool {
                Some(call) => match self.gemini.input_guard(&call.id) {
                    Some(guard) => guard,
                    None => continue,
                },
                None => InputGuard::default(),
            };
            job.trace.t3_dispatch_start = Some(Instant::now());
            let worker = Worker {
                tx: self.exec_tx.clone(),
                overlay: self.overlay.clone(),
                capture: self.capture.clone(),
                guard: self.input_guard.clone(),
                confirm: self.config.confirm_risky_actions,
                mode: self.config.control_mode,
                speed: self.config.speed_mode,
                target_window: job.observed.clone(),
                hud: self.hud_hwnd,
                did_input: false,
                last_point: None,
            };
            let commands = std::mem::take(&mut job.commands);
            let mut trace = job.trace.clone();
            self.dispatch.active = Some(job);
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
                        result,
                        did_input: worker.did_input,
                        target_window: worker.target_window,
                        trace,
                    });
                });
            if spawned.is_ok() {
                return;
            }
            let job = self.dispatch.active.take().unwrap();
            self.log(
                job.source,
                "Could not start action worker",
                ActivityKind::Error,
            );
            self.reply(job.tool, "Error · action worker unavailable".into(), None);
            self.fail_pending("Worker unavailable");
        }
    }

    pub(super) fn cancel_actions(&mut self, reason: &str) {
        self.decision = None;
        self.gemini.cancel_visual();
        self.input_guard.cancel();
        self.dispatch.decision.take();
        self.pending_approval = None;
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
            self.pending_approval = None;
            if self.session_state == SessionState::AwaitingApproval {
                self.session_state = SessionState::Live;
                self.sync_overlay_rim();
            }
        }
    }

    pub(super) fn decide(&mut self, approved: bool) {
        self.pending_approval = None;
        self.session_state = SessionState::Live;
        self.sync_overlay_rim();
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
                WorkerEvent::Approval(approval, tx) => {
                    if self.input_guard.stopped() || self.session_state != SessionState::Live {
                        continue;
                    }
                    self.log(
                        "Guardrail",
                        format!("Paused for approval · {}", approval.reason),
                        ActivityKind::Safety,
                    );
                    self.pending_approval = Some(approval);
                    self.dispatch.decision = Some(tx);
                    self.session_state = SessionState::AwaitingApproval;
                    self.sync_overlay_rim();
                }
                WorkerEvent::Scan(title, els) => {
                    self.ui_window_title = title;
                    self.ui_elements = els;
                }
                WorkerEvent::Finished {
                    result,
                    did_input,
                    target_window,
                    trace,
                } => {
                    if self.dispatch.decision.take().is_some() {
                        self.pending_approval = None;
                        if self.session_state == SessionState::AwaitingApproval {
                            self.session_state = SessionState::Live;
                            self.sync_overlay_rim();
                        }
                    }
                    let Some(job) = self.dispatch.active.take() else {
                        continue;
                    };
                    let ok = result.is_ok();
                    let (message, kind) = match result {
                        Ok(msg) => {
                            if did_input && job.recovery {
                                if let Some(win) = target_window.filter(|w| native::verify_window_foreground(w).is_ok()) {
                                    self.dispatch.failed_lock_reason = None;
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
                        Err(e) => {
                            let drained = fail_and_drain_queue(&mut self.dispatch, &e);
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
                            (format!("Stopped · {e}"), ActivityKind::Safety)
                        }
                    };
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

struct Worker {
    tx: UiSender<WorkerEvent>,
    overlay: OverlayHandle,
    capture: Arc<ScreenCaptureService>,
    guard: InputGuard,
    confirm: bool,
    mode: ControlMode,
    speed: SpeedMode,
    target_window: Option<WindowIdentity>,
    hud: isize,
    did_input: bool,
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

    fn check_window(&self) -> Result<WindowIdentity, String> {
        self.check()?;
        let Some(ref expected) = self.target_window else {
            return Err("No target window bound. Call list_windows or focus_window first.".into());
        };
        native::verify_window_foreground(expected)?;
        Ok(expected.clone())
    }

    fn approve(&self, cmd: &A, reason: String, title: &str, index: usize) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.overlay.set_cursor_style(crate::overlay::AiCursorStyle::Paused);
        let approval = PendingApproval {
            id: index as u64,
            command: cmd.clone(),
            summary: cmd.summary(),
            reason,
            target_window: title.to_owned(),
            created_label: now_hms(),
        };
        self.tx
            .send(WorkerEvent::Approval(approval, tx))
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
        self.overlay.set_cursor_style(crate::overlay::AiCursorStyle::Working);
        if matches!(cmd, A::OpenUrl { .. } | A::OpenFolder { .. }) {
            return Ok(());
        }
        // The banner itself can take focus. Only restore the original live
        // foreground window when the app's own HUD owns focus.
        if let Some(ref win) = self.target_window {
            if win.hwnd != 0 && win.hwnd != self.hud && a11y::foreground_hwnd() == self.hud {
                use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::SetForegroundWindow};
                let _ = unsafe { SetForegroundWindow(HWND(win.hwnd as *mut _)) };
            }
        }
        self.check_window()?;
        if foreground_window_title() != title {
            return Err("Window title changed during approval".into());
        }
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
                    && !matches!(c, A::InspectUi | A::ListWindows | A::Stop | A::ClearOverlay)
            });
        if acting_session {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
            };
            let (sw, sh) = unsafe {
                (
                    GetSystemMetrics(SM_CXSCREEN).max(1),
                    GetSystemMetrics(SM_CYSCREEN).max(1),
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
            if acting_session {
                use crate::overlay::AiCursorStyle as Style;
                self.overlay.set_cursor_style(match &cmd {
                    A::ClickTarget{..} | A::ClickElement{..} | A::FocusWindow{..} => Style::Search,
                    A::OpenApp{..} | A::OpenUrl{..} => Style::Loading,
                    A::OpenFolder{..} => Style::Busy,
                    _ => Style::Working,
                });
            }
            let result = self.step(cmd, step, count > 1, &mut tree, trace);
            trace.step_end_ms.push(trace.t0.elapsed().as_secs_f64()*1000.);
            match result {
                Ok(note) => notes.push(note),
                Err(e) => {
                    if acting_session { self.overlay.pointer_result(false); }
                    return Err(format!("Step {step}/{count} · {e}"));
                }
            }
        }
        if acting_session { self.overlay.pointer_result(true); }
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
        tree: &mut String,
        trace: &mut TraceTimestamps,
    ) -> Result<String, String> {
        self.check()?;
        let cmd = match cmd {
            A::OpenUrl { url } => A::OpenUrl {
                url: crate::native::checked_url(&url)?,
            },
            A::Hotkey { keys, window_id } => {
                let norm: Vec<String> = keys.iter().map(|k| k.trim().to_ascii_lowercase()).collect();
                let has = |name: &str| norm.iter().any(|k| k == name);
                let is_ctrl = has("ctrl") || has("control");
                let is_alt = has("alt") || has("menu");
                if norm.len() == 2 && is_ctrl && (has("w") || has("f4")) {
                    A::CloseTab
                } else if norm.len() == 2 && is_alt && has("f4") {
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
        if matches!(cmd, A::ListWindows) {
            let windows = native::list_windows()?;
            let count = windows.len();
            *tree = native::format_window_list_for_model(&windows);
            // Enumeration is never proof of user intent.
            trace.t5_verified = Some(Instant::now());
            return Ok(format!("Listed {count} visible windows"));
        }
        if matches!(cmd, A::InspectUi) {
            let win = self.check_window()?;
            let (title, els) = a11y::request_scan()
                .recv_timeout(Duration::from_secs(3))
                .map_err(|_| "UI scan timed out")??;
            self.check_window()?;
            let count = els.len();
            *tree = a11y::format_ui_tree_for_model_with_window(&title, Some(&win), &els);
            let _ = self.tx.send(WorkerEvent::Scan(title, els));
            trace.t5_verified = Some(Instant::now());
            return Ok(format!("Scanned {count} controls"));
        }

        // Bind explicit window_id if supplied on TypeText / Hotkey.
        if let A::TypeText { window_id: Some(ref wid), .. }
        | A::Hotkey { window_id: Some(ref wid), .. } = cmd
        {
            if !wid.trim().is_empty() {
                let verified = native::verify_window_id_foreground(wid)?;
                self.target_window = Some(verified);
            }
        }

        let local = matches!(
            cmd,
            A::OpenApp { .. }
                | A::OpenFolder { .. }
                | A::OpenUrl { .. }
                | A::FocusWindow { .. }
                | A::NewTab
                | A::CloseTab
                | A::CloseWindow { .. }
                | A::BrowserSearch { .. }
        );
        let acting = self.mode == ControlMode::ActWithGuardrails && !cmd.is_guide_only();
        if acting && !local {
            self.check_window()?;
        }
        let resolve = || match &cmd {
            A::ClickElement { element_id } => a11y::resolve_element(*element_id).map(Some),
            A::ClickTarget { name } => a11y::resolve_target(name).map(Some),
            _ => Ok(None),
        };
        let mut el = resolve()?;
        // If Gemini sent raw click(x, y) straight onto static text inside a clickable button,
        // link, menu item, or Chrome profile card, snap to the enclosing clickable control.
        if acting && el.is_none() {
            if let A::Click { x, y, .. } | A::DoubleClick { x, y, .. } = &cmd {
                if let Some(ref win) = self.target_window {
                    let (sw, sh) = self.capture.screen_size();
                    let (px, py) = norm_to_screen(*x, *y, sw, sh);
                    if let Ok(Some(promoted)) = a11y::snap_point_to_clickable(win.hwnd, px, py) {
                        el = Some(promoted);
                    }
                }
            }
        }
        let effective = if let Some(target) = &el {
            let (x, y) = target.center();
            match &cmd {
                A::DoubleClick { .. } => A::DoubleClick {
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
        let mut editable_focus = None;
        if acting {
            let title = foreground_window_title();
            let risk = assess_risk(&effective, &title, el.as_ref());
            if matches!(cmd, A::OpenUrl { .. })
                || (self.confirm && risk.level == RiskLevel::HighRisk)
            {
                self.approve(&effective, risk.reason, &title, index)?;
                if let Some(el) = el.as_ref() {
                    let current = resolve()?.ok_or("Control disappeared during approval")?;
                    if el.name != current.name
                        || el.role != current.role
                        || el.center() != current.center()
                    {
                        return Err("Target changed during approval".into());
                    }
                }
            }
            if matches!(cmd, A::TypeText { .. }) {
                let target_win = self.check_window()?;
                let focus_point = if batch { self.last_point } else { None };
                editable_focus = Some(a11y::wait_for_editable_focus(
                    &target_win,
                    focus_point,
                    Duration::from_millis(350),
                )?);
            }
            if !local {
                self.check_window()?;
            }
            self.capture.trigger_burst(Duration::from_millis(1500));
        }
        self.check()?;
        let result = execute_command(
            &effective,
            self.mode,
            self.speed,
            &self.overlay,
            &self.guard,
            self.target_window.as_ref(),
            batch,
            el.as_ref(),
            editable_focus.as_ref(),
        );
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
            a11y::invalidate_cache();
            self.capture.request_fresh_frame();
            self.capture.trigger_burst(Duration::from_millis(1500));
            tree.clear();
            if let Some(new_win) = result.new_window {
                self.target_window = Some(new_win);
            }
        }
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
    fn failure_drains_queue_and_locks_unbound_input() {
        let mut d = Dispatch::default();
        let make_job = |cmd: A| Job {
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
        let cmds = parse_skydive_commands(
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
            RiskLevel::HighRisk
        );
    }
}
