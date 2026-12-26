//! Small deterministic Excel intents and recovery advice. No model or network
//! needed and no workbook contents included in these decisions.
use crate::protocol::ActionCommand as A;

pub(crate) fn normalized(text: &str) -> String {
    let text = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let text = text.trim_end_matches(['.', '!', '?']);
    let text = text.strip_prefix("please ").unwrap_or(text);
    text.strip_suffix(" please").unwrap_or(text).to_string()
}

pub(crate) fn focus_request(text: &str) -> bool {
    matches!(
        normalized(text).as_str(),
        "focus excel"
            | "focus on excel"
            | "focus microsoft excel"
            | "focus on microsoft excel"
            | "switch to excel"
    )
}

/// An explicit non-address token prevents a missing or empty address from
/// silently authorizing the current selection.
pub(crate) const SELECTED_NUMBERS: &str = "selected_numbers";

/// Parse only direct, single Excel requests. Never infer a range from a prior write.
pub(crate) fn range_intent(text: &str) -> Option<A> {
    if text.len() > 160 || text.trim().ends_with('?') || text.chars().any(char::is_control) {
        return None;
    }
    let normalized = normalized(text);
    let s = normalized.strip_prefix("in excel, ").or_else(|| normalized.strip_prefix("in excel ")).unwrap_or(&normalized);
    let s = s.strip_suffix(" in excel").unwrap_or(s);
    let (verb, target) = ["go to ", "move to ", "select ", "click on ", "click ", "cut ", "clear ", "delete ", "remove "]
        .into_iter().find_map(|v| s.strip_prefix(v).map(|body|(v.trim(),body)))?;
    let range = if matches!(target, "these numbers" | "the selected numbers" | "selected numbers" | "these selected numbers") {
        SELECTED_NUMBERS.to_owned()
    } else {
        let target = target.strip_prefix("the ").unwrap_or(target);
        let address = ["cell ", "cells ", "range "].iter().find_map(|p| target.strip_prefix(p)).unwrap_or(target);
        let address = address.replace(" through ", ":").replace(" to ", ":").replace(" : ", ":").to_ascii_uppercase();
        if !crate::a11y::excel::valid_address(&address) { return None; }
        address
    };
    match verb {
        "cut" => Some(A::ExcelCutRange { range, window_id: None }),
        "clear" | "delete" | "remove" => Some(A::ExcelClearRange { range, window_id: None }),
        _ if range != SELECTED_NUMBERS => Some(A::ExcelSelectRange { range, window_id: None }),
        _ => None,
    }
}

pub(crate) fn intent(text: &str) -> Option<A> {
    if let Some(command) = range_intent(text) { return Some(command); }
    let text = normalized(text);
    let text = text.as_str();
    if super::edits::clear_request(text, true) {
        return Some(A::ExcelClearLast);
    }
    if matches!(
        text,
        "no, it's not undone"
            | "it's not undone"
            | "did you undo it"
            | "check excel"
            | "check the last write"
            | "verify the last write"
    ) {
        return Some(A::ExcelStatus);
    }
    let text = text.strip_prefix("then ").unwrap_or(text);
    for verb in [
        "select ",
        "click on ",
        "click ",
        "choose ",
        "go to ",
        "move to ",
    ] {
        if let Some(cell) = text.strip_prefix(verb) {
            if matches!(
                cell,
                "any other cell"
                    | "any other"
                    | "another cell"
                    | "the next blank cell"
                    | "a blank cell"
                    | "any blank cell"
                    | "another blank cell"
                    | "any other blank cell"
                    | "a different cell"
                    | "an empty cell"
                    | "any empty cell"
            ) {
                return Some(A::ExcelSelectBlank);
            }
        }
    }
    let body = ["write ", "enter ", "fill ", "type "]
        .iter()
        .find_map(|v| text.strip_prefix(v))?;
    let body = body.strip_prefix("in ascending order ").unwrap_or(body);
    let body = body.strip_prefix("numbers ").unwrap_or(body);
    let body = body.strip_prefix("from ").unwrap_or(body);
    let body = body.strip_suffix(" in ascending order").unwrap_or(body);
    let (first, last) = body.split_once(" to ")?;
    let (first, last) = (first.parse::<i64>().ok()?, last.parse::<i64>().ok()?);
    let values = if text.contains("in ascending order") {
        series(first.min(last), first.max(last))?
    } else {
        series(first, last)?
    };
    Some(A::FillTable {
        headers: vec![],
        rows: values.into_iter().map(|s| vec![s]).collect(),
        styled: false,
        start_x: None,
        start_y: None,
        window_id: None,
    })
}

pub(crate) fn series(first: i64, last: i64) -> Option<Vec<String>> {
    if first.abs_diff(last) >= 500
        || first.unsigned_abs() > 1_000_000_000
        || last.unsigned_abs() > 1_000_000_000
    {
        return None;
    }
    let step = if first <= last { 1 } else { -1 };
    Some(
        (0..=first.abs_diff(last))
            .map(|i| (first + step * (i as i64)).to_string())
            .collect(),
    )
}

pub(crate) fn recovery(error: &str, state: &str) -> String {
    let error = error.to_ascii_lowercase();
    let tip = if error.contains("after approval")
        || error.contains("cancel")
        || error.contains("denied")
        || error.contains("expired")
    {
        "Stop and await a new user request."
    } else if error.contains("entirely blank") || state.contains("Blank=false") {
        "The selected cell or destination is occupied. Ask before switching cells or clearing the last verified write."
    } else if state.contains("single cell selected=false") {
        "Excel has no confirmed single-cell selection. Ask to select a nearby blank cell."
    } else {
        "Do not retry the write automatically. Ask for the intended cell or a fresh selection."
    };
    format!("Excel is in the foreground. {state} {tip}")
}

#[test]
fn range_requests_are_explicit_and_bounded() {
    assert!(matches!(range_intent("Please go to cell D1."),Some(A::ExcelSelectRange {range,..}) if range=="D1"));
    assert!(matches!(range_intent("Select A1 to A100"),Some(A::ExcelSelectRange {range,..}) if range=="A1:A100"));
    assert!(matches!(range_intent("Cut these numbers"),Some(A::ExcelCutRange {range,..}) if range==SELECTED_NUMBERS));
    assert!(matches!(range_intent("Delete these numbers."),Some(A::ExcelClearRange {range,..}) if range==SELECTED_NUMBERS));
    assert!(matches!(range_intent("Clear range D1:E2"),Some(A::ExcelClearRange {range,..}) if range=="D1:E2"));
    for bad in ["clear all", "select these numbers", "delete these numbers?", "cut A:A", "cut Sheet1!A1", "clear A1 and B2","select A0", "select D1 then delete"] {
        assert!(range_intent(bad).is_none(),"{bad}");
        assert!(!matches!(intent(bad), Some(A::ExcelClearRange {..} | A::ExcelCutRange {..})), "{bad}");
    }
}
