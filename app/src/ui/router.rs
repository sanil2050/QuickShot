use super::*;
use ActionCommand as A;

fn is_disallowed_compound_or_vague(lower: &str) -> bool {
    if lower.contains(" then ")
        || lower.contains(" and ")
        || lower.contains(" after ")
        || lower.contains("http://")
        || lower.contains("https://")
    {
        return true;
    }
    matches!(lower, "it" | "this" | "that" | "here" | "there")
}

fn is_common_app_name(lower: &str) -> bool {
    matches!(
        lower,
        "chrome"
            | "google chrome"
            | "edge"
            | "microsoft edge"
            | "browser"
            | "firefox"
            | "brave"
            | "excel"
            | "microsoft excel"
            | "word"
            | "microsoft word"
            | "powerpoint"
            | "microsoft powerpoint"
            | "outlook"
            | "microsoft outlook"
            | "onenote"
            | "microsoft onenote"
            | "teams"
            | "microsoft teams"
            | "settings"
            | "cmd"
            | "command prompt"
            | "powershell"
            | "terminal"
            | "vscode"
            | "vs code"
            | "visual studio code"
            | "code"
            | "discord"
            | "spotify"
            | "blender"
            | "krita"
            | "capcut"
            | "vlc"
            | "obs"
            | "obs studio"
            | "steam"
            | "notion"
            | "slack"
            | "telegram"
            | "whatsapp"
            | "photoshop"
            | "premiere"
            | "audacity"
            | "gimp"
            | "figma"
            | "notepad++"
    )
}

fn is_vague_voice_target(s: &str) -> bool {
    let s = s.trim();
    s.is_empty()
        || s.len() > 48
        || s.split_whitespace().count() > 4
        || matches!(
            s,
            "it" | "this"
                | "that"
                | "here"
                | "there"
                | "something"
                | "anything"
                | "anywhere"
                | "file"
                | "a file"
                | "my file"
                | "the file"
                | "folder"
                | "the folder"
                | "link"
                | "the link"
                | "result"
                | "the result"
                | "tab"
                | "new tab"
                | "a new tab"
                | "window"
                | "app"
                | "application"
        )
}

fn is_browser_process(process: &str) -> bool {
    matches!(
        process.to_ascii_lowercase().as_str(),
        "chrome.exe" | "msedge.exe" | "firefox.exe" | "brave.exe"
    )
}

fn is_terminal_or_repl_process(process: &str) -> bool {
    matches!(
        process.to_ascii_lowercase().as_str(),
        "wt.exe"
            | "windowsterminal.exe"
            | "conhost.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "mintty.exe"
            | "bash.exe"
            | "git-bash.exe"
            | "wsl.exe"
            | "python.exe"
            | "pythonw.exe"
            | "py.exe"
    )
}

fn ordinal_search_result(request: &str) -> Option<Option<usize>> {
    if matches!(
        request,
        "open it"
            | "click it"
            | "click on it"
            | "open that"
            | "open the result"
            | "open the search result"
            | "open this result"
            | "open the link"
            | "click the link"
            | "click on the link"
    ) {
        return Some(None);
    }
    let rest = [
        "click on the ",
        "click the ",
        "click on ",
        "click ",
        "open the ",
        "open ",
        "go to the ",
        "go to ",
        "select the ",
        "select ",
    ]
    .iter()
    .find_map(|p| request.strip_prefix(p))
    .unwrap_or(request);
    let (ord, tail) = [
        ("first ", 1usize),
        ("1st ", 1),
        ("second ", 2),
        ("2nd ", 2),
        ("third ", 3),
        ("3rd ", 3),
        ("fourth ", 4),
        ("4th ", 4),
        ("fifth ", 5),
        ("5th ", 5),
    ]
    .into_iter()
    .find_map(|(p, n)| rest.strip_prefix(p).map(|t| (n, t.trim())))?;
    if matches!(
        tail,
        "link"
            | "result"
            | "search result"
            | "website"
            | "site"
            | "one"
            | "page"
            | "article"
            | "wikipedia link"
            | "wikipedia result"
    ) {
        return Some(Some(ord));
    }
    None
}

fn manage_window_cmd(op: &str, dx: Option<i32>, dy: Option<i32>, title: Option<String>) -> A {
    A::ManageWindow {
        op: op.into(),
        dx,
        dy,
        x: None,
        y: None,
        width: None,
        height: None,
        window_id: None,
        title,
    }
}

fn parse_window_manage_target(raw: &str) -> Option<Option<String>> {
    let t = raw.trim();
    if t.is_empty()
        || matches!(
            t,
            "it" | "this"
                | "window"
                | "the window"
                | "this window"
                | "current window"
                | "app"
                | "the app"
                | "this app"
                | "application"
                | "the application"
        )
    {
        return Some(None);
    }
    let clean = t
        .strip_prefix("the ")
        .unwrap_or(t)
        .strip_suffix(" window")
        .or_else(|| t.strip_prefix("the ").unwrap_or(t).strip_suffix(" app"))
        .unwrap_or_else(|| t.strip_prefix("the ").unwrap_or(t))
        .trim();
    let clean = if crate::native::explorer_alias(clean) {
        "explorer"
    } else {
        clean
    };
    if is_vague_voice_target(clean) || crate::app_search::validate_app_search_query(clean).is_err() {
        return None;
    }
    Some(Some(clean.into()))
}

