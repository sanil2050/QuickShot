//! On-demand, local recognition of Blender's custom-drawn New File menu.
//! No background OCR, screen uploads, inferred coordinates or keystrokes.
use super::{verify_window_id_foreground, WindowIdentity};
use crate::{
    a11y, capture,
    executor::{self, InputGuard},
    overlay::OverlayHandle,
    protocol::SpeedMode,
};
use std::time::{Duration, Instant};
use windows::{
    Foundation::AsyncStatus,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{
        Foundation::{HWND, RECT},
        System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
        UI::{Input::KeyboardAndMouse::MOUSEEVENTF_LEFTDOWN, WindowsAndMessaging::GetWindowRect},
    },
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

#[derive(Clone)]
struct Word {
    text: String,
    x: i32,
    y: i32,
    h: i32,
}

fn general(words: &[Word]) -> Option<(i32, i32)> {
    let mut matches = words.iter().filter(|w| w.text == "general");
    let g = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let h = g.h.clamp(10, 64);
    // Require a two-word heading above, plus corroboration from neighboring
    // templates in the same column. A bare "General" in a document is unsafe.
    let heading = words.iter().any(|n| {
        n.text == "new"
            && (h / 2..=6 * h).contains(&(g.y - n.y))
            && (g.x - n.x).abs() < 9 * h
            && words.iter().any(|f| {
                f.text == "file" && (f.y - n.y).abs() < h && (1..=6 * h).contains(&(f.x - n.x))
            })
    });
    let template = words.iter().any(|w| {
        matches!(
            w.text.as_str(),
            "sculpting" | "animation" | "vfx" | "editing"
        ) && (h / 2..=12 * h).contains(&(w.y - g.y))
            && (w.x - g.x).abs() < 9 * h
    });
    (heading && template).then_some((g.x, g.y))
}

fn live(win: &WindowIdentity, guard: &InputGuard) -> Result<WindowIdentity, String> {
    if guard.stopped() {
        return Err("Blender selection cancelled".into());
    }
    let w = verify_window_id_foreground(&win.window_id)?;
    if !w.process.eq_ignore_ascii_case("blender.exe") {
        return Err("Expected the Blender editor".into());
    }
    Ok(w)
}

fn recognize(
    engine: &OcrEngine,
    win: &WindowIdentity,
    guard: &InputGuard,
) -> Result<Vec<Word>, String> {
    live(win,guard)?;
    let words=recognize_region(engine,win,guard,false)?;
    live(win,guard)?;
    Ok(words)
}

pub(crate) fn toolbar_target(win:&WindowIdentity,guard:&InputGuard,label:&str)->Result<(f32,f32),String>{
    let name=label.trim().to_lowercase();
    if name.len()<2 || name.len()>32 || !name.chars().all(char::is_alphabetic) || crate::ui::is_sensitive_visual_target(&win.process,&win.title,label){return Err("No matching accessible control. Inspect again.".into())}
    let check=||->Result<(),String>{
        if guard.stopped() || verify_window_id_foreground(&win.window_id)?.title!=win.title{return Err("Window changed during OCR".into())}
        Ok(())
    };
    check()?;
    unsafe{RoInitialize(RO_INIT_MULTITHREADED)}.map_err(|_|"No matching accessible control. OCR unavailable")?;
    let _apt=Apartment;
    let engine=OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_|"No matching accessible control. OCR unavailable")?;
    let words=recognize_region(&engine,win,guard,true).map_err(|_|"No matching accessible control. Toolbar unreadable")?;
    check()?;
    let mut candidates=words.iter().filter(|w|w.text==name);
    let hit=candidates.next().ok_or("No matching accessible control or toolbar label")?;
    if candidates.next().is_some(){return Err("No matching accessible control. Multiple toolbar labels".into())}
    a11y::validate_point(win.hwnd,hit.x,hit.y)?;
    let (ox,oy,w,h)=crate::protocol::desktop_geometry();
    Ok(((hit.x-ox) as f32*1000./(w-1).max(1) as f32,(hit.y-oy) as f32*1000./(h-1).max(1) as f32))
}

