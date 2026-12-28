//! Reviewed Windows task routes. Data is display-only and never parsed into actions.
use std::sync::OnceLock;
const SOURCE: &str = include_str!("agentnet.txt");
const LICENSE: &str = include_str!("AGENTNET-LICENSE.txt");
const APPS: &[(&str, &str, &str)] = &[
    ("blender", "Blender", "blender.exe"),
    ("paint", "Paint", "mspaint.exe"),
    ("pycharm", "PyCharm", "pycharm64.exe"),
    ("powerbi", "Power BI", "pbidesktop.exe"),
    ("excel", "Excel", "excel.exe"),
    ("word", "Word", "winword.exe"),
    ("powerpoint", "PowerPoint", "powerpnt.exe"),
    ("chrome", "Chrome", "chrome.exe"),
    ("edge", "Edge", "msedge.exe"),
    ("firefox", "Firefox", "firefox.exe"),
    ("explorer", "File Explorer", "explorer.exe"),
    ("settings", "Windows Settings", "systemsettings.exe"),
    ("calculator", "Calculator", "calculatorapp.exe"),
    ("clock", "Clock", "time.exe"),
    ("onenote", "OneNote", "onenote.exe"),
    ("outlook", "Outlook", "outlook.exe"),
    ("vscode", "VS Code", "code.exe"),
    ("photoshop", "Photoshop", "photoshop.exe"),
    ("gimp", "GIMP", "gimp.exe"),
    ("figma", "Figma", "figma.exe"),
    ("zoom", "Zoom", "zoom.exe"),
    ("slack", "Slack", "slack.exe"),
    ("discord", "Discord", "discord.exe"),
    ("notion", "Notion", "notion.exe"),
    // LibreOffice shares a process. Require an explicit module for automatic suggestions.
    ("calc", "LibreOffice Calc", "soffice.bin"),
    ("writer", "LibreOffice Writer", "soffice.bin"),
    ("impress", "LibreOffice Impress", "soffice.bin"),
];