fn window_manage_command(s: &str) -> Option<A> {
    if is_disallowed_compound_or_vague(s) || s.contains([';', ',', '|', '/', '\\', ':']) {
        return None;
    }
    // Fit to screen / resize to fit
    if matches!(
        s,
        "fit to screen"
            | "fit to the screen"
            | "fit to my screen"
            | "fit on screen"
            | "fit on the screen"
            | "fit on my screen"
            | "fit in screen"
            | "fit in the screen"
            | "fit in my screen"
            | "fit window"
            | "fit the window"
            | "fit this window"
            | "fit window to screen"
            | "fit the window to screen"
            | "fit the window to the screen"
            | "fit it"
            | "fit it to screen"
            | "fit it to the screen"
            | "fit it on screen"
            | "fit it on my screen"
            | "fit it in my screen"
            | "make it fit"
            | "make it fit on screen"
            | "make it fit on the screen"
            | "make it fit on my screen"
            | "make it fit in screen"
            | "make it fit in my screen"
            | "make it fit the screen"
            | "make the window fit"
            | "make this window fit"
            | "make window fit"
            | "resize to fit"
            | "resize it to fit"
            | "resize to fit screen"
            | "resize to fit the screen"
            | "resize window to fit"
            | "resize the window to fit"
    ) {
        return Some(manage_window_cmd("fit", None, None, None));
    }
    if let Some(mid) = s.strip_prefix("fit ").and_then(|r| {
        r.strip_suffix(" to screen")
            .or_else(|| r.strip_suffix(" to the screen"))
            .or_else(|| r.strip_suffix(" on screen"))
            .or_else(|| r.strip_suffix(" on my screen"))
            .or_else(|| r.strip_suffix(" in my screen"))
    }) {
        if let Some(target) = parse_window_manage_target(mid) {
            return Some(manage_window_cmd("fit", None, None, target));
        }
    }
    if let Some(mid) = s.strip_prefix("make ").and_then(|r| {
        r.strip_suffix(" fit")
            .or_else(|| r.strip_suffix(" fit on screen"))
            .or_else(|| r.strip_suffix(" fit on my screen"))
            .or_else(|| r.strip_suffix(" fit in my screen"))
            .or_else(|| r.strip_suffix(" fit the screen"))
    }) {
        if let Some(target) = parse_window_manage_target(mid) {
            return Some(manage_window_cmd("fit", None, None, target));
        }
    }
    // Center
    if let Some(rest) = s.strip_prefix("center ") {
        if let Some(target) = parse_window_manage_target(rest) {
            return Some(manage_window_cmd("center", None, None, target));
        }
    }
    // Snap left / right
    for (dir, op) in [("left", "snap_left"), ("right", "snap_right")] {
        if let Some(rest) = s.strip_prefix("snap ") {
            let trimmed = rest
                .strip_suffix(&format!(" to the {dir}"))
                .or_else(|| rest.strip_suffix(&format!(" to {dir}")))
                .or_else(|| rest.strip_suffix(&format!(" {dir}")));
            if rest == dir || rest == format!("to {dir}") || rest == format!("to the {dir}") {
                return Some(manage_window_cmd(op, None, None, None));
            }
            if let Some(mid) = trimmed {
                if let Some(target) = parse_window_manage_target(mid) {
                    return Some(manage_window_cmd(op, None, None, target));
                }
            }
        }
    }
    // Minimize / maximize / expand / restore
    for (verb, op) in [
        ("minimize", "minimize"),
        ("maximize", "maximize"),
        ("expand", "maximize"),
        ("restore", "restore"),
    ] {
        if s == verb {
            return Some(manage_window_cmd(op, None, None, None));
        }
        if let Some(rest) = s.strip_prefix(&format!("{verb} ")) {
            if let Some(target) = parse_window_manage_target(rest) {
                return Some(manage_window_cmd(op, None, None, target));
            }
        }
    }
    // Directional window move/drag ("move/drag the window up/down/left/right")
    for prefix in [
        "move the window ",
        "move this window ",
        "move window ",
        "move it ",
        "drag the window ",
        "drag this window ",
        "drag window ",
        "drag it ",
    ] {
        if let Some(dir) = s.strip_prefix(prefix) {
            let (dx, dy) = match dir.trim() {
                "up" | "upward" | "upwards" | "higher" => (Some(0), Some(-180)),
                "down" | "downward" | "downwards" | "lower" => (Some(0), Some(180)),
                "left" | "to the left" => (Some(-240), Some(0)),
                "right" | "to the right" => (Some(240), Some(0)),
                _ => continue,
            };
            return Some(manage_window_cmd("move", dx, dy, None));
        }
    }
    None
}

fn zoom_command(s: &str) -> Option<A> {
    if is_disallowed_compound_or_vague(s) || s.contains([';', ',', '|', '/', '\\', ':']) {
        return None;
    }
    let dir = match s {
        "zoom in"
        | "zoom in please"
        | "zoom in page"
        | "zoom in this page"
        | "zoom in the page"
        | "zoom in on this page"
        | "zoom in on the page"
        | "zoom this page"
        | "zoom page"
        | "zoom the page"
        | "zoom in window"
        | "zoom in this window"
        | "zoom in more"
        | "zoom in closer" => "in",
        "zoom out"
        | "zoom out please"
        | "zoom out page"
        | "zoom out this page"
        | "zoom out the page"
        | "zoom out on this page"
        | "zoom out on the page"
        | "zoom out window"
        | "zoom out this window"
        | "zoom out more" => "out",
        "reset zoom"
        | "reset the zoom"
        | "zoom reset"
        | "zoom 100%"
        | "zoom 100"
        | "zoom to 100%"
        | "zoom to 100"
        | "zoom back to 100%"
        | "zoom back to 100"
        | "zoom normal"
        | "default zoom" => "reset",
        _ => return None,
    };
    Some(A::Zoom {
        direction: dir.into(),
        steps: Some(1),
        window_id: None,
    })
}

fn slow_scroll_command(s: &str) -> Option<A> {
    let delta_y = match s {
        "scroll slowly until i tell you to stop"
        | "scroll slowly until i stop"
        | "keep scrolling slowly"
        | "scroll down slowly until i tell you to stop"
        | "scroll down slowly until i stop"
        | "keep scrolling"
        | "keep scrolling down" => -60,
        "scroll up slowly until i tell you to stop"
        | "scroll up slowly until i stop"
        | "keep scrolling up"
        | "keep scrolling up slowly" => 60,
        _ => return None,
    };
    Some(A::Scroll {
        x: None,
        y: None,
        delta_y,
        window_id: None,
    })
}

// Keep no-tool fallback intentionally small. Never interpret a transcript as
// coordinates, keystrokes, content to type, a URL, or a path.
fn normalize_hinglish_devanagari(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(|c| ('\u{0900}'..='\u{097F}').contains(&c)) {
        return std::borrow::Cow::Borrowed(text);
    }
    let clean: String = text
        .chars()
        .filter(|c| !matches!(c, '।' | '.' | '!' | '?' | ','))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mapped = match clean.as_str() {
        "ओपन फाइल मैनेजर" | "फाइल मैनेजर खोलो" | "ओपन फाइल एक्सप्लोरर" | "फाइल एक्सप्लोरर खोलो" => {
            "open file manager"
        }
        "ओपन कैपकट" | "कैपकट खोलो" => "open capcut",
        "गो टू डाउनलोड्स" | "ओपन डाउनलोड्स" | "डाउनलोड्स खोलो" => "open downloads",
        "ओपन क्रोम" | "ओपन गूगल क्रोम" | "क्रोम खोलो" => "open chrome",
        "ओपन एज" | "ओपन माइक्रोसॉफ्ट एज" | "एज खोलो" => "open edge",
        "ओपन पेंट" | "पेंट खोलो" => "open paint",
        "ओपन नोटपैड" | "नोटपैड खोलो" => "open notepad",
        "ओपन ब्लेंडर" | "ब्लेंडर खोलो" => "open blender",
        "ओपन ऑटोकैड" | "ऑटोकैड खोलो" => "open autocad",
        "ओपन एक्सेल" | "एक्सेल खोलो" => "open excel",
        _ => return std::borrow::Cow::Owned(clean),
    };
    std::borrow::Cow::Borrowed(mapped)
}