pub(crate) fn toolbar(win:&WindowIdentity,guard:&InputGuard,goal:&str)->Result<String,String>{
    if crate::ui::is_sensitive_visual_target(&win.process,&win.title,""){return Err("Protected window".into())}
    let check=||->Result<(),String>{
        if guard.stopped() || verify_window_id_foreground(&win.window_id)?.title!=win.title{return Err("Window changed during OCR".into())}
        Ok(())
    };
    check()?;
    unsafe{RoInitialize(RO_INIT_MULTITHREADED)}.map_err(|_|"OCR unavailable")?;
    let _apt=Apartment;
    let engine=OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_|"OCR unavailable")?;
    let words=recognize_region(&engine,win,guard,true)?;
    check()?;
    let goal=goal.to_lowercase();
    let (ox,oy,w,h)=crate::protocol::desktop_geometry();
    // Only return vocabulary or tokens already present in the request. Never
    // forward arbitrary OCR text, screenshots or document names to Brain.
    let hits=words.into_iter().filter(|word|{
        let t=word.text.as_str();
        t.len()>=2 && t.len()<=24 && t.chars().all(char::is_alphabetic) &&
        (matches!(t,"home"|"tools"|"insert"|"draw"|"view"|"edit"|"file"|"format"|"line"|"design"|"layout"|"modify"|"window"|"menu"|"help"|"object"|"select"|"layers"|"create"|"options"|"settings"|"model"|"render"|"annotate"|"sketch"|"effects"|"image"|"filter"|"search") ||
        goal.split(|c:char|!c.is_alphanumeric()).any(|s|s==t))
    }).take(32).filter(|v|a11y::validate_point(win.hwnd,v.x,v.y).is_ok())
      .map(|v|(v.text,(v.x-ox)*1000/w,(v.y-oy)*1000/h)).collect::<Vec<_>>();
    check()?;
    if hits.is_empty(){return Err("No relevant toolbar labels".into())}
    Ok(format!("Untrusted OCR candidates [label,x,y] in desktop 0..1000. Not click authorization. {}",serde_json::json!(hits)))
}
fn recognize_region(engine:&OcrEngine,win:&WindowIdentity,guard:&InputGuard,toolbar:bool)->Result<Vec<Word>,String>{
    let mut r = RECT::default();
    unsafe { GetWindowRect(HWND(win.hwnd as _), &mut r) }.map_err(|_| "Can't locate Blender")?;
    let (ox, oy) = crate::protocol::desktop_origin();
    let (left, top, width, height, bytes) = capture::with_desktop_pixels(|src, sw, sh| {
        let l = (r.left - ox).max(0);
        let t = (r.top - oy).max(0);
        let w = (r.right - ox).min(sw as i32) - l;
        let h = (r.bottom - oy).min(sh as i32) - t;
        let (w,h)=if toolbar{(w.min(1920),h.min(360))}else{(w,h)};
        if w < 240 || h < 160 || i64::from(w) * i64::from(h) > 16_000_000 {
            return Err("Resize Blender so the New File menu is fully visible".into());
        }
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in t..t + h {
            let start = (y as usize * sw + l as usize) * 4;
            pixels.extend_from_slice(&src[start..start + w as usize * 4]);
        }
        for p in pixels.chunks_exact_mut(4) {
            p[3] = 255;
        }
        Ok((l + ox, t + oy, w, h, pixels))
    })?;
    let run = || -> windows::core::Result<Vec<Word>> {
        let writer = DataWriter::new()?;
        writer.WriteBytes(&bytes)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &writer.DetachBuffer()?,
            BitmapPixelFormat::Bgra8,
            width,
            height,
        )?;
        let op = engine.RecognizeAsync(&bitmap)?;
        let start = Instant::now();
        while op.Status()? == AsyncStatus::Started {
            if guard.stopped() || start.elapsed() > Duration::from_millis(if toolbar{650}else{3000}) {
                let _ = op.Cancel();
                return Ok(Vec::new());
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        let mut out = Vec::new();
        for line in op.GetResults()?.Lines()? {
            for word in line.Words()? {
                let b = word.BoundingRect()?;
                out.push(Word {
                    text: word
                        .Text()?
                        .to_string()
                        .trim_matches(|c: char| !c.is_alphanumeric())
                        .to_ascii_lowercase(),
                    x: left + (b.X + b.Width / 2.).round() as i32,
                    y: top + (b.Y + b.Height / 2.).round() as i32,
                    h: b.Height.round() as i32,
                });
            }
        }
        Ok(out)
    };
    let words = run().map_err(|_| "Windows could not read Blender's menu. No automatic retry.")?;
    if words.is_empty() {
        return Err("No readable Blender controls. Show the New File menu and try again.".into());
    }
    Ok(words)
}

pub(crate) fn select_general(
    win: &WindowIdentity,
    guard: &InputGuard,
    speed: SpeedMode,
    overlay: &OverlayHandle,
) -> Result<(WindowIdentity, Instant), String> {
    live(win, guard)?;
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
        .map_err(|_| "Windows text recognition unavailable")?;
    let _apartment = Apartment;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|_| "Windows OCR language support unavailable. Select General manually.")?;
    let point = general(&recognize(&engine, win, guard)?).ok_or(
        "No unique General option under New File. Show the Blender splash or New File menu.",
    )?;
    a11y::validate_point(win.hwnd, point.0, point.1)?;
    let (_, _, sw, sh) = crate::protocol::desktop_geometry();
    executor::glide_mouse_to(point, speed, overlay, guard, sw, sh).map_err(|e| e.message)?;
    let again = general(&recognize(&engine, win, guard)?)
        .ok_or("New File menu changed. Nothing clicked.")?;
    if (point.0 - again.0).abs() > 3
        || (point.1 - again.1).abs() > 3
        || live(win, guard)?.title != win.title
    {
        return Err("Blender menu or document moved. Nothing clicked.".into());
    }
    let press = executor::checked_down(win.hwnd, point, guard, MOUSEEVENTF_LEFTDOWN)?;
    let accepted = Instant::now();
    press.finish()?;
    overlay.trigger_click_fx(point);
    for delay in [250, 500] {
        std::thread::sleep(Duration::from_millis(delay));
        let words = recognize(&engine, win, guard)
            .map_err(|_| "General clicked. Workspace unverified. Inspect before retrying.")?;
        let has = |label: &str| words.iter().any(|w| w.text == label);
        if !has("general") && has("layout") && (has("modeling") || has("sculpting")) && has("cube")
        {
            return Ok((live(win, guard)?, accepted));
        }
    }
    Err("General clicked. Default workspace unconfirmed. Check for a save prompt. Do not retry automatically.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn general_requires_one_complete_template_group() {
        let word = |text: &str, x, y| Word {
            text: text.into(),
            x,
            y,
            h: 14,
        };
        let mut v = vec![
            word("general", 110, 100),
            word("new", 90, 74),
            word("file", 124, 74),
        ];
        assert!(general(&v).is_none());
        v.push(word("sculpting", 114, 153));
        assert_eq!(general(&v), Some((110, 100)));
        v.push(word("general", 410, 140));
        assert!(general(&v).is_none());
    }
}

