//! Reviewed proposals are separate from executable jobs. Only matching worker
//! completions may advance the cursor. A plan is never a queue of inputs.
use super::*;
use crate::inference::{self, PlanProposal, PlannedStep, RouteTier};
use crate::task_state::HiccupKind;
const SOURCE: &str = "Reviewed plan";
const MAX_REPLANS: u8 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepState {
    Ready,
    Running,
    Review,
    ConfirmResult,
    Blocked,
}

pub(super) struct Plan {
    /// The originating instruction, kept in memory only for worker authorization.
    pub(super) request: String,
    goal: String,
    pub(super) web: Option<crate::agent::WebGoal>,
    pub(super) launch_search: bool,
    pub(super) navigation: Option<crate::agent::Goal>,
    target: Option<WindowIdentity>,
    guard: InputGuard,
    at: Instant,
    pub(super) proposal: Option<PlanProposal>,
    state: StepState,
    remote: bool,
    note: String,
    snapshot: Option<String>,
    replan_count: u8,
    completed_steps: Vec<String>,
    last_observation: Option<String>,
}

fn is_read_only_observation(cmd: &ActionCommand) -> bool {
    matches!(
        cmd,
        A::InspectUi | A::InspectPage { .. } | A::DomInspect | A::ListWindows
    )
}

fn is_private_planning_text(goal_redacted: &str, raw_text: &str) -> bool {
    goal_redacted.contains("[redacted")
        || goal_redacted.contains("[window-id]")
        || raw_text.contains(['@', '\\'])
        || [
            "password",
            "passcode",
            "secret",
            "credit card",
            "api key",
            "bearer ",
            "token",
            "http:",
            "https:",
        ]
        .iter()
        .any(|k| raw_text.to_ascii_lowercase().contains(k))
}

fn format_plan_pill_status(
    state: StepState,
    proposal: Option<&PlanProposal>,
    idx: usize,
) -> String {
    let Some(list) = proposal else {
        return "Planning next step…".into();
    };
    let total = list.steps.len().max(1);
    let step_num = (idx + 1).min(total);
    match state {
        StepState::ConfirmResult => format!("Confirm step {step_num}/{total}"),
        StepState::Review | StepState::Blocked => format!("Review step {step_num}/{total}"),
        StepState::Ready | StepState::Running => {
            let summary = list
                .steps
                .get(idx)
                .or_else(|| list.steps.last())
                .map(|s| s.command.summary())
                .unwrap_or_else(|| "Working…".into());
            let raw = format!("Step {step_num}/{total} · {summary}");
            if raw.chars().count() > 30 {
                let mut out: String = raw.chars().take(29).collect();
                out.push('…');
                out
            } else {
                raw
            }
        }
    }
}

fn should_trigger_post_done_replan(
    can_continue: bool,
    remote: bool,
    replan_count: u8,
    needs_replan: bool,
) -> bool {
    can_continue && remote && replan_count < MAX_REPLANS && needs_replan
}

fn is_no_progress_replan(proposal: &PlanProposal, completed_steps: &[String]) -> bool {
    proposal.steps.len() == 1
        && is_read_only_observation(&proposal.steps[0].command)
        && completed_steps
            .last()
            .is_some_and(|last| last == &proposal.steps[0].command.summary())
}

pub(super) fn step_requires_manual_gate(cmd: &ActionCommand, title: &str) -> bool {
    crate::safety::assess_risk(cmd, title, None).level == crate::protocol::RiskLevel::HighRisk
        || matches!(
            cmd,
            A::DrawPicture { .. }
                | A::EditPicture { .. }
                | A::BlenderTask { .. }
                | A::BlenderGeneral
                | A::SelectChromeProfile { .. }
                | A::CloseWindow { .. }
                | A::DomType {
                    submit: Some(true),
                    ..
                }
                | A::ClearLastText
                | A::ExcelClearLast
                | A::ExcelClearRange { .. }
                | A::ExcelCutRange { .. }
                | A::DragBetween { .. }
        )
}

pub(super) fn classify(error: &str) -> HiccupKind {
    let s = error.to_ascii_lowercase();
    if s.contains("dialog") {
        HiccupKind::ModalDialog
    } else if s.contains("profile") {
        HiccupKind::ProfilePicker
    } else if s.contains("snapshot") {
        HiccupKind::StaleSnapshot
    } else if s.contains("focus") || s.contains("window") {
        HiccupKind::FocusLost
    } else {
        HiccupKind::ControlAmbiguous
    }
}
impl Plan {
    fn install(&mut self, p: PlanProposal, tracker: &mut crate::task_state::TaskReconciler) {
        tracker.start_goal(
            &self.goal,
            self.target.as_ref().map(|w| w.process.as_str()),
            self.target.as_ref().map(|w| w.window_id.as_str()),
            p.steps
                .iter()
                .map(|s| action_label(std::slice::from_ref(&s.command)))
                .collect(),
        );
        self.proposal = Some(p);
        self.note = "Review each proposed action. Only verified steps advance.".into();
    }
    #[allow(dead_code)]
    fn finish(
        &mut self,
        tracker: &mut crate::task_state::TaskReconciler,
        verified: bool,
        attempted: bool,
        target: Option<&WindowIdentity>,
        message: &str,
        completed: bool,
    ) {
        self.finish_with_policy(tracker, verified, attempted, target, message, completed, false);
    }