pub(super) fn review_proposal(text:&str, process:&str)->Option<A> {
    let text = normalize_hinglish_devanagari(text);
    let text = text.as_ref();
    if text.len()>256 || text.chars().any(char::is_control) || text.trim().ends_with('?') {return None;}
    if process.eq_ignore_ascii_case("excel.exe") {
        if let Some(cmd) = crate::brain::excel::range_intent(text) { return Some(cmd); }
    }
    if let Some(cmd)=crate::brain::edits::clear_action(text,process) {return Some(cmd);}
    if process.eq_ignore_ascii_case("excel.exe") {
        match crate::brain::excel::intent(text) {
            Some(cmd @ (A::FillTable{..}|A::ExcelSelectBlank))=>return Some(cmd),
            Some(_) => return None,
            None=>{}
        }
    }
    let normalized=crate::brain::excel::normalized(text);
    let s=normalized.as_str();
    if !s.is_ascii() || is_disallowed_compound_or_vague(s) || s.contains([';',',','|','/','\\',':']) {return None;}
    if is_browser_process(process) {
        if let Some(rank) = ordinal_search_result(s) {
            return Some(A::OpenSearchResult { query: String::new(), rank });
        }
    }
    if let Some(cmd) = window_manage_command(s) {
        return Some(cmd);
    }
    if let Some(cmd) = zoom_command(s) {
        return Some(cmd);
    }
    if let Some(cmd) = slow_scroll_command(s) {
        return Some(cmd);
    }
    if matches!(s, "scroll down" | "scroll down the page" | "scroll down the web page" | "scroll through the page" | "scroll through the web page") {
        return Some(A::Scroll { x: None, y: None, delta_y: -8, window_id: None });
    }
    if matches!(s, "scroll up" | "scroll up the page" | "scroll up the web page") {
        return Some(A::Scroll { x: None, y: None, delta_y: 8, window_id: None });
    }
    if !is_terminal_or_repl_process(process)
        && matches!(s, "copy all" | "copy all text" | "copy the whole text" | "copy the whole text from here" | "copy all the text" | "copy everything")
    {
        return Some(A::BatchActions {
            actions: vec![
                A::Hotkey { keys: vec!["ctrl".into(), "a".into()], window_id: None },
                A::Hotkey { keys: vec!["ctrl".into(), "c".into()], window_id: None },
            ],
        });
    }
    if s.starts_with("click ") {
        if let Some(A::ClickTarget{name})=command_with_context_ext(s,false,false,false) {
            if name.len()<=80 && !matches!(name.as_str(),"any other"|"any other cell"|"anything"|"anywhere"|"something") {
                return Some(A::ClickTarget{name});
            }
        }
        return None;
    }
    if let Some(app)=s.strip_prefix("open ").or_else(||s.strip_prefix("launch ")).or_else(||s.strip_prefix("start ")) {
        let app=app.strip_prefix("the ").unwrap_or(app).trim();
        let app=if crate::native::explorer_alias(app) {"explorer"} else {app};
        if matches!(app,"explorer"|"paint"|"notepad"|"calculator")
            || crate::native::known_app_process_hint(app).is_some()
            || (!is_vague_voice_target(app) && crate::app_search::validate_app_search_query(app).is_ok())
        {
            return Some(A::OpenApp{app:app.into()});
        }
        return None;
    }
    if s.starts_with("close ") {
        if let Some(cmd @ (A::CloseTab | A::CloseWindow { .. })) = command_with_context_ext(s, false, false, false) {
            return Some(cmd);
        }
        let target = s.strip_prefix("close ").unwrap_or("").trim();
        let target = target.strip_prefix("the ").unwrap_or(target);
        let target = target
            .strip_suffix(" application")
            .or_else(|| target.strip_suffix(" window"))
            .or_else(|| target.strip_suffix(" app"))
            .unwrap_or(target)
            .trim();
        if !is_vague_voice_target(target) && crate::app_search::validate_app_search_query(target).is_ok() {
            return Some(A::CloseWindow { window_id: None, title: Some(target.into()) });
        }
        return None;
    }
    if let Some(target) = s
        .strip_prefix("focus on ")
        .or_else(|| s.strip_prefix("focus to "))
        .or_else(|| s.strip_prefix("focus "))
        .or_else(|| s.strip_prefix("switch to "))
        .or_else(|| s.strip_prefix("bring up "))
    {
        let target = target.strip_prefix("the ").unwrap_or(target).trim();
        let target = if crate::native::explorer_alias(target) { "explorer" } else { target };
        if !is_vague_voice_target(target) && crate::app_search::validate_app_search_query(target).is_ok() {
            return Some(A::FocusWindow { window_id: None, title: Some(target.into()) });
        }
        return None;
    }
    for prefix in [
        "search google for ",
        "google search for ",
        "google search ",
        "search on google for ",
        "search in chrome for ",
        "search chrome for ",
        "search for ",
    ] {
        if let Some(q) = s.strip_prefix(prefix) {
            let q = q.trim();
            if !q.is_empty()
                && q.len() <= 120
                && !matches!(q, "it" | "this" | "that" | "something" | "anything")
                && !is_disallowed_compound_or_vague(q)
            {
                return Some(A::BrowserSearch { query: q.into() });
            }
            return None;
        }
    }
    None
}