struct Guide {
    app: &'static str,
    title: &'static str,
    steps: &'static str,
    id: &'static str,
    terms: Vec<String>,
    aliases: Vec<String>,
}
fn tokens(q: &str) -> Vec<String> {
    let s = q
        .to_ascii_lowercase()
        .replace("visual studio code", "vscode")
        .replace("vs code", "vscode")
        .replace("file manager", "explorer")
        .replace("power point", "powerpoint")
        .replace("dark mode", "dark theme")
        .replace("bookmarks", "bookmark");
    let mut words = Vec::new();
    for word in s.split(|c: char| !c.is_ascii_alphanumeric()) {
        if word.len() < 2
            || matches!(
                word,
                "to" | "of"
                    | "on"
                    | "at"
                    | "in"
                    | "from"
                    | "my"
                    | "this"
                    | "the"
                    | "and"
                    | "for"
                    | "an"
                    | "with"
                    | "how"
                    | "can"
                    | "you"
                    | "please"
                    | "show"
                    | "me"
                    | "make"
                    | "change"
                    | "add"
                    | "apply"
                    | "use"
                    | "open"
                    | "set"
                    | "enable"
                    | "create"
                    | "insert"
                    | "new"
                    | "microsoft"
                    | "windows"
                    | "libreoffice"
                    | "google"
                    | "help"
            )
        {
            continue;
        }
        let word = if word.len() > 4 {
            word.strip_suffix('s').unwrap_or(word)
        } else {
            word
        };
        if !words.iter().any(|v| v == word) {
            words.push(word.to_owned());
        }
        if words.len() >= 48 {
            break;
        }
    }
    words
}
fn catalog() -> &'static [Guide] {
    static CACHE: OnceLock<Vec<Guide>> = OnceLock::new();
    CACHE.get_or_init(|| {
        SOURCE
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('|');
                let (app, title, tags, steps, id) = (
                    parts.next()?,
                    parts.next()?,
                    parts.next()?,
                    parts.next()?,
                    parts.next()?,
                );
                if !APPS.iter().any(|a| a.0 == app) || steps.len() > 400 || id.len() != 20 {
                    return None;
                }
                Some(Guide {
                    app,
                    title,
                    steps,
                    id,
                    terms: tokens(title),
                    aliases: tokens(tags),
                })
            })
            .collect()
    })
}
fn app_for(q: &str) -> Option<&'static str> {
    let q = q
        .to_ascii_lowercase()
        .replace("power bi", "powerbi")
        .replace("visual studio code", "vscode")
        .replace("vs code", "vscode")
        .replace("file manager", "explorer")
        .replace("power point", "powerpoint");
    let words:Vec<_>=q.split(|c:char|!c.is_ascii_alphanumeric()).filter(|w|!w.is_empty()).collect();
    let mut found=APPS.iter().filter(|a| {
        words.iter().enumerate().any(|(i,&word)| {
            if word != a.0 {return false;}
            // A feature phrase is not a second application. An explicit
            // Windows Settings reference or a separate clause stays distinct.
            if word == "word" && matches!(words.get(i+1), Some(&"count" | &"counts" | &"wrap"))
                && words.iter().any(|w| APPS.iter().any(|a|a.0==*w && a.0!="word" && a.0!="settings")) {
                return false;
            }
            if word != "settings" {return true;}
            if i > 0 && words[i-1] == "windows" {return true;}
            !words.iter().enumerate().any(|(j,&candidate)| {
                if candidate=="settings" || !APPS.iter().any(|a|a.0==candidate) {return false;}
                let between = &words[i.min(j)+1..i.max(j)];
                !between.iter().any(|w|matches!(*w,"and"|"or"|"then"|"versus"|"vs"|"windows"))
                    && (j < i || between.iter().any(|w|matches!(*w,"in"|"for"|"of"|"on")))
            })
        })
    });
    let first = found.next()?;
    if found.next().is_some() {
        None
    } else {
        Some(first.0)
    }
}
fn key(process: &str, app: Option<&str>) -> Option<&'static str> {
    let process = match process.to_ascii_lowercase().as_str() {
        "calculator.exe" => "calculatorapp.exe",
        "olk.exe" => "outlook.exe",
        "gimp-3.0.exe" | "gimp-2.10.exe" => "gimp.exe",
        _ => process,
    };
    if process.eq_ignore_ascii_case("soffice.bin")
        && !matches!(app, Some("writer" | "calc" | "impress"))
    {
        return None;
    }
    APPS.iter()
        .find(|a| process.eq_ignore_ascii_case(a.2) && app.is_none_or(|k| k == a.0))
        .map(|a| a.0)
}
fn ranked(q: &str, filter: Option<&str>) -> Vec<(usize, usize, usize)> {
    let mut words = tokens(&q.to_ascii_lowercase().replace("power bi", "powerbi"));
    words.retain(|w| filter != Some(w.as_str()));
    let mut results = Vec::new();
    for (i, g) in catalog().iter().enumerate() {
        if filter.is_some_and(|a| a != g.app) {
            continue;
        }
        let mut hits = 0;
        let mut score = 0;
        for w in &words {
            if g.terms.contains(w) {
                score += 4;
                hits += 1
            } else if g.aliases.contains(w) {
                score += 2;
                hits += 1
            }
        }
        if !words.is_empty() && hits == g.terms.len() && g.terms.iter().all(|w| words.contains(w)) {
            score += 2;
        }
        if hits > 0 || words.is_empty() {
            results.push((score, hits, i))
        }
    }
    results.sort_by_key(|r| std::cmp::Reverse(r.0));
    results
}
pub fn hint(q: &str, process: Option<&str>) -> Option<String> {
    let explicit = app_for(q);
    let app = match process {
        Some(p) => key(p, explicit)?,
        None => explicit?,
    };
    let results = ranked(q, Some(app));
    let &(score, hits, i) = results.first()?;
    if hits < 2 || score < 6 || results.get(1).is_some_and(|r| r.0 == score) {
        return None;
    }
    let g = &catalog()[i];
    Some(format!("\nAgentNet Windows reference for {} ({}). Only use if requested. Reinspect live controls, stop on mismatch and preserve all approval rules. {}.",g.app,g.title,g.steps.replace(";"," → ")))
}