    fn finish_with_policy(
        &mut self,
        tracker: &mut crate::task_state::TaskReconciler,
        verified: bool,
        attempted: bool,
        target: Option<&WindowIdentity>,
        message: &str,
        completed: bool,
        safe_auto_continue: bool,
    ) {
        let snap = message.lines().find_map(|line| {
            if !line.starts_with("<untrusted_") {
                return None;
            }
            let id = line.split_once("snapshot_id=\"")?.1.split_once('"')?.0;
            (id.starts_with("uia:") || id.starts_with("dom:")).then(|| id.to_owned())
        });
        if verified {
            self.state = StepState::Ready;
            self.snapshot = snap;
            tracker.record_step_result("", true, self.snapshot.as_deref());
            if let Some(w) = target {
                self.target = Some(w.clone());
                tracker.bind(w);
            }
            self.note = "Verified. Review the next step.".into();
            self.at = Instant::now();
        } else if completed && attempted && target.is_some() && safe_auto_continue {
            tracker.record_completed_unverified("");
            self.state = StepState::Ready;
            if let Some(w) = target {
                self.target = Some(w.clone());
                tracker.bind(w);
            }
            self.snapshot = None;
            self.at = Instant::now();
            self.note = "Action sent cleanly. Continuing…".into();
        } else if completed && attempted && target.is_some() {
            // The worker accepted the action but has no proof of its effect.
            // Only the user can advance this step. Never dispatch it a second time.
            self.state = StepState::ConfirmResult;
            self.target = target.cloned();
            self.snapshot = None;
            self.at = Instant::now();
            self.note = "Check the app. If this step succeeded, confirm its result to continue. Otherwise discard the task.".into();
        } else {
            let retry = tracker.record_hiccup(classify(message), "Recheck the current step");
            self.state = if attempted || !retry {
                StepState::Blocked
            } else {
                StepState::Review
            };
            self.note = if attempted {
                "Input may have occurred. Check the result and discard this plan before issuing new input.".into()
            } else if !retry {
                "Retry limit reached. Discard the plan and start again.".into()
            } else {
                format!(
                    "Paused. Resolve the issue and review the same step. {}",
                    message
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(145)
                        .collect::<String>()
                )
            };
        }
    }
}

// Automatic steps that resolve their target afresh can tolerate a changed
// caption. Never silently carry coordinates, text insertion, or a snapshot
// across what may be a different page or document.
pub(super) fn title_requires_review(cmd: &A, old: &WindowIdentity, live: &WindowIdentity) -> bool {
    if old.title == live.title || cmd.is_guide_only() {
        return false;
    }
    if step_requires_manual_gate(cmd, &live.title)
        || is_sensitive_visual_target(&live.process, &live.title, "")
    {
        return true;
    }
    if crate::inference::is_complex_visual_app(&live.process)
        && old.pid == live.pid
        && old.create_time == live.create_time
    {
        return false;
    }
    !matches!(
        cmd,
        A::ClickTarget { .. }
            | A::NewTab
            | A::BrowserSearch { .. }
            | A::OpenSearchResult { .. }
            | A::ManageWindow { .. }
            | A::FocusWindow { .. }
    )
}

// The HUD temporarily owns focus during manual review. Resolve the current
// title from the original live window, never from the cached HUD observation.
fn live_target(
    expected: &WindowIdentity,
    hud: isize,
    last: Option<&WindowIdentity>,
) -> Option<WindowIdentity> {
    let live = if a11y::foreground_hwnd() == hud {
        let old = last.filter(|w| w.window_id == expected.window_id)?;
        native::window_identity(windows::Win32::Foundation::HWND(old.hwnd as *mut _))?
    } else {
        native::foreground_identity()?
    };
    if live.window_id == expected.window_id && live.process == expected.process {
        return Some(live);
    }
    // Follow same-PID child/editor windows on non-browser, non-protected apps
    // (e.g. AutoCAD [Start] -> Select template -> Drawing1.dwg, CapCut Home -> Editor).
    if !native::is_browser_process(&expected.process)
        && !crate::safety::targets::protected_app(&expected.process)
        && live.pid == expected.pid
        && live.create_time == expected.create_time
        && live.process == expected.process
    {
        return Some(live);
    }
    None
}

impl QuickShotApp {
    fn pause_plan(&mut self, reason: &str) {
        if let Some(p) = self.dispatch.plan.as_mut() {
            p.state = StepState::Review;
            p.note = reason.to_owned();
            if self.mini_pill {
                self.expand(&self.ctx.clone());
            }
            self.active_tab = Tab::Brain;
            self.show_toast(reason);
        }
    }

    fn confirm_plan_result(&mut self) {
        let Some(p) = self.dispatch.plan.as_ref() else {
            return;
        };
        if p.state != StepState::ConfirmResult
            || p.guard.stopped()
            || self.config.control_mode != ControlMode::ActWithGuardrails
            || self.session_state != SessionState::Live
            || !self.workflow_idle()
            || self.dispatch.pending_dialog.is_some()
            || self.needs_profile()
            || self.dispatch.failed_lock_reason.is_some()
            || crate::brain::workflow::active()
            || p.at.elapsed() > Duration::from_secs(180)
        {
            self.show_toast("Resolve the current blocker before confirming a result.");
            return;
        }
        let Some(target) = p.target.as_ref().and_then(|w| {
            live_target(w, self.hud_hwnd, self.last_external_window.as_ref())
                .filter(|live| live.title == w.title)
        }) else {
            self.show_toast("Return to the same app and document before confirming the result.");
            return;
        };
        self.dispatch.task_state.record_user_confirmation();
        self.dispatch.task_state.bind(&target);
        if self.dispatch.task_state.done() {
            self.action_feedback("You confirmed the final step.");
            self.discard_plan();
        } else if let Some(p) = self.dispatch.plan.as_mut() {
            p.state = StepState::Ready;
            p.target = Some(target);
            p.at = Instant::now();
            p.note = "You confirmed the previous step. Continue with the next action.".into();
        }
    }