fn command_with_context_ext(
    text: &str,
    explorer_open: bool,
    explorer_fg: bool,
    browser_open: bool,
) -> Option<A> {
    let text = normalize_hinglish_devanagari(text);
    let text = text.as_ref();
    if crate::inference::looks_multi_step(text){return None;}
    let clean = crate::protocol::polite_request(text);
    let trimmed = clean.as_str();
    let normalized = trimmed.to_ascii_lowercase();
    let request = normalized.as_str();
    if let Some(cmd) = window_manage_command(request) {
        return Some(cmd);
    }
    if let Some(cmd) = zoom_command(request) {
        return Some(cmd);
    }
    if let Some(cmd) = slow_scroll_command(request) {
        return Some(cmd);
    }
    if let Some(drag) = request.strip_prefix("drag ") {
        if let Some((from, to)) = drag.split_once(" to ") {
            if !from.is_empty() && !to.is_empty() {
                return Some(A::DragBetween {
                    from: from.into(),
                    to: to.into(),
                });
            }
        }
    }
    let drawing = request.strip_prefix("open paint and ").or_else(|| request.strip_prefix("open ms paint and ")).unwrap_or(request);
    if let Some(subject) = drawing.strip_prefix("draw ") {
        let subject = subject.strip_suffix(" in paint").unwrap_or(subject);
        let subject = subject.strip_prefix("a ").unwrap_or(subject);
        if matches!(subject, "face" | "smiley" | "smiling face" | "happy face" | "smiley face" | "sad face" | "heart" | "house") {
            return Some(A::DrawPicture { subject: subject.into(), strokes: String::new() });
        }
    }
    if let Some(n) = request.strip_prefix("inspect page ") {
        return Some(A::InspectPage { page:n.parse().ok()? });
    }
    if let Some(rank) = ordinal_search_result(request) {
        return browser_open.then(|| A::OpenSearchResult { query: String::new(), rank });
    }
    for prefix in ["open ","start ","launch ","show ","bring up "] {
        if request.strip_prefix(prefix).is_some_and(crate::native::explorer_alias) {
            return Some(A::OpenApp{app:"explorer".into()});
        }
    }
    if matches!(request, "new tab" | "open new tab" | "open a new tab") {
        return Some(A::NewTab);
    }
    if matches!(
        request,
        "close tab" | "close this tab" | "close current tab" | "close the tab"
    ) {
        return Some(A::CloseTab);
    }
    if matches!(
        request,
        "close window"
            | "close this window"
            | "close the window"
            | "close app"
            | "close this app"
            | "close the app"
            | "close application window"
            | "close this application window"
            | "close the application window"
            | "close application"
            | "close this application"
            | "close the application"
    ) {
        return Some(A::CloseWindow {
            window_id: None,
            title: None,
        });
    }
    for prefix in [
        "search google for ",
        "google search for ",
        "google search ",
        "search on google for ",
        "search in chrome for ",
        "search chrome for ",
    ] {
        if let Some(rest) = request.strip_prefix(prefix) {
            let query = trimmed[trimmed.len() - rest.len()..].trim();
            if !query.is_empty() && !query.contains('|') {
                return Some(A::BrowserSearch {
                    query: query.into(),
                });
            }
            return None;
        }
    }

    // Preserve literal whitespace and punctuation in a bound typing payload.
    if request.starts_with("in ") && text.contains('|') {
        let (before, payload) = text.split_once('|')?;
        let title = crate::protocol::polite_request(before);
        let (_, title) = title.split_once(' ')?;
        if let Some((verb, arg)) = payload.trim().split_once(' ') {
            if verb.eq_ignore_ascii_case("type") {
                if title.len()<4 || title.contains(['*','?']) || arg.trim().is_empty(){return None}
                return Some(A::BatchActions{actions:vec![
                    A::FocusWindow{title:Some(title.into()),window_id:None},
                    A::TypeText{text:arg.into(),press_enter:Some(false),window_id:None},
                ]});
            }
        }
    }
    let (verb, tail) = trimmed.split_once(' ')?;
    let tail = tail.trim();
    let verb_low = verb.to_ascii_lowercase();
    if verb_low == "close" {
        let lower = tail.to_ascii_lowercase();
        let stripped = lower
            .strip_suffix(" application")
            .or_else(|| lower.strip_suffix(" window"))
            .or_else(|| lower.strip_suffix(" app"))
            .unwrap_or(&lower)
            .trim();
        let target = if crate::native::explorer_alias(stripped) {
            Some("explorer".to_string())
        } else {
            match stripped {
                "chrome" | "google chrome" => Some("chrome".into()),
                "edge" | "microsoft edge" => Some("edge".into()),
                "notepad" => Some("notepad".into()),
                "calculator" => Some("calculator".into()),
                "paint" => Some("paint".into()),
                "tab" | "this tab" | "current tab" | "the tab" | "it" | "this" | "" => None,
                name if crate::native::known_app_process_hint(name).is_some() => Some(name.into()),
                "gridcraft" => Some("gridcraft".into()),
                _ => None,
            }
        }?;
        return Some(A::CloseWindow {
            window_id: None,
            title: Some(target),
        });
    }
    if verb_low == "in" {
        let (title, action) = tail.split_once('|')?;
        let title = title.trim();
        let (kind, arg) = action.trim().split_once(' ')?;
        if title.len() < 4 || title.contains(['*', '?']) || arg.trim().is_empty() {
            return None;
        }
        let step = match kind.to_ascii_lowercase().as_str() {
            "click" => A::ClickTarget {
                name: arg.trim().into(),
            },
            "type" => A::TypeText {
                text: arg.into(),
                press_enter: Some(false),
                window_id: None,
            },
            _ => return None,
        };
        return Some(A::BatchActions {
            actions: vec![
                A::FocusWindow {
                    title: Some(title.into()),
                    window_id: None,
                },
                step,
            ],
        });
    }

    if matches!(verb_low.as_str(), "go" | "search" | "find") {
        let raw_target = if verb_low == "go" {
            let lower = tail.to_ascii_lowercase();
            let rest = lower.strip_prefix("to ")?;
            tail[tail.len() - rest.len()..].trim()
        } else if verb_low == "search" {
            let lower = tail.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("for ") {
                tail[tail.len() - rest.len()..].trim()
            } else {
                tail
            }
        } else {
            tail
        };
        if matches!(verb_low.as_str(), "search" | "find")
            && !explorer_fg
            && (browser_open || !explorer_open)
        {
            let clean_q = raw_target
                .strip_prefix('"')
                .and_then(|p| p.strip_suffix('"'))
                .unwrap_or(raw_target)
                .trim();
            if crate::native::explorer_alias(clean_q) {
                return None;
            }
            if !clean_q.is_empty() && !clean_q.contains('|') {
                return Some(A::BrowserSearch {
                    query: clean_q.into(),
                });
            }
        }
        if !explorer_open {
            return None;
        }
        let lower_t = raw_target.to_ascii_lowercase();
        let clean = if lower_t.starts_with("folder ") {
            raw_target[7..].trim()
        } else if lower_t.starts_with("the ") {
            raw_target[4..].trim()
        } else {
            raw_target
        };
        let clean = clean
            .strip_prefix('"')
            .and_then(|p| p.strip_suffix('"'))
            .unwrap_or(clean)
            .trim();
        let clean_low = clean.to_ascii_lowercase();
        if clean.is_empty()
            || clean.contains('|')
            || is_disallowed_compound_or_vague(&clean_low)
        {
            return None;
        }
        if explorer_fg && matches!(verb_low.as_str(),"search"|"find") && clean.contains('.') {
            return Some(A::LocalFile {name:clean.into(),select_only:true});
        }
        return Some(A::OpenFolder { path: clean.into() });
    }

    if !is_disallowed_compound_or_vague(&request.to_ascii_lowercase()) && !request.contains('|') {
        for (prefix, kind) in [
            ("right-click on ", 1),
            ("right click on ", 1),
            ("right-click ", 1),
            ("right click ", 1),
            ("double-click on ", 2),
            ("double click on ", 2),
            ("double-click ", 2),
            ("double click ", 2),
            ("left-click on ", 0),
            ("left click on ", 0),
            ("left-click ", 0),
            ("left click ", 0),
            ("click on ", 0),
            ("click ", 0),
        ] {
            if let Some(rest) = request.strip_prefix(prefix) {
                let target_low = rest.trim().trim_matches('"').trim();
                if !target_low.is_empty()
                    && !matches!(
                        target_low,
                        "it" | "this" | "that" | "here" | "there" | "new tab" | "close tab"
                    )
                    && !is_disallowed_compound_or_vague(target_low)
                {
                    let fallback = target_low;
                    let orig_clean = trimmed
                        .to_ascii_lowercase()
                        .rfind(target_low)
                        .map(|idx| trimmed[idx..idx + target_low.len()].trim())
                        .unwrap_or(fallback)
                        .trim_end_matches(['.', '!', '?'])
                        .trim_matches('"')
                        .trim();
                    if !orig_clean.is_empty() {
                        return Some(match kind {
                            1 => A::RightClickTarget {
                                name: orig_clean.into(),
                            },
                            2 => A::DoubleClickTarget {
                                name: orig_clean.into(),
                            },
                            _ => A::ClickTarget {
                                name: orig_clean.into(),
                            },
                        });
                    }
                }
            }
        }
    }

    if !matches!(verb_low.as_str(), "open" | "start" | "launch" | "show") {
        return None;
    }
    let lower = tail.to_ascii_lowercase();
    if is_disallowed_compound_or_vague(&lower) || lower.contains('|') {
        return None;
    }
    if verb_low == "open"
        && lower.contains('.')
        && !lower.starts_with("folder ") && !lower.contains(['/', '\\', ':'])
        && (lower == "paint.net" || crate::app_catalog::lookup(tail).is_ok_and(|x| x.is_some()))
    {
        return Some(A::OpenApp { app: tail.into() });
    }
    if explorer_fg && verb_low == "open" && lower.contains('.') && !lower.contains(['/', '\\', ':']) {
        return Some(A::LocalFile {name:tail.trim_matches('"').into(),select_only:false});
    }
    let app = match lower.as_str() {
        "file explorer" | "windows explorer" | "explorer" | "file manager" => "explorer",
        "chrome" | "google chrome" => "chrome",
        "edge" | "microsoft edge" => "edge",
        "notepad" | "calculator" | "paint" => lower.as_str(),
        _ => {
            let explicit_folder = lower.starts_with("folder ");
            let path = if explicit_folder {
                tail[7..].trim()
            } else if let Some(rest) = lower.strip_prefix("the ") {
                tail[tail.len() - rest.len()..].trim()
            } else {
                tail
            };
            let path = path
                .strip_prefix('"')
                .and_then(|p| p.strip_suffix('"'))
                .unwrap_or(path)
                .trim();
            let path_low = path.to_ascii_lowercase();
            if path.is_empty() || is_disallowed_compound_or_vague(&path_low) {
                return None;
            }
            let is_known_or_drive = path.as_bytes().get(1) == Some(&b':')
                || matches!(
                    path_low.as_str(),
                    "desktop" | "documents" | "downloads" | "pictures" | "music" | "videos"
                );
            if explicit_folder || is_known_or_drive {
                return Some(A::OpenFolder { path: path.into() });
            }
            let valid_query = crate::app_search::validate_app_search_query(path).is_ok();
            let is_installed = is_common_app_name(&path_low)
                || (valid_query
                    && crate::app_catalog::lookup(path).is_ok_and(|opt| opt.is_some()));
            if is_installed && valid_query {
                return Some(A::OpenApp { app: path.into() });
            }
            if explorer_open && !is_installed && path.chars().count() <= 80 {
                return Some(A::OpenFolder { path: path.into() });
            }
            return None;
        }
    };
    Some(A::OpenApp { app: app.into() })
}

