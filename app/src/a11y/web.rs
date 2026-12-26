// UIA references stay in the worker apartment. Pin the selected tab and document;
// neither an unrelated page repaint nor a title change is evidence of success.
use super::*;
use crate::executor::InputGuard;
use url::Url;
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
pub(crate) struct Page {
    a: Automation,
    root: IUIAutomationElement,
    doc: IUIAutomationElement,
    win: WindowIdentity,
    url: Url,
    _apt: Apartment,
}
fn check_input(g: &InputGuard) -> Result<(), String> {
    if g.stopped() || crate::safety::is_takeover_triggered() {
        return Err("Browser action stopped".into());
    }
    Ok(())
}
impl Page {
    pub fn bind(w: &WindowIdentity) -> Result<Self, String> {
        unsafe {
            verify_window_foreground(w)?;
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|_| "Cannot initialize browser inspection")?;
            let apt = Apartment;
            let mut a = Automation::new().map_err(|_| "Cannot inspect browser")?;
            let root = a
                .api
                .ElementFromHandle(HWND(w.hwnd as _))
                .map_err(|_| "Browser closed")?;
            a.check_tab(w.hwnd, &root, Some(&PageCheck::BindActionTab))?;
            let (doc, s) = a.find_document(&root, &PageCheck::Shopping)?;
            let url = Url::parse(&s).map_err(|_| "Cannot identify browser site")?;
            if url.scheme() != "https" {
                return Err("Focus an HTTPS webpage first.".into());
            }
            let mut p = Self {
                a,
                root,
                doc,
                win: w.clone(),
                url,
                _apt: apt,
            };
            p.unchanged()?;
            Ok(p)
        }
    }
    pub fn unchanged(&mut self) -> Result<(), String> {
        unsafe {
            self.same_tab()?;
            if accessible_url(&self.doc).as_ref() != Some(&self.url)
                || self.doc.CurrentIsOffscreen().map_or(true, |b| b.as_bool())
            {
                return Err("Original page changed. Inspect again.".into());
            }
            Ok(())
        }
    }
    fn same_tab(&mut self) -> Result<(), String> {
        unsafe {
            verify_window_foreground(&self.win)?;
            self.a
                .check_tab(self.win.hwnd, &self.root, Some(&PageCheck::SameActionTab))?;
            verify_window_foreground(&self.win)
        }
    }
    pub fn scroll(
        &mut self,
        slow: bool,
        g: &InputGuard,
        attempted: &mut bool,
        accepted: &mut Option<Instant>,
    ) -> Result<String, String> {
        unsafe {
            let pattern=self.doc.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
            .map_err(|_|"Navigation paused: page has no measurable scroll region. Enable CDP for custom pages.")?;
            let start = Instant::now();
            let mut state = Progress::default();
            let mut steps = 0;
            while start.elapsed() < Duration::from_secs(45) && steps < 160 {
                check_input(g)?;
                self.unchanged()?;
                let pos = pattern
                    .CurrentVerticalScrollPercent()
                    .map_err(|_| "Scroll position unavailable")?;
                let size = pattern
                    .CurrentVerticalViewSize()
                    .map_err(|_| "Scroll extent unavailable")?;
                let bottom = state.observe(pos, size)?;
                if bottom {
                    self.unchanged()?;
                    check_input(g)?;
                    return Ok(format!(
                        "Verified end of current page after {steps} scroll steps."
                    ));
                }
                if pos < 99.99 {
                    let r = self
                        .doc
                        .CurrentBoundingRectangle()
                        .map_err(|_| "Page no longer visible")?;
                    validate_point(
                        self.win.hwnd,
                        (r.left + r.right) / 2,
                        (r.top + r.bottom) / 2,
                    )?;
                    check_input(g)?;
                    *attempted = true;
                    pattern
                        .Scroll(
                            ScrollAmount_NoAmount,
                            if slow {
                                ScrollAmount_SmallIncrement
                            } else {
                                ScrollAmount_LargeIncrement
                            },
                        )
                        .map_err(|_| "Scroll request rejected. Inspect before retrying.")?;
                    accepted.get_or_insert_with(Instant::now);
                    steps += 1;
                }
                let ticks = if pos >= 99.99 {
                    14
                } else if slow {
                    9
                } else {
                    5
                };
                for _ in 0..ticks {
                    check_input(g)?;
                    std::thread::sleep(Duration::from_millis(25))
                }
            }
            Err("Scroll limit reached. End not verified.".into())
        }
    }
}
#[derive(Default)]
struct Progress {
    last: Option<(f64, f64)>,
    stable: u8,
}
impl Progress {
    fn observe(&mut self, pos: f64, size: f64) -> Result<bool, String> {
        if !(0.0..=100.0).contains(&pos) || !(0.0..=100.0).contains(&size) || size == 0.0 {
            return Err("Navigation paused: no measurable vertical scroll position".into());
        }
        self.stable = if self.last == Some((pos, size)) {
            self.stable + 1
        } else {
            0
        };
        self.last = Some((pos, size));
        if pos < 99.99 && self.stable >= 3 {
            return Err("Scrolling stalled before the end. No further input.".into());
        }
        Ok(pos >= 99.99 && self.stable >= 4)
    }
}

