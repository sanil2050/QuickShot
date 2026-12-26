//! Live Paint gestures and local document handling.
use super::*;
use crate::executor::InputGuard;
use crate::{a11y, executor, overlay::OverlayHandle, protocol::SpeedMode};
use std::os::windows::fs::MetadataExt;
use windows::Win32::{
    Foundation::RECT,
    UI::Input::KeyboardAndMouse::{MOUSEEVENTF_LEFTDOWN},
};
use windows::{
    core::{w, HSTRING},
    Win32::UI::Shell::*,
};

pub(crate) mod edits;
type Outcome = Result<(String, WindowIdentity, Instant), String>;
type Point = (i32, i32);
pub(crate) fn paths(subject: &str, strokes: &str) -> Result<Vec<Vec<Point>>, String> {
    let subject = subject.trim().to_ascii_lowercase();
    let mut paths = strokes.trim();
    if paths.is_empty() {
        match subject.as_str(){
            "face"|"smiley"|"happy face"|"smiley face"|"smiling face"|"sad face"|"a face"=>{
                let oval=|x:i32,y:i32,rx:f64,ry:f64| (0..=96).map(|i|{
                    let t=i as f64*std::f64::consts::TAU/96.;
                    (x+(rx*t.cos()).round() as i32,y+(ry*t.sin()).round() as i32)
                }).collect::<Vec<Point>>();
                let mouth=(-180..=180).step_by(6).map(|x|(500+x,if subject=="sad face"{600+x*x/300}else{705-x*x/300})).collect();
                return Ok(vec![oval(500,500,397.,397.),oval(360,417,37.,58.),oval(640,417,37.,58.),mouth]);
            }
            "house"=>paths="100,460 500,120 900,460 100,460;200,460 200,870 800,870 800,460;430,870 430,600 570,600 570,870;270,550 360,550 360,660 270,660 270,550;640,550 730,550 730,660 640,660 640,550",
            "heart"=>paths="500,850 210,560 130,430 130,300 180,210 300,160 400,180 500,270 600,180 700,160 820,210 870,300 870,430 790,560 500,850",
            "circle"|"a circle"=>return Ok(vec![edits::circle((500,500),370)]),
            "car"|"a car"=>{
                // Separate closed paths make individual parts independently editable.
                let mut car=self::paths("", "80,575 105,440 260,410 365,255 640,255 755,410 895,450 925,575 890,610 110,610 80,575;315,405 394,297 478,297 478,405 315,405;525,405 525,297 617,297 698,405 525,405")?;
                car.extend([edits::circle((270,745),95), edits::circle((730,745),95)]);
                return Ok(car);
            }
            "rectangle"|"a rectangle"=>paths="100,200 900,200 900,800 100,800 100,200",
            "arrow"|"an arrow"|"right arrow"=>paths="250,500 750,500;610,360 750,500 610,640",
            "left arrow"=>paths="750,500 250,500;390,360 250,500 390,640",
            "up arrow"=>paths="500,750 500,250;360,390 500,250 640,390",
            "down arrow"=>paths="500,250 500,750;360,610 500,750 640,610",
            _=>return Err("Describe the artwork as paths using draw_picture strokes".into())
        }
    }
    if paths.len() > 8192 {
        return Err("Drawing too long".into());
    }
    let coord = |s: &str| {
        s.parse::<i32>()
            .ok()
            .filter(|x| (0..=1000).contains(x))
            .ok_or("Invalid drawing coordinate")
    };
    let mut result = Vec::new();
    let mut budget = 12000;
    for path in paths.split(';') {
        if result.len() >= 32 {
            return Err("Too many paths".into());
        }
        let mut points = Vec::new();
        let mut prev = None;
        let mut segments = 0;
        for point in path.split_whitespace() {
            let (x, y) = point.split_once(',').ok_or("Expected x,y")?;
            let p = (coord(x)?, coord(y)?);
            if let Some((a, b)) = prev {
                budget -= i32::abs(p.0 - a).max(i32::abs(p.1 - b));
                if budget < 0 {
                    return Err("Drawing exceeds stroke budget".into());
                }
                if p == (a, b) {
                    continue;
                }
                segments += 1;
            }
            points.push(p);
            prev = Some(p);
        }
        if segments == 0 {
            return Err("Each path needs two points".into());
        }
        result.push(points);
    }
    Ok(result)
}