    fn capture_planning_screenshot(&self, target: Option<&WindowIdentity>) -> Option<String> {
        let is_sensitive_win = |w: &WindowIdentity| {
            is_sensitive_visual_target(&w.process, &w.title, "")
                || crate::safety::targets::custom_text(&w.process, &w.title)
        };
        if target.is_some_and(is_sensitive_win) {
            return None;
        }
        if native::foreground_identity().is_some_and(|fg| is_sensitive_win(&fg)) {
            return None;
        }
        self.capture.latest_jpeg_base64()
    }

    fn capture_fresh_planning_screenshot(&self, target: Option<&WindowIdentity>) -> Option<String> {
        let is_sensitive_win = |w: &WindowIdentity| {
            is_sensitive_visual_target(&w.process, &w.title, "")
                || crate::safety::targets::custom_text(&w.process, &w.title)
        };
        if target.is_some_and(is_sensitive_win) {
            return None;
        }
        if native::foreground_identity().is_some_and(|fg| is_sensitive_win(&fg)) {
            return None;
        }
        self.capture.fresh_jpeg_base64()
    }

    pub(in crate::ui) fn active_plan_pill_status(&self) -> Option<String> {
        let p = self.dispatch.plan.as_ref()?;
        Some(format_plan_pill_status(
            p.state,
            p.proposal.as_ref(),
            self.dispatch.task_state.index(),
        ))
    }

    pub(in crate::ui) fn discard_plan(&mut self) {
        self.dispatch.direct_at = None;
        if let Some(p) = self.dispatch.plan.take() {
            p.guard.cancel();
        }
        self.brain.discard_plan();
        self.dispatch.task_state.clear();
    }
    pub(in crate::ui) fn plan_goal(
        &mut self,
        text: &str,
        window: Option<WindowIdentity>,
        guard: InputGuard,
        at: Instant,
    ) -> bool {
        let art = crate::creative::kind(text, window.as_ref().map(|w| w.process.as_str()))
            .filter(|_| self.config.planner_enabled && self.brain.is_planner_ready());
        let web = crate::agent::web(text);
        let navigation = crate::agent::parse(text);
        let sequence = inference::local_sequence(text);
        if web.is_none()
            && sequence.is_none()
            && navigation.is_none()
            && art.is_none()
            && !inference::looks_multi_step(text)
            && inference::listing_request(text).is_none()
        {
            return false;
        }
        if text.trim_end().ends_with('?') || text.chars().any(char::is_control) || text.len() > 400
        {
            self.show_toast("Use a short, explicit multi-step request.");
            return true;
        }
        if !self.workflow_idle()
            || self.session_state != SessionState::Live
            || self.dispatch.pending_dialog.is_some()
            || guard.stopped()
            || at.elapsed() > Duration::from_secs(25)
            || crate::brain::workflow::active()
        {
            self.show_toast("Finish the current action or dialog before planning.");
            return true;
        }
        if self.dispatch.plan.is_some() {
            self.show_toast("Finish or discard the current plan in Brain.");
            return true;
        }
        let mut plan = Plan {
            web,
            launch_search: sequence.is_some(),
            navigation: navigation.clone(),
            goal: crate::brain::redact_text(text, 400),
            request: text.to_owned(),
            target: window,
            guard,
            at: Instant::now(),
            proposal: None,
            state: StepState::Ready,
            remote: false,
            note: "Planning…".into(),
            snapshot: None,
            replan_count: 0,
            completed_steps: Vec::new(),
            last_observation: None,
        };
        let route = inference::route_request(
            text,
            sequence,
            self.config.planner_enabled,
            self.brain.is_planner_ready(),
            self.gemini.is_connected(),
        );
        if let Some(task) = web {
            if !plan
                .target
                .as_ref()
                .is_some_and(|w| native::is_browser_process(&w.process))
            {
                self.show_toast("Focus the browser tab first.");
                return true;
            }
            let command = task.command();
            plan.install(
                PlanProposal {
                    rationale: "Verify the active browser tab before each action.".into(),
                    steps: vec![PlannedStep {
                        description: command.summary(),
                        command,
                    }],
                    needs_replan: false,
                },
                &mut self.dispatch.task_state,
            );
        } else if let Some(nav) = navigation {
            if plan.target.is_none() {
                self.show_toast("Focus the app before asking for its tools.");
                return true;
            }
            let command = if nav.locate {
                A::InspectUi
            } else {
                A::ClickTarget {
                    name: nav.path.last().unwrap().clone(),
                }
            };
            plan.install(
                PlanProposal {
                    rationale: "Inspect the active app and verify each navigation change.".into(),
                    steps: vec![PlannedStep {
                        description: plan.goal.clone(),
                        command,
                    }],
                    needs_replan: false,
                },
                &mut self.dispatch.task_state,
            );
        } else if let Some(result) = inference::listing_request(text) {
            let cmd = match result {
                Ok(c) => c,
                Err(e) => {
                    self.show_toast(e);
                    return true;
                }
            };
            if !plan
                .target
                .as_ref()
                .is_some_and(|w| native::is_browser_process(&w.process))
            {
                self.show_toast("Focus the browser for this product search first.");
                return true;
            }
            plan.install(
                PlanProposal {
                    rationale: "Open the search with the requested price and sort parameters. Check the displayed results.".into(),
                    steps: vec![PlannedStep {
                        command: cmd,
                        description: plan.goal.clone(),
                    }],
                    needs_replan: false,
                },
                &mut self.dispatch.task_state,
            );
        } else if !route.local_commands.is_empty() {
            let steps = route
                .local_commands
                .into_iter()
                .map(|command| PlannedStep {
                    description: command.summary(),
                    command,
                })
                .collect();
            plan.install(
                PlanProposal {
                    rationale: "Local commands. Confirm the opened browser before searching."
                        .into(),
                    steps,
                    needs_replan: false,
                },
                &mut self.dispatch.task_state,
            );
        } else if art.is_some() || route.tier == RouteTier::Planner {
            if is_private_planning_text(&plan.goal, text) {
                self.show_toast("Leave private data out of planning requests.");
                return true;
            }
            plan.remote = true;
            self.dispatch.task_state.start_goal(
                &plan.goal,
                plan.target.as_ref().map(|w| w.process.as_str()),
                None,
                vec!["Review proposal".into()],
            );
            let context = plan
                .target
                .as_ref()
                .map(|w| self.brain.experience.recall(w, text))
                .unwrap_or_default();
            // Send only redacted observations that still belong to this document.
            let snapshot = plan.target.as_ref().and_then(a11y::planning_snapshot);
            plan.snapshot = snapshot.as_ref().map(|(id, _)| id.clone());
            if let Err(e) = if let Some(kind) = art {
                self.brain.request_art(kind, &plan.goal, &self.ctx)
            } else {
                let screenshot_b64 = self.capture_planning_screenshot(plan.target.as_ref());
                self.brain.request_plan_with_image(
                    plan.goal.clone(),
                    self.dispatch.task_state.context_summary(),
                    context,
                    snapshot.map(|(_, summary)| summary),
                    screenshot_b64,
                    &self.ctx,
                )
            } {
                self.dispatch.task_state.clear();
                self.show_toast(e);
                return true;
            }
        } else {
            if route.tier == RouteTier::VoiceLive {
                return false;
            }
            self.show_toast("Connect Live or enable the Brain planner for a multi-step task.");
            return true;
        }
        self.dispatch.direct_at = None;
        let stay_compact = art.is_none()
            && self.config.control_mode == ControlMode::ActWithGuardrails
            && (plan.remote
                || plan
                    .proposal
                    .as_ref()
                    .and_then(|p| p.steps.first())
                    .is_some_and(|s| {
                        let title = plan.target.as_ref().map(|w| w.title.as_str()).unwrap_or("");
                        !step_requires_manual_gate(&s.command, title)
                    }));
        self.dispatch.plan = Some(plan);
        if !stay_compact {
            if self.mini_pill {
                self.expand(&self.ctx.clone());
            }
            self.active_tab = Tab::Brain;
        }
        true
    }