#[cfg(test)]
fn command_with_context(text: &str, explorer_open: bool) -> Option<A> {
    command_with_context_ext(text, explorer_open, explorer_open, false)
}

#[cfg(test)]
fn command(text: &str) -> Option<A> {
    command_with_context(text, false)
}

impl QuickShotApp {
    pub(super) fn route_local(&mut self, text: &str) -> bool {
        let start = Instant::now();
        if let Some(intent) = crate::protocol::stop_intent(text) {
            if intent == "end_control" {
                self.emergency_stop("Desktop control stopped");
            } else {
                self.stop_voice();
                self.show_toast("Microphone stopped");
            }
            return true;
        }
        if let Some(choice) = self.pending_dialog_choice(text) {
            self.submit("Rust router".into(), choice, None, start, Some(text.to_owned()));
            return true;
        }
        let lower = text.to_ascii_lowercase();
        if lower.starts_with("guide ") || lower=="guides" || lower=="agentnet" {
            if self.mini_pill {self.expand(&self.ctx.clone());}
            self.active_tab=Tab::Brain;
            self.brain.guide(if lower.starts_with("guide "){&text[6..]}else{""});
            return true;
        }
        if lower.starts_with("workflow ") || lower=="workflows"{
            if self.mini_pill{self.expand(&self.ctx.clone());}
            self.active_tab=Tab::Brain;
            let name=text.get(9..).unwrap_or("").trim();
            let app=crate::native::foreground_identity().or_else(||self.last_external_window.clone()
                .filter(|w|crate::native::verify_window_alive(w).is_ok()));
            if let Some(win)=app{self.brain.flows.exact_saved(name,&win.process);}
            self.brain.workflow_review(name);
            return true;
        }
        if lower.starts_with("brain ") || lower == "brain" {
            if self.mini_pill {
                self.expand(&self.ctx.clone());
            }
            self.active_tab = Tab::Brain;
            if text.len() > 6 { self.brain.ask_text(&text[6..], &self.ctx); }
            return true;
        }
        if let Some(name) = lower.strip_prefix("pointer ") {
            let name = name.trim();
            match self.overlay.choose_pointer(name) {
                Ok(()) => self.show_toast(format!("AI pointer · {name}")),
                Err(msg) => self.show_toast(msg),
            }
            return true;
        }
        let explorer_open = crate::native::has_open_explorer_window();
        let fg = crate::native::foreground_identity().or_else(|| {
            self.last_external_window.clone().filter(|w| crate::native::verify_window_alive(w).is_ok())
        });
        if let Some(price) = crate::protocol::price_request(text) {
            match price {
                Ok(cmd) => self.submit("Rust router".into(), cmd, None, start, Some(text.to_owned())),
                Err(msg) => self.show_toast(msg),
            }
            return true;
        }
        if let Some(name) = crate::gemini_live::requested_profile(text) {
            self.submit("Rust router".into(), A::SelectChromeProfile { name }, None, start, Some(text.to_owned()));
            return true;
        }
        if let Some(cmd) = crate::protocol::desktop_request(text, fg.as_ref().map(|w|w.process.as_str())) {
            self.submit("Rust router".into(),cmd,None,start, Some(text.to_owned()));
            return true;
        }
        let explorer_fg = fg.as_ref().is_some_and(crate::native::is_file_manager);
        let browser_fg = fg
            .as_ref()
            .is_some_and(|w| crate::native::is_browser_process(&w.process));
        let normalized = crate::protocol::polite_request(text).to_ascii_lowercase();
        let request = normalized.as_str();
        if let Some(win) = fg.as_ref().filter(|w| w.process.eq_ignore_ascii_case("excel.exe")) {
            if let Some(mut cmd) = crate::brain::excel::range_intent(text) {
                if let A::ExcelSelectRange { window_id, .. } | A::ExcelClearRange { window_id, .. }
                    | A::ExcelCutRange { window_id, .. } = &mut cmd
                {
                    *window_id = Some(win.window_id.clone());
                }
                self.submit("Rust router".into(), cmd, None, start, Some(text.to_owned()));
                return true;
            }
        }
        if let Some(command) = fg
            .as_ref()
            .and_then(|w| crate::brain::edits::clear_action(request, &w.process))
        {
            self.submit("Rust router".into(), command, None, start, Some(text.to_owned()));
            return true;
        }
        if let Some(win) = fg
            .as_ref()
            .filter(|w| w.process.eq_ignore_ascii_case("excel.exe"))
        {
            if crate::brain::excel::focus_request(request) {
                self.submit("Rust router".into(), A::FocusWindow{window_id:Some(win.window_id.clone()),title:None},None,start, Some(text.to_owned()));
                return true;
            }
            if let Some(cmd)=crate::brain::excel::intent(text) {
                self.submit("Rust router".into(),cmd,None,start, Some(text.to_owned()));
                return true;
            }
        }
        if matches!(request, "back" | "go back" | "forward" | "go forward") {
            if explorer_fg || browser_fg {
                let arrow = if request.ends_with("back") { "left" } else { "right" };
                self.submit("Rust router".into(), A::Hotkey {
                    keys: vec!["alt".into(), arrow.into()], window_id: None,
                }, None, start, Some(text.to_owned()));
            } else {
                self.show_toast("Focus a browser or File Explorer before navigating.");
            }
            return true;
        }
        let browser_open =
            browser_fg || (!explorer_open && crate::native::find_open_browser_window(None).is_some());
        // A background browser is eligible only if no Explorer window owns this search.
        let background_search = browser_open && !explorer_open && !browser_fg;
        if let Some(cmd) = command_with_context_ext(text, explorer_open, explorer_fg, browser_open) {
            if let A::OpenApp{app}=&cmd {
                if app.eq_ignore_ascii_case("paint.net") && !crate::app_catalog::lookup(app)
                    .is_ok_and(|t|t.is_some_and(|v|v.display_name().eq_ignore_ascii_case("paint.net"))){
                    self.show_toast("Paint.NET is not registered as an installed application.");
                    return true;
                }
            }
            if matches!(cmd, A::BrowserSearch { .. })
                && (request.starts_with("search chrome for ")
                    || request.starts_with("search in chrome for "))
            {
                let chrome = fg
                    .as_ref()
                    .filter(|w| w.process.eq_ignore_ascii_case("chrome.exe"))
                    .cloned()
                    .or_else(|| {
                        let mut windows = crate::native::list_windows().ok()?.into_iter().filter(|w| {
                            w.process.eq_ignore_ascii_case("chrome.exe")
                                && !w.title.trim().eq_ignore_ascii_case("Restore pages?")
                        });
                    let first = windows.next()?;
                    windows.next().is_none().then_some(first)
                });
                let Some(win) = chrome else {
                    self.show_toast("Open or focus the intended Chrome window first.");
                    return true;
                };
                self.submit("Rust router".into(), A::BatchActions { actions: vec![
                    A::FocusWindow { window_id: Some(win.window_id), title: None }, cmd,
                ] }, None, start, Some(text.to_owned()));
                return true;
            }
            if matches!(cmd, A::BrowserSearch { .. })
                && !browser_fg
                && !background_search
                && (request.starts_with("search ") || request.starts_with("find "))
                && !["search google for ", "search on google for ", "search in chrome for ", "search chrome for "]
                    .iter().any(|prefix| request.starts_with(prefix))
            {
                self.show_toast("Focus a browser or File Explorer, or specify 'search Google for ...'.");
                return true;
            }
            self.submit("Rust router".into(), cmd, None, start, Some(text.to_owned()));
        } else if ordinal_search_result(lower.trim().trim_end_matches(['.', '!', '?'])).is_some() {
            self.show_toast("No search browser available. Search again or specify the target.");
        } else if lower.starts_with("in ") && text.contains('|') {
            self.show_toast("Use in <unique window title> | click <label> or type <text>");
        } else if lower.starts_with("decide ")
            || (self.gemini.is_connected() && lower.starts_with("choose ") && text.contains('|'))
        {
            self.start_decision(&text[7..]);
        } else {
            return false;
        }
        true
    }
}