unsafe fn paint(path: &Path) -> windows::core::Result<()> {
    let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        hr.ok()?;
    }
    let _guard = ComGuard(hr.is_ok());
    let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
    let items: IShellItemArray = SHCreateShellItemArrayFromShellItem(&item)?;
    let manager: IApplicationActivationManager =
        CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_ALL)?;
    manager.ActivateForFile(w!("Microsoft.Paint_8wekyb3d8bbwe!App"), &items, w!("open"))?;
    Ok(())
}

fn launch(path: &Path, select: bool, guard: &InputGuard) -> Outcome {
    let ext = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = path
        .file_stem()
        .and_then(|v| v.to_str())
        .ok_or("Missing file name")?
        .to_lowercase();
    if guard.stopped() {
        return Err("Cancelled".into());
    }
    let app = match (select, ext.as_str()) {
        (true, _) => "explorer.exe",
        (_, "txt" | "md" | "csv" | "log" | "json") => "notepad.exe",
        (_, "png") => "mspaint.exe",
        _ => return Err("Unsupported document. Use find to reveal it in Explorer.".into()),
    };
    let exe = trusted_path(app)?;
    if app == "mspaint.exe" && !exe.is_file() {
        unsafe { paint(path) }.map_err(|_| "Paint could not open the PNG")?;
    } else {
        let mut cmd = Command::new(exe);
        if select {
            use std::os::windows::process::CommandExt;
            let mut quoted = std::ffi::OsString::from("/select,\"");
            quoted.push(path);
            quoted.push("\"");
            cmd.raw_arg(quoted);
        } else {
            cmd.arg(path);
        }
        cmd.spawn().map_err(|_| "Could not open document")?;
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(6) && !guard.stopped() {
        if let Some(win) = foreground_identity().filter(|w| w.process.eq_ignore_ascii_case(app)) {
            if select
                && path
                    .parent()
                    .is_some_and(|p| verify_explorer_directory(HWND(win.hwnd as _), p))
            {
                return Ok((
                    "Containing folder verified. Check the selection.".into(),
                    win,
                    t,
                ));
            }
            if !select
                && win
                    .title
                    .to_lowercase()
                    .rsplit_once(" - ")
                    .map(|(title, _)| title)
                    .is_some_and(|s| s == stem || s == format!("{stem}.{ext}"))
            {
                return Ok(("Document opened in the expected app".into(), win, t));
            }
        }
        thread::sleep(Duration::from_millis(70));
    }
    Err(
        "Document launch requested. Could not verify foreground document, inspect before retrying."
            .into(),
    )
}

fn center(r: RECT) -> Point {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn blank_square(c: RECT) -> Result<(i32, i32, i32), String> {
    crate::capture::with_desktop_pixels(|pixels, w, h| {
        let (ox, oy) = crate::protocol::desktop_origin();
        let left = (c.left - ox).clamp(0, w as i32);
        let right = (c.right - ox).clamp(0, w as i32);
        let top = (c.top - oy).clamp(0, h as i32);
        let bottom = (c.bottom - oy).clamp(0, h as i32);
        if right - left < 140 || bottom - top < 140 {
            return Err("Enlarge the visible Paint canvas".into());
        }
        // Clip off the viewport background and resize handles. Do not treat the
        // outer application window as the canvas when the UIA group is larger.
        let white = |x: i32, y: i32| {
            let i = (y as usize * w + x as usize) * 4;
            pixels[i..i + 3].iter().all(|&v| v >= 248)
        };
        let mid = ((left + right) / 2, (top + bottom) / 2);
        if !white(mid.0, mid.1) {
            return Err("Expected a blank white Paint canvas".into());
        }
        let mut l = mid.0;
        let mut r = mid.0;
        let mut t = mid.1;
        let mut b = mid.1;
        while l > left && white(l - 1, mid.1) {
            l -= 1
        }
        while r + 1 < right && white(r + 1, mid.1) {
            r += 1
        }
        while t > top && white(mid.0, t - 1) {
            t -= 1
        }
        while b + 1 < bottom && white(mid.0, b + 1) {
            b += 1
        }
        // Check the complete visible canvas, including strips outside the drawing
        // square. Exclude only the narrow border containing Paint resize handles.
        if right - left < 140
            || bottom - top < 140
            || (top + 6..bottom - 6).any(|yy| (left + 6..right - 6).any(|xx| !white(xx, yy)))
        {
            return Err("Use a blank, unobstructed Paint canvas before drawing.".into());
        }
        let side = (r - l).min(b - t) - 36;
        if side < 120 {
            return Err("Paint needs a larger blank canvas".into());
        }
        let x = (l + r - side) / 2;
        let y = (t + b - side) / 2;
        for yy in y..=y + side {
            if (x..=x + side).any(|xx| !white(xx, yy)) {
                return Err("Drawing area is covered or already contains marks".into());
            }
        }
        Ok((x + ox, y + oy, side))
    })
}
fn verify_ink(strokes: &[Vec<Point>]) -> Result<(), String> {
    crate::capture::with_desktop_pixels(|pixels, w, h| {
        let (ox, oy) = crate::protocol::desktop_origin();
        for stroke in strokes {
            let mut hits = 0;
            let mut samples = 0;
            for seg in stroke.windows(2) {
                let ((x, y), (u, v)) = (seg[0], seg[1]);
                for t in 0..4 {
                    let a = x - ox + (u - x) * t / 4;
                    let b = y - oy + (v - y) * t / 4;
                    samples += 1;
                    let marked = (b - 3..=b + 3).any(|yy| {
                        (a - 3..=a + 3).any(|xx| {
                            if xx < 0 || yy < 0 || xx >= w as i32 || yy >= h as i32 {
                                return false;
                            }
                            let i = (yy as usize * w + xx as usize) * 4;
                            pixels[i..i + 3].iter().any(|&v| v < 205)
                        })
                    });
                    if marked {
                        hits += 1
                    }
                }
            }
            if hits * 4 < samples * 3 {
                return Err(
                    "Could not verify all Paint strokes. Inspect the canvas before retrying."
                        .into(),
                );
            }
        }
        Ok(())
    })
}

/// A session remembers a digest of visible ink, never a screenshot. A reused
/// Untitled window, undo, or manual edit must not inherit permission to draw.
#[derive(Clone)]
struct LastPaintSquare {
    window_id: String,
    bounds: RECT,
    square: (i32, i32, i32),
    ink: u64,
    labels:Vec<String>,
    strokes: Vec<Vec<Point>>,
}

fn last_paint_square() -> &'static std::sync::Mutex<Option<LastPaintSquare>> {
    static SLOT: std::sync::OnceLock<std::sync::Mutex<Option<LastPaintSquare>>> =
        std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::Mutex::new(None))
}