#[derive(Clone, PartialEq)]
enum Effect {
    Link(Url),
    Toggle(i32),
    Expand(i32),
    Selected(bool),
}
pub(crate) struct Click {
    page: Page,
    el: IUIAutomationElement,
    before: Effect,
}
unsafe fn effect(el: &IUIAutomationElement) -> Option<Effect> {
    if el.CurrentControlType().ok()? == UIA_HyperlinkControlTypeId {
        if let Some(href) = accessible_url(el) {
            return Some(Effect::Link(href));
        }
    }
    if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
        return Some(Effect::Toggle(p.CurrentToggleState().ok()?.0));
    }
    if let Ok(p) =
        el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
    {
        let v = p.CurrentExpandCollapseState().ok()?;
        if v == ExpandCollapseState_Collapsed || v == ExpandCollapseState_Expanded {
            return Some(Effect::Expand(v.0));
        }
    }
    el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        .ok()?
        .CurrentIsSelected()
        .ok()
        .map(|v| Effect::Selected(v.as_bool()))
}
impl Click {
    pub fn capture(w: &WindowIdentity, x: f32, y: f32) -> Option<Self> {
        unsafe {
            let page = Page::bind(w).ok()?;
            let (sw, sh) = size();
            let (x, y) = crate::protocol::norm_to_screen(x, y, sw, sh);
            validate_point(w.hwnd, x, y).ok()?;
            let mut el = page.a.api.ElementFromPoint(POINT { x, y }).ok()?;
            let walker = page.a.api.ControlViewWalker().ok()?;
            let mut target = None;
            for depth in 0..32 {
                if page.a.api.CompareElements(&el, &page.doc).ok()?.as_bool() {
                    let (el, before) = target?;
                    return Some(Self { page, el, before });
                }
                if depth < 5
                    && target.is_none()
                    && el.CurrentIsEnabled().ok()?.as_bool()
                    && !el.CurrentIsPassword().ok()?.as_bool()
                {
                    if let Some(e) = effect(&el) {
                        target = Some((el.clone(), e))
                    }
                }
                el = walker.GetParentElement(&el).ok()?;
            }
            None
        }
    }
    pub fn ready(&mut self) -> Result<(), String> {
        self.page.unchanged()?;
        if unsafe { effect(&self.el) } != Some(self.before.clone()) {
            return Err("Control changed or covered. Inspect again.".into());
        }
        Ok(())
    }
    pub fn verify(&mut self, g: &InputGuard) -> Option<&'static str> {
        unsafe {
            let start = Instant::now();
            for wait in [90, 150, 260, 380] {
                if start.elapsed() > Duration::from_secs(2) {
                    break;
                }
                check_input(g).ok()?;
                std::thread::sleep(Duration::from_millis(wait));
                check_input(g).ok()?;
                let proof = if let Effect::Link(ref want) = self.before {
                    if want == &self.page.url {
                        return None;
                    }
                    self.page.same_tab().ok()?;
                    let (_, raw) = self
                        .page
                        .a
                        .find_document(&self.page.root, &PageCheck::Shopping)
                        .ok()?;
                    (Url::parse(&raw).ok().as_ref() == Some(want))
                        .then_some("Verified the clicked link's exact destination in the same tab.")
                } else {
                    self.page.unchanged().ok()?;
                    let new = effect(&self.el)?;
                    (std::mem::discriminant(&new) == std::mem::discriminant(&self.before)
                        && new != self.before)
                        .then_some("Verified the clicked control changed its own state.")
                };
                if proof.is_some() {
                    self.page.same_tab().ok()?;
                    check_input(g).ok()?;
                    return proof;
                }
            }
            None
        }
    }
}
#[test]
fn end_requires_stable_extent() {
    let mut p = Progress::default();
    for (pos, size) in [
        (90., 10.),
        (100., 10.),
        (100., 10.),
        (85., 8.),
        (100., 8.),
        (100., 8.),
        (100., 8.),
        (100., 8.),
    ] {
        assert!(!p.observe(pos, size).unwrap())
    }
    assert!(p.observe(100., 8.).unwrap());
    assert!(p.observe(-1., 8.).is_err());
    for _ in 0..3 {
        assert!(!p.observe(51., 5.).unwrap())
    }
    assert!(p.observe(51., 5.).is_err());
}