#[test]
fn no_tool_reviews_are_bounded() {
    assert!(matches!(review_proposal("Remove it.", "excel.exe"),Some(A::ExcelClearLast)));
    assert!(matches!(review_proposal("select A1:A100", "excel.exe"),Some(A::ExcelSelectRange{..})));
    assert!(matches!(review_proposal("delete these numbers", "excel.exe"),Some(A::ExcelClearRange{range,..}) if range==crate::brain::excel::SELECTED_NUMBERS));
    assert!(matches!(review_proposal("cut A1:D1", "excel.exe"),Some(A::ExcelCutRange{..})));
    assert!(review_proposal("cut A1:D1", "notepad.exe").is_none());
    assert!(matches!(review_proposal("Delete it.", "notepad.exe"),Some(A::ClearLastText)));
    assert!(matches!(review_proposal("click on Preview.", "custom.exe"),Some(A::ClickTarget{..})));
    assert!(matches!(review_proposal("Open File Manager", "custom.exe"),Some(A::OpenApp{app}) if app=="explorer"));
    assert!(matches!(review_proposal("Open Spotify", "custom.exe"),Some(A::OpenApp{app}) if app=="spotify"));
    assert!(matches!(review_proposal("Close Notepad", "custom.exe"),Some(A::CloseWindow{title:Some(t),..}) if t=="notepad"));
    assert!(matches!(review_proposal("Close Spotify", "custom.exe"),Some(A::CloseWindow{title:Some(t),..}) if t=="spotify"));
    assert!(matches!(review_proposal("Focus Blender", "custom.exe"),Some(A::FocusWindow{title:Some(t),..}) if t=="blender"));
    assert!(matches!(review_proposal("Switch to Edge", "custom.exe"),Some(A::FocusWindow{title:Some(t),..}) if t=="edge"));
    assert!(matches!(review_proposal("Search for rust serde", "custom.exe"),Some(A::BrowserSearch{query}) if query=="rust serde"));
    assert!(matches!(review_proposal("Click on the first link", "chrome.exe"),Some(A::OpenSearchResult{rank:Some(1),..})));
    assert!(matches!(review_proposal("Go to the first website", "msedge.exe"),Some(A::OpenSearchResult{rank:Some(1),..})));
    assert!(matches!(review_proposal("Open the second result", "chrome.exe"),Some(A::OpenSearchResult{rank:Some(2),..})));
    assert!(matches!(review_proposal("Scroll down", "chrome.exe"),Some(A::Scroll{x:None,y:None,delta_y:-8,..})));
    assert!(matches!(review_proposal("Copy the whole text from here", "chrome.exe"),Some(A::BatchActions{actions}) if actions.len()==2));
    assert!(review_proposal("Copy all", "wt.exe").is_none());
    assert!(review_proposal("Copy the whole text", "powershell.exe").is_none());
    assert!(review_proposal("Click on the first link", "notepad.exe").is_none());
    assert!(matches!(review_proposal("Make it fit in my screen", "filmcraft.exe"), Some(A::ManageWindow { op, title: None, .. }) if op == "fit"));
    assert!(matches!(review_proposal("Resize to fit", "filmcraft.exe"), Some(A::ManageWindow { op, title: None, .. }) if op == "fit"));
    assert!(matches!(review_proposal("Center window", "filmcraft.exe"), Some(A::ManageWindow { op, title: None, .. }) if op == "center"));
    assert!(matches!(review_proposal("Snap left", "chrome.exe"), Some(A::ManageWindow { op, title: None, .. }) if op == "snap_left"));
    assert!(matches!(review_proposal("Snap right", "chrome.exe"), Some(A::ManageWindow { op, title: None, .. }) if op == "snap_right"));
    assert!(matches!(review_proposal("Minimize FilmCraft", "chrome.exe"), Some(A::ManageWindow { op, title: Some(t), .. }) if op == "minimize" && t == "filmcraft"));
    assert!(matches!(review_proposal("Maximize it", "filmcraft.exe"), Some(A::ManageWindow { op, title: None, .. }) if op == "maximize"));
    assert!(matches!(review_proposal("Restore Blender", "chrome.exe"), Some(A::ManageWindow { op, title: Some(t), .. }) if op == "restore" && t == "blender"));
    assert!(matches!(review_proposal("Move the window down", "filmcraft.exe"), Some(A::ManageWindow { op, dy: Some(180), .. }) if op == "move"));
    assert!(matches!(command("fit to screen"), Some(A::ManageWindow { op, .. }) if op == "fit"));
    assert!(matches!(command("drag the window left"), Some(A::ManageWindow { op, dx: Some(-240), .. }) if op == "move"));
    for (phrase, expected) in [
        ("zoom in", "in"),
        ("zoom in this page", "in"),
        ("zoom this page", "in"),
        ("zoom out", "out"),
        ("zoom out this page", "out"),
        ("reset zoom", "reset"),
        ("zoom 100%", "reset"),
    ] {
        assert!(matches!(review_proposal(phrase, "chrome.exe"), Some(A::Zoom { direction, steps: Some(1), .. }) if direction == expected), "{phrase}");
        assert!(matches!(command(phrase), Some(A::Zoom { direction, steps: Some(1), .. }) if direction == expected), "{phrase}");
    }
    for (phrase, expected) in [
        ("scroll slowly until I tell you to stop", -60),
        ("scroll slowly until I stop", -60),
        ("keep scrolling slowly", -60),
        ("scroll down slowly until I stop", -60),
        ("keep scrolling", -60),
        ("keep scrolling down", -60),
        ("keep scrolling up", 60),
    ] {
        assert!(matches!(review_proposal(phrase, "chrome.exe"), Some(A::Scroll { x: None, y: None, delta_y, window_id: None }) if delta_y == expected), "{phrase}");
        assert!(matches!(command(phrase), Some(A::Scroll { x: None, y: None, delta_y, window_id: None }) if delta_y == expected), "{phrase}");
    }
    for s in ["don't remove it", "delete my file", "press delete", "open it", "open my file", "close it", "focus it", "search for it",
              "can you open spotify?", "don't click the first link", "can you click the first link?", "type secret", "click anywhere",
              "open Chrome and click on Save", "clear all except B4", "status", "check excel"] {
        assert!(review_proposal(s,"excel.exe").is_none(),"{s}");
    }
}