fn canvas_ink(
    pixels: &[u8],
    w: usize,
    h: usize,
    origin: Point,
    c: RECT,
    require_rectangle: bool,
) -> Result<(u64, Option<RECT>), String> {
    use std::hash::{DefaultHasher, Hasher};
    let (ox, oy) = origin;
    let left = (c.left - ox).clamp(0, w as i32) + 6;
    let right = (c.right - ox).clamp(0, w as i32) - 6;
    let top = (c.top - oy).clamp(0, h as i32) + 6;
    let bottom = (c.bottom - oy).clamp(0, h as i32) - 6;
    if right <= left || bottom <= top {
        return Err("Paint canvas is no longer visible.".into());
    }
    let rgb = |x: i32, y: i32| {
        let i = (y as usize * w + x as usize) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    let marked = |p: [u8; 3]| p.iter().any(|v| *v < 248);
    let (mut l, mut r, mut t, mut b) = (right, left, bottom, top);
    let mut hash = DefaultHasher::new();
    for y in top..bottom {
        for x in left..right {
            let p = rgb(x, y);
            if marked(p) {
                hash.write_i32(x + ox);
                hash.write_i32(y + oy);
                // Ignore cosmetic channel noise while preserving every ink location.
                hash.write(&p.map(|v|v/16));
                l = l.min(x);
                r = r.max(x);
                t = t.min(y);
                b = b.max(y);
            }
        }
    }
    if l > r {
        return Err("The previous Paint drawing is no longer visible.".into());
    }
    if !require_rectangle {
        return Ok((hash.finish(), None));
    }
    // Fit only to one visible rectangular outline. Reject multiple shapes,
    // broken sides and any ink in the interior, including an earlier arrow.
    let ink = |x, y| marked(rgb(x, y));
    let horizontal = |start| {
        (l..=r)
            .filter(|&x| (start..=start + 5).any(|y| ink(x, y)))
            .count() as i32
    };
    let vertical = |start| {
        (t..=b)
            .filter(|&y| (start..=start + 5).any(|x| ink(x, y)))
            .count() as i32
    };
    if r - l < 64
        || b - t < 64
        || [t, b - 5]
            .into_iter()
            .any(|y| horizontal(y) * 10 < (r - l + 1) * 9)
        || [l, r - 5]
            .into_iter()
            .any(|x| vertical(x) * 10 < (b - t + 1) * 9)
        || (t + 6..=b - 6).any(|y| (l + 6..=r - 6).any(|x| ink(x, y)))
    {
        return Err("I need one visible, empty rectangle from this Paint session.".into());
    }
    Ok((
        hash.finish(),
        Some(RECT {
            left: l + ox,
            top: t + oy,
            right: r + ox,
            bottom: b + oy,
        }),
    ))
}

fn store_last_paint_square(
    window_id: &str,
    c: RECT,
    square: (i32, i32, i32),
    strokes: Vec<Vec<Point>>,
    labels:Vec<String>,
) -> Result<(), String> {
    let (ink, _) = stable_ink(c,false)?;
    let mut slot = last_paint_square()
        .lock()
        .map_err(|_| "Lost Paint session")?;
    *slot = Some(LastPaintSquare {
        window_id: window_id.to_owned(),
        bounds: c,
        square,
        ink,
        labels,
        strokes,
    });
    Ok(())
}

// Wait for the Paint renderer and transient hover effects to settle. Keep
// rejecting a real edit, including a single added or removed ink pixel.
fn stable_ink(c:RECT, rectangle:bool)->Result<(u64,Option<RECT>),String>{
    let mut previous=None;
    for _ in 0..5 {
        let now=crate::capture::with_desktop_pixels(|pixels,w,h|
            canvas_ink(pixels,w,h,crate::protocol::desktop_origin(),c,rectangle));
        if let Ok(value)=now.as_ref() {
            if previous==Some(value.0) {return now;}
        }
        previous=now.ok().map(|v|v.0);
        thread::sleep(Duration::from_millis(60));
    }
    Err("Paint still rendering or the intended shape is unavailable. Check the canvas.".into())
}

fn verify_square_unobstructed(hwnd: isize, (x, y, side): (i32, i32, i32)) -> Result<(i32, i32, i32), String> {
    if side < 120 {
        return Err("Paint needs a larger visible canvas".into());
    }
    for &(px, py) in &[
        (x + 8, y + 8),
        (x + side - 8, y + 8),
        (x + 8, y + side - 8),
        (x + side - 8, y + side - 8),
        (x + side / 2, y + side / 2),
    ] {
        a11y::validate_point(hwnd, px, py)?;
    }
    Ok((x, y, side))
}

/// Recheck ownership and visible ink instead of guessing a new square after
/// a window, zoom, document, or layout change.
fn canvas_square_unobstructed(
    window_id: &str,
    hwnd: isize,
    c: RECT,
    require_rectangle: bool,
) -> Result<((i32, i32, i32), Option<RECT>), String> {
    let saved = last_paint_square()
        .lock()
        .map_err(|_| "Lost Paint session")?
        .clone()
        .filter(|s| s.window_id == window_id && s.bounds == c)
        .ok_or("Paint canvas changed. Restore the original canvas and zoom before continuing.")?;
    verify_square_unobstructed(hwnd, saved.square)?;
    let (ink, rect) = stable_ink(c,require_rectangle)?;
    if ink != saved.ink {
        return Err(
            "Paint content changed since QuickShot last drew. Check the canvas before continuing."
                .into(),
        );
    }
    Ok((saved.square, rect))
}

fn screen_paths(
    paths: Vec<Vec<Point>>,
    (x, y, side): (i32, i32, i32),
    rectangle: Option<RECT>,
) -> Vec<Vec<Point>> {
    paths
        .into_iter()
        .map(|path| {
            path.into_iter()
                .map(|(u, v)| match rectangle {
                    // The arrow presets occupy 250..750 with the head at 360..640
                    // on the other axis. Preserve a clear margin within every edge.
                    Some(r) => (
                        r.left + u * (r.right - r.left) / 1000,
                        r.top + v * (r.bottom - r.top) / 1000,
                    ),
                    None => (x + u * side / 1000, y + v * side / 1000),
                })
                .collect()
        })
        .collect()
}

/// Captures RGB samples around each planned stroke point so iterative drawing
/// (`allow_continue == true`) can verify that NEW ink appeared along the new paths.
fn sample_stroke_points(strokes: &[Vec<Point>]) -> Result<Vec<(i32, i32)>, String> {
    let mut pts = Vec::new();
    for stroke in strokes {
        for seg in stroke.windows(2) {
            let ((x, y), (u, v)) = (seg[0], seg[1]);
            for t in 0..4 {
                let a = x + (u - x) * t / 4;
                let b = y + (v - y) * t / 4;
                pts.push((a, b));
            }
        }
    }
    if pts.is_empty() {
        return Err("Empty drawing".into());
    }
    Ok(pts)
}

fn capture_stroke_patches(pts: &[(i32, i32)]) -> Result<Vec<Vec<[u8; 3]>>, String> {
    crate::capture::with_desktop_pixels(|pixels, w, h| {
        let (ox, oy) = crate::protocol::desktop_origin();
        let mut patches = Vec::with_capacity(pts.len());
        for &(sx, sy) in pts {
            let a = sx - ox;
            let b = sy - oy;
            let mut patch = Vec::with_capacity(49);
            for yy in b - 3..=b + 3 {
                for xx in a - 3..=a + 3 {
                    if xx < 0 || yy < 0 || xx >= w as i32 || yy >= h as i32 {
                        patch.push([255, 255, 255]);
                    } else {
                        let i = (yy as usize * w + xx as usize) * 4;
                        patch.push([pixels[i], pixels[i + 1], pixels[i + 2]]);
                    }
                }
            }
            patches.push(patch);
        }
        Ok(patches)
    })
}

fn verify_new_ink_diff(
    before: &[Vec<[u8; 3]>],
    after: &[Vec<[u8; 3]>],
) -> Result<(), String> {
    if before.is_empty() || before.len() != after.len() {
        return Err("Could not verify new Paint strokes. Inspect the canvas before retrying.".into());
    }
    let mut changed = 0usize;
    for (bp, ap) in before.iter().zip(after.iter()) {
        let darkened = bp.iter().zip(ap.iter()).any(|(b, a)| {
            let diff = (b[0] as i32 - a[0] as i32).abs()
                .max((b[1] as i32 - a[1] as i32).abs())
                .max((b[2] as i32 - a[2] as i32).abs());
            diff >= 28
        });
        if darkened {
            changed += 1;
        }
    }
    // At least 35% of newly sampled stroke points must show a new pixel change
    // (old strokes already present in `before` have diff == 0 and cannot satisfy this).
    if changed * 100 < before.len() * 35 {
        return Err(
            "Could not verify new ink along the requested Paint strokes. Inspect the canvas before retrying."
                .into(),
        );
    }
    Ok(())
}

fn verify_new_ink(pts: &[(i32, i32)], before: &[Vec<[u8; 3]>]) -> Result<(), String> {
    let after = capture_stroke_patches(pts)?;
    verify_new_ink_diff(before, &after)
}

fn possible_blank_document(title: &str) -> bool {
    // A title can disqualify a saved or dirty document. It cannot establish
    // identity or prove blankness. Treat localized new document titles equally.
    let title = title.trim();
    !title.is_empty() && !title.contains(['*', '.', '/', '\\'])
}

/// True when `title` represents an untitled Paint window that QuickShot may continue
/// drawing on during an active same-session continuation (allows Windows 11's dirty
/// `*` marker only when the document name itself is still untitled with no extension/path).
pub(crate) fn is_continuable_untitled_paint_title(title: &str) -> bool {
    let title = title.trim();
    if title.is_empty() || title.contains(['.', '/', '\\']) {
        return false;
    }
    let without_app = title
        .rsplit_once(" - ")
        .or_else(|| title.rsplit_once(" – "))
        .map(|(left, _)| left.trim())
        .unwrap_or(title);
    let doc = without_app.trim_matches(['*', ' ']);
    if doc.is_empty() || doc.contains('*') {
        return false;
    }
    doc.eq_ignore_ascii_case("untitled") || doc.eq_ignore_ascii_case("sans titre")
}

fn paint_title_allowed(title: &str, allow_continue: bool) -> bool {
    if allow_continue {
        is_continuable_untitled_paint_title(title)
    } else {
        possible_blank_document(title)
    }
}

pub(crate) fn check_existing_paint(win: &WindowIdentity, allow_continue: bool) -> Result<(), String> {
    verify_window_foreground(win)?;
    if !win.process.eq_ignore_ascii_case("mspaint.exe") || !paint_title_allowed(&win.title, allow_continue) {
        return Err("Open a new blank Paint canvas before drawing.".into());
    }
    let (_, canvas) = a11y::paint_bounds(win.hwnd)?;
    if allow_continue {
        canvas_square_unobstructed(&win.window_id, win.hwnd, canvas, false)?;
    } else {
        blank_square(canvas)?;
    }
    if verify_window_id_foreground(&win.window_id)?.title != win.title {
        return Err("Paint document changed during inspection".into());
    }
    Ok(())
}

pub fn draw(
    expected: Option<&WindowIdentity>,
    subject: &str,
    strokes: &str,
    allow_continue: bool,
    guard: &InputGuard,
    speed: SpeedMode,
    overlay: &OverlayHandle,
) -> Outcome {
    let subject = subject.trim().to_ascii_lowercase();
    let inside = subject.strip_suffix(" inside").filter(|s| {
        matches!(
            *s,
            "arrow" | "an arrow" | "right arrow" | "left arrow" | "up arrow" | "down arrow"
        )
    });
    if inside.is_some() && !allow_continue {
        return Err("A verified rectangle from this Paint session is required.".into());
    }
    // Relative placement is a preset. Never accept model coordinates for it.
    let paths = match inside {
        Some(arrow) => paths(arrow, "")?,
        None => paths(&subject, strokes)?,
    };
    if guard.stopped() {
        return Err("Cancelled".into());
    }
    let win = if let Some(bound) = expected.filter(|w| w.process.eq_ignore_ascii_case("mspaint.exe")) {
        // This exact window and document were presented for approval (or belong to the active session).
        let current = verify_window_id_foreground(&bound.window_id)?;
        if !paint_title_allowed(&current.title, allow_continue)
            || (!allow_continue && current.title != bound.title)
        {
            return Err("The approved Paint document changed".into());
        }
        current
    } else {
        if allow_continue {
            return Err("No active Paint canvas session to continue.".into());
        }
        // A launch may foreground an existing Paint window. Never adopt it
        // without a fresh user request bound to that specific canvas.
        let old = list_windows()?;
        let fresh = open_app_guarded("paint", guard)?.1;
        if old.iter().any(|w| w.window_id == fresh.window_id) {
            return Err("Paint reused an existing window. Focus a new blank canvas and ask again.".into());
        }
        fresh
    };
    let (sw, sh) = unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let start = Instant::now();
    let (pencil, canvas) = loop {
        verify_window_foreground(&win)?;
        if guard.stopped() {
            return Err("Drawing cancelled".into());
        }
        match a11y::paint_bounds(win.hwnd) {
            Ok(v) => break v,
            Err(e) if start.elapsed() > Duration::from_secs(4) => return Err(e),
            _ => thread::sleep(Duration::from_millis(140)),
        }
    };
    let document = verify_window_id_foreground(&win.window_id)?;
    if !paint_title_allowed(&document.title, allow_continue)
        || (expected.is_some_and(|w| w.window_id == win.window_id)
            && !allow_continue
            && document.title != win.title)
    {
        return Err("Paint document changed or is not new".into());
    }
    if allow_continue {
        canvas_square_unobstructed(&win.window_id, win.hwnd, canvas, inside.is_some())?;
    } else {
        blank_square(canvas)?;
    }
    let p = center(pencil);
    a11y::validate_point(win.hwnd, p.0, p.1)?;
    executor::glide_mouse_to(p, speed, overlay, guard, sw, sh).map_err(|e| e.message)?;
    verify_window_foreground(&win)?;
    if verify_window_id_foreground(&win.window_id)?.title != document.title
        || center(a11y::paint_bounds(win.hwnd)?.0) != p
    {
        return Err("Paint ribbon moved".into());
    }
    let held = executor::checked_down(win.hwnd, p, guard, MOUSEEVENTF_LEFTDOWN)?;
    held.finish()?;
    thread::sleep(Duration::from_millis(130));
    let (_, c) = a11y::selected_paint_tool(win.hwnd,false)?;
    let (square, rectangle) = if allow_continue {
        canvas_square_unobstructed(&win.window_id, win.hwnd, c, inside.is_some())?
    } else {
        (blank_square(c)?, None)
    };
    if verify_window_id_foreground(&win.window_id)?.title != document.title || c != canvas {
        return Err("Paint document or canvas changed before drawing".into());
    }
    let (mut history,mut labels) = if allow_continue {let s=edits::snapshot(&win)?;(s.strokes,s.labels)} else {(Vec::new(),Vec::new())};
    if let Some(parts)=subject.strip_prefix("parts:"){
        let names=parts.split('|').collect::<Vec<_>>();
        if names.len()!=paths.len()||names.iter().any(|n|n.len()>24||!n.bytes().all(|b|b.is_ascii_alphanumeric()||b==b' '||b==b'-')){return Err("Invalid drawing labels".into())}
        if names.iter().any(|n|labels.iter().any(|old|old.eq_ignore_ascii_case(n))){return Err("Choose a new component name for added strokes".into())}
        labels.extend(names.into_iter().map(str::to_owned));
    }else{labels.resize(history.len()+paths.len(),String::new());}
    let planned = screen_paths(paths, square, rectangle);
    if history.len()+planned.len()>96 {return Err("This Paint session has reached 96 strokes.".into());}
    let sample_pts = if allow_continue {
        Some(sample_stroke_points(&planned)?)
    } else {
        None
    };
    let before_patches = if let Some(ref pts) = sample_pts {
        Some(capture_stroke_patches(pts)?)
    } else {
        None
    };

    let mut drawn = Vec::new();
    let mut accepted = None;
    for points in planned {
        verify_window_foreground(&win)?;
        let (_, r) = a11y::selected_paint_tool(win.hwnd,false)?;
        if (r.left, r.top, r.right, r.bottom) != (c.left, c.top, c.right, c.bottom) {
            return Err("Paint canvas moved".into());
        }
        let t = executor::drag_path(&win, &points, guard, speed, overlay, sw, sh, None)?;
        accepted.get_or_insert(t);
        drawn.push(points);
    }
    // A pencil/eraser preview is painted by Paint itself, even when the OS
    // cursor is hidden. Move it off the image before sampling the canvas.
    executor::glide_mouse_to(p,speed,overlay,guard,sw,sh).map_err(|e|e.message)?;
    thread::sleep(Duration::from_millis(140));
    verify_window_foreground(&win)?;
    if guard.stopped() {
        return Err("Drawing cancelled".into());
    }
    if let (Some(pts), Some(before)) = (&sample_pts, &before_patches) {
        verify_new_ink(pts, before)?;
    } else {
        verify_ink(&drawn)?;
    }
    if a11y::paint_bounds(win.hwnd)?.1 != c {
        return Err("Paint canvas moved during verification".into());
    }
    let fresh = verify_window_id_foreground(&win.window_id)?;
    // Only a successful, verified draw may seed the next continuation.
    history.extend(drawn);
    store_last_paint_square(&win.window_id, c, square, history,labels)?;
    let msg = if allow_continue {
        "Added new pencil marks along the requested paths in Paint."
    } else {
        "Pencil marks detected along the requested paths in Paint."
    };
    Ok((msg.into(), fresh, accepted.ok_or("Empty drawing")?))
}

pub fn file(win: Option<&WindowIdentity>, name: &str, select: bool, guard: &InputGuard) -> Outcome {
    let win = win
        .filter(|w| is_file_manager(w))
        .ok_or("Focus the intended Explorer directory first")?;
    verify_window_alive(win)?;
    if name.len() > 255
        || name.contains(['/', '\\', ':', '*', '?', '"'])
        || name.chars().any(char::is_control)
        || name.ends_with([' ', '.'])
        || name.trim().is_empty()
    {
        return Err("Use one exact local filename".into());
    }
    let dir = current_explorer_directory(HWND(win.hwnd as _)).ok_or("No local folder")?;
    let dir = checked_folder_path(&dir.to_string_lossy())?;
    let path = dir.join(name);
    let meta = path
        .symlink_metadata()
        .map_err(|_| "No exact file in this folder")?;
    if !meta.is_file()
        || meta.file_type().is_symlink()
        || (meta.file_attributes() & 0x400 != 0
            && !path
                .canonicalize()
                .ok()
                .and_then(|p| strip_verbatim_prefix(p).ok())
                .is_some_and(|p| canonical_path_eq(&p,&path)))
    {
        return Err("Only regular local files".into());
    }
    if !verify_explorer_directory(HWND(win.hwnd as _), &dir) {
        return Err("Explorer directory changed".into());
    }
    launch(&path, select, guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paint_title_can_veto_but_never_select_a_document() {
        assert!(possible_blank_document("Sans titre - Paint"));
        assert!(possible_blank_document("Untitled - Paint"));
        assert!(!possible_blank_document("*Untitled - Paint"));
        assert!(!possible_blank_document("photo.png - Paint"));
        assert!(!possible_blank_document(""));

        // allow_continue accepts untitled dirty markers only, never saved files or paths.
        assert!(paint_title_allowed("Untitled - Paint", true));
        assert!(paint_title_allowed("*Untitled - Paint", true));
        assert!(paint_title_allowed("Untitled* - Paint", true));
        assert!(paint_title_allowed("*Sans titre - Paint", true));
        assert!(!paint_title_allowed("photo.png - Paint", true));
        assert!(!paint_title_allowed("*photo.png - Paint", true));
        assert!(!paint_title_allowed(r"C:\a\b - Paint", true));
        assert!(!paint_title_allowed("Drawing - Paint", true));
        assert!(paint_title_allowed("Untitled - Paint", false));
        assert!(!paint_title_allowed("*Untitled - Paint", false));
    }
    #[test]
    fn followup_arrows_fit_actual_rectangle_and_detect_stale_content() {
        // Off-center outline on a secondary monitor with negative origin.
        let c = RECT {
            left: -240,
            top: -40,
            right: 0,
            bottom: 120,
        };
        let mut pixels = vec![255u8; 240 * 160 * 4];
        let inspect = |p: &[u8], need_rect| canvas_ink(p, 240, 160, (-240, -40), c, need_rect);
        assert!(inspect(&pixels, false).is_err());
        assert_eq!(paths("rectangle", "").unwrap()[0].len(), 5);
        for y in 15..=95 {
            for x in 20..=140 {
                if x == 20 || x == 140 || y == 15 || y == 95 {
                    pixels[(y * 240 + x) * 4] = 0;
                }
            }
        }
        let (hash, rect) = inspect(&pixels, true).unwrap();
        let outline = rect.unwrap();
        assert_eq!(
            (outline.left, outline.top, outline.right, outline.bottom),
            (-220, -25, -100, 55)
        );
        for name in ["right arrow", "left arrow", "up arrow", "down arrow"] {
            let planned = screen_paths(paths(name, "").unwrap(), (-200, -20, 120), rect);
            assert!(planned
                .iter()
                .flatten()
                .all(|&(x, y)| { (-190..=-130).contains(&x) && (-5..=35).contains(&y) }));
            assert_eq!(planned[0][1], planned[1][1]);
        }
        // No silent adoption of an altered canvas or a second interior arrow.
        pixels[(55 * 240 + 70) * 4] = 0;
        assert_ne!(inspect(&pixels, false).unwrap().0, hash);
        assert!(inspect(&pixels, true).is_err());
    }

    #[test]
    fn artwork_is_bounded() {
        let face = paths("face", "").unwrap();
        assert_eq!(face.len(), 4);
        assert!(face
            .iter()
            .flatten()
            .all(|&(x, y)| (0..=1000).contains(&x) && (0..=1000).contains(&y)));
        for name in ["arrow", "an arrow", "right arrow", "left arrow", "up arrow", "down arrow"] {
            let arr = paths(name, "").unwrap();
            assert_eq!(arr.len(), 2, "{name}");
            assert!(arr
                .iter()
                .flatten()
                .all(|&(x, y)| (0..=1000).contains(&x) && (0..=1000).contains(&y)));
        }
        assert!(paths("", "0,0 1001,0").is_err());
        assert!(paths("", "0,0 1000,1000").is_ok());

        // New-ink diff verification must reject unchanged patches (old ink alone cannot pass).
        let white = vec![vec![[255u8, 255, 255]; 49]; 10];
        let black = vec![vec![[0u8, 0, 0]; 49]; 10];
        assert!(verify_new_ink_diff(&white, &white).is_err());
        assert!(verify_new_ink_diff(&black, &black).is_err());
        assert!(verify_new_ink_diff(&white, &black).is_ok());
    }
}
