//! Lightweight task-level reconciliation state for multi-step goals.
//! Tracks active sub-steps, latest verified snapshot, and bounded hiccup recovery attempts
//! so transient obstacles (modal dialogs, stale snapshots, focus shifts) don't wipe progress.

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubStepStatus {
    Pending,
    InProgress,
    Verified,
    UserConfirmed,
    CompletedUnverified,
    Blocked,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiccupKind {
    ModalDialog,
    FocusLost,
    StaleSnapshot,
    ProfilePicker,
    ControlAmbiguous,
}

impl HiccupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ModalDialog => "modal_dialog",
            Self::FocusLost => "focus_lost",
            Self::StaleSnapshot => "stale_snapshot",
            Self::ProfilePicker => "profile_picker",
            Self::ControlAmbiguous => "control_ambiguous",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubStep {
    pub label: String,
    pub status: SubStepStatus,
}

#[allow(dead_code)]
pub const MAX_RECONCILE_ATTEMPTS: u8 = 3;

#[derive(Debug, Clone, Default)]
pub struct TaskReconciler {
    goal: Option<String>,
    target_app: Option<String>,
    window_id: Option<String>,
    steps: Vec<SubStep>,
    current_index: usize,
    last_snapshot_id: Option<String>,
    active_hiccup: Option<(HiccupKind, String)>,
    reconcile_attempts: u8,
}

#[allow(dead_code)]
fn sanitize(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

#[allow(dead_code)]
impl TaskReconciler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_goal(
        &mut self,
        goal: &str,
        app: Option<&str>,
        window_id: Option<&str>,
        steps: Vec<String>,
    ) {
        let g = sanitize(goal, 140);
        if g.is_empty() {
            self.clear();
            return;
        }
        self.goal = Some(g);
        self.target_app = app.map(|s| sanitize(s, 48)).filter(|s| !s.is_empty());
        self.window_id = window_id.map(|s| sanitize(s, 64)).filter(|s| !s.is_empty());
        self.steps = steps
            .into_iter()
            .map(|s| sanitize(&s, 80))
            .filter(|s| !s.is_empty())
            .take(16)
            .enumerate()
            .map(|(i, label)| SubStep {
                label,
                status: if i == 0 {
                    SubStepStatus::InProgress
                } else {
                    SubStepStatus::Pending
                },
            })
            .collect();
        self.current_index = 0;
        self.last_snapshot_id = None;
        self.active_hiccup = None;
        self.reconcile_attempts = 0;
    }

    pub fn record_step_result(&mut self, summary: &str, verified: bool, snapshot_id: Option<&str>) {
        if let Some(id) = snapshot_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.last_snapshot_id = Some(sanitize(id, 48));
        }
        if !verified {
            return;
        }
        self.advance(SubStepStatus::Verified, summary);
    }

    pub fn record_user_confirmation(&mut self) {
        self.last_snapshot_id = None;
        self.advance(SubStepStatus::UserConfirmed, "");
    }

    pub fn record_completed_unverified(&mut self, summary: &str) {
        self.last_snapshot_id = None;
        self.advance(SubStepStatus::CompletedUnverified, summary);
    }

    pub fn user_confirmed(&self, index: usize) -> bool {
        self.steps.get(index).is_some_and(|s| s.status == SubStepStatus::UserConfirmed)
    }

    fn advance(&mut self, status: SubStepStatus, summary: &str) {
        self.active_hiccup = None;
        self.reconcile_attempts = 0;
        if let Some(step) = self.steps.get_mut(self.current_index) {
            step.status = status;
            let s = sanitize(summary, 80);
            if !s.is_empty() && step.label.is_empty() {
                step.label = s;
            }
            self.current_index += 1;
            if let Some(next) = self.steps.get_mut(self.current_index) {
                next.status = SubStepStatus::InProgress;
            }
        }
    }

    /// Records a recoverable obstacle on the current sub-step.
    /// Returns `false` once `MAX_RECONCILE_ATTEMPTS` (3) has been reached.
    pub fn record_hiccup(&mut self, kind: HiccupKind, detail: &str) -> bool {
        if self.reconcile_attempts >= MAX_RECONCILE_ATTEMPTS {
            if let Some(step) = self.steps.get_mut(self.current_index) {
                step.status = SubStepStatus::Blocked;
            }
            self.active_hiccup = Some((kind, sanitize(detail, 100)));
            return false;
        }
        self.reconcile_attempts = self.reconcile_attempts.saturating_add(1);
        self.active_hiccup = Some((kind, sanitize(detail, 100)));
        true
    }

    pub fn clear_hiccup(&mut self) {
        self.active_hiccup = None;
        self.reconcile_attempts = 0;
        if let Some(step) = self.steps.get_mut(self.current_index) {
            if step.status == SubStepStatus::Blocked {
                step.status = SubStepStatus::InProgress;
            }
        }
    }

    pub fn clear(&mut self) {
        self.goal = None;
        self.target_app = None;
        self.window_id = None;
        self.steps.clear();
        self.current_index = 0;
        self.last_snapshot_id = None;
        self.active_hiccup = None;
        self.reconcile_attempts = 0;
    }

    pub fn index(&self) -> usize {
        self.current_index
    }
    pub fn done(&self) -> bool {
        self.current_index >= self.steps.len()
    }
    pub fn bind(&mut self, w: &crate::protocol::WindowIdentity) {
        self.target_app = Some(w.process.clone());
        self.window_id = Some(w.window_id.clone());
    }
    pub fn has_active_goal(&self) -> bool {
        self.goal.is_some()
    }

    pub fn context_summary(&self) -> Option<String> {
        let goal = self.goal.as_deref()?;
        let verified = self
            .steps
            .iter()
            .filter(|s| s.status == SubStepStatus::Verified)
            .count();
        let confirmed = self
            .steps
            .iter()
            .filter(|s| s.status == SubStepStatus::UserConfirmed)
            .count();
        let unverified = self
            .steps
            .iter()
            .filter(|s| s.status == SubStepStatus::CompletedUnverified)
            .count();
        let done = verified + confirmed + unverified;
        let total = self.steps.len();
        let mut out = format!("[TaskState goal=\"{goal}\" done={done}/{total}");
        if confirmed != 0 {
            out.push_str(&format!(" user_confirmed={confirmed} verified={verified}"));
        }
        if unverified > 0 {
            out.push_str(&format!(" unverified={unverified}"));
        }
        if let Some(next) = self.steps.get(self.current_index) {
            out.push_str(&format!(" next=\"{}\"", next.label));
        }
        if let Some(app) = self.target_app.as_deref() {
            out.push_str(&format!(" app=\"{app}\""));
        }
        if let Some(wid) = self.window_id.as_deref() {
            out.push_str(&format!(" window_id={wid}"));
        }
        if let Some((kind, _)) = self.active_hiccup.as_ref() {
            out.push_str(&format!(" hiccup=\"{}\"", kind.as_str()));
        }
        if let Some(snap) = self.last_snapshot_id.as_deref() {
            out.push_str(&format!(" snap=\"{snap}\""));
        }
        out.push(']');
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_reconciler_tracks_progress_and_caps_hiccup_retries_at_three() {
        let mut tr = TaskReconciler::new();
        assert!(!tr.has_active_goal());
        assert!(tr.context_summary().is_none());

        tr.start_goal(
            "Download invoice",
            Some("chrome.exe"),
            Some("w:1:2:3"),
            vec!["Open page".into(), "Click Download".into()],
        );
        assert!(tr.has_active_goal());
        let s0 = tr.context_summary().unwrap();
        assert!(s0.contains("goal=\"Download invoice\""));
        assert!(s0.contains("done=0/2"));
        assert!(s0.contains("next=\"Open page\""));

        // First 3 hiccups return true; 4th returns false and marks step Blocked
        assert!(tr.record_hiccup(HiccupKind::StaleSnapshot, "uia:1 expired"));
        assert!(tr.record_hiccup(HiccupKind::FocusLost, "HUD stole focus"));
        assert!(tr.record_hiccup(HiccupKind::ModalDialog, "Save dialog"));
        assert!(!tr.record_hiccup(HiccupKind::ControlAmbiguous, "2 buttons"));
        assert_eq!(tr.steps[0].status, SubStepStatus::Blocked);
        assert!(tr
            .context_summary()
            .unwrap()
            .contains("hiccup=\"control_ambiguous\""));

        // Clearing hiccup unblocks step and resets retry counter
        tr.clear_hiccup();
        assert_eq!(tr.steps[0].status, SubStepStatus::InProgress);
        assert!(tr.record_hiccup(HiccupKind::StaleSnapshot, "retry"));

        // Verified step advances index, clears hiccup, stores snapshot_id
        tr.record_step_result("Opened page", true, Some("dom:4"));
        let s1 = tr.context_summary().unwrap();
        assert!(s1.contains("done=1/2"));
        assert!(s1.contains("next=\"Click Download\""));
        assert!(s1.contains("snap=\"dom:4\""));
        assert!(!s1.contains("hiccup="));

        // Clear wipes everything (Stop / Deny / takeover)
        tr.clear();
        assert!(!tr.has_active_goal());
        assert!(tr.context_summary().is_none());
    }

    #[test]
    fn confirmation_advances_without_claiming_verification_or_reusing_snapshots() {
        let mut tr = TaskReconciler::new();
        tr.start_goal("Show details", None, None, vec!["Click".into(), "Inspect".into()]);
        tr.record_step_result("", false, Some("uia:33"));
        tr.record_user_confirmation();
        assert!(tr.user_confirmed(0));
        assert_eq!(tr.index(), 1);
        let context = tr.context_summary().unwrap();
        assert!(context.contains("user_confirmed=1 verified=0"));
        assert!(!context.contains("uia:33"));
    }

    #[test]
    fn unverified_step_does_not_advance_progress_but_updates_snapshot() {
        let mut tr = TaskReconciler::new();
        tr.start_goal("Fill form", None, None, vec!["Enter name".into()]);
        tr.record_step_result("Snapshot taken", false, Some("uia:9"));
        let s = tr.context_summary().unwrap();
        assert!(s.contains("done=0/1"));
        assert!(s.contains("snap=\"uia:9\""));
    }

    #[test]
    fn record_completed_unverified_advances_done_without_inflating_verified() {
        let mut tr = TaskReconciler::new();
        tr.start_goal(
            "Draw shape",
            Some("krita.exe"),
            Some("w:1:2:3"),
            vec!["Click brush".into(), "Draw stroke".into()],
        );
        tr.record_step_result("", false, Some("uia:7"));
        tr.record_completed_unverified("Clicked brush");
        assert_eq!(tr.index(), 1);
        assert_eq!(tr.steps[0].status, SubStepStatus::CompletedUnverified);
        let summary = tr.context_summary().unwrap();
        assert!(summary.contains("done=1/2"));
        assert!(summary.contains("unverified=1"));
        assert!(!summary.contains("uia:7"));
        assert!(!summary.contains(" verified=1"));
    }
}