#[test]
fn router_requires_specific_commands() {
    assert!(matches!(command("Open Paint and draw a face"),Some(A::DrawPicture{..})));
    assert!(matches!(command("inspect page 2"),Some(A::InspectPage{page:2})));
    assert!(matches!(command_with_context_ext("open demo.txt",true,true,false),Some(A::LocalFile{select_only:false,..})));
    assert!(matches!(command_with_context_ext("search demo.txt",true,true,false),Some(A::LocalFile{select_only:true,..})));
    assert!(command("open it").is_none());
    assert!(matches!(command_with_context_ext("open it", true, false, true),
        Some(A::OpenSearchResult { .. })));
    assert_eq!(
        command("right click Folder Alpha"),
        Some(A::RightClickTarget {
            name: "Folder Alpha".into()
        })
    );
    assert_eq!(
        command("double-click Child Folder"),
        Some(A::DoubleClickTarget {
            name: "Child Folder".into()
        })
    );
    assert_eq!(
        command("click on Audit Action Button"),
        Some(A::ClickTarget {
            name: "Audit Action Button".into()
        })
    );
    assert!(matches!(command("Open File Explorer"), Some(A::OpenApp { .. })));
    assert!(matches!(command(r"Open folder C:\A B"), Some(A::OpenFolder { .. })));
    assert!(matches!(command("in Blank - Notepad | type Hi"), Some(A::BatchActions { .. })));
    for text in [
        "open explorer then type",
        "in * | click OK",
        "in test | click",
        "decide hi",
    ] {
        assert!(command(text).is_none());
    }
}

