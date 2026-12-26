//! Search scope and postconditions. Never infer a host from the page title.
use super::*;
use serde_json::{json, Value};
use std::sync::{mpsc, Mutex};
use url::Url;
type Result<T> = std::result::Result<T, String>;
pub(crate) fn request(raw: &str) -> Option<crate::protocol::ActionCommand> {
    let s = crate::protocol::polite_request(raw);
    let l = s.to_ascii_lowercase();
    if raw.trim_end().ends_with('?') || s.contains('"') || s.contains(" then ") {
        return None;
    }
    for p in [
        "search google for ",
        "google search for ",
        "google search ",
        "search on google for ",
        "google ",
    ] {
        if l.starts_with(p) {
            let q = s[p.len()..].trim();
            if q.eq_ignore_ascii_case("this") {
                return Some(crate::protocol::ActionCommand::BrowserSearch {
                    query: "google this".into(),
                });
            }
            if q.is_empty() {
                return None;
            }
            let mut u = Url::parse("https://www.google.com/search").ok()?;
            u.query_pairs_mut().append_pair("q", q);
            return Some(crate::protocol::ActionCommand::OpenUrl { url: u.to_string() });
        }
    }
    for p in ["search for ", "search ", "find "] {
        if l.starts_with(p) {
            let q = s[p.len()..].trim();
            if q.is_empty()
                || [
                    "chrome for ",
                    "in chrome for ",
                    "windows ",
                    "and open ",
                    "file manager",
                    "in explorer",
                ]
                .iter()
                .any(|v| q.to_ascii_lowercase().starts_with(v))
                || native::explorer_alias(q)
            {
                return None;
            }
            return Some(crate::protocol::ActionCommand::BrowserSearch { query: q.into() });
        }
    }
    None
}
fn host(u: &Url) -> Result<&str> {
    if u.scheme() != "https"
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return Err("Use a verified HTTPS website".into());
    }
    let h = u.domain().ok_or("Missing website")?;
    Ok(h.strip_prefix("www.").unwrap_or(h))
}
fn base(u: &Url) -> Result<&'static str> {
    Ok(match host(u)? {
        "reddit.com" => "reddit",
        "youtube.com" => "youtube",
        "amazon.in" => "amazon.in",
        "amazon.com" => "amazon.com",
        "flipkart.com" => "flipkart",
        "github.com" => "github",
        "google.com" | "bing.com" | "duckduckgo.com" => "web",
        h if h == "wikipedia.org"
            || h.strip_suffix(".wikipedia.org").is_some_and(|v| {
                v.len() <= 12 && v.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
            }) =>
        {
            "wikipedia"
        }
        _ => "other",
    })
}
fn destination(u: &Url, q: &str) -> Result<Option<Url>> {
    let site = base(u)?;
    let mut q = q.trim();
    let low = q.to_ascii_lowercase();
    for name in [
        "reddit",
        "flipkart",
        "github",
        "amazon",
        "youtube",
        "wikipedia",
    ] {
        for sep in [" on ", " in "] {
            let suffix = format!("{sep}{name}");
            if low.ends_with(&suffix) {
                if !site.starts_with(name) {
                    return Err(format!("Focus the requested {name} tab first."));
                }
                q = q[..q.len() - suffix.len()].trim();
                break;
            }
        }
    }
    let mut params = vec![];
    let (path, key) = match site {
        "reddit" => {
            let l = q.to_ascii_lowercase();
            if l.contains("subreddits") || l.contains("subreddit ") || l.contains("communities") {
                params.push(("type", "sr"));
                for p in [
                    "subreddits about ",
                    "subreddits for ",
                    "subreddits on ",
                    "communities for ",
                    "communities about ",
                ] {
                    if l.starts_with(p) {
                        q = &q[p.len()..];
                        break;
                    }
                }
                for p in [" subreddits", " communities"] {
                    if l.ends_with(p) && q.len() == l.len() {
                        q = &q[..q.len() - p.len()];
                        break;
                    }
                }
            }
            ("/search/", "q")
        }
        "youtube" => ("/results", "search_query"),
        "github" => {
            params.push(("type", "repositories"));
            if q.to_ascii_lowercase().ends_with(" projects") {
                q = &q[..q.len() - 9]
            }
            ("/search", "q")
        }
        "wikipedia" => ("/wiki/Special:Search", "search"),
        "amazon.in" | "amazon.com" | "flipkart" => {
            let l = q.to_ascii_lowercase();
            let mut cap = None;
            for sep in [" under ", " below ", " up to "] {
                if let Some(i) = l.rfind(sep) {
                    let raw = q[i + sep.len()..].trim();
                    if raw.contains('$') && site != "amazon.com"
                        || raw.contains('₹') && site == "amazon.com"
                    {
                        return Err("Currency does not match the active store".into());
                    }
                    let n = super::price::number(raw)
                        .filter(|v| *v > 0 && *v <= 100_000_000)
                        .ok_or("Invalid maximum price")?;
                    cap = Some(n);
                    q = q[..i].trim();
                    break;
                }
            }
            if q.is_empty() {
                return Err("Missing product".into());
            }
            let mut url = u
                .join(if site == "flipkart" { "/search" } else { "/s" })
                .map_err(|e| e.to_string())?;
            url.query_pairs_mut()
                .append_pair(if site == "flipkart" { "q" } else { "k" }, q);
            if let Some(n) = cap {
                if site == "flipkart" {
                    url.query_pairs_mut()
                        .append_pair("p[]", &format!("facets.price_range.to={n}"));
                } else {
                    url.query_pairs_mut()
                        .append_pair("high-price", &n.to_string());
                }
            }
            return Ok(Some(url));
        }
        "web" => match host(u)? {
            "bing.com" => ("/search", "q"),
            "duckduckgo.com" => ("/", "q"),
            _ => ("/search", "q"),
        },
        _ => return Ok(None),
    };
    if q.trim().is_empty() {
        return Err("Missing site search query".into());
    }
    let mut url = u.join(path).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair(key, q.trim())
        .extend_pairs(params);
    Ok(Some(url))
}
static LAST_STORAGE_WARNING: Mutex<Option<String>> = Mutex::new(None);