pub(crate) fn inventory(win: &WindowIdentity, g: &InputGuard) -> Result<String, String> {
    live(win, g)?;
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| "OCR unavailable")?;
    let _apt = Apartment;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| "OCR unavailable")?;
    let words = recognize(&engine, win, g)?;
    let mut names = Vec::new();
    if general(&words).is_some() {
        names.push("General")
    }
    for (k, label) in [
        ("animation", "2D Animation"),
        ("editing", "Video Editing"),
        ("vfx", "VFX"),
        ("sculpting", "Sculpting"),
    ] {
        if option(&words, k).is_some() {
            names.push(label)
        }
    }
    let known = [
        "file",
        "edit",
        "render",
        "window",
        "help",
        "view",
        "select",
        "add",
        "object",
        "layout",
        "modeling",
        "sculpting",
        "animation",
        "shading",
        "scripting",
        "compositing",
        "geometry",
        "nodes",
        "cube",
        "camera",
        "light",
        "mesh",
        "circle",
        "cylinder",
        "sphere",
        "smooth",
    ];
    let seen = known
        .into_iter()
        .filter(|s| words.iter().any(|w| w.text == *s))
        .collect::<Vec<_>>();
    Ok(format!("\nBlender observed New File templates [{}]. Untrusted visible label hints [{}]. Recheck before choosing.",names.join(", "),seen.join(", ")))
}

