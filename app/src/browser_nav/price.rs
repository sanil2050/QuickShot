//! One price request, one bound browser tab. Never search the web for a filter.
use super::*;
use a11y::{PageCheck, PriceControls};
use url::Url;

fn on_site(url: &Url, site: &str) -> bool {
    let host = url
        .domain()
        .unwrap_or_default()
        .strip_prefix("www.")
        .unwrap_or(url.domain().unwrap_or_default());
    match site {
        "amazon" => matches!(
            host,
            "amazon.in" | "amazon.com" | "amazon.co.uk" | "amazon.ca"
        ),
        _ => host == format!("{site}.com"),
    }
}

fn flipkart_listing(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && on_site(url, "flipkart")
        && url.fragment().is_none()
        && match url.path() {
            "/search" => {
                let mut qs = url.query_pairs().filter(|(k, _)| k == "q");
                qs.next().is_some_and(|(_, q)| !q.trim().is_empty()) && qs.next().is_none()
            }
            p => p.ends_with("/pr") && url.query_pairs().any(|(k, v)| k == "sid" && !v.is_empty()),
        }
}

fn price_param(k: &str, v: &str) -> bool {
    k == "p[]"
        && (v.starts_with("facets.price_range.from=") || v.starts_with("facets.price_range.to="))
}

fn flipkart_range(page: &Url, min: u64, max: u64) -> Result<Url, String> {
    if !flipkart_listing(page) || min >= max {
        return Err("Open a Flipkart results page with a valid price range.".into());
    }
    let mut url = page.clone();
    {
        let mut pairs = url.query_pairs_mut();
        pairs.clear();
        for (k, v) in page.query_pairs() {
            if k != "page" && !price_param(&k, &v) {
                pairs.append_pair(&k, &v);
            }
        }
        pairs.append_pair("p[]", &format!("facets.price_range.from={min}"));
        pairs.append_pair("p[]", &format!("facets.price_range.to={max}"));
    }
    native::checked_url(url.as_str())?;
    Ok(url)
}

fn matches_listing(before: &Url, now: &Url) -> bool {
    if before.origin() != now.origin() || before.path() != now.path() {
        return false;
    }
    let terms = |u: &Url| {
        let mut pairs = u
            .query_pairs()
            .filter(|(k, v)| {
                matches!(
                    k.as_ref(),
                    "q" | "sid" | "k" | "query" | "search" | "sort" | "p[]"
                ) && !price_param(k, v)
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<Vec<_>>();
        pairs.sort();
        pairs
    };
    terms(before) == terms(now)
}

pub(super) fn number(raw: &str) -> Option<u64> {
    let s = raw.trim().trim_start_matches(['₹', '$']).trim();
    let s = s.strip_suffix(".00").unwrap_or(s);
    let groups = s.split(',').collect::<Vec<_>>();
    if groups.iter().any(|g|g.is_empty() || !g.bytes().all(|b|b.is_ascii_digit())) {return None;}
    if let [first, middle @ .., last] = groups.as_slice() {
        if last.len()!=3 || !(first.len()<=3 && middle.iter().all(|g|g.len()==3)
            || first.len()<=2 && middle.iter().all(|g|g.len()==2)) {return None;}
    }
    groups.concat().parse().ok()
}

fn fields_equal(controls: &PriceControls, min: u64, max: u64) -> bool {
    controls
        .fields
        .as_ref()
        .is_some_and(|[lo, hi]| number(&lo.1) == Some(min) && number(&hi.1) == Some(max))
}

// URL evidence is only accepted together with the matching live fields.
// A URL QuickShot typed itself is not evidence that the site honored it.
fn field_evidence(url: &Url, c: &PriceControls, min: u64, max: u64) -> bool {
    if !fields_equal(c, min, max) {
        return false;
    }
    let mut bounds = [None, None];
    for (key, value) in url.query_pairs() {
        let i = match key.to_ascii_lowercase().replace(['_', '-'], "").as_str() {
            "minprice" | "pricemin" | "lowprice" | "pricefrom" => 0,
            "maxprice" | "pricemax" | "highprice" | "priceto" => 1,
            _ => continue,
        };
        if bounds[i].is_some() {
            return false;
        }
        let Some(n) = number(&value) else {
            return false;
        };
        bounds[i] = Some(n);
    }
    bounds == [Some(min), Some(max)]
}

struct Filter<'a> {
    win: &'a WindowIdentity,
    guard: &'a InputGuard,
    overlay: &'a OverlayHandle,
    speed: SpeedMode,
    min: u64,
    max: u64,
    accepted: &'a std::cell::Cell<Option<Instant>>,
}

impl Filter<'_> {
    fn check(&self) -> Result<(), String> {
        if self.guard.stopped() {
            return Err("Filtering cancelled".into());
        }
        native::verify_window_foreground(self.win)?;
        a11y::browser_page(self.win.hwnd, PageCheck::SameActionTab)?;
        native::verify_window_foreground(self.win)
    }
    fn scan(&self) -> Result<(Url, PriceControls), String> {
        if self.guard.stopped() {
            return Err("Filtering cancelled".into());
        }
        native::verify_window_foreground(self.win)?;
        a11y::price_controls(self.win.hwnd, self.min, self.max)
    }
    fn click(&self, el: &UiElement, page: &Url) -> Result<(i32, i32), String> {
        let (sw, sh) = screen_dims();
        let ((x, y, w, h), pt) = element_box_and_center(el, sw, sh);
        self.overlay
            .add_target_box(x, y, w, h, None, Some("cyan"), Duration::from_millis(850));
        glide_search_to(pt, self.speed, self.overlay, self.guard, sw, sh).map_err(|e| e.message)?;
        a11y::browser_page(
            self.win.hwnd,
            PageCheck::ExactShopping(page.as_str().into()),
        )?;
        checked_click(self.win, el, pt, self.overlay, self.guard)?;
        self.accepted.set(Some(Instant::now()));
        Ok(pt)
    }
    fn replace(&self, el: &UiElement, page: &Url, value: &str, go: bool) -> Result<(), String> {
        let pt = self.click(el, page)?;
        let focus = a11y::wait_for_editable_focus(self.win, Some(pt), Duration::from_millis(650))?;
        self.check()?;
        if go {
            a11y::browser_page(self.win.hwnd, PageCheck::ShoppingAddress(None))?;
        }
        a11y::verify_editable_still_focused(&focus)?;
        if self.guard.stopped() || !tap_combo(true, VIRTUAL_KEY(b'A' as u16)) {
            return Err("Selection cancelled".into());
        }
        sleep_checked(Duration::from_millis(18), self.guard)?;
        if !go {
            return type_animated(
                value,
                false,
                self.speed,
                &focus,
                self.win,
                self.overlay,
                self.guard,
            );
        }
        // Bounded ASCII chunks keep long, percent-encoded listings responsive
        // without using the clipboard or ever typing a site-provided command.
        for chunk in value.as_bytes().chunks(16) {
            if self.guard.stopped() {
                return Err("Filtering cancelled".into());
            }
            native::verify_window_foreground(self.win)?;
            a11y::verify_editable_still_focused(&focus)?;
            let input: Vec<_> = chunk.iter().flat_map(|c| unicode_pair(*c as u16)).collect();
            if !send_text_events(&input) {
                return Err("Address entry interrupted".into());
            }
        }
        sleep_checked(Duration::from_millis(60), self.guard)?;
        a11y::browser_page(
            self.win.hwnd,
            PageCheck::ShoppingAddress(Some(value.to_owned())),
        )?;
        a11y::verify_editable_still_focused(&focus)?;
        if self.guard.stopped() || !tap_combo(false, VK_RETURN) {
            return Err("Price navigation cancelled".into());
        }
        Ok(())
    }
}