    pub(in crate::ui) fn plan_open_goal(
        &mut self,
        text: &str,
        window: Option<WindowIdentity>,
        guard: InputGuard,
        at: Instant,
    ) -> bool {
        if !self.config.planner_enabled || !self.brain.is_planner_ready() {
            return false;
        }
        let trimmed = text.trim();
        if trimmed.is_empty()
            || trimmed.ends_with('?')
            || trimmed.chars().any(char::is_control)
            || trimmed.len() > 400
        {
            self.show_toast("Use a short, explicit goal without control characters.");
            return true;
        }
        if !self.workflow_idle()
            || self.session_state != SessionState::Live
            || self.dispatch.pending_dialog.is_some()
            || guard.stopped()
            || at.elapsed() > Duration::from_secs(25)
            || crate::brain::workflow::active()
        {
            self.show_toast("Finish the current action or dialog before planning.");
            return true;
        }
        if self.dispatch.plan.is_some() {
            self.show_toast("Finish or discard the current plan in Brain.");
            return true;
        }
        let goal = crate::brain::redact_text(trimmed, 400);
        if is_private_planning_text(&goal, trimmed) {
            self.show_toast("Leave private data out of planning requests.");
            return true;
        }
        let mut plan = Plan {
            web: None,
            launch_search: false,
            navigation: None,
            goal,
            request: trimmed.to_owned(),
            target: window,
            guard,
            at: Instant::now(),
            proposal: None,
            state: StepState::Ready,
            remote: true,
            note: "Planning…".into(),
            snapshot: None,
            replan_count: 0,
            completed_steps: Vec::new(),
            last_observation: None,
        };
        self.dispatch.task_state.start_goal(
            &plan.goal,
            plan.target.as_ref().map(|w| w.process.as_str()),
            None,
            vec!["Review proposal".into()],
        );
        let context = plan
            .target
            .as_ref()
            .map(|w| self.brain.experience.recall(w, trimmed))
            .unwrap_or_default();
        let snapshot = plan.target.as_ref().and_then(a11y::planning_snapshot);
        plan.snapshot = snapshot.as_ref().map(|(id, _)| id.clone());
        let screenshot_b64 = self.capture_planning_screenshot(plan.target.as_ref());
        if let Err(e) = self.brain.request_plan_with_image(
            plan.goal.clone(),
            self.dispatch.task_state.context_summary(),
            context,
            snapshot.map(|(_, summary)| summary),
            screenshot_b64,
            &self.ctx,
        ) {
            self.dispatch.task_state.clear();
            self.show_toast(e);
            return true;
        }
        self.dispatch.direct_at = None;
        self.dispatch.plan = Some(plan);
        if self.config.control_mode != ControlMode::ActWithGuardrails {
            if self.mini_pill {
                self.expand(&self.ctx.clone());
            }
            self.active_tab = Tab::Brain;
        }
        true
    }