fn record_storage_warning(msg: String) {
    if let Ok(mut slot) = LAST_STORAGE_WARNING.lock() {
        *slot = Some(msg);
    }
}

fn clear_storage_warning() {
    if let Ok(mut slot) = LAST_STORAGE_WARNING.lock() {
        *slot = None;
    }
}

/// Returns and clears the most recent `search_methods.json` storage warning (GUI-visible).
pub fn take_storage_warning() -> Option<String> {
    LAST_STORAGE_WARNING.lock().ok().and_then(|mut s| s.take())
}

/// Returns the most recent `search_methods.json` storage warning without clearing it.
pub fn last_storage_warning() -> Option<String> {
    LAST_STORAGE_WARNING.lock().ok().and_then(|s| s.clone())
}

fn is_wikipedia_search_redirect(want: &Url, got: &Url) -> bool {
    let Ok(want_host) = host(want) else {
        return false;
    };
    let Ok(got_host) = host(got) else {
        return false;
    };
    if want_host != got_host {
        return false;
    }
    let is_wiki = want_host == "wikipedia.org"
        || want_host
            .strip_suffix(".wikipedia.org")
            .is_some_and(|v| v.len() <= 12 && v.bytes().all(|c| c.is_ascii_lowercase() || c == b'-'));
    if !is_wiki {
        return false;
    }
    let want_is_search = (want.path().eq_ignore_ascii_case("/w/index.php")
        && want
            .query_pairs()
            .any(|(k, v)| k == "search" && !v.trim().is_empty()))
        || (want.path().eq_ignore_ascii_case("/wiki/Special:Search")
            && want
                .query_pairs()
                .any(|(k, v)| k == "search" && !v.trim().is_empty()));
    if !want_is_search {
        return false;
    }
    got.path()
        .strip_prefix("/wiki/")
        .is_some_and(|seg| !seg.is_empty() && !seg.starts_with("Special:"))
}

