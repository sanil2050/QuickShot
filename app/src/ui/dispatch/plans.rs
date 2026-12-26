//! Reviewed proposals are separate from executable jobs. Only matching worker
//! completions may advance the cursor. A plan is never a queue of inputs.
use super::*;
use crate::inference::{self, PlanProposal, PlannedStep, RouteTier};
use crate::task_state::HiccupKind;
const SOURCE: &str = "Reviewed plan";

pub(super) struct Plan {
    goal: String,
    pub(super) web: Option<crate::agent::WebGoal>,
    pub(super) launch_search: bool,
    pub(super) navigation: Option<crate::agent::Goal>,
    target: Option<WindowIdentity>,
    guard: InputGuard,
    at: Instant,
    proposal: Option<PlanProposal>,
    inflight: bool,
    uncertain: bool,
    remote: bool,
    note: String,
    snapshot: Option<String>,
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
    fn finish(
        &mut self,
        tracker: &mut crate::task_state::TaskReconciler,
        verified: bool,
        attempted: bool,
        target: Option<&WindowIdentity>,
        message: &str,
    ) {
        self.inflight = false;
        let snap = message.lines().find_map(|line| {
            if !line.starts_with("<untrusted_") {
                return None;
            }
            let id = line.split_once("snapshot_id=\"")?.1.split_once('"')?.0;
            (id.starts_with("uia:") || id.starts_with("dom:")).then(|| id.to_owned())
        });
        if verified {
            self.snapshot = snap;
            tracker.record_step_result("", true, self.snapshot.as_deref());
            if let Some(w) = target {
                self.target = Some(w.clone());
                tracker.bind(w);
            }
            self.note = "Verified. Review the next step.".into();
            self.at = Instant::now();
        } else {
            let retry = tracker.record_hiccup(classify(message), "Recheck the current step");
            self.uncertain = attempted || !retry;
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

impl QuickShotApp {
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
        let art=crate::creative::kind(text,window.as_ref().map(|w|w.process.as_str())).filter(|_|self.config.planner_enabled&&self.brain.is_configured());
        let web=crate::agent::web(text);
        let navigation=crate::agent::parse(text);
        let sequence = inference::local_sequence(text);
        if web.is_none() && sequence.is_none() && navigation.is_none() && art.is_none() && !inference::looks_multi_step(text) && inference::listing_request(text).is_none() {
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
            target: window,
            guard,
            at: Instant::now(),
            proposal: None,
            inflight: false,
            uncertain: false,
            remote: false,
            note: "Planning…".into(),
            snapshot: None,
        };
        let route = inference::route_request(
            text,
            sequence,
            self.config.planner_enabled,
            self.brain.is_configured(),
            self.gemini.is_connected(),
        );
        if let Some(task)=web {
            if !plan.target.as_ref().is_some_and(|w|native::is_browser_process(&w.process)) {
                self.show_toast("Focus the browser tab first.");
                return true;
            }
            let command = task.command();
            plan.install(PlanProposal{rationale:"Verify the active browser tab before each action.".into(),steps:vec![PlannedStep{description:command.summary(),command}]},&mut self.dispatch.task_state);
        } else if let Some(nav)=navigation {
            if plan.target.is_none(){self.show_toast("Focus the app before asking for its tools.");return true}
            let command=if nav.locate{A::InspectUi}else{A::ClickTarget{name:nav.path.last().unwrap().clone()}};
            plan.install(PlanProposal{rationale:"Inspect the active app and verify each navigation change.".into(),steps:vec![PlannedStep{description:plan.goal.clone(),command}]},&mut self.dispatch.task_state);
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
            plan.install(PlanProposal{rationale:"Open the search with the requested price and sort parameters. Check the displayed results.".into(),
                steps:vec![PlannedStep{command:cmd,description:plan.goal.clone()}]},&mut self.dispatch.task_state);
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
                },
                &mut self.dispatch.task_state,
            );
        } else if art.is_some() || route.tier == RouteTier::Planner {
            if plan.goal.contains("[redacted")
                || plan.goal.contains("[window-id]")
                || text.contains(['@', '\\'])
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
                .any(|k| text.to_ascii_lowercase().contains(k))
            {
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
            if let Err(e) = if let Some(kind)=art {self.brain.request_art(kind,&plan.goal,&self.ctx)} else {self.brain.request_plan(
                plan.goal.clone(),
                self.dispatch.task_state.context_summary(),
                context,
                snapshot.map(|(_, summary)| summary),
                &self.ctx,
            )} {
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
                || plan.proposal.as_ref().and_then(|p| p.steps.first()).is_some_and(|s| {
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

    fn dispatch_next_plan_step(&mut self, manual: bool) -> bool {
        let idx = self.dispatch.task_state.index();
        let Some((cmd, target, guard)) = self.dispatch.plan.as_ref().and_then(|p| {
            let step = p.proposal.as_ref()?.steps.get(idx)?;
            Some((step.command.clone(), p.target.clone(), p.guard.clone()))
        }) else {
            return false;
        };
        if crate::brain::workflow::active() || crate::safety::is_takeover_triggered() {
            if manual {
                self.show_toast("Finish recording and resume the session first.");
            }
            return false;
        }
        if matches!(cmd, A::BrowserSearch { .. } | A::OpenUrl { .. })
            && !target
                .as_ref()
                .is_some_and(|w| native::is_browser_process(&w.process))
        {
            if manual {
                self.show_toast(
                    "The reviewed target must be a browser. Start again from the intended tab.",
                );
            }
            return false;
        }
        if !matches!(cmd, A::OpenApp { .. } | A::ListWindows) {
            let current = native::foreground_identity().or_else(|| {
                (a11y::foreground_hwnd() == self.hud_hwnd)
                    .then(|| self.last_external_window.clone())
                    .flatten()
            });
            let matches_target = target.as_ref().zip(current.as_ref()).is_some_and(|(a, b)| {
                a.window_id == b.window_id
                    && a.title == b.title
                    && native::verify_window_alive(a).is_ok()
            });
            if !matches_target {
                if self.dispatch.plan.as_ref().is_some_and(|p|p.navigation.is_some() || p.web.is_some()) {
                    self.discard_plan();
                    self.show_toast("Navigation stopped. Refocus the requested window.");
                    return false;
                }
                if manual {
                    self.show_toast("Return to the original window and document before continuing.");
                }
                return false;
            }
        }
        if self.dispatch.pending_dialog.is_some() || self.needs_profile() {
            if manual {
                self.show_toast("Resolve the dialog or profile choice first.");
            }
            return false;
        }
        if self.dispatch.failed_lock_reason.is_some() && !allowed_during_failure_lock(&cmd) {
            if self.dispatch.plan.as_ref().is_some_and(|p|p.navigation.is_some() || p.web.is_some()) {
                self.discard_plan();
                self.show_toast("Navigation stopped. Recheck focus and inspect the app before continuing.");
                return false;
            }
            if manual {
                self.show_toast("Reverify focus and inspect the window before continuing.");
            }
            return false;
        }
        if guard.stopped() {
            self.discard_plan();
            return false;
        }
        self.submit_plan_step(SOURCE.into(), cmd, target, guard, manual);
        let active = self
            .dispatch
            .active
            .as_ref()
            .is_some_and(|j| j.source == SOURCE);
        if let Some(p) = self.dispatch.plan.as_mut() {
            p.inflight = active;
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
            || (!plan.inflight && plan.at.elapsed() > Duration::from_secs(180))
        {
            self.discard_plan();
            return;
        }
        let mut just_installed = false;
        if plan.proposal.is_none() && !self.brain.planning() {
            if let Some(p) = self.brain.take_plan() {
                let p=match crate::creative::validate_goal(&plan.goal,p){
                    Ok(p)=>p,
                    Err(e)=>{self.discard_plan();self.show_toast(&e);return;}
                };
                if p.steps.iter().enumerate().any(|(i, s)| {
                    inference::snapshot_ref(&s.command)
                        .is_some_and(|id| i != 0 || Some(id) != plan.snapshot.as_deref())
                }) {
                    self.discard_plan();
                    self.show_toast("Plan used an unknown or future observation. Inspect again.");
                    return;
                }
                plan.install(p, &mut self.dispatch.task_state);
                just_installed = true;
            } else {
                self.discard_plan();
                self.show_toast("Brain returned no usable plan. Check the provider response in Brain.");
                return;
            }
        }
        let idx = self.dispatch.task_state.index();
        let next_manual_gate = self.dispatch.plan.as_ref().and_then(|p| {
            if p.inflight || p.uncertain {
                return None;
            }
            let step = p.proposal.as_ref()?.steps.get(idx)?;
            let title = p.target.as_ref().map(|w| w.title.as_str()).unwrap_or("");
            Some(step_requires_manual_gate(&step.command, title))
        });
        let Some(needs_gate) = next_manual_gate else {
            return;
        };
        if just_installed && (needs_gate || self.config.control_mode != ControlMode::ActWithGuardrails) {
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
                let status = if i < idx {
                    "Verified"
                } else if i == idx {
                    "Next"
                } else {
                    "Pending"
                };
                crate::creative::preview(ui,&s.command);
                ui.label(format!("{} · {} · {}", i + 1, status, s.command.summary()));
            }
        }
        let ready = !p.inflight
            && !p.uncertain
            && p.proposal.is_some()
            && self.workflow_idle()
            && self.session_state == SessionState::Live
            && self.config.control_mode == ControlMode::ActWithGuardrails;
        let run = ui
            .add_enabled(ready, egui::Button::new(format!("Review step {}", idx + 1)))
            .clicked();
        let discard = ui
            .add_enabled(!p.inflight, egui::Button::new("Discard task"))
            .clicked();
        ui.separator();
        if discard {
            self.discard_plan();
            return;
        }
        if !run {
            return;
        }
        self.dispatch_next_plan_step(true);
    }
    pub(super) fn finish_plan_step(
        &mut self,
        verified: bool,
        attempted: bool,
        target: Option<&WindowIdentity>,
        msg: &str,
    ) {
        let Some(plan) = &mut self.dispatch.plan else {
            return;
        };
        if !plan.inflight {
            return;
        }
        if plan.guard.stopped() || msg.to_ascii_lowercase().contains("approval denied") || msg.to_ascii_lowercase().contains("approval expired") {
            self.discard_plan();
            return;
        }
        if plan.navigation.is_some() || plan.web.is_some(){
            let detail=msg.lines().next().unwrap_or("Could not verify navigation").to_string();
            // Finished jobs share the dispatch guard. Cancelling it here
            // would turn every pre-input navigation miss into a global stop.
            self.dispatch.plan = None;
            self.dispatch.task_state.clear();
            self.brain.discard_plan();
            self.action_feedback(&detail);
            return
        }
        plan.finish(
            &mut self.dispatch.task_state,
            verified,
            attempted,
            target,
            msg,
        );
        if self.dispatch.task_state.done() {
            self.action_feedback("Reviewed steps finished. Check the requested result.");
            self.discard_plan();
        } else {
            let idx = self.dispatch.task_state.index();
            let auto_next = self.config.control_mode == ControlMode::ActWithGuardrails
                && self.dispatch.plan.as_ref().is_some_and(|p| {
                    !p.uncertain
                        && p.proposal.as_ref().and_then(|q| q.steps.get(idx)).is_some_and(|s| {
                            let title = p.target.as_ref().map(|w| w.title.as_str()).unwrap_or("");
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
            inflight: true,
            uncertain: false,
            remote: true,
            note: String::new(),
            snapshot: None,
        };
        let list=inference::parse_plan_proposal(r#"{"steps":[{"command":{"action":"open_app","app":"paint"}},{"command":{"action":"inspect_ui"}}]}"#).unwrap();
        p.install(list.clone(), &mut t);
        p.finish(&mut t, false, false, None, "Dialog pending");
        assert_eq!(t.index(), 0);
        assert!(t.context_summary().unwrap().contains("modal_dialog"));
        p.finish(&mut t, true, true, None, "Paint");
        assert_eq!(t.index(), 1);
        p.finish(&mut t, false, true, None, "Effect unknown");
        assert!(p.uncertain);
        assert_eq!(t.index(), 1);
        assert_eq!(p.proposal.as_ref(), Some(&list));
        p.uncertain = false;
        for _ in 0..4 {
            p.finish(&mut t, false, false, None, "Snapshot expired");
        }
        assert!(p.uncertain);
        assert_eq!(t.index(), 1);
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
}
