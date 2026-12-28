//! Local intents with explicit, observable completion conditions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Goal {
    pub path: Vec<String>,
    pub locate: bool,
}
pub(crate) fn parse(raw: &str) -> Option<Goal> {
    if raw.len() > 180
        || raw.chars().any(char::is_control)
        || raw.trim().ends_with('?')
        || crate::protocol::overlay_request(raw)
    {
        return None;
    }
    let s = crate::protocol::polite_request(raw).to_lowercase();
    let s = s.trim_end_matches('.').trim();
    let (verb, rest) = s.split_once(' ')?;
    let locate = matches!(verb, "find" | "locate");
    if !locate
        && !matches!(
            verb,
            "open" | "expand" | "show" | "navigate" | "select" | "switch"
        )
    {
        return None;
    }
    let rest = rest.strip_prefix("to ").unwrap_or(rest);
    let rest = rest.strip_prefix("the ").unwrap_or(rest);
    let mut path = Vec::new();
    let mut explicit = false;
    let normalized = rest
        .replace(" and then ", " > ")
        .replace(" and select ", " > ")
        .replace(" and open ", " > ")
        .replace(" then ", " > ")
        .replace(" followed by ", " > ");
    for part in normalized.split('>') {
        let mut name = part.trim();
        for prefix in ["open ", "expand ", "select ", "switch to ", "the "] {
            name = name.strip_prefix(prefix).unwrap_or(name);
        }
        for suffix in [
            " in the ribbon",
            " on the ribbon",
            " in the toolbar",
            " on the toolbar",
            " submenu",
            " menu",
            " tab",
            " ribbon",
            " toolbar",
            " button",
        ] {
            if let Some(n) = name.strip_suffix(suffix) {
                explicit = true;
                name = n.trim();
                break;
            }
        }
        let blocked_always = |t: &str| {
            matches!(
                t,
                "not"
                    | "never"
                    | "without"
                    | "or"
                    | "and"
                    | "delete"
                    | "remove"
                    | "close"
                    | "save"
                    | "exit"
                    | "send"
                    | "buy"
                    | "pay"
                    | "submit"
                    | "install"
                    | "run"
                    | "password"
                    | "login"
                    | "account"
                    | "browser"
                    | "chrome"
                    | "edge"
                    | "filemanager"
            )
        };
        if name.is_empty()
            || name.len() > 48
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || " -&".contains(c))
            || name.split_whitespace().any(blocked_always)
            || path.iter().any(|p| p == name)
        {
            return None;
        }
        path.push(name.to_string());
    }
    let multi_step = path.len() > 1;
    if !multi_step
        && path.iter().any(|part| {
            part.split_whitespace()
                .any(|t| matches!(t, "settings" | "new"))
        })
    {
        return None;
    }
    if path.len() > 4
        || (locate && (path.len() != 1 || !explicit))
        || (!explicit
            && !(rest.contains('>')
                || path.first().is_some_and(|p| {
                    matches!(
                        p.as_str(),
                        "view"
                            | "edit"
                            | "tools"
                            | "home"
                            | "insert"
                            | "format"
                            | "draw"
                            | "layout"
                    )
                }) && path.len() > 1))
    {
        return None;
    }
    Some(Goal { path, locate })
}
pub fn sparse(items: &[crate::protocol::UiElement]) -> bool {
    !items.iter().any(|e| {
        matches!(
            e.role.as_str(),
            "MenuItem"
                | "TabItem"
                | "Button"
                | "Edit"
                | "ComboBox"
                | "SplitButton"
                | "TreeItem"
                | "ListItem"
        ) && !matches!(
            e.name.trim().to_lowercase().as_str(),
            "" | "(unnamed)"
                | "minimize"
                | "maximize"
                | "close"
                | "restore"
                | "system"
                | "system menu"
        )
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_paths_only() {
        assert_eq!(
            parse("Open the View menu then expand Zoom.").unwrap().path,
            ["view", "zoom"]
        );
        assert_eq!(
            parse("Navigate to View > Zoom").unwrap().path,
            ["view", "zoom"]
        );
        assert_eq!(
            parse("Open the View menu and select Zoom").unwrap().path,
            ["view", "zoom"]
        );
        assert_eq!(
            parse("Switch to Layout tab then switch to Insert tab")
                .unwrap()
                .path,
            ["layout", "insert"]
        );
        assert!(parse("Find Line in the ribbon").unwrap().locate);
        assert_eq!(
            parse("Open File > New").unwrap().path,
            ["file", "new"]
        );
        assert_eq!(
            parse("Open View > Settings").unwrap().path,
            ["view", "settings"]
        );
        assert_eq!(
            parse("Navigate to Tools > Settings").unwrap().path,
            ["tools", "settings"]
        );
        for q in [
            "Open Chrome then search for Rust",
            "Open new tab",
            "Open settings",
            "Open Paint",
            "Don't open View menu",
            "Open View > delete",
            "Open File > Delete",
            "Open Tools > password",
            "Open View > View",
            "Find a file",
            "open menu >",
            "Open View > Zoom > Save",
        ] {
            assert_eq!(parse(q), None, "{q}")
        }
    }
    #[test]
    fn no_false_rich_scan() {
        let mut e = crate::protocol::UiElement {
            id: 1,
            name: "Minimize".into(),
            role: "Button".into(),
            x: 1.,
            y: 1.,
            w: 1.,
            h: 1.,
        };
        assert!(sparse(std::slice::from_ref(&e)));
        e.name = "Line".into();
        assert!(!sparse(&[e]));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WebGoal {
    End(bool),
    Gmail(Option<u8>),
}
impl WebGoal {
    pub fn command(self) -> crate::protocol::ActionCommand {
        use crate::protocol::ActionCommand as A;
        match self{
            Self::End(slow)=>A::Scroll{x:None,y:None,delta_y:if slow{-2}else{-6},window_id:None},
            Self::Gmail(n)=>A::OpenUrl{url:match n{
                None=>"https://accounts.google.com/AccountChooser?continue=https%3A%2F%2Fmail.google.com%2Fmail%2F".into(),
                Some(i)=>format!("https://mail.google.com/mail/u/{i}/")
            }}
        }
    }
}
pub(crate) fn web(raw: &str) -> Option<WebGoal> {
    if raw.len() > 120 || raw.chars().any(char::is_control) || raw.trim_end().ends_with('?') {
        return None;
    }
    let clean = crate::protocol::polite_request(raw)
        .to_ascii_lowercase()
        .replace(['.', ','], " ");
    let low = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(tail) = low.strip_prefix("scroll ") {
        let slow = tail.split_whitespace().any(|v| v == "slowly");
        let t = tail
            .split_whitespace()
            .filter(|t| *t != "slowly")
            .collect::<Vec<_>>()
            .join(" ");
        let t = t.strip_prefix("down ").unwrap_or(&t);
        if ["until ", "till ", "to ", "all the way to "]
            .iter()
            .any(|p| {
                t.strip_prefix(p)
                    .is_some_and(|end| matches!(end, "the end" | "the bottom" | "bottom" | "end"))
            })
        {
            return Some(WebGoal::End(slow));
        }
    }
    let tail = low
        .strip_prefix("switch ")
        .or_else(|| low.strip_prefix("change "))?;
    let tail = tail
        .strip_prefix("my ")
        .or_else(|| tail.strip_prefix("to "))
        .unwrap_or(tail);
    for prefix in ["gmail profile", "gmail account"] {
        if tail == prefix {
            return Some(WebGoal::Gmail(None));
        }
        if let Some(n) = tail
            .strip_prefix(prefix)
            .and_then(|s| s.strip_prefix(" to ").or_else(|| s.strip_prefix(' ')))
        {
            let n = n.strip_prefix("number ").unwrap_or(n);
            let ordinal = match n {
                "one" | "first" => 1,
                "two" | "second" => 2,
                "three" | "third" => 3,
                _ => n.parse::<u8>().ok()?,
            };
            return (1..=10)
                .contains(&ordinal)
                .then(|| WebGoal::Gmail(Some(ordinal - 1)));
        }
    }
    None
}
#[test]
fn web_request_scope() {
    assert_eq!(
        web("Scroll slowly. Till the end."),
        Some(WebGoal::End(true))
    );
    assert_eq!(web("Scroll down to the bottom"), Some(WebGoal::End(false)));
    assert_eq!(web("Switch my Gmail profile."), Some(WebGoal::Gmail(None)));
    assert_eq!(
        web("Switch to Gmail account two"),
        Some(WebGoal::Gmail(Some(1)))
    );
    for s in [
        "Scroll down",
        "don't scroll to the bottom",
        "switch Gmail account 0",
        "switch gmail account 2 then send",
        "switch chrome profile",
        "scroll to bottom?",
    ] {
        assert_eq!(web(s), None)
    }
}