    fn request_replan(&mut self, note: &str) -> bool {
        if !self.config.planner_enabled
            || !self.brain.is_planner_ready()
            || self.session_state != SessionState::Live
            || self.config.control_mode != ControlMode::ActWithGuardrails
        {
            return false;
        }
        let Some(plan) = self.dispatch.plan.as_mut() else {
            return false;
        };
        if !plan.remote || plan.replan_count >= MAX_REPLANS || plan.guard.stopped() {
            return false;
        }
        let fresh_snapshot = plan.target.as_ref().and_then(a11y::planning_snapshot);
        let snapshot_summary = if let Some((id, summary)) = fresh_snapshot {
            plan.snapshot = Some(id);
            Some(summary)
        } else {
            plan.last_observation.clone()
        };
        let mut context_parts = Vec::new();
        if let Some(w) = plan.target.as_ref() {
            let recalled = self.brain.experience.recall(w, &plan.request);
            if !recalled.is_empty() {
                context_parts.push(recalled);
            }
        }
        if !plan.completed_steps.is_empty() {
            let recent: Vec<&str> = plan
                .completed_steps
                .iter()
                .rev()
                .take(8)
                .rev()
                .map(String::as_str)
                .collect();
            context_parts.push(format!("Completed steps: {}", recent.join(" -> ")));
        }
        let clean_note = crate::brain::redact_text(note, 200);
        if !clean_note.is_empty() {
            context_parts.push(clean_note);
        }
        let context = context_parts.join(" | ");
        let goal = plan.goal.clone();
        let target_copy = plan.target.clone();
        let task_summary = self.dispatch.task_state.context_summary();
        let screenshot_b64 = self.capture_fresh_planning_screenshot(target_copy.as_ref());
        if self
            .brain
            .request_plan_with_image(
                goal,
                task_summary,
                context,
                snapshot_summary,
                screenshot_b64,
                &self.ctx,
            )
            .is_err()
        {
            return false;
        }
        let Some(plan) = self.dispatch.plan.as_mut() else {
            return false;
        };
        plan.replan_count = plan.replan_count.saturating_add(1);
        plan.proposal = None;
        plan.state = StepState::Ready;
        plan.at = Instant::now();
        plan.note = "Observing updated window and planning next steps…".into();
        true
    }

    fn dispatch_next_plan_step(&mut self, manual: bool) -> bool {
        let idx = self.dispatch.task_state.index();
        let Some((cmd, mut target, guard)) = self.dispatch.plan.as_ref().and_then(|p| {
            if !(p.state == StepState::Ready || (manual && p.state == StepState::Review)) {
                return None;
            }
            let step = p.proposal.as_ref()?.steps.get(idx)?;
            Some((step.command.clone(), p.target.clone(), p.guard.clone()))
        }) else {
            return false;
        };
        if guard.stopped() {
            self.discard_plan();
            return false;
        }
        if crate::brain::workflow::active()
            || self.session_state != SessionState::Live
            || self.config.control_mode != ControlMode::ActWithGuardrails
            || !self.workflow_idle()
        {
            self.pause_plan(
                "Finish the current action and resume the session before reviewing this step.",
            );
            return false;
        }
        if self.dispatch.pending_dialog.is_some() || self.needs_profile() {
            self.pause_plan("Resolve the dialog or profile choice first.");
            return false;
        }
        if matches!(cmd, A::BrowserSearch { .. } | A::OpenUrl { .. })
            && !target
                .as_ref()
                .is_some_and(|w| native::is_browser_process(&w.process))
        {
            self.discard_plan();
            self.show_toast(
                "The reviewed target must be a browser. Start again from the intended tab.",
            );
            return false;
        }
        if !matches!(cmd, A::OpenApp { .. } | A::ListWindows) {
            let Some((old, live)) = target.as_ref().and_then(|w| {
                live_target(w, self.hud_hwnd, self.last_external_window.as_ref())
                    .map(|current| (w, current))
            }) else {
                self.pause_plan(
                    "Return to the original window, then review the paused step in Brain.",
                );
                return false;
            };
            if title_requires_review(&cmd, old, &live) && !manual {
                self.pause_plan(
                    "The document may have changed. Review the target before continuing.",
                );
                return false;
            }
            target = Some(live);
        }
        if self.dispatch.failed_lock_reason.is_some() && !allowed_during_failure_lock(&cmd) {
            self.pause_plan(
                "Reverify focus and inspect the window before reviewing the step again.",
            );
            return false;
        }
        self.submit_plan_step(SOURCE.into(), cmd, target, guard, manual);
        let active = self
            .dispatch
            .active
            .as_ref()
            .is_some_and(|j| j.source == SOURCE);
        if active {
            if let Some(p) = self.dispatch.plan.as_mut() {
                p.state = StepState::Running;
            }
        } else {
            // Admission failed before a worker was started. Retrying on each UI
            // frame would flood both window verification and failure messages.
            self.pause_plan("Step not dispatched. Check the activity log, then review the step.");
        }
        active
    }

