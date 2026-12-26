//! Local scan feedback is separate from the portable, closed vocabulary.
use super::memory::dir;
use std::{
    collections::BTreeMap,
    fs,
    sync::{Mutex, OnceLock},
};

const PUBLIC: &[(&str, &str)] = &[
    ("explorer.exe", "file_manager"),
    ("chrome.exe", "chrome"),
    ("msedge.exe", "edge"),
    ("mspaint.exe", "paint"),
    ("excel.exe", "spreadsheet"),
    ("notepad.exe", "text_editor"),
    ("winword.exe", "word"),
    ("powerpnt.exe", "slides"),
    ("firefox.exe", "firefox"),
];
// Method identifiers are fixed. No app-supplied strings are emitted.
const METHODS: &[(&str, &str)] = &[
    (
        "open_app",
        "open_app then inspect_ui to confirm the requested app",
    ),
    (
        "open_folder",
        "open_folder then inspect_ui to confirm the directory",
    ),
    (
        "draw_picture",
        "draw_picture alone for live Paint pencil strokes",
    ),
    (
        "type_text",
        "type_text on a confirmed blank Excel cell with workbook readback",
    ),
    ("browser_search", "browser_search in the verified browser"),
    (
        "open_search_result",
        "open_search_result in the original search window",
    ),
];
const SHARED: &str = include_str!("methods.txt");
type Scores = BTreeMap<String, i8>;
fn state() -> std::sync::MutexGuard<'static, Scores> {
    static DATA: OnceLock<Mutex<Scores>> = OnceLock::new();
    DATA.get_or_init(|| {
        let mut scores: Scores = fs::read(dir().join("scan-history.json"))
            .ok()
            .and_then(|v| serde_json::from_slice(&v).ok())
            .unwrap_or_default();
        for &(exe, id) in PUBLIC {
            for &(method, _) in METHODS {
                if SHARED.lines().any(|s| s == format!("{id} {method}")) {
                    scores.entry(format!("{exe}/{method}")).or_insert(2);
                }
            }
            if SHARED.lines().any(|s| s == format!("{id} extended_lookup")) {
                scores.entry(exe.into()).or_insert(3);
            }
        }
        Mutex::new(scores)
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}
pub fn prefer_extended(app: &str) -> bool {
    state().get(&app.to_ascii_lowercase()).copied().unwrap_or(0) >= 2
}
pub fn observe(app: &str, rescued: bool) {
    let mut data = state();
    let score = data.entry(app.to_ascii_lowercase()).or_default();
    let old = *score;
    *score = if rescued {
        old.saturating_add(3)
    } else {
        old.saturating_sub(1)
    }
    .clamp(-2, 5);
    if *score != old {
        let _ = fs::create_dir_all(dir());
        if let Ok(bytes) = serde_json::to_vec(&*data) {
            let _ = fs::create_dir_all(dir());
            let tmp = dir().join("scan-history.tmp");
            let _ =
                fs::write(&tmp, bytes).and_then(|_| fs::rename(tmp, dir().join("scan-history.json")));
        }
    }
}
pub fn feedback(app: &str, action: &str, success: bool) {
    if !METHODS.iter().any(|&(m, _)| m == action) || (action == "type_text" && app != "excel.exe") {
        return;
    }
    let mut data = state();
    let value = data.entry(format!("{app}/{action}")).or_default();
    let next = if success {
        value.saturating_add(1)
    } else {
        value.saturating_sub(2)
    }
    .clamp(0, 5);
    if *value == next {
        return;
    }
    *value = next;
    if let Ok(bytes) = serde_json::to_vec(&*data) {
        let _ = fs::create_dir_all(dir());
        let tmp = dir().join("scan-history.tmp");
        let _ = fs::write(&tmp, bytes).and_then(|_| fs::rename(tmp, dir().join("scan-history.json")));
    }
}
fn portable(data: &Scores) -> String {
    let mut lines = String::from("# QuickShot discovery preferences v1\n");
    for &(exe, id) in PUBLIC {
        for &(method, _) in METHODS {
            if data.get(&format!("{exe}/{method}")).copied().unwrap_or(0) >= 2 {
                lines.push_str(&format!("{id} {method}\n"));
            }
        }
        if data.get(exe).copied().unwrap_or(0) >= 2 {
            lines.push_str(&format!("{id} extended_lookup\n"));
        }
    }
    lines
}
pub fn export() -> std::io::Result<String> {
    fs::create_dir_all(dir())?;
    fs::write(dir().join("methods.txt"), portable(&state()))?;
    Ok("Exported Brain/methods.txt. Review before sharing.".into())
}
pub fn summary() -> String {
    let data = state();
    let scores = data.iter().filter(|(k, _)| !k.contains('/'));
    format!(
        "{} app scan profiles. {} reusable methods.",
        scores.count(),
        data.iter()
            .filter(|(k, v)| k.contains('/') && **v >= 2)
            .count()
    )
}
pub fn hint(app: &str) -> String {
    let app = app.to_ascii_lowercase();
    let mut result = if prefer_extended(&app) {
        String::from("\nExtended named-control lookup has helped here. Use click_target with a known exact label.")
    } else {
        String::new()
    };
    let data = state();
    for &(key, description) in METHODS {
        if data.get(&format!("{app}/{key}")).copied().unwrap_or(0) >= 2 {
            result.push_str(&format!(
                "\nPreviously successful method when requested: {description}."
            ));
        }
    }
    result
}
#[test]
fn export_excludes_private_context() {
    let data = Scores::from([
        ("private-laptop.exe".into(), 5),
        ("excel.exe".into(), 3),
        ("secret/path".into(), 5),
        ("chrome.exe".into(), -2),
    ]);
    assert_eq!(
        portable(&data),
        "# QuickShot discovery preferences v1\nspreadsheet extended_lookup\n"
    );
}
