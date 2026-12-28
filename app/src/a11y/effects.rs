//! Read only the target's observable state. Every sample stays in the UIA apartment.
//! A repaint, changed title or accepted SendInput is never proof.
use super::*;
use crate::executor::InputGuard;

static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
pub(crate) enum Intent {
    Click,
    Scroll(bool),
    Zoom(i8),
    Slider(bool),
    SelectAll,
    Address,
}

enum State {
    Toggle(ToggleState),
    Expanded(ExpandCollapseState),
    Select,
    Edit,
    Vertical(f64, bool),
    Zoom(f64, i8),
    Range(f64, bool),
    SelectAll,
    Address,
}

pub(super) struct Sample {
    key: u64,
    window: WindowIdentity,
    target: IUIAutomationElement,
    state: State,
}

pub(crate) struct Ticket(u64);

// Bound both queueing and caller wait. Never enqueue a scan or send input
// from this thread, even if a provider hangs and the caller has moved on.
fn run<T: Send + 'static>(
    ms: u64,
    f: impl FnOnce(&mut Automation) -> Option<T> + Send + 'static,
) -> Option<T> {
    let start = Instant::now();
    let limit = Duration::from_millis(ms);
    submit(move |tx| {
        Request::Text(Box::new(move |a| {
            if start.elapsed() < limit {
                let _ = tx.send(Ok(f(a)));
            }
        }))
    })
    .recv_timeout(limit)
    .ok()?
    .ok()?
}

fn direction(before: f64, after: f64, increasing: bool) -> bool {
    before.is_finite()
        && after.is_finite()
        && if increasing {
            after > before
        } else {
            after < before
        }
}

unsafe fn all_selected(el: &IUIAutomationElement) -> Option<bool> {
    let p = el
        .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
        .ok()?;
    let doc = p.DocumentRange().ok()?;
    if doc.GetText(1).ok()?.is_empty() {
        return None;
    }
    let sel = p.GetSelection().ok()?;
    if sel.Length().ok()? != 1 {
        return None;
    }
    Some(doc.Compare(&sel.GetElement(0).ok()?).ok()?.as_bool())
}

unsafe fn state(
    a: &Automation,
    el: &IUIAutomationElement,
    intent: Intent,
    w: &WindowIdentity,
) -> Option<State> {
    let role = el.CachedControlType().ok()?;
    match intent {
        Intent::Click => {
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
            {
                return Some(State::Toggle(p.CurrentToggleState().ok()?));
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                UIA_ExpandCollapsePatternId,
            ) {
                let old = p.CurrentExpandCollapseState().ok()?;
                if old == ExpandCollapseState_Collapsed || old == ExpandCollapseState_Expanded {
                    return Some(State::Expanded(old));
                }
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            ) {
                if !p.CurrentIsSelected().ok()?.as_bool() {
                    return Some(State::Select);
                }
            }
            if role == UIA_EditControlTypeId && !el.CurrentHasKeyboardFocus().ok()?.as_bool() {
                return Some(State::Edit);
            }
            None
        }
        Intent::Scroll(down) => {
            let p = el
                .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                .ok()?;
            let v = p.CurrentVerticalScrollPercent().ok()?;
            (0.0..=100.0)
                .contains(&v)
                .then_some(State::Vertical(v, down))
        }
        Intent::Zoom(dir) => {
            let p = el
                .GetCurrentPatternAs::<IUIAutomationTransformPattern2>(UIA_TransformPattern2Id)
                .ok()?;
            let v = p.CurrentZoomLevel().ok()?;
            (p.CurrentCanZoom().ok()?.as_bool() && v > 0.).then_some(State::Zoom(v, dir))
        }
        Intent::Slider(right) => {
            if role != UIA_SliderControlTypeId
                || el.CurrentOrientation().ok()? != OrientationType_Horizontal
            {
                return None;
            }
            let p = el
                .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
                .ok()?;
            (!p.CurrentIsReadOnly().ok()?.as_bool())
                .then_some(State::Range(p.CurrentValue().ok()?, right))
        }
        Intent::SelectAll => (!all_selected(el)?).then_some(State::SelectAll),
        Intent::Address => {
            (is_browser_process(&w.process) && !a.omnibox_hit(w.hwnd, el)).then_some(State::Address)
        }
    }
}

fn same_document(w: &WindowIdentity) -> Option<()> {
    let current = crate::native::verify_window_id_foreground(&w.window_id).ok()?;
    (current.title == w.title && current.process == w.process).then_some(())
}

// A truncated or stale tree cannot establish that a control was absent.
pub(crate) fn control_count(win: &WindowIdentity, name: &str, guard: &InputGuard) -> Option<usize> {
    let w = win.clone();
    let g = guard.clone();
    let label = name.trim().to_owned();
    run(260, move |a| unsafe {
        if g.stopped() || label.is_empty() {
            return None;
        }
        same_document(&w)?;
        invalidate_cache();
        let (title, items) = a.scan_once(w.hwnd, false, true).ok()?;
        let snap = a.cache.as_ref()?;
        if !snap.complete_for_transition
            || snap.window_id != w.window_id
            || items.is_empty()
            || title != w.title
            || g.stopped()
        {
            return None;
        }
        same_document(&w)?;
        Some(
            items
                .iter()
                .filter(|e| {
                    e.name.trim().eq_ignore_ascii_case(&label)
                        && matches!(
                            e.role.as_str(),
                            "Button"
                                | "MenuItem"
                                | "TabItem"
                                | "SplitButton"
                                | "ComboBox"
                                | "ListItem"
                                | "CheckBox"
                                | "RadioButton"
                        )
                })
                .count(),
        )
    })
}