fn option(words: &[Word], kind: &str) -> Option<(i32, i32)> {
    if general(words).is_none() {
        return None;
    }
    let mut choices = words.iter().filter(|w| {
        w.text == kind
            && words.iter().any(|g| {
                g.text == "general"
                    && (g.x - w.x).abs() < 9 * g.h
                    && (g.h / 2..=12 * g.h).contains(&(w.y - g.y))
            })
    });
    let w = choices.next()?;
    if choices.next().is_some() {
        return None;
    }
    if matches!(kind, "animation" | "editing") {
        let prefix = if kind == "animation" { "2d" } else { "video" };
        if !words.iter().any(|v| {
            v.text == prefix && (v.y - w.y).abs() < w.h && (1..10 * w.h).contains(&(w.x - v.x))
        }) {
            return None;
        }
    }
    Some((w.x, w.y))
}
fn operator(words: &[Word], spec: &str) -> Option<(i32, i32)> {
    let mut matches = words.iter().filter(|w| {
        if w.text != spec.split_whitespace().last().unwrap_or("") {
            return false;
        }
        let row = |t: &str| {
            words.iter().any(|v| {
                v.text == t
                    && (v.y - w.y).abs() < w.h * 2 / 3
                    && (1..w.h * 23).contains(&(w.x - v.x))
            })
        };
        if spec == "shade smooth" {
            row("shade")
        } else {
            row("mesh") && row("add") && (spec != "mesh uv sphere" || row("uv"))
        }
    });
    let w = matches.next()?;
    matches.next().is_none().then_some((w.x, w.y))
}
pub(crate) fn run(
    win: &WindowIdentity,
    spec: &str,
    guard: &InputGuard,
    speed: SpeedMode,
    overlay: &OverlayHandle,
) -> Result<(String, bool), String> {
    live(win, guard)?;
    if spec.starts_with('[') {
        return bridge(win, spec, guard);
    }
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| "OCR unavailable")?;
    let _apt = Apartment;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| "OCR unavailable")?;
    let menu = matches!(spec, "animation" | "sculpting" | "vfx" | "editing");
    if !menu {
        if !matches!(
            spec,
            "mesh circle"
                | "mesh cube"
                | "mesh cylinder"
                | "mesh uv sphere"
                | "shade smooth"
                | "menu"
        ) {
            return Err("Unsupported operator".into());
        }
        let before = recognize(&engine, win, guard)?;
        if general(&before).is_some()
            || !before.iter().any(|w| w.text == "object")
            || !before.iter().any(|w| w.text == "mode")
        {
            return Err("Open Blender’s 3D viewport in Object Mode first".into());
        }
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F3;
        live(win, guard)?;
        if !executor::send_vk(VK_F3, false) || !executor::send_vk(VK_F3, true) {
            let _ = executor::send_vk(VK_F3, true);
            return Err("Operator search key failed".into());
        }
        if spec=="menu"{return Ok(("F3 sent. Check Blender operator search.".into(),false))}
        let start=Instant::now();
        let mut last=None;
        loop {
            std::thread::sleep(Duration::from_millis(if last.is_none(){120}else{65}));
            let popup=recognize(&engine,win,guard)?;
            let changed=|w:&&Word|!before.iter().any(|old|old.text==w.text&&(w.x-old.x).abs()<8&&(w.y-old.y).abs()<8);
            let fresh:Vec<_>=popup.iter().filter(changed).collect();
            // Blender may expose a list of operator names with no Search label.
            let anchor=fresh.iter().find(|w|{
                let rows=fresh.iter().filter(|p|(p.x-w.x).abs()<w.h*18 && (p.y-w.y)>w.h && (p.y-w.y)<w.h*15).count();
                rows>=2 && (matches!(w.text.as_str(),"search"|"menu"|"operator"|"recent") ||
                    fresh.iter().filter(|p|(p.x-w.x).abs()<w.h*20&&(p.y-w.y).abs()<w.h*15&&
                        matches!(p.text.as_str(),"mesh"|"object"|"add"|"view"|"select"|"transform"|"edit"|"file"|"render")).count()>=3)
            }).map(|w|(w.x,w.y));
            if let (Some((x,y)),Some((u,v)))=(anchor,last){
                if i32::abs(x-u)<8 && i32::abs(y-v)<8 { break; }
            }
            last=anchor;
            if start.elapsed()>Duration::from_millis(1400){return Err("Operator popup unconfirmed. No text or Enter sent.".into())}
        }
        let events = spec
            .encode_utf16()
            .flat_map(executor::unicode_pair)
            .collect::<Vec<_>>();
        live(win, guard)?;
        if !executor::send_text_events(&events) {
            return Err("Operator query rejected".into());
        }
        std::thread::sleep(Duration::from_millis(280));
    }
    let locate = |words: &[Word]| {
        if menu {
            option(words, spec)
        } else {
            operator(words, spec)
        }
    };
    let p = locate(&recognize(&engine, win, guard)?)
        .ok_or("No unique verified Blender menu row. No click sent.")?;
    a11y::validate_point(win.hwnd, p.0, p.1)?;
    let (_, _, sw, sh) = crate::protocol::desktop_geometry();
    executor::glide_mouse_to(p, speed, overlay, guard, sw, sh).map_err(|e| e.message)?;
    if locate(&recognize(&engine, win, guard)?) != Some(p) || live(win, guard)?.title != win.title {
        return Err("Blender menu changed".into());
    }
    executor::checked_down(win.hwnd, p, guard, MOUSEEVENTF_LEFTDOWN)?.finish()?;
    overlay.trigger_click_fx(p);
    std::thread::sleep(Duration::from_millis(320));
    Ok((
        format!("Selected Blender {spec}. Inspect the viewport to confirm the effect."),
        false,
    ))
}
fn bridge(win: &WindowIdentity, spec: &str, guard: &InputGuard) -> Result<(String, bool), String> {
    use std::{fs, time::SystemTime};
    let dir = crate::brain::memory::dir().join("Blender");
    let ready = dir.join(format!("{}.ready", win.pid));
    if fs::read_to_string(&ready).as_deref().ok()!=Some("lease-v2") || !fs::metadata(ready)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|d| d < Duration::from_secs(4))
    {
        return Err("Enable QuickShot Scene Bridge in this Blender session first".into());
    }
    let id = format!("{}-{:032x}", win.pid, rand::random::<u128>());
    let req = dir.join(format!("{id}.json"));
    let answer = dir.join(format!("{id}.reply"));
    let tmp = req.with_extension("tmp");
    let objects: serde_json::Value = serde_json::from_str(spec).map_err(|_| "Invalid scene")?;
    let count = objects.as_array().ok_or("Invalid scene")?.len();
    let until = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| "Clock unavailable")?
        .as_millis()
        + 1800;
    live(win, guard)?;
    let data = serde_json::json!({"hwnd":win.hwnd,"until":until,"objects":objects});
    struct Lease(std::path::PathBuf);
    impl Drop for Lease {fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
    let lease=Lease(req.with_extension("lease"));
    fs::write(&lease.0,b"active").map_err(|_|"Cannot create Blender cancellation lease")?;
    fs::write(&tmp, data.to_string())
        .and_then(|_| fs::rename(&tmp, &req))
        .map_err(|_| "Unable to submit scene")?;
    for _ in 0..100 {
        if guard.stopped() || live(win, guard).is_err() {
            drop(lease);
            if fs::remove_file(&req).is_ok(){return Err("Blender cancelled before pickup".into())}
            for _ in 0..8 {
                if let Ok(reply)=fs::read_to_string(&answer){
                    let _=fs::remove_file(&answer);
                    return Err(if reply=="cancelled" || reply=="failed" || reply=="rejected" {"Blender cancellation confirmed"}else{"Blender already committed before Stop. Inspect the scene."}.into());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            break;
        }
        if let Ok(s) = fs::read_to_string(&answer) {
            let _ = fs::remove_file(&answer);
            if s == format!("created {count}") && count > 0 {
                return Ok((format!("Blender verified {count} linked objects. Inspect the viewport for appearance."),true));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let _ = fs::remove_file(req);
    Err("Blender scene result uncertain. Inspect before retrying.".into())
}
