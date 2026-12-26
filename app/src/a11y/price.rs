//! Read-only discovery. No UIA references leave the automation thread.
use super::*;

fn clean(label: &str) -> String {
    label
        .to_ascii_lowercase()
        .replace(['₹', '$', ':', '(', ')', '_', '-'], " ")
        .split_whitespace()
        .filter(|s| !matches!(*s, "rs" | "rs." | "inr" | "usd" | "rupees" | "in"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn bound(name: &str, in_price_group: bool) -> Option<usize> {
    let s = clean(name);
    let explicit = s
        .strip_prefix("price ")
        .or_else(|| s.strip_suffix(" price"));
    if explicit.is_none() && !in_price_group {
        return None;
    }
    match explicit.unwrap_or(&s) {
        "min" | "minimum" | "from" | "lower" => Some(0),
        "max" | "maximum" | "to" | "upper" => Some(1),
        _ => None,
    }
}

fn denom(s: &str) -> Option<&'static str> {
    let s = s.to_ascii_lowercase();
    let rs = s.contains('₹')
        || s.split(|c: char| !c.is_ascii_alphabetic())
            .any(|w| matches!(w, "inr" | "rs" | "rupees"));
    let usd = s.contains('$') || s.contains("usd");
    match (rs, usd) {
        (true, false) => Some("INR"),
        (false, true) => Some("USD"),
        (false, false) if !s.contains(['€', '£', '¥']) => None,
        _ => Some("unknown"),
    }
}

fn number(s: &str) -> Option<u64> {
    let lower = s.trim().to_ascii_lowercase();
    let digits = ["₹", "$", "rs.", "rs", "inr", "usd"]
        .into_iter()
        .find_map(|p| lower.strip_prefix(p))
        .unwrap_or(&lower)
        .trim();
    let digits = digits.strip_suffix(".00").unwrap_or(digits);
    if digits.contains(',') {
        let mut groups = digits.rsplit(',');
        if groups.next()?.len() != 3 || groups.any(|s| s.is_empty() || s.len() > 3) {
            return None;
        }
    }
    let digits = digits.replace(',', "");
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

// Ordinary product prices and unselected range options are not proof of a filter.
fn chip(name: &str, min: u64, max: u64) -> bool {
    let s = name.to_ascii_lowercase().replace(['–', '—'], "-");
    let Some(label) = [
        "remove price filter",
        "remove filter price",
        "remove price",
        "applied price",
        "price filter applied",
        "selected price",
        "clear price filter",
    ]
    .iter()
    .find_map(|prefix| s.strip_prefix(prefix)) else {
        return false;
    };
    let label = label.trim_start_matches([':', ',', ' ']);
    label
        .split_once(" to ")
        .or_else(|| label.split_once('-'))
        .is_some_and(|(lo, hi)| number(lo) == Some(min) && number(hi) == Some(max))
}

fn near(x: &UiElement, y: &UiElement) -> bool {
    let (a, b) = x.center();
    let (c, d) = y.center();
    (a - c).abs() <= 260. && (b - d).abs() <= 130.
}

// Ignore controls in nested ads or embedded forms even when their names match.
unsafe fn in_document(
    a: &Automation,
    doc: &IUIAutomationElement,
    el: &IUIAutomationElement,
) -> bool {
    let Ok(walker) = a.api.ControlViewWalker() else {
        return false;
    };
    let mut parent = el.clone();
    for _ in 0..32 {
        let Ok(next) = walker.GetParentElement(&parent) else {
            return false;
        };
        let Ok(role) = next.CurrentControlType() else {
            return false;
        };
        if role == UIA_DocumentControlTypeId {
            return a.api.CompareElements(&next, doc).is_ok_and(|v| v.as_bool());
        }
        parent = next;
    }
    false
}

#[allow(non_upper_case_globals)]
pub(super) unsafe fn discover(
    a: &Automation,
    doc: &IUIAutomationElement,
    min: u64,
    max: u64,
) -> Result<PriceControls, String> {
    let mut out = PriceControls::default();
    let flipkart = accessible_url(doc).is_some_and(|u| {
        matches!(u.domain(), Some("flipkart.com" | "www.flipkart.com")) && u.scheme() == "https"
    });
    let (sw, sh) = size();
    let visible = a
        .api
        .CreatePropertyCondition(
            UIA_IsOffscreenPropertyId,
            &windows::core::VARIANT::from(false),
        )
        .map_err(|e| e.to_string())?;
    let items = doc
        .FindAllBuildCache(TreeScope_Descendants, &visible, &a.focus_request)
        .map_err(|_| "Cannot inspect price filters")?;
    let count = items.Length().map_err(|_| "Price filters unavailable")?;
    if count > 3000 {
        return Err("Too many visible controls. Open just the Price filter.".into());
    }
    let mut headings = vec![];
    let mut candidates = vec![];
    let mut price_openers = vec![];
    let mut filter_openers = vec![];
    let mut buttons = vec![];
    let mut currency = String::new();
    for i in 0..count {
        let el = items
            .GetElement(i)
            .map_err(|_| "Page changed while reading price controls")?;
        let Some(role) = el.CachedControlType().ok() else {
            continue;
        };
        if !matches!(
            role,
            UIA_TextControlTypeId
                | UIA_GroupControlTypeId
                | UIA_ButtonControlTypeId
                | UIA_EditControlTypeId
                | UIA_ComboBoxControlTypeId
        ) {
            continue;
        }
        let Some(ui) = control(&el, sw, sh, true) else {
            continue;
        };
        if ui.name.chars().count() >= 128 {
            continue;
        }
        let name = clean(&ui.name);
        let heading = matches!(
            name.as_str(),
            "price" | "price range" | "filter by price" | "price filter"
        );
        let is_chip = chip(&ui.name, min, max);
        let is_edit = role == UIA_EditControlTypeId && bound(&ui.name, true).is_some();
        let is_select = role == UIA_ComboBoxControlTypeId && flipkart;
        let is_button = role == UIA_ButtonControlTypeId
            && matches!(
                name.as_str(),
                "filters"
                    | "filter"
                    | "show filters"
                    | "all filters"
                    | "open filters"
                    | "show price filters"
                    | "go"
                    | "apply"
                    | "apply price"
                    | "apply filter"
                    | "apply filters"
                    | "apply price filter"
                    | "show results"
            );
        if !(heading || is_chip || is_edit || is_select || is_button) || !in_document(a, doc, &el) {
            continue;
        }
        if is_chip {
            out.applied = true;
            currency.push_str(&ui.name);
            continue;
        }
        if heading {
            headings.push(ui.clone());
        }
        if is_edit || is_select {
            candidates.push((ui, el, is_select));
            continue;
        }
        if role != UIA_ButtonControlTypeId {
            continue;
        }
        if heading || name == "show price filters" {
            let collapsed = el
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )
                .and_then(|p| p.CurrentExpandCollapseState())
                .is_ok_and(|s| s == ExpandCollapseState_Collapsed);
            if collapsed || name == "show price filters" {
                price_openers.push(ui);
            }
        } else if matches!(
            name.as_str(),
            "filters" | "filter" | "open filters" | "show filters" | "all filters"
        ) {
            filter_openers.push(ui);
        } else {
            buttons.push(ui);
        }
    }
    let mut fields = [vec![], vec![]];
    let mut selects = vec![];
    for (ui, el, select) in candidates {
        let group = headings.iter().find(|h| {
            let (x, y) = ui.center();
            h.y <= y && y - h.y <= 260. && x >= h.x - 70. && x <= h.x + h.w + 245.
        });
        if select {
            if group.is_none() {
                continue;
            }
            let value = [
                UIA_ValueValuePropertyId,
                UIA_LegacyIAccessibleValuePropertyId,
            ]
            .iter()
            .find_map(|id| {
                let v = el.GetCurrentPropertyValue(*id).ok()?;
                let s = windows::core::BSTR::try_from(&v).ok()?.to_string();
                (denom(&s).is_none_or(|unit| unit == "INR"))
                    .then(|| number(&s))
                    .flatten()
            });
            let value = value.or_else(|| {
                (denom(&ui.name) == Some("INR"))
                    .then(|| number(&ui.name))
                    .flatten()
            });
            selects.push((ui, value));
            continue;
        }
        let Some(idx) = bound(&ui.name, group.is_some()) else {
            continue;
        };
        let Ok(v) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) else {
            continue;
        };
        if !v.CurrentIsReadOnly().is_ok_and(|r| !r.as_bool()) {
            continue;
        }
        let Ok(value) = v.CurrentValue().map(|s| s.to_string()) else {
            continue;
        };
        if !value.is_empty() && number(&value).is_none() {
            continue;
        }
        if let Some(group) = group {
            currency.push_str(&group.name);
            currency.push(' ');
        }
        currency.push_str(&ui.name);
        currency.push(' ');
        currency.push_str(&value);
        currency.push(' ');
        fields[idx].push((ui, value));
    }
    if selects.len() == 2 {
        selects.sort_by(|x, y| x.0.x.total_cmp(&y.0.x));
        let [(left, lo), (right, hi)] = selects.as_slice() else {
            unreachable!()
        };
        if left.x + left.w <= right.x
            && (left.y - right.y).abs() < 20.
            && near(left, right)
            && *lo == Some(min)
            && *hi == Some(max)
        {
            out.applied = true;
            currency.push('₹');
        }
    }
    let [mut low, mut high] = fields;
    if low.len() > 1 || high.len() > 1 {
        return Err("Multiple price inputs. Show one price filter.".into());
    }
    if let (Some(lo), Some(hi)) = (low.pop(), high.pop()) {
        if !near(&lo.0, &hi.0) || lo.0.center() == hi.0.center() {
            return Err("No single price range group.".into());
        }
        buttons.retain(|b| near(b, &lo.0) && near(b, &hi.0) && b.center().1 >= lo.0.y.min(hi.0.y));
        if buttons.len() == 1 {
            out.apply = buttons.pop();
        }
        out.fields = Some([lo, hi]);
    } else if price_openers.len() == 1 {
        out.expand = price_openers.pop();
    } else if headings.is_empty() && filter_openers.len() == 1 {
        out.expand = filter_openers.pop();
    }
    out.currency = denom(&currency).map(str::to_owned);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn needs_price_context() {
        assert_eq!(bound("Minimum price ($)", false), Some(0));
        assert_eq!(bound("Price to", false), Some(1));
        assert_eq!(bound("Max", true), Some(1));
        assert_eq!(bound("From", false), None);
        assert_eq!(bound("Min quantity", true), None);
        assert_eq!(bound("Search", true), None);
    }
    #[test]
    fn selected_bounds_only() {
        assert!(chip("Remove price filter: ₹1,000 to ₹2,500", 1000, 2500));
        assert!(chip("Applied price: $12.00–$27", 12, 27));
        assert!(!chip("₹1,000 to ₹2,500", 1000, 2500));
        assert!(!chip("Remove price: ₹1,000 - ₹2,500+", 1000, 2500));
        assert!(!chip("Remove price: 1000 to 2500", 1000, 250));
        assert_eq!(denom("Rs. 300"), Some("INR"));
        assert_eq!(denom("₹1 $2"), Some("unknown"));
    }
}