#[derive(Default)]
pub struct Library {
    query: String,
    filter: Option<&'static str>,
    results: Vec<(usize, usize, usize)>,
    elapsed: u128,
    initialized: bool,
    limit: usize,
}
impl Library {
    pub fn search(&mut self, q: &str) {
        self.query = q.chars().take(160).collect();
        self.filter = app_for(&self.query);
        self.update();
    }
    fn update(&mut self) {
        let start = std::time::Instant::now();
        self.results = ranked(&self.query, self.filter);
        self.elapsed = start.elapsed().as_micros();
        self.initialized = true;
        self.limit = 8;
    }
    pub fn render(&mut self, ui: &mut egui::Ui) -> Option<(String, String, Vec<String>)> {
        let mut adapt = None;
        ui.heading("AgentNet · Windows guides");
        ui.label("Reviewed examples for orientation. Verify each control in the current app. Guides cannot send input.");
        let changed = ui
            .add(
                egui::TextEdit::singleline(&mut self.query)
                    .char_limit(160)
                    .desired_width(f32::INFINITY)
                    .hint_text("Try Excel pivot table or Word page numbers"),
            )
            .changed();
        if changed {
            self.filter = app_for(&self.query);
        }
        let before = self.filter;
        egui::ComboBox::from_id_salt("windows_guides")
            .selected_text(self.filter.unwrap_or("All apps"))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.filter, None, "All apps");
                for &(id, name, _) in APPS {
                    ui.selectable_value(&mut self.filter, Some(id), name);
                }
            });
        if !self.initialized || changed || before != self.filter {
            self.update()
        }
        ui.small(format!(
            "{} of {} guides · {} apps · local lookup {} µs",
            self.results.len(),
            catalog().len(),
            APPS.len(),
            self.elapsed
        ));
        if self.results.is_empty() {
            ui.label("No matching guide. Teach the app in Workflows.");
        }
        for &(_, _, i) in self.results.iter().take(self.limit) {
            let g = &catalog()[i];
            let label = APPS.iter().find(|a| a.0 == g.app).unwrap().1;
            ui.group(|ui| {
                ui.strong(format!("{} · {}", label, g.title));
                for (n, step) in g.steps.split(';').enumerate() {
                    ui.label(format!("{}. {}", n + 1, step));
                }
                ui.small(format!("AgentNet · Windows · {}", g.id));
                if ui.button("Adapt as manual checklist").clicked() {
                    let exe = APPS.iter().find(|a| a.0 == g.app).unwrap().2;
                    adapt = Some((
                        format!("{label} {}", g.title),
                        exe.into(),
                        g.steps.split(';').map(String::from).collect(),
                    ));
                }
            });
        }
        if self.limit < self.results.len() && ui.button("Show more guides").clicked() {
            self.limit += 8;
        }
        ui.collapsing("Source and license", |ui| {
            ui.hyperlink_to(
                "OpenCUA AgentNet",
                "https://huggingface.co/datasets/xlangai/AgentNet",
            );
            ui.label(LICENSE);
        });
        adapt
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corpus() {
        assert_eq!(catalog().len(), SOURCE.lines().count());
        assert_eq!(APPS.len(), 27);
        assert_eq!(catalog().len(), 69);
        for &(app, _, _) in APPS {
            assert!(catalog().iter().any(|g| g.app == app))
        }
        assert_eq!(
            catalog()
                .iter()
                .map(|g| g.id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            catalog().len()
        );
    }
    #[test]
    #[ignore = "optional local timing probe"]
    fn measure_lookup() {
        let t = std::time::Instant::now();
        let _ = catalog();
        println!(
            "Index initialization {:?} (may already be warm)",
            t.elapsed()
        );
        let mut times = Vec::with_capacity(10000);
        for q in [
            "create a pivot table",
            "show data labels",
            "pie chart percentages",
            "sort ascending",
            "unrelated task",
        ]
        .into_iter()
        .cycle()
        .take(10000)
        {
            let t = std::time::Instant::now();
            std::hint::black_box(hint(q, Some("excel.exe")));
            times.push(t.elapsed());
        }
        times.sort_unstable();
        println!("10000 lookups p50 {:?} p95 {:?}", times[4999], times[9499]);
    }
    #[test]
    fn context_bound() {
        assert_eq!(app_for("chrome dark mode settings"),Some("chrome"));
        assert_eq!(app_for("Excel word count"),Some("excel"));
        assert_eq!(app_for("word count"),Some("word"));
        assert_eq!(app_for("open Word and Excel"),None);
        assert_eq!(app_for("Windows settings for Chrome"),None);
        assert_eq!(app_for("please open chrome settings dark mode"), Some("chrome"));
        assert_eq!(app_for("change settings in Edge"), Some("edge"));
        assert_eq!(app_for("Chrome and Windows settings"), None);
        assert_eq!(app_for("Chrome settings and Excel"), None);
        assert!(hint("create a pivot table", Some("EXCEL.EXE"))
            .unwrap()
            .contains("PivotTable"));
        assert!(hint("Excel pivot table", Some("winword.exe")).is_none());
        assert!(hint("add page numbers", Some("winword.exe")).is_some());
        assert!(hint("Paint draw a circle", Some("mspaint.exe")).is_some());
        assert!(hint("Paint blank canvas drawing", Some("mspaint.exe"))
            .unwrap()
            .contains("blank canvas"));
        assert!(hint("Blender splash startup", Some("blender.exe"))
            .unwrap()
            .contains("blender_general"));
        assert!(hint("Blender viewport orbit", Some("blender.exe"))
            .unwrap()
            .contains("UI Automation"));
        assert!(hint("Chrome first search result link", Some("chrome.exe"))
            .unwrap()
            .contains("open_search_result"));
        assert!(hint("Chrome scroll copy whole page", Some("chrome.exe"))
            .unwrap()
            .contains("Ctrl+A"));
        assert!(hint("Chrome select from heading to end", Some("chrome.exe"))
            .unwrap()
            .contains("Ctrl+Shift+End"));
        assert!(hint("Chrome drag image drop", Some("chrome.exe"))
            .unwrap()
            .contains("unobstructed"));
        assert!(hint("Edge first link copy page", Some("msedge.exe"))
            .unwrap()
            .contains("open_search_result"));
        assert!(hint("Explorer fit window to screen", Some("explorer.exe"))
            .unwrap()
            .contains("manage_window"));
        assert!(hint("page numbers", Some("custom.exe")).is_none());
        assert!(hint("change color", Some("powerpnt.exe")).is_none());
        assert!(hint("page numbers", Some("soffice.bin")).is_none());
    }
}
