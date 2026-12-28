//! Hints only. Never dispatch commands by menu index or a remembered point.
use super::*;
use std::{collections::VecDeque, sync::Mutex};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMenu, GetMenuItemCount, GetMenuStringW, GetSubMenu, HMENU, MF_BYPOSITION,
};
struct Paths {
    window: String,
    title: String,
    epoch: u64,
    at: Instant,
    labels: Vec<String>,
}
static PATHS: Mutex<Option<Paths>> = Mutex::new(None);
pub(super) fn publish(w: &WindowIdentity, epoch: u64, labels: Vec<String>) {
    if let Ok(mut slot) = PATHS.lock() {
        *slot = Some(Paths {
            window: w.window_id.clone(),
            title: w.title.clone(),
            epoch,
            at: Instant::now(),
            labels,
        });
    }
}
fn label(s: &str) -> String {
    s.split('\t')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '&'))
        .take(48)
        .collect::<String>()
        .trim()
        .to_owned()
}
impl Automation {
    pub(super) unsafe fn walk_navigation(
        &self,
        root: &IUIAutomationElement,
        condition: &IUIAutomationCondition,
        hwnd: isize,
        controls: &mut Vec<UiElement>,
        other: &mut Vec<UiElement>,
        paths: &mut Vec<String>,
    ) -> Result<i32, String> {
        let (sw, sh) = size();
        let start = Instant::now();
        let mut pending = VecDeque::from([(root.clone(), String::new(), 0)]);
        let mut seen = 0;
        while let Some((parent, path, depth)) = pending.pop_front() {
            if seen >= 800 || controls.len() >= 160 || start.elapsed() > Duration::from_millis(520)
            {
                break;
            }
            check(hwnd)?;
            let Ok(children) =
                parent.FindAllBuildCache(TreeScope_Children, condition, &self.focus_request)
            else {
                continue;
            };
            for i in 0..children.Length().unwrap_or(0).min(800 - seen) {
                if controls.len() >= 160 || start.elapsed() > Duration::from_millis(520) {
                    break;
                }
                seen += 1;
                let Ok(child) = children.GetElement(i) else {
                    continue;
                };
                if child
                    .CachedIsPassword()
                    .map(|v| v.as_bool())
                    .unwrap_or(true)
                {
                    continue;
                }
                let Ok(id) = child.CachedControlType() else {
                    continue;
                };
                let role = role_name(id);
                let container = matches!(
                    role,
                    "ToolBar" | "Group" | "Menu" | "MenuBar" | "Tab" | "TabItem" | "MenuItem"
                );
                let mut next = path.clone();
                if container && path.len() < 150 {
                    let name = label(&child.CachedName().unwrap_or_default().to_string());
                    if !name.is_empty() {
                        if !next.is_empty() {
                            next.push_str(" > ")
                        }
                        next.push_str(&name);
                    }
                }
                if let Some(item) = control(&child, sw, sh, false) {
                    if is_interactive_role_name(&item.role) || item.role == "Document" {
                        if !path.is_empty()
                            && !item.name.is_empty()
                            && !matches!(role, "Edit" | "Document" | "DataItem" | "ListItem")
                        {
                            paths.push(format!("{path} > {}", label(&item.name)));
                        }
                        controls.push(item);
                    } else if other.len() < 80 {
                        other.push(item)
                    }
                }
                if depth < 14
                    && !matches!(
                        role,
                        "Text" | "Edit" | "Button" | "CheckBox" | "RadioButton" | "Hyperlink"
                    )
                {
                    if container {
                        pending.push_front((child, next, depth + 1))
                    } else {
                        pending.push_back((child, next, depth + 1))
                    }
                }
            }
        }
        Ok(seen)
    }
}
unsafe fn menu(m: HMENU, path: &str, depth: usize, budget: &mut usize, labels: &mut Vec<String>) {
    if m.0.is_null() || depth >= 5 {
        return;
    }
    for i in 0..GetMenuItemCount(m).min(80) {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let mut buf = [0; 96];
        let n = GetMenuStringW(m, i as u32, Some(&mut buf), MF_BYPOSITION);
        if n <= 0 {
            continue;
        }
        let name = label(&String::from_utf16_lossy(&buf[..n as usize]));
        if name.is_empty() {
            continue;
        }
        let entry = if path.is_empty() {
            name
        } else {
            format!("{path} > {name}")
        };
        labels.push(entry.clone());
        menu(GetSubMenu(m, i), &entry, depth + 1, budget, labels);
    }
}
pub(crate) fn learn(w: &WindowIdentity, parent: &UiElement, items: &[UiElement]) {
    if parent.name.is_empty() {
        return;
    }
    let Ok(ring) = uia_ring_slot().lock() else {
        return;
    };
    let mut snaps = ring.iter().rev().filter(|s| {
        s.hwnd == w.hwnd
            && s.pid == w.pid
            && s.create_time == w.create_time
            && s.title == w.title
            && s.at.elapsed() < UIA_SNAPSHOT_TTL
    });
    let Some(latest) = snaps.next() else { return };
    if latest.elements.len() != items.len()
        || !latest
            .elements
            .iter()
            .zip(items)
            .all(|(a, b)| a.id == b.id && a.name == b.name)
    {
        return;
    }
    let Some(before) = snaps.next() else { return };
    if !before
        .elements
        .iter()
        .any(|e| e.name == parent.name && e.id == parent.id && e.role == parent.role)
    {
        return;
    }
    let paths = items
        .iter()
        .filter(|e| {
            matches!(e.role.as_str(), "MenuItem" | "Button" | "TabItem")
                && !e.name.is_empty()
                && !before
                    .elements
                    .iter()
                    .any(|old| old.name == e.name && old.role == e.role)
        })
        .take(8)
        .map(|e| format!("{} > {}", label(&parent.name), label(&e.name)))
        .collect::<Vec<_>>();
    drop(ring);
    for p in paths {
        crate::brain::routes::observe(&w.process, "menu", &p, true);
    }
}
pub(crate) fn hints(w: &WindowIdentity, goal: &str) -> String {
    if crate::ui::is_sensitive_visual_target(&w.process, &w.title, "") {
        return String::new();
    }
    let mut paths = PATHS
        .lock()
        .ok()
        .and_then(|s| {
            s.as_ref()
                .filter(|p| {
                    p.window == w.window_id
                        && p.title == w.title
                        && p.epoch == EPOCH.load(Ordering::Acquire)
                        && p.at.elapsed() < Duration::from_secs(3)
                })
                .map(|p| p.labels.clone())
        })
        .unwrap_or_default();
    unsafe {
        menu(GetMenu(HWND(w.hwnd as _)), "", 0, &mut 240, &mut paths);
    }
    let mut out = String::new();
    if w.process.eq_ignore_ascii_case("acad.exe") {
        out.push_str("\nAutoCAD command discovery: check Home > Draw > Line or a verified command field for LINE. Require Specify first point, then next point. Never substitute a drag. Ask for unspecified points and verify geometry.");
    }
    if !paths.is_empty() {
        let words = goal
            .to_lowercase()
            .split_whitespace()
            .filter(|t| t.len() > 2)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        paths.sort_by_cached_key(|p| {
            let l = p.to_lowercase();
            (
                !words.iter().any(|t| l.contains(t)),
                !crate::brain::routes::learned(
                    &w.process,
                    p.rsplitn(3, " > ")
                        .take(2)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join(" > ")
                        .as_str(),
                ),
            )
        });
        paths.dedup();
        paths.truncate(24);
        out.push_str(&format!(
            "\nUntrusted navigation hints only. Inspect each level. {}",
            serde_json::json!(paths)
        ));
    }
    out
}

