use super::*;
use url::Url;
fn host(u: &Url, h: &str) -> bool {
    u.scheme() == "https"
        && u.host_str() == Some(h)
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
}
pub(crate) fn gmail_slot(u: &Url) -> Option<u8> {
    if !host(u, "mail.google.com") {
        return None;
    }
    let (n, _) = u.path().strip_prefix("/mail/u/")?.split_once('/')?;
    if n.len() != 1 {
        return None;
    }
    n.parse().ok()
}
fn verified(u: &Url, slot: Option<u8>) -> bool {
    match slot {
        Some(n) => {
            gmail_slot(u) == Some(n)
                && u.path() == format!("/mail/u/{n}/")
                && u.fragment()
                    .is_some_and(|f| f == "inbox" || f.starts_with("inbox/"))
        }
        None => {
            host(u, "accounts.google.com")
                && matches!(
                    u.path(),
                    "/AccountChooser"
                        | "/v3/signin/accountchooser"
                        | "/signin/v2/identifier/accountchooser"
                )
        }
    }
}
pub(crate) fn gmail_switch(
    w: &WindowIdentity,
    from: &Url,
    target: &str,
    slot: Option<u8>,
    speed: SpeedMode,
    overlay: &OverlayHandle,
    g: &InputGuard,
    attempted: &mut bool,
    t4: &mut Option<Instant>,
) -> Result<String, String> {
    let crate::protocol::ActionCommand::OpenUrl { url } =
        crate::agent::WebGoal::Gmail(slot).command()
    else {
        unreachable!()
    };
    if target != url || gmail_slot(from).is_none() {
        return Err("Invalid Gmail action".into());
    }
    let check = || -> Result<(), String> {
        if g.stopped() || crate::safety::is_takeover_triggered() {
            return Err("Stopped".into());
        }
        native::verify_window_foreground(w)?;
        if a11y::read_site(w.hwnd, false)? != *from {
            return Err("Gmail tab changed".into());
        }
        Ok(())
    };
    check()?;
    a11y::browser_page(w.hwnd, a11y::PageCheck::BindActionTab)?;
    let el = a11y::scan_window_chrome(w.hwnd)?
        .address_or_search_box
        .ok_or("No verified address bar")?;
    let (sw, sh) = screen_dims();
    let (_, px) = element_box_and_center(&el, sw, sh);
    glide_search_to(px, speed, overlay, g, sw, sh).map_err(|e| e.message)?;
    check()?;
    *attempted = true;
    checked_click(w, &el, px, overlay, g)?;
    *t4 = Some(Instant::now());
    let focus = a11y::wait_for_editable_focus(w, Some(px), Duration::from_millis(850))?;
    a11y::browser_page(w.hwnd, a11y::PageCheck::ShoppingAddress(None))?;
    a11y::verify_editable_still_focused(&focus)?;
    if g.stopped() || !tap_combo(true, VIRTUAL_KEY(b'A' as u16)) {
        return Err("Selection cancelled".into());
    }
    type_animated(target, false, speed, &focus, w, overlay, g)?;
    check()?;
    a11y::browser_page(
        w.hwnd,
        a11y::PageCheck::ShoppingAddress(Some(target.to_owned())),
    )?;
    a11y::verify_editable_still_focused(&focus)?;
    if g.stopped() || !tap_combo(false, VK_RETURN) {
        return Err("Navigation cancelled".into());
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(9) {
        sleep_checked(Duration::from_millis(220), g)?;
        native::verify_window_foreground(w)?;
        a11y::browser_page(w.hwnd, a11y::PageCheck::SameActionTab)?;
        if a11y::read_site(w.hwnd, false).is_ok_and(|u| verified(&u, slot)) {
            return Ok(match slot{Some(n)=>format!("Gmail inbox loaded in session {}. Account owner not verified.",n+1),
                None=>"Google account chooser opened. Select the account yourself. No switch confirmed.".into()});
        }
    }
    Err(
        "Gmail navigation sent. Destination unverified. Check for a sign-in prompt. No retry."
            .into(),
    )
}
#[test]
fn inbox_proof() {
    let check = |s: &str, slot| verified(&Url::parse(s).unwrap(), slot);
    assert!(check("https://mail.google.com/mail/u/1/#inbox", Some(1)));
    assert!(!check("https://mail.google.com/mail/u/0/#inbox", Some(1)));
    assert!(!check(
        "https://mail.google.com.evil.invalid/mail/u/1/#inbox",
        Some(1)
    ));
    assert!(!check("https://accounts.google.com/signin", None));
    assert!(check("https://accounts.google.com/AccountChooser", None));
}