pub fn matches(want: &Url, got: &Url) -> bool {
    if is_wikipedia_search_redirect(want, got) {
        return true;
    }
    host(want).is_ok()
        && host(want) == host(got)
        && want.path().trim_end_matches('/') == got.path().trim_end_matches('/')
        && want.query_pairs().all(|(k, _)| {
            want.query_pairs()
                .filter(|(n, _)| *n == k)
                .eq(got.query_pairs().filter(|(n, _)| *n == k))
        })
}
// Only fixed site classes and method names go on disk.
// Unknown origins never leave this process. Drop expired entries and bound cardinality.
fn stats(u:&Url,method:&str,outcome:Option<bool>)->u64 {
    let Ok(site)=base(u) else{return 0};
    if site!="other"{return history(site,method,outcome)}
    static SESSION:Mutex<Vec<(String,u64,Instant)>>=Mutex::new(Vec::new());
    let Ok(mut v)=SESSION.lock() else{return 0};
    v.retain(|(_,_,at)|at.elapsed()<Duration::from_secs(90));
    let key=format!("{} {method}",u.origin().ascii_serialization());
    let count=v.iter().find(|e|e.0==key).map_or(0,|e|e.1);
    if let Some(success)=outcome {
        v.retain(|e|e.0!=key);
        if !success {
            if v.len()>=128{v.remove(0);}
            v.push((key,count.saturating_add(1),Instant::now()));
        }
    }
    count
}
fn history(site: &str, method: &str, outcome: Option<bool>) -> u64 {
    static LOCK: Mutex<()> = Mutex::new(());
    let Ok(_g) = LOCK.lock() else { return 0 };
    let name = crate::brain::memory::dir().join("search_methods.json");
    let mut data=match std::fs::read(&name) {
        Ok(b)=>match serde_json::from_slice::<Value>(&b){
            Ok(v) if v.is_object()=>{clear_storage_warning(); v},
            _=>{
                record_storage_warning("search_methods.json is unreadable; original preserved.".into());
                return 0
            }
        },
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{clear_storage_warning(); json!({})},
        Err(e)=>{
            record_storage_warning(format!("search_methods.json read failed ({:?}).", e.kind()));
            return 0
        }
    };
    let key = format!("{site}.{method}");
    let mut fails = data[&key]["failures"].as_u64().unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if now.saturating_sub(data[&key]["at"].as_u64().unwrap_or(0)) > 90 {
        fails = 0
    }
    if let Some(ok) = outcome {
        let success = data[&key]["verified"].as_u64().unwrap_or(0);
        fails = if ok { 0 } else { fails.saturating_add(1) };
        data[key] = json!({"at":now,"verified":success.saturating_add(ok as u64),"failures":fails});
        let tmp=name.with_extension(format!("{}.tmp",std::process::id()));
        if let Err(e)=std::fs::write(&tmp,data.to_string()).and_then(|_|std::fs::rename(&tmp,&name)){
            let _=std::fs::remove_file(&tmp);
            record_storage_warning(format!("search_methods.json update failed ({:?}).", e.kind()));
        } else {
            clear_storage_warning();
        }
    }
    fails
}
type Job = (
    WindowIdentity,
    String,
    InputGuard,
    mpsc::Sender<Result<(Url,Instant,bool /* unchanged */)>>,
);
static LINK: Mutex<Option<mpsc::SyncSender<Job>>> = Mutex::new(None);
fn read_with_idle_timeout(
    ws: &mut tungstenite::WebSocket<std::net::TcpStream>,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    idle_limit: Duration,
) -> Result<Value> {
    let last_activity = Instant::now();
    loop {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return Err("Extension disconnected".into());
        }
        match ws.read() {
            Ok(msg) => {
                return serde_json::from_str(msg.to_text().map_err(|_| "Invalid reply")?)
                    .map_err(|_| "Invalid tab reply".into());
            }
            Err(tungstenite::Error::Io(ref e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if last_activity.elapsed() >= idle_limit {
                    return Err("Extension timeout. Check the active tab before retrying.".into());
                }
                continue;
            }
            Err(_) => {
                return Err("Extension disconnected".into());
            }
        }
    }
}
fn is_unchanged_reply(got: &Value) -> bool {
    got.get("unchanged").and_then(Value::as_bool) == Some(true)
}
pub(crate) fn serve(
    mut ws: tungstenite::WebSocket<std::net::TcpStream>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let (tx, rx) = mpsc::sync_channel::<Job>(1);
    {
        let start=Instant::now();
        loop {
            let Ok(mut slot)=LINK.lock() else{return};
            if slot.is_none(){*slot=Some(tx);break;}
            drop(slot);
            if start.elapsed()>Duration::from_millis(2250){return;}
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    let send = |s: &mut tungstenite::WebSocket<_>, v: Value| {
        s.send(tungstenite::Message::Text(v.to_string().into()))
            .map_err(|_| "Extension disconnected".to_string())
    };
    let _ = ws.get_mut().set_read_timeout(Some(Duration::from_secs(1)));
    let _ = send(&mut ws, json!({"op":"ready"}));
    while !stop.load(std::sync::atomic::Ordering::Acquire) {
        let (win, q, g, answer) = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(j) => j,
            Err(_) => {
                if send(&mut ws, json!({"op":"ping"})).is_err()
                    || !read_with_idle_timeout(&mut ws, &stop, Duration::from_secs(15))
                        .is_ok_and(|r| r["pong"] == true)
                {
                    break;
                }
                continue;
            }
        };
        let check = || -> Result<()> {
            if g.stopped()
                || native::verify_window_id_foreground(&win.window_id)?.title != win.title
            {
                return Err("Search window changed or stopped".into());
            }
            Ok(())
        };
        let r = (|| -> Result<(Url,Instant,bool)> {
            check()?;
            send(&mut ws, json!({"op":"inspect"}))?;
            let v = read_with_idle_timeout(&mut ws, &stop, Duration::from_secs(15))?;
            if v["stage"]=="inspection"{return Err("no-input:unpaired".into())}
            let title = v["title"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Focus the paired website tab")?;
            if !win.title.strip_prefix(title).is_some_and(|s| {
                s.is_empty()
                    || s.starts_with(" - ")

                    || s.starts_with(" – ")
            }) || !v["process"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&win.process))
            {
                return Err("Paired tab and foreground browser disagree".into());
            }
            let u = Url::parse(v["url"].as_str().ok_or("No website")?)
                .map_err(|_| "Invalid website")?;
            if avoid(&u, "extension") {
                return Err("no-input:cooldown".into());
            }
            let dest = match destination(&u, &q)? {
                Some(d) => d,
                None => match form(&u, &q, &v["form"]) {
                    Ok(d) => d,
                    Err(_) => {
                        record(&u, "extension", false);
                        return Err("no-input:unsupported".into());
                    }
                },
            };
            check()?;
            let submitted=Instant::now();
            send(
                &mut ws,
                json!({"op":"navigate","url":dest.as_str(),"from":u.as_str()}),
            )?;
            let got = read_with_idle_timeout(&mut ws, &stop, Duration::from_secs(15))?;
            let unchanged = is_unchanged_reply(&got);
            if g.stopped()
                || native::verify_window_foreground(&win).is_err()
                || !got["url"]
                    .as_str()
                    .and_then(|s| Url::parse(s).ok())
                    .is_some_and(|now| matches(&dest, &now))
            {
                if !g.stopped(){record(&u, "extension", false);}
                return Err("Extension navigation unconfirmed. Inspect before retrying.".into());
            }
            Ok((dest,submitted,unchanged))
        })();
        let broken = r
            .as_ref()
            .err()
            .is_some_and(|e| e == "Extension disconnected" || e == "Invalid tab reply");
        let _ = answer.send(r);
        if broken {
            break;
        }
    }
    if let Ok(mut slot) = LINK.lock() {
        *slot = None;
    }
}
fn form(u: &Url, q: &str, f: &Value) -> Result<Url> {
    let blocked = "No unique same-origin search form. Inspect this site. No web search sent.";
    let mut url = Url::parse(f["action"].as_str().ok_or(blocked)?).map_err(|_| blocked)?;
    if url.origin() != u.origin()
        || !url.path().to_lowercase().contains("search")
        || url.query().is_some()
    {
        return Err(blocked.into());
    }
    let key = f["key"]
        .as_str()
        .filter(|s| {
            matches!(
                *s,
                "q" | "query" | "search" | "s" | "keyword" | "term" | "search_query"
            )
        })
        .ok_or(blocked)?;
    url.query_pairs_mut().append_pair(key, q);
    Ok(url)
}
pub fn extension(w: &WindowIdentity, q: &str, g: &InputGuard) -> Option<Result<(Url,Instant,bool)>> {
    let link = LINK.lock().ok()?.clone()?;
    let (tx, rx) = mpsc::channel();
    if link.try_send((w.clone(), q.into(), g.clone(), tx)).is_err() {
        return Some(Err("Paired extension busy".into()));
    }
    let result = rx
        .recv_timeout(Duration::from_secs(11))
        .unwrap_or_else(|_| Err("Extension timeout. Check the active tab before retrying.".into()));
    if result.as_ref().is_err_and(|s| s.starts_with("no-input:")) {
        None
    } else {
        Some(result)
    }
}
pub fn resolve(u: &Url, q: &str) -> Result<Url> {
    destination(u,q)?.ok_or_else(||"No known site search. Pair QuickShot Site Access or enable CDP. No external search sent.".into())
}
pub fn record(u: &Url, m: &str, ok: bool) {
    stats(u,m,Some(ok));
}
pub fn form_url(u: &Url, q: &str, data: &Value) -> Result<Url> {
    form(u, q, data)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn site_search_templates() {
        for (host, q, pair) in [
            ("www.reddit.com", "AI subreddits", "q=AI&type=sr"),
            ("www.amazon.in", "headphones", "k=headphones"),
            (
                "www.flipkart.com",
                "phones under ₹20,000",
                "facets.price_range.to%3D20000",
            ),
            (
                "www.youtube.com",
                "Blender tutorials",
                "search_query=Blender+tutorials",
            ),
            (
                "github.com",
                "Rust automation projects",
                "q=Rust+automation&type=repositories",
            ),
            ("en.wikipedia.org", "AI & ML", "search=AI+%26+ML"),
        ] {
            let u = Url::parse(&format!("https://{host}/")).unwrap();
            let d = resolve(&u, q).unwrap();
            assert!(d.as_str().contains(pair), "{d}");
            assert!(matches(&d, &d));
            assert!(!matches(&d, &u));
        }
    }
    #[test]
    fn unknown_sites_stay_local() {
        let u = Url::parse("https://reddit.com.example.org/").unwrap();
        assert!(resolve(&u, "abc").is_err());
        assert!(form(
            &u,
            "abc",
            &json!({"key":"q","action":"https://google.com/search"})
        )
        .is_err());
    }
    #[test]
    fn storage_warning_capture_and_clear() {
        let _ = take_storage_warning();
        record_storage_warning("search_methods.json is unreadable; original preserved.".into());
        assert_eq!(
            last_storage_warning().as_deref(),
            Some("search_methods.json is unreadable; original preserved.")
        );
        assert!(take_storage_warning().is_some());
        assert!(last_storage_warning().is_none());
        record_storage_warning("search_methods.json read failed (PermissionDenied).".into());
        clear_storage_warning();
        assert!(take_storage_warning().is_none());
    }
    #[test]
    fn wikipedia_redirect_and_unchanged_reply() {
        let want_idx = Url::parse("https://en.wikipedia.org/w/index.php?search=Rust").unwrap();
        let want_sp = Url::parse("https://en.wikipedia.org/wiki/Special:Search?search=Rust").unwrap();
        let got_article = Url::parse("https://en.wikipedia.org/wiki/Rust_(programming_language)").unwrap();
        let got_special = Url::parse("https://en.wikipedia.org/wiki/Special:BlankPage").unwrap();
        let got_other = Url::parse("https://fr.wikipedia.org/wiki/Rust").unwrap();
        assert!(matches(&want_idx, &got_article));
        assert!(matches(&want_sp, &got_article));
        assert!(!matches(&want_idx, &got_special));
        assert!(!matches(&want_idx, &got_other));

        assert!(is_unchanged_reply(&json!({"url":"https://example.org/","unchanged":true})));
        assert!(!is_unchanged_reply(&json!({"url":"https://example.org/","unchanged":false})));
        assert!(!is_unchanged_reply(&json!({"url":"https://example.org/"})));
    }
}

pub fn avoid(u: &Url, method: &str) -> bool {
    stats(u,method,None)>=2
}
pub fn field(
    win: &WindowIdentity,
    u: &Url,
    q: &str,
    speed: SpeedMode,
    overlay: &OverlayHandle,
    g: &InputGuard,
) -> Result<(String, WindowIdentity, Instant)> {
    let target = a11y::site_edit(win.hwnd, u.as_str()).map_err(|e| {
        if e.starts_with("No unique empty search field.") {
            format!("Site search stopped before input: {e}")
        } else { e }
    })?;
    let (sw, sh) = screen_dims();
    let (_, p) = element_box_and_center(&target, sw, sh);
    glide_search_to(p, speed, overlay, g, sw, sh).map_err(|e| e.message)?;
    let now = a11y::site_edit(win.hwnd, u.as_str())?;
    if now.name != target.name || now.center() != target.center() {
        return Err("Site search field moved".into());
    }
    checked_click(win, &target, p, overlay, g)?;
    let focus = a11y::wait_for_editable_focus(win, Some(p), Duration::from_millis(750))?;
    if a11y::read_site(win.hwnd, false)? != *u {
        return Err("Site changed before typing".into());
    }
    type_animated(q, false, speed, &focus, win, overlay, g)?;
    if a11y::read_site(win.hwnd, false)? != *u {
        return Err("Site changed during entry. Inspect before retrying.".into());
    }
    a11y::verify_editable_still_focused(&focus)?;
    if g.stopped() || !tap_combo(false, VK_RETURN) {
        return Err("Search interrupted".into());
    }
    let sent = Instant::now();
    for _ in 0..10 {
        sleep_checked(Duration::from_millis(180), g)?;
        native::verify_window_foreground(win)?;
        if let Ok(next) = a11y::read_site(win.hwnd, false) {
            if next.origin() != u.origin() {
                break;
            }
            if next != *u
                && next.query_pairs().any(|(k, v)| {
                    matches!(
                        k.as_ref(),
                        "q" | "query" | "s" | "keyword" | "search" | "search_query"
                    ) && v == q
                })
            {
                return Ok((
                    "Verified site search URL. Inspect results before describing them.".into(),
                    win.clone(),
                    sent,
                ));
            }
        }
    }
    Err("Site search submitted. Results unverified. Do not repeat.".into())
}
#[test]
fn full_route() {
    for q in [
        "Find phones under ₹20,000",
        "Find AI subreddits",
        "Search headphones",
        "Search Blender tutorials",
        "Find Rust automation projects",
        "Search artificial intelligence",
    ] {
        assert!(
            matches!(
                crate::protocol::desktop_request(q, Some("msedge.exe")),
                Some(crate::protocol::ActionCommand::BrowserSearch { .. })
            ),
            "{q}"
        );
    }
    assert!(matches!(
        crate::protocol::desktop_request("Google Rust", Some("chrome.exe")),
        Some(crate::protocol::ActionCommand::OpenUrl { .. })
    ));
}

pub(crate) fn result_page(u:&Url,q:&str)->bool {
    !q.trim().is_empty() && destination(u,q).ok().flatten().is_some_and(|want|matches(&want,u))
}
pub(crate) fn result_link(page:&Url,link:&Url)->bool{
    if host(page).is_err() || host(page)!=host(link){return false}
    let p=link.path();
    let bits:Vec<_>=p.split('/').filter(|v|!v.is_empty()).collect();
    match base(page).unwrap_or_default(){
        "reddit" if page.query_pairs().any(|(k,v)|k=="type"&&v=="sr")=>bits.len()==2&&bits[0]=="r",
        "reddit"=>p.contains("/comments/"),
        "youtube"=>p=="/watch"&&link.query_pairs().any(|(k,v)|k=="v"&&!v.is_empty()),
        "flipkart"=>p.contains("/p/"),
        "amazon.in"|"amazon.com"=>p.contains("/dp/")||p.contains("/gp/product/"),
        "github"=>bits.len()==2&&!matches!(bits[0],"topics"|"orgs"|"users"|"search"|"settings"|"features"|"collections"|"marketplace"|"sponsors"|"enterprise"),
        "wikipedia"=>p.starts_with("/wiki/")&&!p.contains(':')&&p!="/wiki/Main_Page",
        _=>false
    }
}
#[test]fn isolated_method_and_result_scope(){
    let a=Url::parse("https://custom-a.invalid/").unwrap();
    let b=Url::parse("https://custom-b.invalid/").unwrap();
    for _ in 0..2{record(&a,"probe",false);}
    assert!(avoid(&a,"probe")&&!avoid(&b,"probe"));
    record(&a,"probe",true);
    let u=Url::parse("https://www.reddit.com/search/?q=AI&type=sr").unwrap();
    assert!(result_page(&u,"AI subreddits")&&!result_page(&u,"phones"));
    assert!(result_link(&u,&u.join("/r/artificial/").unwrap()));
    assert!(!result_link(&u,&u.join("/settings/").unwrap()));
}
