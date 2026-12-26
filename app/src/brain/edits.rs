//! Recognize a request to review the last verified write. This never constitutes
//! consent to clear a range, use Undo, or delete a selection.
use crate::protocol::ActionCommand as A;

pub(crate) fn clear_request(text: &str, excel: bool) -> bool {
    let normalized = super::excel::normalized(text);
    let s = normalized.trim_matches(|c: char| c.is_whitespace() || ",.!?".contains(c));
    // Only a bounded set of whole introductory clauses is permitted. Do not
    // search for verbs inside quotes, negated instructions or compound tasks.
    let mut s = s;
    for _ in 0..4 {
        let Some((head, rest)) = s.split_once(['.', '!', ',']) else {
            break;
        };
        if !matches!(
            head.trim(),
            "i allow you" | "use anything" | "okay" | "ok" | "yes" | "please" | "go ahead"
        ) {
            break;
        }
        s = rest.trim_start_matches(|c: char| c.is_whitespace() || ",.!".contains(c));
    }
    for intro in ["can you ", "could you ", "would you ", "please "] {
        s = s.strip_prefix(intro).unwrap_or(s);
    }
    let s = s.strip_suffix(" please").unwrap_or(s).trim_end_matches(',');
    if matches!(
        s,
        "undo"
            | "undo that"
            | "undo it"
            | "undo last action"
            | "undo the last action"
            | "undo the last write"
            | "undo last write"
            | "undo what you just did"
            | "undo what you wrote"
    ) {
        return true;
    }
    let Some((verb, object)) = s.split_once(' ') else {
        return false;
    };
    if !matches!(verb, "remove" | "clear" | "delete" | "erase") {
        return false;
    }
    matches!(
        object,
        "it" | "that"
            | "this"
            | "them"
            | "all"
            | "all of it"
            | "all of that"
            | "all of them"
            | "them all"
            | "it all"
            | "the text"
            | "that text"
            | "the last entry"
            | "the last write"
            | "last write"
            | "what you wrote"
            | "what you just wrote"
            | "what you typed"
            | "what you just typed"
    ) || (excel
        && matches!(
            object,
            "one by one"
                | "them one by one"
                | "the numbers"
                | "all the numbers"
                | "the last table"
                | "the table"
                | "the values"
                | "the data"
                | "the series"
                | "the entries"
                | "the last values"
        ))
}

pub(crate) fn clear_action(text: &str, process: &str) -> Option<A> {
    let excel = process.eq_ignore_ascii_case("excel.exe");
    clear_request(text, excel).then_some(if excel {
        A::ExcelClearLast
    } else {
        A::ClearLastText
    })
}

pub(crate) fn requests_current_focus(text: &str, process: &str) -> bool {
    let s = super::excel::normalized(text);
    let Some(app) = ["focus on ", "focus ", "switch to "]
        .iter()
        .find_map(|p| s.strip_prefix(p))
    else {
        return false;
    };
    let app = app.strip_prefix("the ").unwrap_or(app);
    let name = process.to_ascii_lowercase();
    match app {
        "notepad" => name == "notepad.exe",
        "paint" | "ms paint" => name == "mspaint.exe",
        "calculator" => matches!(name.as_str(), "calculatorapp.exe" | "calculator.exe"),
        _ if crate::native::explorer_alias(app) => name == "explorer.exe",
        _ => crate::native::known_app_process_hint(app)
            .is_some_and(|names| names.contains(&name.as_str())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reported_followups_request_review_only() {
        for s in [
            "Remove it.",
            "I allow you. Use anything. Remove all of it.",
            "Delete it.",
            "Remove one by one.",
            "Please, clear them all.",
            "Undo last action",
            "remove all",
        ] {
            assert!(
                matches!(super::super::excel::intent(s), Some(A::ExcelClearLast)),
                "{s}"
            );
        }
        assert!(matches!(
            clear_action("Delete it.", "notepad.exe"),
            Some(A::ClearLastText)
        ));
        for s in [
            "I allow you.",
            "Use anything.",
            "Don't remove it.",
            "do not delete it",
            "say remove it",
            "remove it and write 1 to 100",
            "Delete all files",
            "delete the sheet",
            "did you remove it?",
            "never. delete it",
            "remove all of it except A2",
            "check excel",
        ] {
            assert!(!clear_request(s, true), "{s}");
        }
        assert!(!clear_request("Remove the last table.", false));
    }
}