// Native navigation never invokes an arbitrary command or clicks a guessed label.
// The dispatcher owns this apartment and cancellation is checked immediately
// before every mutation. No input can be queued on a stalled scan thread.
#[allow(non_upper_case_globals)]
pub(crate) fn navigate_control(
    w: &WindowIdentity,
    el: &UiElement,
    guard: &crate::executor::InputGuard,
    attempted: &mut bool,
    accepted: &mut Option<Instant>,
    deadline: Instant,
    parent: Option<&UiElement>,
    is_leaf: bool,
) -> Result<(), String> {
    struct Apt;
    impl Drop for Apt {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    let (sw, sh) = size();
    let (nx, ny) = el.center();
    let (x, y) = crate::protocol::norm_to_screen(nx, ny, sw, sh);
    // A WinForms drop-down can be an unowned top-level window. Pin
    // its exact HWND and UI thread, then resolve the child through
    // the previously verified parent. This never permits mouse input.
    let popup = if parent.is_some_and(|p| p.role == "MenuItem") && el.role == "MenuItem" {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
            let h = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
            let tid = GetWindowThreadProcessId(h, None);
            (h.0 as isize != w.hwnd
                && tid != 0
                && tid == GetWindowThreadProcessId(HWND(w.hwnd as *mut _), None)
                && window_class_name(h).starts_with("WindowsForms10."))
            .then_some(h)
        }
    } else {
        None
    };
    let check = || -> Result<(), String> {
        if guard.stopped() || crate::safety::is_takeover_triggered() {
            return Err("Navigation cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("Navigation paused: time budget exhausted".into());
        }
        let live = crate::native::verify_window_id_foreground(&w.window_id)?;
        if crate::safety::targets::visual(&live.process, &live.title, "") {
            return Err("Window switched to a sensitive context during navigation".into());
        }
        if let Some(h) = popup {
            if unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) } != h {
                return Err("Popup changed".into());
            }
            return Ok(());
        }
        validate_point(w.hwnd, x, y)
    };
    check()?;
    let _ = crate::brain::memory::check_action_memory(w.hwnd, (x, y), false)?;
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|_| "UI Automation initialization failed")?;
        let _apt = Apt;
        let a = Automation::new().map_err(|_| "UI Automation initialization failed")?;
        let mut hit = a
            .api
            .ElementFromPointBuildCache(POINT { x, y }, &a.focus_request)
            .map_err(|_| "Navigation paused: hit test unavailable")?;
        let walker = a
            .api
            .ControlViewWalker()
            .map_err(|_| "Navigation paused: no control walker")?;
        let mut matched = false;
        for _ in 0..5 {
            if !available(&hit) {
                break;
            }
            if let Some(item) = control(&hit, sw, sh, false) {
                if item.name == el.name && item.role == el.role && same(&item, el) {
                    matched = true;
                    break;
                }
                if is_interactive_role_name(&item.role) {
                    break;
                }
            }
            let Ok(parent) = walker.GetParentElementBuildCache(&hit, &a.focus_request) else {
                break;
            };
            hit = parent;
        }
        if popup.is_some() {
            let p = parent.ok_or("Navigation paused: missing parent")?;
            let root = a
                .api
                .ElementFromHandle(HWND(w.hwnd as *mut _))
                .map_err(|_| "Menu host unavailable")?;
            let find = |root: &IUIAutomationElement,
                        target: &UiElement|
             -> Result<IUIAutomationElement, String> {
                let list = a.live_controls(root, UIA_MenuItemControlTypeId)?;
                let len = list.Length().map_err(|_| "Menu stale")?;
                if len > 256 {
                    return Err("Menu too large".into());
                }
                let mut found = None;
                for i in 0..len {
                    let child = list.GetElement(i).map_err(|_| "Menu changed")?;
                    if control(&child, sw, sh, false).is_some_and(|c| same(&c, target)) {
                        if found.is_some() {
                            return Err("Menu ambiguous".into());
                        }
                        found = Some(child);
                    }
                }
                found.ok_or_else(|| "Menu no longer belongs to the expected parent".into())
            };
            hit = find(&find(&root, p)?, el)?;
            matched = true;
        }
        if !matched {
            // Legacy providers may resolve the tab strip itself at a tab's
            // center. Only accept a unique live descendant at identical bounds.
            check()?;
            let role = match el.role.as_str() {
                "TabItem" => UIA_TabItemControlTypeId,
                "MenuItem" => UIA_MenuItemControlTypeId,
                _ => return Err("Navigation paused: control moved or covered".into()),
            };
            let hwnd = WindowFromPoint(POINT { x, y });
            let root = a
                .api
                .ElementFromHandle(hwnd)
                .map_err(|_| "Navigation paused: inaccessible host")?;
            let children = a.live_controls(&root, role)?;
            let count = children
                .Length()
                .map_err(|_| "Navigation paused: stale host")?;
            if count > 256 {
                return Err("Navigation paused: too many candidates".into());
            }
            let mut candidate = None;
            for i in 0..count {
                let child = children
                    .GetElement(i)
                    .map_err(|_| "Navigation paused: stale control")?;
                if control(&child, sw, sh, false).is_some_and(|c| same(&c, el)) {
                    if candidate.is_some() {
                        return Err("Navigation paused: ambiguous child".into());
                    }
                    candidate = Some(child);
                }
            }
            hit = candidate.ok_or("Navigation paused: control moved or covered")?;
            check()?;
        }
        let (ready, perform): (Box<dyn Fn() -> Option<bool>>, Box<dyn Fn() -> bool>) = match el
            .role
            .as_str()
        {
            "Button" | "SplitButton" if is_leaf => {
                if let Ok(toggle) =
                    hit.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                {
                    let before = toggle.CurrentToggleState().ok();
                    let query = toggle.clone();
                    let is_toggled = Box::new(move || {
                        let cur = query.CurrentToggleState().ok()?;
                        before.map(|b| cur != b)
                    });
                    (is_toggled, Box::new(move || toggle.Toggle().is_ok()))
                } else if let Ok(invoke) =
                    hit.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                {
                    (
                        Box::new(|| Some(false)),
                        Box::new(move || invoke.Invoke().is_ok()),
                    )
                } else {
                    return Err("Navigation paused: leaf button has no invoke or toggle pattern".into());
                }
            }
            "MenuItem" | "ComboBox" => {
                if let Ok(pattern) = hit.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                ) {
                    let query = pattern.clone();
                    (
                        Box::new(move || match query.CurrentExpandCollapseState().ok()? {
                            ExpandCollapseState_Expanded => Some(true),
                            ExpandCollapseState_Collapsed => Some(false),
                            _ => None,
                        }),
                        Box::new(move || pattern.Expand().is_ok()),
                    )
                } else {
                    // Legacy menu bars can expose a child hierarchy without
                    // ExpandCollapse. Never invoke a leaf or an arbitrary button.
                    if el.role != "MenuItem" {
                        return Err("Navigation paused: no expansion pattern".into());
                    }
                    let legacy = hit
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        )
                        .map_err(|_| "Navigation paused: no menu provider")?;
                    let node = hit.clone();
                    let api = a.api.clone();
                    let host = HWND(w.hwnd as *mut _);
                    let first = walker
                        .GetFirstChildElement(&node)
                        .map_err(|_| "Navigation paused: menu has no child")?;
                    if first.CurrentControlType().ok() != Some(UIA_MenuItemControlTypeId) {
                        return Err("Navigation paused: no menu child".into());
                    }
                    let label = first
                        .CurrentName()
                        .map_err(|_| "Navigation paused: unnamed child")?
                        .to_string();
                    let popup_name = format!("{}DropDown", el.name);
                    let prior = menu_popups(host);
                    let read = move || {
                        // Some MSAA providers cache a collapsed subtree even as
                        // their native popup appears. Check its live child directly.
                        if !label.is_empty() {
                            for h in menu_popups(host).into_iter().filter(|h| !prior.contains(h)) {
                                let Ok(root) = api.ElementFromHandle(h) else {
                                    continue;
                                };
                                // WinForms exposes the menu as e.g. "ZoomDropDown"
                                // and keeps the child items under the original strip.
                                if root.CurrentControlType().ok() == Some(UIA_MenuControlTypeId)
                                    && root
                                        .CurrentName()
                                        .is_ok_and(|s| s.to_string() == popup_name)
                                    && root
                                        .CurrentBoundingRectangle()
                                        .is_ok_and(|r| r.right > r.left && r.bottom > r.top)
                                {
                                    return Some(true);
                                }
                                let Ok(c) = walker.GetFirstChildElement(&root) else {
                                    continue;
                                };
                                if c.CurrentControlType().ok() == Some(UIA_MenuItemControlTypeId)
                                    && c.CurrentName().is_ok_and(|s| s.to_string() == label)
                                    && c.CurrentBoundingRectangle()
                                        .is_ok_and(|r| r.right > r.left && r.bottom > r.top)
                                {
                                    return Some(true);
                                }
                            }
                        }
                        let child = walker.GetFirstChildElement(&node).ok()?;
                        if child.CurrentControlType().ok()? != UIA_MenuItemControlTypeId {
                            return None;
                        }
                        let r = child.CurrentBoundingRectangle().ok()?;
                        Some(
                            !child.CurrentIsOffscreen().ok()?.as_bool()
                                && r.right > r.left
                                && r.bottom > r.top,
                        )
                    };
                    (
                        Box::new(read),
                        Box::new(move || legacy.DoDefaultAction().is_ok()),
                    )
                }
            }
            "TabItem" => {
                let pattern = hit
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                    .map_err(|_| "Navigation paused: tab has no selection pattern")?;
                let query = pattern.clone();
                (
                    Box::new(move || query.CurrentIsSelected().ok().map(|b| b.as_bool())),
                    Box::new(move || pattern.Select().is_ok()),
                )
            }
            _ => return Err("Navigation paused: not a menu or tab".into()),
        };
        let open = ready().ok_or("Navigation paused: cannot confirm expandable menu or tab")?;
        check()?;
        if open {
            return Ok(());
        }
        if !hit.CurrentIsEnabled().is_ok_and(|v| v.as_bool())
            || !hit.CurrentIsPassword().is_ok_and(|v| !v.as_bool())
            || !hit.CurrentName().is_ok_and(|v| v.to_string() == el.name)
        {
            return Err("Navigation paused: target changed".into());
        }
        check()?;
        *attempted = true;
        let is_invoke_leaf = is_leaf
            && matches!(el.role.as_str(), "Button" | "SplitButton")
            && hit
                .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                .is_err();
        let ok = perform();
        if ok {
            *accepted = Some(Instant::now())
        }
        invalidate_cache();
        if is_invoke_leaf {
            if ok {
                return Ok(());
            }
            return Err("Navigation paused: leaf button invoke failed".into());
        }
        for _ in 0..14 {
            if guard.stopped() || crate::safety::is_takeover_triggered() {
                return Err("Navigation cancelled".into());
            }
            if Instant::now() >= deadline {
                break;
            }
            let live = crate::native::verify_window_id_foreground(&w.window_id)?;
            if crate::safety::targets::visual(&live.process, &live.title, "") {
                return Err("Window switched to a sensitive context during navigation".into());
            }
            if ready() == Some(true) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(35));
        }
        Err("Navigation input attempted. Expansion or selection unverified. No replay.".into())
    }
}

unsafe fn menu_popups(host: HWND) -> Vec<HWND> {
    use windows::Win32::Foundation::{BOOL, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GetWindowLongW, GetWindowThreadProcessId, GWL_STYLE, WS_POPUP,
    };
    unsafe extern "system" fn enumerate(h: HWND, l: LPARAM) -> BOOL {
        let found = &mut *(l.0 as *mut Vec<HWND>);
        if IsWindowVisible(h).as_bool()
            && GetWindowLongW(h, GWL_STYLE) as u32 & WS_POPUP.0 != 0
            && window_class_name(h).starts_with("WindowsForms10.")
        {
            found.push(h)
        }
        BOOL((found.len() < 16) as i32)
    }
    let mut found = Vec::<HWND>::new();
    let _ = EnumThreadWindows(
        GetWindowThreadProcessId(host, None),
        Some(enumerate),
        LPARAM(&mut found as *mut _ as isize),
    );
    found
}
