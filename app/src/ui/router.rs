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

fn command_with_context_ext(
    text: &str,
    explorer_open: bool,
    explorer_fg: bool,
    browser_open: bool,
) -> Option<A> {
    let trimmed = text.trim();
    let full_low = trimmed.to_ascii_lowercase();
    if matches!(
        full_low.as_str(),
        "new tab" | "open new tab" | "open a new tab"
    ) {
        return Some(A::NewTab);
    }
    if matches!(
        full_low.as_str(),
        "close tab" | "close this tab" | "close current tab" | "close the tab"
    ) {
        return Some(A::CloseTab);
    }
    if matches!(
        full_low.as_str(),
        "close window" | "close this window" | "close the window"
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
        if let Some(rest) = full_low.strip_prefix(prefix) {
            let query = trimmed[trimmed.len() - rest.len()..].trim();
            if !query.is_empty() && !query.contains('|') {
                return Some(A::BrowserSearch {
                    query: query.into(),
                });
            }
            return None;
        }
    }

    let (verb, tail) = trimmed.split_once(' ')?;
    let tail = tail.trim();
    let verb_low = verb.to_ascii_lowercase();
    if verb_low == "close" {
        let lower = tail.to_ascii_lowercase();
        let target = match lower.as_str() {
            "chrome" | "google chrome" => Some("chrome"),
            "edge" | "microsoft edge" => Some("edge"),
            "notepad" => Some("notepad"),
            "calculator" => Some("calculator"),
            "paint" => Some("paint"),
            "explorer" | "file explorer" | "windows explorer" => Some("explorer"),
            _ => None,
        }?;
        return Some(A::CloseWindow {
            window_id: None,
            title: Some(target.into()),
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
        if verb_low == "search" && !explorer_fg && (browser_open || !explorer_open) {
            let clean_q = raw_target
                .strip_prefix('"')
                .and_then(|p| p.strip_suffix('"'))
                .unwrap_or(raw_target)
                .trim();
            if browser_open && !clean_q.is_empty() && !clean_q.contains('|') {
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
        return Some(A::OpenFolder { path: clean.into() });
    }

    if !matches!(verb_low.as_str(), "open" | "start" | "launch" | "show") {
        return None;
    }
    let lower = tail.to_ascii_lowercase();
    if is_disallowed_compound_or_vague(&lower) || lower.contains('|') {
        return None;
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
            if is_common_app_name(&path_low) && crate::app_search::validate_app_search_query(path).is_ok() {
                return Some(A::OpenApp { app: path.into() });
            }
            if explorer_open && !is_common_app_name(&path_low) && path.chars().count() <= 80 {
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
        let lower = text.to_ascii_lowercase();
        if let Some(name) = lower.strip_prefix("pointer ") {
            let name = name.trim();
            match self.overlay.choose_pointer(name) {
                Ok(()) => self.show_toast(format!("AI pointer · {name}")),
                Err(msg) => self.show_toast(msg),
            }
            return true;
        }
        let explorer_open = crate::native::has_open_explorer_window();
        let fg = crate::native::foreground_identity();
        let explorer_fg = fg
            .as_ref()
            .is_some_and(|w| w.process.eq_ignore_ascii_case("explorer.exe"));
        let browser_open = crate::native::find_open_browser_window(None).is_some();
        if let Some(cmd) = command_with_context_ext(text, explorer_open, explorer_fg, browser_open) {
            self.submit("Rust router".into(), cmd, None, start);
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
fn router_requires_specific_commands() {
    assert!(matches!(command("Open File Explorer"), Some(A::OpenApp { .. })));
    assert!(matches!(command(r"Open folder C:\A B"), Some(A::OpenFolder { .. })));
    assert!(matches!(command("in Blank - Notepad | type Hi"), Some(A::BatchActions { .. })));
    for text in [
        "open it",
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
        command_with_context("Search skydive", true),
        Some(A::OpenFolder {
            path: "skydive".into()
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