pub(crate) fn apply(
    win: &WindowIdentity,
    min: u64,
    max: u64,
    currency: Option<&str>,
    site: Option<&str>,
    speed: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
    accepted: &std::cell::Cell<Option<Instant>>,
) -> Result<(String, WindowIdentity), String> {
    if min >= max || !native::is_browser_process(&win.process) {
        return Err("Specify two increasing prices in a shopping tab.".into());
    }
    let f = Filter {
        win,
        min,
        max,
        speed,
        overlay,
        guard,
        accepted,
    };
    let (original, mut c) = f.scan()?;
    if site.is_some_and(|s| !on_site(&original, s)) {
        return Err("The active tab does not match the requested site.".into());
    }
    let flip = on_site(&original, "flipkart");
    if flip && !flipkart_listing(&original) {
        return Err("Open the Flipkart product results first.".into());
    }
    let mut page = original.clone();
    let context = |url: &Url, c: &PriceControls| -> Result<(), String> {
        if !matches_listing(&original, url) {
            return Err("Shopping results changed. No further input.".into());
        }
        let known = if flip
            || url
                .domain()
                .is_some_and(|h| h.ends_with(".in") && on_site(url, "amazon"))
        {
            Some("INR")
        } else {
            c.currency.as_deref()
        };
        if currency.is_some() && currency != known
            || c.currency.as_deref() == Some("unknown")
            || (flip && c.currency.as_deref().is_some_and(|u| u != "INR"))
        {
            return Err("Cannot confirm matching price currency on this page.".into());
        }
        Ok(())
    };
    if !flip {
        let mut opened = Vec::new();
        for _ in 0..2 {
            let Some(button) = c.expand.as_ref() else {
                break;
            };
            if c.applied || !opened.is_empty() && opened.contains(&button.name) {
                break;
            }
            opened.push(button.name.clone());
            f.click(button, &page)?;
            sleep_checked(Duration::from_millis(290), guard)?;
            (page, c) = f.scan()?;
            if !matches_listing(&original, &page) {
                return Err("Page changed while opening filters".into());
            }
        }
    }
    context(&page, &c)?;
    let confirmed = |u: &Url, c: &PriceControls| c.applied || field_evidence(u, c, min, max);
    if !confirmed(&page, &c) {
        if let Some(fields) = &c.fields {
            // Set the outer bound first when moving beyond the existing range.
            let order = if number(&fields[1].1).is_some_and(|n| n < min) {
                [1, 0]
            } else {
                [0, 1]
            };
            for i in order {
                let target = [min, max][i];
                let (el, raw) = &c
                    .fields
                    .as_ref()
                    .ok_or("The site changed the price controls.")?[i];
                if number(raw) == Some(target) {
                    continue;
                }
                f.replace(el, &page, &target.to_string(), false)?;
                sleep_checked(Duration::from_millis(200), guard)?;
                (page, c) = f.scan()?;
                context(&page, &c)?;
                if confirmed(&page, &c) {
                    break;
                }
                if !c
                    .fields
                    .as_ref()
                    .is_some_and(|v| number(&v[i].1) == Some(target))
                {
                    return Err("The website did not retain the requested amount. Stopped.".into());
                }
            }
            if !confirmed(&page, &c) {
                if !fields_equal(&c, min, max) {
                    return Err("The price fields changed before Apply.".into());
                }
                if let Some(button) = &c.apply {
                    f.click(button, &page)?;
                }
            }
        } else if flip {
            let url = flipkart_range(&page, min, max)?;
            if !url.as_str().is_ascii() {
                return Err("Unsupported listing URL".into());
            }
            let bar = a11y::scan_window_chrome(win.hwnd)?
                .address_or_search_box
                .ok_or("No verified browser address bar")?;
            f.replace(&bar, &page, url.as_str(), true)?;
        } else {
            return Err("No unique editable price range here. Expose the minimum and maximum price fields and retry.".into());
        }
    }
    let sent = Instant::now();
    loop {
        if confirmed(&page, &c) {
            f.check()?;
            let fresh = native::verify_window_id_foreground(&win.window_id)?;
            return Ok((
                format!("Verified price filter {min} to {max} in the same tab."),
                fresh,
            ));
        }
        if sent.elapsed() > Duration::from_secs(5) {
            return Err("Price filter requested, but the site did not confirm both limits. Check the visible filters.".into());
        }
        sleep_checked(Duration::from_millis(270), guard)?;
        if let Ok((u, controls)) = f.scan() {
            if !matches_listing(&original, &u) {
                return Err("The shopping results changed. Price filter unverified.".into());
            }
            if confirmed(&u, &controls) {
                context(&u, &controls)?;
            }
            page = u;
            c = controls;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_listing_and_other_filters() {
        let u=Url::parse("https://www.flipkart.com/search?q=red+shoes&p%5B%5D=facets.price_range.from%3D10&p%5B%5D=facets.brand%3DNike&sort=asc&page=3").unwrap();
        let filtered = flipkart_range(&u, 500, 1500).unwrap();
        assert!(matches_listing(&u, &filtered));
        assert!(filtered
            .query_pairs()
            .any(|(k, v)| k == "p[]" && v == "facets.brand=Nike"));
        assert!(!filtered.query_pairs().any(|(k, _)| k == "page"));
        let prices = filtered
            .query_pairs()
            .filter(|(k, v)| price_param(k, v))
            .map(|(_, v)| v.into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            prices,
            ["facets.price_range.from=500", "facets.price_range.to=1500"]
        );
        assert!(!field_evidence(
            &filtered,
            &PriceControls::default(),
            500,
            1500
        ));
        assert!(!matches_listing(
            &u,
            &Url::parse("https://www.flipkart.com/search?q=other").unwrap()
        ));
    }
    #[test]
    fn fields_must_agree_with_applied_bounds() {
        let field = |value: &str| {
            (
                UiElement {
                    id: 0,
                    role: "Edit".into(),
                    name: "Price".into(),
                    x: 0.,
                    y: 0.,
                    w: 10.,
                    h: 10.,
                },
                value.to_string(),
            )
        };
        let c = PriceControls {
            fields: Some([field("500"), field("1,500")]),
            ..Default::default()
        };
        let ok =
            Url::parse("https://shop.example.com/catalog?min_price=500&max_price=1500").unwrap();
        assert!(field_evidence(&ok, &c, 500, 1500));
        assert!(!field_evidence(&ok, &c, 400, 1500));
        for params in [
            "?min_price=500",
            "?min_price=500&max_price=2500",
            "?minPrice=500&maxPrice=1500&maxPrice=2000",
        ] {
            assert!(!field_evidence(&ok.join(params).unwrap(), &c, 500, 1500));
        }
    }
    #[test]
    fn reject_untrusted_or_wrong_listing() {
        for s in [
            "https://www.flipkart.com.fake.com/search?q=x",
            "https://flipkart.com/checkout",
            "https://flipkart.com/search?q=a&q=b",
            "https://flipkart.com/search",
            "http://www.flipkart.com/search?q=x",
        ] {
            assert!(flipkart_range(&Url::parse(s).unwrap(), 1, 20).is_err());
        }
    }
}