#[test]
fn router_uses_open_explorer_for_folder_navigation() {
    assert_eq!(
        command_with_context("Open Downloads", true),
        Some(A::OpenFolder {
            path: "Downloads".into()
        })
    );
    assert_eq!(
        command_with_context("Open Video", true),
        Some(A::OpenFolder {
            path: "Video".into()
        })
    );
    assert_eq!(
        command_with_context("Go to Documents", true),
        Some(A::OpenFolder {
            path: "Documents".into()
        })
    );
    assert_eq!(
        command_with_context("Search quickshot", true),
        Some(A::OpenFolder {
            path: "quickshot".into()
        })
    );
    assert_eq!(
        command_with_context("Find folder Video", true),
        Some(A::OpenFolder {
            path: "Video".into()
        })
    );
    assert_eq!(
        command_with_context("Open Chrome", true),
        Some(A::OpenApp {
            app: "chrome".into()
        })
    );
    assert_eq!(
        command_with_context_ext("Open Google Chrome", false, false, false),
        Some(A::OpenApp {
            app: "chrome".into()
        })
    );
    assert_eq!(
        command_with_context_ext("new tab", false, false, true),
        Some(A::NewTab)
    );
    assert_eq!(
        command_with_context_ext("close tab", false, false, true),
        Some(A::CloseTab)
    );
    assert_eq!(
        command_with_context_ext("close chrome", false, false, true),
        Some(A::CloseWindow {
            window_id: None,
            title: Some("chrome".into())
        })
    );
    assert_eq!(
        command_with_context_ext("search weather", true, false, true),
        Some(A::BrowserSearch {
            query: "weather".into()
        })
    );
    assert_eq!(
        command_with_context_ext("search google for rust lang", false, false, false),
        Some(A::BrowserSearch {
            query: "rust lang".into()
        })
    );
    assert!(command_with_context("Open it", true).is_none());
    assert!(command_with_context("Open explorer then type", true).is_none());
    assert!(command_with_context("Open Video", false).is_none());
    assert_eq!(
        command_with_context("Open Excel", false),
        Some(A::OpenApp {
            app: "Excel".into()
        })
    );
    assert_eq!(
        command_with_context("Open Excel", true),
        Some(A::OpenApp {
            app: "Excel".into()
        })
    );
    assert_eq!(
        command_with_context("Open Microsoft Excel", true),
        Some(A::OpenApp {
            app: "Microsoft Excel".into()
        })
    );
}

#[test]
fn file_manager_requests_bypass_search_in_all_window_contexts() {
    for text in ["Open File Manager","please open the file manager","Launch Windows Explorer",
        "Can you open File Explorer?","open filemanager","open explorer.exe",
        "Open the File Manager","Open Explorer","Launch File Explorer","Please open File Manager"] {
        for open in [false,true] {
            assert!(matches!(command_with_context_ext(text,open,open,true),
                Some(A::OpenApp{app}) if app=="explorer"),"{text}");
        }
    }
    assert_eq!(
        command_with_context_ext("Please open Excel", true, true, true),
        Some(A::OpenApp { app: "Excel".into() })
    );
    assert_eq!(
        command_with_context_ext("Can you open Chrome?", false, false, false),
        Some(A::OpenApp { app: "chrome".into() })
    );
    assert_eq!(
        command_with_context_ext("Close File Manager", true, true, true),
        Some(A::CloseWindow {
            window_id: None,
            title: Some("explorer".into())
        })
    );
    assert!(command_with_context_ext("search file manager", false, false, true).is_none());
}

#[test]
fn normalized_and_contextual_commands() {
    assert_eq!(
        normalize_hinglish_devanagari("ओपन फाइल मैनेजर।").as_ref(),
        "open file manager"
    );
    assert_eq!(
        normalize_hinglish_devanagari("ओपन कैपकट।").as_ref(),
        "open capcut"
    );
    assert_eq!(
        normalize_hinglish_devanagari("गो टू डाउनलोड्स।").as_ref(),
        "open downloads"
    );
    assert!(matches!(
        command_with_context_ext("ओपन कैपकट।", false, false, false),
        Some(A::OpenApp { ref app }) if app == "capcut"
    ));
    assert_eq!(command("please close tab."), Some(A::CloseTab));
    for q in ["please search google for Rust Option::unwrap", "could you   search  chrome  for  Rust Option::unwrap please?"] {
        assert_eq!(command(q),Some(A::BrowserSearch{query:"Rust Option::unwrap".into()}));
    }
    assert!(matches!(
        command_with_context_ext("open paint.net", true, false, false),
        Some(A::OpenApp { .. })
    ));
    assert!(matches!(command("close window."), Some(A::CloseWindow { .. })));
    assert_eq!(command("could you open a new tab please?"), Some(A::NewTab));
    assert!(matches!(
        command_with_context_ext("search report", true, false, false),
        Some(A::OpenFolder { .. })
    ));
    assert!(matches!(
        command_with_context_ext("find report", false, false, true),
        Some(A::BrowserSearch { .. })
    ));
    assert!(matches!(
        command_with_context_ext("open paint.net", true, true, false),
        Some(A::OpenApp { .. })
    ));
    let _ = command("click  é  b");
}
    #[cfg(test)]
    #[test]
    fn audit_shop_multi_step_should_not_be_literal_search() {
        let text = "search earbuds on Amazon, filter 6000–10000, sort low to high";
        assert!(crate::protocol::price_request(text).is_none());
        assert!(crate::protocol::desktop_request(text, Some("chrome.exe")).is_none());
        let result = command_with_context_ext(text, false, false, true);
        assert!(
            !matches!(&result,Some(A::BrowserSearch{query}) if query.contains("sort low to high")),
            "{:?}",
            result
        );
    }