pub(crate) fn begin(
    win: Option<&WindowIdentity>,
    point: Option<(i32, i32)>,
    intent: Intent,
    label: Option<&str>,
    guard: &InputGuard,
) -> Option<Ticket> {
    let w = win?.clone();
    if guard.stopped() {
        return None;
    }
    if matches!(intent, Intent::Click) && is_browser_process(&w.process) {
        return None;
    }
    let label = label.map(|s| s.trim().to_owned());
    let g = guard.clone();
    run(95, move |a| unsafe {
        a.effect = None;
        if g.stopped() {
            return None;
        }
        same_document(&w)?;
        let mut el = match point {
            Some((x, y)) => {
                validate_point(w.hwnd, x, y).ok()?;
                a.api
                    .ElementFromPointBuildCache(POINT { x, y }, &a.focus_request)
                    .ok()?
            }
            None => a.api.GetFocusedElementBuildCache(&a.focus_request).ok()?,
        };
        let walker = a.api.ControlViewWalker().ok()?;
        let limit = match intent {
            Intent::Click => 3,
            Intent::SelectAll | Intent::Address => 1,
            _ => 6,
        };
        for _ in 0..limit {
            if !available(&el) || g.stopped() {
                return None;
            }
            let label_ok = label.as_ref().is_none_or(|s| {
                !s.is_empty()
                    && s != "(unnamed)"
                    && el
                        .CachedName()
                        .is_ok_and(|n| n.to_string().trim().eq_ignore_ascii_case(s))
            });
            if label_ok {
                if let Some(state) = state(a, &el, intent, &w) {
                    same_document(&w)?;
                    let key = NEXT.fetch_add(1, Ordering::Relaxed);
                    a.effect = Some(Sample {
                        key,
                        window: w,
                        target: el,
                        state,
                    });
                    return Some(Ticket(key));
                }
            }
            if el.CachedControlType().ok()? == UIA_WindowControlTypeId {
                break;
            }
            el = walker
                .GetParentElementBuildCache(&el, &a.focus_request)
                .ok()?;
        }
        None
    })
}

unsafe fn observe(a: &Automation, s: &Sample) -> Option<&'static str> {
    let el = &s.target;
    match s.state {
        State::Toggle(before) => {
            let after = el
                .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                .ok()?
                .CurrentToggleState()
                .ok()?;
            (before != after).then_some("Target toggle changed")
        }
        State::Expanded(before) => {
            let after = el
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )
                .ok()?
                .CurrentExpandCollapseState()
                .ok()?;
            if before == ExpandCollapseState_Collapsed && after == ExpandCollapseState_Expanded {
                Some("Target expanded")
            } else if before == ExpandCollapseState_Expanded
                && after == ExpandCollapseState_Collapsed
            {
                Some("Target collapsed")
            } else {
                None
            }
        }
        State::Select => el
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .ok()?
            .CurrentIsSelected()
            .ok()?
            .as_bool()
            .then_some("Target selected"),
        State::Vertical(v, down) => {
            let now = el
                .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                .ok()?
                .CurrentVerticalScrollPercent()
                .ok()?;
            ((0.0..=100.0).contains(&now) && direction(v, now, down))
                .then_some("Scroll position moved in the requested direction")
        }
        State::Zoom(v, dir) => {
            let now = el
                .GetCurrentPatternAs::<IUIAutomationTransformPattern2>(UIA_TransformPattern2Id)
                .ok()?
                .CurrentZoomLevel()
                .ok()?;
            (now > 0.
                && if dir == 0 {
                    now == 100. && v != 100.
                } else {
                    direction(v, now, dir > 0)
                })
            .then_some("Zoom level changed as requested")
        }
        State::Range(v, right) => {
            let now = el
                .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
                .ok()?
                .CurrentValue()
                .ok()?;
            direction(v, now, right).then_some("Slider value changed in the requested direction")
        }
        State::SelectAll | State::Edit | State::Address => {
            let now = a.api.GetFocusedElementBuildCache(&a.focus_request).ok()?;
            if !available(&now) {
                return None;
            }
            if matches!(s.state, State::Address) {
                return a
                    .omnibox_hit(s.window.hwnd, &now)
                    .then_some("Browser address bar focused");
            }
            if !a.api.CompareElements(&now, el).ok()?.as_bool() {
                return None;
            }
            if matches!(s.state, State::Edit) {
                return Some("Selected text field received keyboard focus");
            }
            all_selected(&now)?.then_some("Entire field contents selected")
        }
    }
}

pub(crate) fn verify(ticket: Option<Ticket>, guard: &InputGuard) -> Option<&'static str> {
    let key = ticket?.0;
    if guard.stopped() {
        return None;
    }
    let g = guard.clone();
    let answer = run(135, move |a| unsafe {
        if a.effect.as_ref()?.key != key {
            return None;
        }
        let sample = a.effect.take()?;
        for wait in [0, 18, 32] {
            if wait > 0 {
                std::thread::sleep(Duration::from_millis(wait))
            }
            if g.stopped() {
                return None;
            }
            same_document(&sample.window)?;
            if let Some(message) = observe(a, &sample) {
                same_document(&sample.window)?;
                return Some(message);
            }
        }
        None
    });
    answer.filter(|_| !guard.stopped())
}

#[test]
fn directional_evidence_rejects_no_change_wrong_direction_and_nonfinite() {
    assert!(direction(2., 3., true) && direction(2., 1., false));
    assert!(!direction(2., 2., true) && !direction(2., 3., false));
    assert!(!direction(f64::NAN, 3., false) && !direction(2., f64::INFINITY, true));
}
