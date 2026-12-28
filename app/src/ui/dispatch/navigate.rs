use super::*;
use crate::protocol::UiElement;

fn choose<'a>(
    items: &'a [UiElement],
    name: &str,
    locate: bool,
    is_leaf: bool,
) -> Result<Option<&'a UiElement>, String> {
    let mut exact = items.iter().filter(|e| {
        e.name.trim().eq_ignore_ascii_case(name)
            && (locate
                || matches!(e.role.as_str(), "MenuItem" | "TabItem" | "ComboBox")
                || (is_leaf && matches!(e.role.as_str(), "Button" | "SplitButton")))
    });
    let one = exact.next();
    if exact.next().is_some() {
        return Err("Navigation paused: multiple matching controls".into());
    }
    Ok(one)
}

fn verify_nav_window(bound: &WindowIdentity) -> Result<WindowIdentity, String> {
    let live = native::verify_window_id_foreground(&bound.window_id)?;
    if crate::safety::targets::visual(&live.process, &live.title, "") {
        return Err("Window switched to a sensitive context during navigation".into());
    }
    Ok(live)
}
fn parent<'a>(
    app: &str,
    items: &'a [UiElement],
    name: &str,
) -> Result<Option<&'a UiElement>, String> {
    let mut found = items.iter().filter(|e| {
        matches!(e.role.as_str(), "TabItem" | "MenuItem")
            && (crate::brain::routes::learned(app, &format!("{} > {name}", e.name))
                || (e.name.eq_ignore_ascii_case("view")
                    && matches!(name, "zoom" | "show" | "toolbars" | "panes")))
    });
    let first = found.next();
    if found.next().is_some() {
        return Err("Navigation paused: ambiguous parent menus".into());
    }
    Ok(first)
}
impl Worker {
    pub(super) fn navigate(
        &mut self,
        goal: crate::agent::Goal,
        trace: &mut TraceTimestamps,
    ) -> Result<String, String> {
        if self.mode != ControlMode::ActWithGuardrails
            || self.pending_dialog.is_some()
            || self.review
        {
            return Err("Navigation paused: needs live Act mode and an unobstructed target".into());
        }
        let bound = self
            .target_window
            .clone()
            .ok_or("Navigation paused: no known app")?;
        if native::is_browser_process(&bound.process)
            || is_sensitive_visual_target(&bound.process, &bound.title, "")
        {
            return Err(
                "Navigation paused: use the dedicated browser or protected app workflow".into(),
            );
        }
        let (w, _) = self.ensure_window_active()?;
        let until = Instant::now() + Duration::from_secs(9);
        let mut visited = Vec::<String>::new();
        let mut idx = 0;
        let mut previous = None;
        while let Some(name) = goal.path.get(idx) {
            self.check()?;
            let is_leaf = idx + 1 == goal.path.len();
            let _ = verify_nav_window(&bound)?;
            if visited.len() >= 5 || Instant::now() >= until {
                return Err("Navigation paused: step limit".into());
            }
            a11y::invalidate_cache();
            let mut items = Vec::new();
            for pass in 0..2 {
                let request = if pass == 0 {
                    a11y::request_scan()
                } else {
                    a11y::request_extended(w.hwnd)
                };
                if let Ok(Ok((title, list))) =
                    request.recv_timeout(Duration::from_millis(if pass == 0 { 780 } else { 950 }))
                {
                    if crate::safety::targets::visual(&bound.process, &title, "") {
                        return Err("Window switched to a sensitive context during navigation".into());
                    }
                    items = list;
                }
                self.check()?;
                if choose(&items, name, goal.locate, is_leaf)?.is_some() || crate::agent::sparse(&items) {
                    break;
                }
            }
            let live_win = verify_nav_window(&bound)?;
            crate::brain::routes::observe(&w.process, "scan", "", !crate::agent::sparse(&items));
            let exact = choose(&items, name, goal.locate, is_leaf)?;
            if goal.locate {
                let result = if let Some(e) = exact {
                    let (x, y) = e.center();
                    let (sw, sh) = self.capture.screen_size();
                    let (px, py) = norm_to_screen(x, y, sw, sh);
                    a11y::validate_point(w.hwnd, px, py)?;
                    format!("Visible {} {} at ({px},{py})", e.role, e.name)
                } else {
                    let (x, y) = native::blender::toolbar_target(&live_win, &self.guard, name)?;
                    let (sw, sh) = self.capture.screen_size();
                    let (px, py) = norm_to_screen(x, y, sw, sh);
                    format!("OCR found the label {name} at ({px},{py}). Function unverified.")
                };
                self.check()?;
                trace.t5_verified = Some(Instant::now());
                return Ok(result);
            }
            let e = if let Some(e) = exact {
                e
            } else {
                parent(&w.process, &items, name)?
                    .ok_or("Navigation paused: no unique visible menu or known parent")?
            };
            let key = e.name.trim().to_lowercase();
            if visited.contains(&key) {
                return Err("Navigation paused: no progress after opening the parent".into());
            }
            if let Some(prev) = previous.as_ref() {
                a11y::navigation::learn(&w, prev, &items);
            }
            let cmd = A::ClickTarget {
                name: e.name.clone(),
            };
            if assess_risk(&cmd, &live_win.title, Some(e)).level == RiskLevel::HighRisk
                || is_sensitive_visual_target(&w.process, &live_win.title, &e.name)
            {
                return Err("Navigation paused: sensitive action needs separate review".into());
            }
            a11y::navigation::navigate_control(
                &live_win,
                e,
                &self.guard,
                &mut self.did_input,
                &mut trace.t4_os_accepted,
                until,
                previous.as_ref(),
                exact.is_some() && is_leaf,
            )?;
            self.check()?;
            previous = Some(e.clone());
            visited.push(key);
            if exact.is_some() {
                idx += 1;
            }
            self.capture.request_fresh_frame();
            if idx < goal.path.len() {
                std::thread::sleep(Duration::from_millis(85));
            }
        }
        self.check()?;
        let _ = verify_nav_window(&bound)?;
        trace.t5_verified = Some(Instant::now());
        Ok(format!(
            "Verified menu or tab state · {}",
            visited.join(" > ")
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn item(role: &str, name: &str) -> UiElement {
        UiElement {
            id: 1,
            role: role.into(),
            name: name.into(),
            x: 10.,
            y: 10.,
            w: 20.,
            h: 20.,
        }
    }
    #[test]
    fn ambiguity_and_leaf() {
        let mut items = vec![item("Button", "Zoom")];
        // Non-leaf step rejects Button/SplitButton
        assert!(choose(&items, "zoom", false, false).unwrap().is_none());
        // Leaf step accepts unique Button or SplitButton
        assert!(choose(&items, "zoom", false, true).unwrap().is_some());
        let split = vec![item("SplitButton", "Export")];
        assert!(choose(&split, "export", false, false).unwrap().is_none());
        assert!(choose(&split, "export", false, true).unwrap().is_some());
        // MenuItem matches non-leaf and leaf; duplicates rejected
        items.push(item("MenuItem", "Zoom"));
        assert!(choose(&items, "zoom", false, false).unwrap().is_some());
        assert!(choose(&items, "zoom", false, true).is_err());
        items.push(item("MenuItem", "Zoom"));
        assert!(choose(&items, "zoom", false, false).is_err());
    }
}

impl Worker {
    pub(super) fn run_web(
        &mut self,
        goal: crate::agent::WebGoal,
        cmd: &A,
        index: usize,
        trace: &mut TraceTimestamps,
    ) -> Result<String, String> {
        if self.mode != ControlMode::ActWithGuardrails
            || self.pending_dialog.is_some()
            || !self.planned
        {
            return Err("Navigation paused: requires Act mode and a clear browser tab.".into());
        }
        let target = self.target_window.clone().ok_or("No bound browser")?;
        if !native::is_browser_process(&target.process) {
            return Err("Focus the browser first".into());
        }
        self.ensure_window_active()?;
        let w = native::verify_window_id_foreground(&target.window_id)?;
        if w.title != target.title {
            return Err("Browser window changed before action".into());
        }
        self.check()?;
        let msg = match goal {
            crate::agent::WebGoal::End(slow) => {
                let mut page = a11y::web::Page::bind(&w)?;
                let result = page.scroll(
                    slow,
                    &self.guard,
                    &mut self.did_input,
                    &mut trace.t4_os_accepted,
                );
                match result {
                    Err(ref msg)
                        if (msg.starts_with("Navigation paused: page has no measurable")
                            || msg.starts_with("Navigation paused: no measurable vertical"))
                            && self.cdp_enabled
                            && !self.did_input
                            && !self.guard.stopped() =>
                    {
                        crate::cdp::scroll_end(
                            &w,
                            &mut page,
                            self.cdp_port,
                            slow,
                            &self.guard,
                            &mut self.did_input,
                            &mut trace.t4_os_accepted,
                        )?
                    }
                    r => r?,
                }
            }
            crate::agent::WebGoal::Gmail(slot) => {
                let A::OpenUrl { url } = cmd else {
                    return Err("Missing Gmail action".into());
                };
                let source = a11y::read_site(w.hwnd, true)?;
                let current = crate::browser_nav::gmail_slot(&source)
                    .ok_or("Navigation paused: focus a signed-in Gmail inbox first.")?;
                if slot == Some(current) {
                    return Ok("Gmail is already on that session. No switch performed.".into());
                }
                let prompt=slot.map_or_else(||"Open Google's account chooser for Gmail? Choose the account yourself.".into(),
                    |s|format!("Switch to Gmail session {} (/mail/u/{s}/) in this tab? No sign-in will be performed.",s+1));
                self.approve(cmd, prompt, &foreground_window_title(), index)?;
                self.check()?;
                if a11y::read_site(w.hwnd, false)? != source {
                    return Err("Gmail tab changed during approval".into());
                }
                crate::browser_nav::gmail_switch(
                    &w,
                    &source,
                    url,
                    slot,
                    self.speed,
                    &self.overlay,
                    &self.guard,
                    &mut self.did_input,
                    &mut trace.t4_os_accepted,
                )?
            }
        };
        self.check()?;
        self.target_window = Some(native::verify_window_id_foreground(&w.window_id)?);
        trace.t5_verified = Some(Instant::now());
        self.capture.request_fresh_frame();
        a11y::invalidate_cache();
        Ok(msg)
    }
}
