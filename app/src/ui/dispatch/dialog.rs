use super::*;

fn may_dismiss(action: &str, request: Option<&str>, accepted: bool) -> bool {
    if !accepted {
        return false;
    }
    let action = action.trim().replace('&', "").to_ascii_lowercase();
    let Some(req) = request.filter(|s| has_active_non_negated_request(Some(s))) else {
        return false;
    };
    let clean = crate::protocol::polite_request(req).to_ascii_lowercase();
    let explicit = clean
        .rsplit_once(" then ")
        .or_else(|| clean.rsplit_once(" and "))
        .and_then(|(_, tail)| dialog_request(tail))
        .is_some_and(|name| name.eq_ignore_ascii_case(&action));
    match action.as_str() {
        "ok" | "got it" | "dismiss" => true,
        "apply" | "later" => explicit,
        _ => false,
    }
}

impl Worker {
    pub(super) fn handle_owned_dialog(
        &mut self,
        parent: WindowIdentity,
        report: a11y::modal::ModalReport,
        eligible: bool,
        _tree: &mut String,
        trace: &mut TraceTimestamps,
    ) -> Result<String, String> {
        let verified = trace.t5_verified.take();
        self.dialog = Some((parent.clone(), report.clone()));
        // UIA can also expose the system-menu Close button. Confirm there is
        // only one actual native dialog push button before accepting the label.
        let mut candidates = report.buttons.iter().filter(|b| {
            may_dismiss(
                &b.name,
                self.user_request.as_deref(),
                trace.t4_os_accepted.is_some(),
            )
        });
        let button = candidates.next().ok_or("Dialog requires a choice")?;
        if candidates.next().is_some() {
            return Err("Dialog requires a choice".into());
        }
        let matched_step = self.next_control.as_ref().is_some_and(|next| {
            next.trim()
                .eq_ignore_ascii_case(&button.name.replace('&', ""))
        });
        let window = &report.window;
        if !eligible
            || self.bridge
            || self.review
            || self.pending_dialog.is_some()
            || self.mode != ControlMode::ActWithGuardrails
            || self.guard.stopped()
            || !self.can_follow_notice
            || !a11y::modal::still_active(&parent, window)
            || !a11y::modal::verified_notice(window, &button.name)
        {
            return Err("Dialog requires a choice".into());
        }
        let (x, y) = button.center();
        let cmd = A::Click {
            x,
            y,
            label: Some(button.name.clone()),
        };
        if assess_risk(&cmd, &window.title, Some(button)).level == RiskLevel::HighRisk {
            return Err("Dialog requires a choice".into());
        }
        self.check()?;
        let click = execute_command(
            &cmd,
            self.mode,
            self.speed,
            &self.overlay,
            &self.guard,
            Some(window),
            Some(&parent),
            Some(button),
            None,
            None,
            false,
            false,
            false,
            None,
        );
        self.did_input |= click.was_os_input;
        trace.t4_os_accepted = trace.t4_os_accepted.or(click.t4_os_accepted);
        if click.interrupted || !click.was_os_input {
            return Err("Notice dismissal unconfirmed".into());
        }
        for _ in 0..12 {
            self.check()?;
            if native::verify_window_alive(window).is_err()
                && native::verify_window_foreground(&parent).is_ok()
            {
                self.dialog = None;
                self.target_window = Some(parent);
                a11y::invalidate_cache();
                self.capture.request_fresh_frame();
                if matched_step {
                    // A matching next button was observed, pressed once, and
                    // the owned notice closed. Never click it on the parent.
                    self.consumed_notice = true;
                    trace.t5_verified = Some(Instant::now());
                    return Ok("Requested dialog appeared and its dismissal was verified. Check the underlying result.".into());
                }
                trace.t5_verified = verified;
                return Ok(if verified.is_some() {
                    "Original control change verified. Informational notice dismissed."
                } else {
                    "Notice dismissed. Original action still unverified."
                }
                .into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err("Notice dismissal unconfirmed. Inspect before retrying.".into())
    }
}
#[test]
fn default_buttons_never_authorize_choices() {
    assert!(may_dismiss("OK", Some("Show the view"), true));
    assert!(!may_dismiss("OK", Some("Show the view"), false));
    assert!(!may_dismiss("Apply", Some("Show the view"), true));
    assert!(may_dismiss(
        "Apply",
        Some("Show the view then click Apply"),
        true
    ));
    assert!(!may_dismiss(
        "Apply",
        Some("Show the view then click Apply"),
        false
    ));
    assert!(!may_dismiss("Save", Some("Close then click Save"), true));
    assert!(!may_dismiss("OK", Some("Do not click OK"), true));
}