    pub(in crate::ui) fn poll_plan(&mut self) {
        if self
            .dispatch
            .direct_at
            .is_some_and(|at| at.elapsed() > Duration::from_secs(30))
            && self.dispatch.active.is_none()
        {
            self.dispatch.task_state.clear();
            self.dispatch.direct_at = None;
        }
        let Some(plan) = self.dispatch.plan.as_mut() else {
            return;
        };
        if plan.guard.stopped()
            || (plan.remote && !self.config.planner_enabled)
            || (plan.state != StepState::Running && plan.at.elapsed() > Duration::from_secs(180))
        {
            self.discard_plan();
            return;
        }
        let mut just_installed = false;
        if plan.proposal.is_none() && !self.brain.planning() {
            if let Some(p) = self.brain.take_plan() {
                let p = match crate::creative::validate_goal(&plan.goal, p) {
                    Ok(p) => p,
                    Err(e) => {
                        self.discard_plan();
                        self.show_toast(&e);
                        return;
                    }
                };
                if p.steps.iter().enumerate().any(|(i, s)| {
                    inference::snapshot_ref(&s.command)
                        .is_some_and(|id| i != 0 || Some(id) != plan.snapshot.as_deref())
                }) {
                    self.discard_plan();
                    self.show_toast("Plan used an unknown or future observation. Inspect again.");
                    return;
                }
                if plan.replan_count > 0 && is_no_progress_replan(&p, &plan.completed_steps) {
                    plan.replan_count = MAX_REPLANS;
                }
                plan.install(p, &mut self.dispatch.task_state);
                just_installed = true;
            } else {
                self.discard_plan();
                self.show_toast(
                    "Brain returned no usable plan. Check the provider response in Brain.",
                );
                return;
            }
        }
        let idx = self.dispatch.task_state.index();
        let next_manual_gate = self.dispatch.plan.as_ref().and_then(|p| {
            if p.state != StepState::Ready {
                return None;
            }
            let step = p.proposal.as_ref()?.steps.get(idx)?;
            let title = p.target.as_ref().map(|w| w.title.as_str()).unwrap_or("");
            Some(step_requires_manual_gate(&step.command, title))
        });
        let Some(needs_gate) = next_manual_gate else {
            return;
        };
        if just_installed
            && (needs_gate || self.config.control_mode != ControlMode::ActWithGuardrails)
        {
            if self.mini_pill {
                self.expand(&self.ctx.clone());
            }
            self.active_tab = Tab::Brain;
            return;
        }
        if !needs_gate
            && self.workflow_idle()
            && self.session_state == SessionState::Live
            && self.config.control_mode == ControlMode::ActWithGuardrails
            && self.dispatch.pending_dialog.is_none()
            && !self.needs_profile()
            && !crate::brain::workflow::active()
            && !crate::safety::is_takeover_triggered()
        {
            self.dispatch_next_plan_step(false);
        } else if needs_gate && self.mini_pill && self.session_state == SessionState::Live {
            self.expand(&self.ctx.clone());
            self.active_tab = Tab::Brain;
        }
    }
    pub(in crate::ui) fn render_plan(&mut self, ui: &mut egui::Ui) {
        let Some(p) = self.dispatch.plan.as_ref() else {
            return;
        };
        let idx = self.dispatch.task_state.index();
        ui.heading("Review task");
        ui.label(&p.goal);
        ui.label(&p.note);
        if let Some(list) = &p.proposal {
            ui.small(&list.rationale);
            for (i, s) in list.steps.iter().enumerate() {
                let status = if self.dispatch.task_state.user_confirmed(i) {
                    "Confirmed by you"
                } else if i < idx {
                    "Verified"
                } else if i == idx && p.state == StepState::ConfirmResult {
                    "Check result"
                } else if i == idx {
                    "Next"
                } else {
                    "Pending"
                };
                crate::creative::preview(ui, &s.command);
                ui.label(format!("{} · {} · {}", i + 1, status, s.command.summary()));
            }
        }
        let confirming = p.state == StepState::ConfirmResult;
        let ready = matches!(
            p.state,
            StepState::Ready | StepState::Review | StepState::ConfirmResult
        ) && p.proposal.is_some()
            && self.workflow_idle()
            && self.session_state == SessionState::Live
            && self.config.control_mode == ControlMode::ActWithGuardrails;
        let button = if confirming {
            format!("Confirm step {} succeeded", idx + 1)
        } else {
            format!("Review step {}", idx + 1)
        };
        let run = ui.add_enabled(ready, egui::Button::new(button)).clicked();
        let discard = ui
            .add_enabled(
                p.state != StepState::Running,
                egui::Button::new("Discard task"),
            )
            .clicked();
        ui.separator();
        if discard {
            self.discard_plan();
            return;
        }
        if !run {
            return;
        }
        if confirming {
            self.confirm_plan_result();
        } else {
            self.dispatch_next_plan_step(true);
        }
    }
    pub(super) fn finish_plan_step(
        &mut self,
        verified: bool,
        attempted: bool,
        target: Option<&WindowIdentity>,
        msg: &str,
        completed: bool,
        consumed_notice: bool,
    ) {
        let Some(plan) = &mut self.dispatch.plan else {
            return;
        };
        if plan.state != StepState::Running {
            return;
        }
        if plan.guard.stopped()
            || msg.to_ascii_lowercase().contains("approval denied")
            || msg.to_ascii_lowercase().contains("approval expired")
        {
            self.discard_plan();
            return;
        }
        if plan.navigation.is_some() || plan.web.is_some() {
            let detail = msg
                .lines()
                .next()
                .unwrap_or("Could not verify navigation")
                .to_string();
            // Finished jobs share the dispatch guard. Cancelling it here
            // would turn every pre-input navigation miss into a global stop.
            self.dispatch.plan = None;
            self.dispatch.task_state.clear();
            self.brain.discard_plan();
            self.action_feedback(&detail);
            return;
        }
        let prev_idx = self.dispatch.task_state.index();
        let (prev_cmd, prev_summary, was_needs_replan, was_remote) = {
            let p = self.dispatch.plan.as_ref().unwrap();
            let step = p.proposal.as_ref().and_then(|q| q.steps.get(prev_idx));
            (
                step.map(|s| s.command.clone()),
                step.map(|s| s.command.summary()),
                p.proposal.as_ref().is_some_and(|q| q.needs_replan),
                p.remote,
            )
        };
        let refreshed = if completed && attempted && !verified {
            target.and_then(|w| live_target(w, self.hud_hwnd, self.last_external_window.as_ref()))
        } else {
            None
        };
        let effective_win = refreshed.as_ref().or(target);
        let step_is_gated = prev_cmd.as_ref().is_some_and(|cmd| {
            let title = effective_win.map(|w| w.title.as_str()).unwrap_or("");
            let proc_name = effective_win.map(|w| w.process.as_str()).unwrap_or("");
            step_requires_manual_gate(cmd, title)
                || is_sensitive_visual_target(proc_name, title, "")
        });
        let safe_auto_continue = completed
            && attempted
            && !verified
            && refreshed.is_some()
            && !step_is_gated
            && self.config.control_mode == ControlMode::ActWithGuardrails
            && !crate::safety::is_takeover_triggered();
        if let Some(plan) = self.dispatch.plan.as_mut() {
            plan.finish_with_policy(
                &mut self.dispatch.task_state,
                verified,
                attempted,
                effective_win,
                msg,
                completed && refreshed.is_some(),
                safe_auto_continue,
            );
            if verified || safe_auto_continue {
                if let Some(summary) = prev_summary {
                    let entry = if verified {
                        summary
                    } else {
                        format!("{summary} (sent)")
                    };
                    plan.completed_steps.push(entry);
                    if plan.completed_steps.len() > 16 {
                        plan.completed_steps.remove(0);
                    }
                }
                if msg.contains("<untrusted_") {
                    let obs = crate::brain::redact_desktop_context(msg, 1200);
                    if !obs.is_empty() {
                        plan.last_observation = Some(obs);
                    }
                }
            }
        }
        if verified && consumed_notice {
            self.dispatch
                .task_state
                .record_step_result("Verified notice dismissal", true, None);
        }
        if self.dispatch.task_state.done() {
            let replan_count = self
                .dispatch
                .plan
                .as_ref()
                .map(|p| p.replan_count)
                .unwrap_or(MAX_REPLANS);
            if should_trigger_post_done_replan(
                verified || safe_auto_continue,
                was_remote,
                replan_count,
                was_needs_replan,
            ) && self.request_replan("Observation complete; choose next steps or return done")
            {
                return;
            }
            self.action_feedback("Reviewed steps finished. Check the requested result.");
            self.discard_plan();
        } else {
            if !attempted
                && !verified
                && was_remote
                && self
                    .dispatch
                    .plan
                    .as_ref()
                    .is_some_and(|p| p.replan_count < MAX_REPLANS)
            {
                let short_msg =
                    crate::brain::redact_text(msg.lines().next().unwrap_or_default(), 140);
                if self.request_replan(&format!("Previous step missed before input: {short_msg}")) {
                    return;
                }
            }
            let idx = self.dispatch.task_state.index();
            let auto_next = self.config.control_mode == ControlMode::ActWithGuardrails
                && self.dispatch.plan.as_ref().is_some_and(|p| {
                    p.state == StepState::Ready
                        && p.proposal
                            .as_ref()
                            .and_then(|q| q.steps.get(idx))
                            .is_some_and(|s| {
                                let title =
                                    p.target.as_ref().map(|w| w.title.as_str()).unwrap_or("");
                                !step_requires_manual_gate(&s.command, title)
                            })
                });
            if !auto_next {
                if self.mini_pill {
                    self.expand(&self.ctx.clone());
                }
                self.active_tab = Tab::Brain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reviewed_cursor_survives_modal_then_advances_only_on_verified_result() {
        let mut t = crate::task_state::TaskReconciler::default();
        let mut p = Plan {
            web: None,
            launch_search: false,
            navigation: None,
            goal: "open and inspect".into(),
            target: None,
            guard: InputGuard::default(),
            at: Instant::now(),
            proposal: None,
            state: StepState::Running,
            request: "open and inspect".into(),
            remote: true,
            note: String::new(),
            snapshot: None,
            replan_count: 0,
            completed_steps: Vec::new(),
            last_observation: None,
        };
        let list=inference::parse_plan_proposal(r#"{"steps":[{"command":{"action":"open_app","app":"paint"}},{"command":{"action":"inspect_ui"}}]}"#).unwrap();
        p.install(list.clone(), &mut t);
        p.finish(&mut t, false, false, None, "Dialog pending", false);
        assert_eq!(t.index(), 0);
        assert!(t.context_summary().unwrap().contains("modal_dialog"));
        p.finish(&mut t, true, true, None, "Paint", true);
        assert_eq!(t.index(), 1);
        p.finish(
            &mut t,
            false,
            true,
            Some(&window("Paint")),
            "Effect unknown",
            true,
        );
        assert_eq!(p.state, StepState::ConfirmResult);
        assert_eq!(t.index(), 1);
        assert!(p.snapshot.is_none());
        p.finish(&mut t, false, true, None, "Effect unknown", false);
        assert_eq!(p.state, StepState::Blocked);
        assert_eq!(t.index(), 1);
        assert_eq!(p.proposal.as_ref(), Some(&list));
        p.state = StepState::Ready;
        for _ in 0..4 {
            p.finish(&mut t, false, false, None, "Snapshot expired", false);
        }
        assert_eq!(p.state, StepState::Blocked);
        assert_eq!(t.index(), 1);
    }

    fn window(title: &str) -> WindowIdentity {
        WindowIdentity {
            window_id: "w:a:17:10".into(),
            hwnd: 10,
            pid: 17,
            create_time: 16,
            process: "notes.exe".into(),
            title: title.into(),
            is_foreground: true,
        }
    }

    #[test]
    fn only_fresh_safe_lookups_tolerate_caption_changes() {
        let original = window("Document");
        let changed = window("Document *");
        let point = A::VisualClick {
            x: 200.,
            y: 200.,
            label: "View".into(),
        };
        assert!(!title_requires_review(
            &A::ClickTarget {
                name: "View".into()
            },
            &original,
            &changed
        ));
        assert!(title_requires_review(
            &A::ClickTarget {
                name: "Delete account".into()
            },
            &original,
            &changed
        ));
        assert!(title_requires_review(&point, &original, &changed));
        assert!(!title_requires_review(&point, &original, &original));
    }

    #[test]
    fn step_requires_manual_gate_allows_safe_steps_and_gates_high_risk_and_art() {
        assert!(!step_requires_manual_gate(
            &A::OpenApp {
                app: "notepad".into()
            },
            ""
        ));
        assert!(!step_requires_manual_gate(&A::InspectUi, "Chrome"));
        assert!(!step_requires_manual_gate(
            &A::ClickTarget {
                name: "Next".into()
            },
            "Chrome"
        ));
        assert!(!step_requires_manual_gate(
            &A::DomType {
                node_id: 1,
                text: "rust".into(),
                snapshot_id: None,
                submit: Some(false),
            },
            "Chrome"
        ));
        assert!(step_requires_manual_gate(
            &A::DomType {
                node_id: 1,
                text: "rust".into(),
                snapshot_id: None,
                submit: Some(true),
            },
            "Chrome"
        ));
        assert!(step_requires_manual_gate(
            &A::DrawPicture {
                subject: "car".into(),
                strokes: String::new(),
            },
            "Paint"
        ));
        assert!(step_requires_manual_gate(
            &A::CloseWindow {
                window_id: None,
                title: Some("Notepad".into()),
            },
            "Notepad"
        ));
        assert!(step_requires_manual_gate(
            &A::ExcelClearRange {
                range: "A1:A5".into(),
                window_id: None,
            },
            "Excel"
        ));
        assert!(step_requires_manual_gate(
            &A::ClickTarget {
                name: "Delete account".into()
            },
            "Chrome"
        ));
    }

    #[test]
    fn closed_loop_replan_caps_and_pill_status_formatting() {
        assert_eq!(MAX_REPLANS, 14);
        assert_eq!(
            format_plan_pill_status(StepState::Ready, None, 0),
            "Planning next step…"
        );
        let proposal = PlanProposal {
            rationale: "Open and inspect".into(),
            steps: vec![
                PlannedStep {
                    description: "Open Notepad".into(),
                    command: A::OpenApp {
                        app: "notepad".into(),
                    },
                },
                PlannedStep {
                    description: "Inspect UI".into(),
                    command: A::InspectUi,
                },
            ],
            needs_replan: true,
        };
        let s1 = format_plan_pill_status(StepState::Running, Some(&proposal), 0);
        assert!(s1.starts_with("Step 1/2 · "));
        assert!(s1.chars().count() <= 30);
        assert_eq!(
            format_plan_pill_status(StepState::ConfirmResult, Some(&proposal), 1),
            "Confirm step 2/2"
        );
        assert_eq!(
            format_plan_pill_status(StepState::Blocked, Some(&proposal), 1),
            "Review step 2/2"
        );

        // Replan honors explicit needs_replan: true vs false and respects MAX_REPLANS = 8.
        assert!(should_trigger_post_done_replan(true, true, 0, true));
        assert!(should_trigger_post_done_replan(true, true, 7, true));
        assert!(!should_trigger_post_done_replan(true, true, MAX_REPLANS, true));
        assert!(!should_trigger_post_done_replan(true, true, 0, false));
        assert!(!should_trigger_post_done_replan(false, true, 0, true));
        assert!(!should_trigger_post_done_replan(true, false, 0, true));

        // finish_with_policy: safe_auto_continue = true advances unverified cleanly; false pauses in ConfirmResult.
        let mut t_auto = crate::task_state::TaskReconciler::default();
        let mut p_auto = Plan {
            web: None,
            launch_search: false,
            navigation: None,
            goal: "draw".into(),
            target: Some(window("Canvas")),
            guard: InputGuard::default(),
            at: Instant::now(),
            proposal: None,
            state: StepState::Running,
            request: "draw".into(),
            remote: true,
            note: String::new(),
            snapshot: None,
            replan_count: 0,
            completed_steps: Vec::new(),
            last_observation: None,
        };
        p_auto.install(proposal.clone(), &mut t_auto);
        p_auto.finish_with_policy(
            &mut t_auto,
            false,
            true,
            Some(&window("Canvas")),
            "sent",
            true,
            true,
        );
        assert_eq!(p_auto.state, StepState::Ready);
        assert_eq!(t_auto.index(), 1);
        assert!(t_auto.context_summary().unwrap().contains("unverified=1"));

        let mut t_confirm = crate::task_state::TaskReconciler::default();
        let mut p_confirm = Plan {
            web: None,
            launch_search: false,
            navigation: None,
            goal: "draw".into(),
            target: Some(window("Canvas")),
            guard: InputGuard::default(),
            at: Instant::now(),
            proposal: None,
            state: StepState::Running,
            request: "draw".into(),
            remote: true,
            note: String::new(),
            snapshot: None,
            replan_count: 0,
            completed_steps: Vec::new(),
            last_observation: None,
        };
        p_confirm.install(proposal, &mut t_confirm);
        p_confirm.finish_with_policy(
            &mut t_confirm,
            false,
            true,
            Some(&window("Canvas")),
            "sent",
            true,
            false,
        );
        assert_eq!(p_confirm.state, StepState::ConfirmResult);
        assert_eq!(t_confirm.index(), 0);

        // No-progress guard detects identical single read-only observation.
        let single_inspect = PlanProposal {
            rationale: "Re-inspect".into(),
            steps: vec![PlannedStep {
                description: "Inspect".into(),
                command: A::InspectUi,
            }],
            needs_replan: true,
        };
        assert!(is_no_progress_replan(
            &single_inspect,
            &[A::InspectUi.summary()]
        ));
        assert!(!is_no_progress_replan(
            &single_inspect,
            &[A::OpenApp { app: "notepad".into() }.summary()]
        ));
    }
}
