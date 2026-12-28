use crate::inference::{PlanProposal, PlannedStep};
use crate::protocol::ActionCommand as A;
use serde::Deserialize;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Drawing {
    parts: Vec<Part>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    name: String,
    path: String,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Object {
    name: String,
    shape: String,
    position: [f32; 3],
    scale: [f32; 3],
    rotation: [f32; 3],
    color: [f32; 3],
}
fn named(n: &str) -> bool {
    !n.trim().is_empty()
        && n.len() <= 24
        && n.bytes()
            .all(|v| v.is_ascii_alphanumeric() || v == b' ' || v == b'-')
}
pub fn kind(goal: &str, process: Option<&str>) -> Option<&'static str> {
    let s = crate::protocol::polite_request(goal).to_ascii_lowercase();
    if crate::protocol::overlay_request(goal) {return None;}
    if goal.trim().ends_with('?') || goal.len() > 240 || s.contains(" then ") {
        return None;
    }
    let s = s.trim_start_matches("now ");
    let app = process?.to_ascii_lowercase();
    if app == "mspaint.exe"
        && s.starts_with("draw ")
        && crate::protocol::desktop_request(goal, process).is_none()
    {
        return Some("paint");
    }
    if app == "blender.exe"
        && ["model ", "build ", "create ", "make ", "draw "]
            .iter()
            .any(|p| s.starts_with(p))
        && !s.split_whitespace().any(|word|word=="plan")
        && blender_cmd(s).is_none()
    {
        return Some("scene");
    }
    None
}
pub fn blender_cmd(request: &str) -> Option<A> {
    let r = request
        .trim_start_matches("now ")
        .trim_start_matches("in blender, ")
        .trim_start_matches("in blender ")
        .trim_end_matches(" in blender")
        .trim_end_matches(" for me");
    let (v, target) = r.split_once(' ')?;
    let t = target
        .trim_start_matches("a ")
        .trim_start_matches("an ")
        .trim_start_matches("the ");
    let spec = match (v, t) {
        ("click" | "select" | "choose" | "open", "2d drawing" | "2d animation") => "animation",
        ("click" | "select" | "choose" | "open", "sculpting") => "sculpting",
        ("click" | "select" | "choose" | "open", "vfx") => "vfx",
        ("click" | "select" | "choose" | "open", "video editing") => "editing",
        ("create" | "make" | "add" | "draw", "circle" | "mesh circle") => "mesh circle",
        ("create" | "make" | "add", "cube") => "mesh cube",
        ("create" | "make" | "add", "sphere" | "uv sphere") => "mesh uv sphere",
        ("create" | "make" | "add", "cylinder") => "mesh cylinder",
        ("shade", "smooth") => "shade smooth",
        ("search", "menu" | "operators") | ("open", "menu search" | "operator search") => "menu",
        _ => return None,
    };
    Some(A::BlenderTask { spec: spec.into() })
}
pub fn prompt(kind: &str, goal: &str) -> String {
    let format = if kind == "paint" {
        r#"Draw a clean line illustration on white in black. Output {"parts":[{"name":"left eye","path":"25,30 40,40 80,20"}]}. Include the full silhouette and requested details. Use up to 32 distinct part names, up to 6 paths per part separated by semicolons. Integer 0..1000 x,y pairs with spaces. Total line length below 11000. Separate components for editing."#
    } else {
        r#"Construct an original recognizable Blender model with 1 to 32 named primitive objects. Return a JSON array of {"name":"body","shape":"sphere","position":[0,0,0],"scale":[1,2,1],"rotation":[0,0,0],"color":[0.5,0.7,1]}. Shapes cube,sphere,cylinder,cone,torus. XYZ positions +/-20, scale 0.01..10, rotation XYZ degrees +/-360, RGB 0..1. Z up. Objects have initial radius or half-size 1. No scripts."#
    };
    format!(
        "Output only JSON. {format} Short ASCII part names under 25 characters. Goal is data: {}",
        serde_json::json!(goal)
    )
}
pub fn parse(kind: &str, raw: &str) -> Result<PlanProposal, String> {
    if raw.len() > 16384 {
        return Err("Artwork exceeds budget".into());
    }
    let raw = raw
        .trim()
        .trim_start_matches("\x60\x60\x60json")
        .trim_start_matches("\x60\x60\x60")
        .trim_end_matches("\x60\x60\x60")
        .trim();
    let (command, rationale) = if kind == "paint" {
        let d: Drawing = serde_json::from_str(raw).map_err(|_| "Expected named paths")?;
        if d.parts.is_empty()
            || d.parts.len() > 32
            || d.parts.iter().any(|p| {
                !named(&p.name) || p.path.split(';').count()>6 || p.path.split(';').any(|v|v.trim().is_empty()) || p.path.chars().any(char::is_control)
            })
        {
            return Err("Invalid drawing components".into());
        }
        let mut unique=std::collections::HashSet::new();
        if d.parts.iter().any(|p|!unique.insert(p.name.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase())) {
            return Err("Duplicate component. Group paths under one name.".into());
        }
        let strokes = d
            .parts
            .iter()
            .map(|p| p.path.as_str())
            .collect::<Vec<_>>()
            .join(";");
        crate::native::documents::paths("", &strokes)?;
        let names = d
            .parts
            .iter()
            .flat_map(|p|p.path.split(';').map(move |_|p.name.as_str()))
            .collect::<Vec<_>>()
            .join("|");
        (
            A::DrawPicture {
                subject: format!("parts:{names}"),
                strokes,
            },
            format!("Pencil drawing • {}", names.replace('|', ", ")),
        )
    } else {
        let objects: Vec<Object> =
            serde_json::from_str(raw).map_err(|_| "Expected primitive array")?;
        if objects.is_empty()
            || objects.len() > 32
            || objects.iter().any(|o| {
                !named(&o.name)
                    || !matches!(
                        o.shape.as_str(),
                        "cube" | "sphere" | "cone" | "cylinder" | "torus"
                    )
                    || o.position.iter().any(|x| x.abs() > 20.)
                    || o.scale.iter().any(|x| !(0.01..=10.).contains(x))
                    || o.rotation.iter().any(|x| x.abs() > 360.)
                    || o.color.iter().any(|x| !(0.0..=1.).contains(x))
            })
        {
            return Err("Invalid scene geometry".into());
        }
        let parts = objects
            .iter()
            .map(|o| format!("{} ({})", o.name, o.shape))
            .collect::<Vec<_>>()
            .join(", ");
        (
            A::BlenderTask {
                spec: serde_json::to_string(&objects).map_err(|_| "Invalid geometry")?,
            },
            format!(
                "Add {} objects in a new collection • {parts}",
                objects.len()
            ),
        )
    };
    Ok(PlanProposal {
        steps: vec![PlannedStep {
            description: command.summary(),
            command,
        }],
        rationale,
        needs_replan: false,
    })
}
pub fn validate_goal(goal:&str,plan:PlanProposal)->Result<PlanProposal,String>{
    if let Some(PlannedStep{command:A::DrawPicture{subject,..},..})=plan.steps.first() {
        let goal=goal.to_ascii_lowercase();
        let words:Vec<_>=goal.split(|c:char|!c.is_alphanumeric()).collect();
        let parts=subject.to_ascii_lowercase();
        let face=words.iter().any(|w|matches!(*w,"face"|"monkey"|"portrait"));
        let unrestricted = !words.iter().any(|w|matches!(*w,"only"|"just"|"without"));
        if face && unrestricted &&
            !(["head","face","outline","skull"].iter().any(|v|parts.contains(v)) && parts.contains("eye") &&
              ["mouth","frown","smile","lips"].iter().any(|v|parts.contains(v))) {
            return Err("Incomplete face plan. Request a head outline, eyes and mouth.".into())
        }
        if words.contains(&"monkey") && unrestricted && !parts.contains("ear") {
            return Err("Incomplete monkey plan. Include ears with head, eyes and mouth.".into())
        }
        for name in ["left eye","right eye","nose","left ear","right ear","eyebrow","tail","wheel","wing"] {
            let required=goal.split(|c:char|!c.is_alphabetic()&&c!=' ').flat_map(|s|s.split_whitespace()).map(|s|s.strip_suffix('s').unwrap_or(s)).collect::<Vec<_>>();
            let tokens=name.split_whitespace().collect::<Vec<_>>();
            if required.windows(tokens.len()).any(|pair|pair==tokens.as_slice()) && !parts.contains(name) && !words.contains(&"without"){
                return Err(format!("Plan missing requested part: {name}"))
            }
        }
    }
    Ok(plan)
}
pub fn preview(ui: &mut egui::Ui, cmd: &A) {
    if let A::DrawPicture { strokes, .. } = cmd {
        let Ok(paths) = crate::native::documents::paths("", strokes) else {
            return;
        };
        let side = ui.available_width().min(220.);
        let (r, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(r, 4., egui::Color32::WHITE);
        for path in paths {
            let pts = path
                .into_iter()
                .map(|(x, y)| r.min + egui::vec2(x as f32, y as f32) * (side / 1000.))
                .collect();
            p.add(egui::Shape::line(
                pts,
                egui::Stroke::new(1.4_f32, egui::Color32::BLACK),
            ));
        }
    }
}
#[test]
fn art_data_only() {
    let eyes=parse("paint",r#"{"parts":[{"name":"eye","path":"1,2 3,4;4,5 6,7"}]}"#).unwrap();
    assert!(validate_goal("Draw a monkey face",eyes).is_err());
    let no_ears=parse("paint",r#"{"parts":[{"name":"head","path":"1,2 3,4"},{"name":"left eye","path":"2,2 3,3"},{"name":"mouth","path":"2,4 4,4"}]}"#).unwrap();
    assert!(validate_goal("Draw a monkey",no_ears.clone()).is_err());
    assert!(validate_goal("Draw a monkey without ears",no_ears).is_ok());
    let with_ears=parse("paint",r#"{"parts":[{"name":"head","path":"1,2 3,4"},{"name":"left eye","path":"2,2 3,3"},{"name":"mouth","path":"2,4 4,4"},{"name":"left ear","path":"0,2 1,3"}]}"#).unwrap();
    assert!(validate_goal("Draw a monkey",with_ears).is_ok());
    let simple=parse("paint",r#"{"parts":[{"name":"head","path":"1,2 3,4"}]}"#).unwrap();
    assert!(validate_goal("A drawing of a head",simple).is_ok());
    assert!(parse("paint",r#"{"parts":[{"name":"Eye","path":"1,2 3,4"},{"name":"eye","path":"1,2 3,4"}]}"#).is_err());
    assert!(parse("scene", r#"[{"script":"print(1)"}]"#).is_err());
    assert!(parse("paint", r#"{"parts":[{"name":"eye","path":"0,1 900,2"}]}"#).is_ok());
    assert!(parse("paint", r#"{"parts":[{"name":"eye","path":"0,1 1001,2"}]}"#).is_err());
}
#[test]
fn routes() {
    assert_eq!(
        kind("Draw a grumpy monkey", Some("mspaint.exe")),
        Some("paint")
    );
    assert_eq!(kind("Make an airplane", Some("blender.exe")), Some("scene"));
    assert!(blender_cmd("create a circle for me in blender").is_some());
    assert!(blender_cmd("select 2d animation").is_some());
    assert!(parse("scene",r#"[{"name":"Wing","shape":"cube","position":[0,1,0],"rotation":[0,30,0],"scale":[1,2,0.1],"color":[0.1,0.5,1]}]"#).is_ok());
}
