use super::{blend_px, caption, draw_line, draw_soft_disc, Instant, OverlayHandle};
use std::sync::Arc;
type Point = (f32, f32);
type Color = (u8, u8, u8);
const LIFE: f32 = 24.;
struct Row {
    width: usize,
    height: usize,
    pixels: Vec<[u8; 4]>,
    duration: f32,
    color: Color,
}
#[derive(Clone)]
pub(super) struct Note {
    born: Instant,
    origin: Point,
    anchor: Point,
    color: Color,
    rows: Arc<Vec<Row>>,
    lines: Arc<Vec<(Point, Point, f32)>>,
    length: f32,
    kit:bool,
    duration: f32,
}

fn valid(x: f32) -> bool {
    (0.0..=1000.).contains(&x)
}
// Subdivide once, anchoring each original point exactly. The pen does not
// jitter on idle frames or change its route while a stroke is being revealed.
fn sketch(lines: &mut Vec<(Point, Point, f32)>, a: Point, b: Point, len: f32) {
    let n = (len / 9.).ceil() as usize;
    let phase = a.0 * 0.069 + a.1 * 0.041;
    let mut last = a;
    for i in 1..=n {
        let u = i as f32 / n as f32;
        let d = u * len;
        let wobble = (std::f32::consts::PI * u).sin()
            * ((d * 0.052 + phase).sin() * 1.05
                + (d * 0.17 + phase).sin() * 0.36
                + phase.cos() * (len * 0.012).min(2.));
        let next = if i == n {
            b
        } else {
            (
                a.0 + (b.0 - a.0) * u - (b.1 - a.1) * wobble / len,
                a.1 + (b.1 - a.1) * u + (b.0 - a.0) * wobble / len,
            )
        };
        lines.push((last, next, len / n as f32));
        last = next;
    }
}

// Keep the original shaped glyphs, with a small baseline drift and a
// hand-drawn underline. Rasterize everything once when the note arrives.
fn pen_row(
    src: &[[u8; 4]],
    width: usize,
    height: usize,
    heading: bool,
    seed: f32,
    color: Color,
) -> (Vec<[u8; 4]>, usize) {
    let h = height + if heading { 12 } else { 6 };
    let mut dst = vec![[0; 4]; width * h];
    for x in 0..width {
        let f = x as f32;
        let u = f / width as f32;
        let lift =
            3. + (f * 0.047 + seed).sin() * 0.85 + (f * 0.14 + seed).sin() * 0.34 + (0.5 - u) * 2.4;
        let dy = lift.round() as usize;
        for y in 0..height {
            dst[(y + dy) * width + x] = src[y * width + x];
        }
        if heading && x > 2 && x + 2 < width {
            let center = height as f32 + 5. + (u * 5.6).sin() * 1.25 + (f * 0.093).sin() * 0.4;
            for y in height + 1..h {
                let dist = (y as f32 - center).abs();
                let ink = (1.55 - dist).clamp(0., 1.) * (1. - 0.45 * u);
                if ink > 0. {
                    dst[y * width + x] = [color.0, color.1, color.2, (230. * ink) as u8];
                }
            }
        }
    }
    (dst, h)
}

fn build(
    at: Point,
    title: &str,
    body: &str,
    path: &str,
    color: &str,
    w: i32,
    h: i32,
) -> Result<Note, &'static str> {
    let body=body.split_whitespace().collect::<Vec<_>>().join(" ");
    let err = "Invalid screen guide. Use normalized 0-1000 coordinates and short text.";
    if !valid(at.0)
        || !valid(at.1)
        || w < 160
        || h < 120
        || title.chars().count() > 52
        || body.chars().count() > 500
        || path.len() > 2048
        || title.chars().chain(body.chars()).any(char::is_control)
    {
        return Err(err);
    }
    let color = match color {
        "" | "cyan" => (76, 217, 248),
        "yellow" => (255, 218, 43),
        "white" => (255, 255, 255),
        _ => return Err(err),
    };
    let scale = |p: Point| (p.0 * (w - 1) as f32 / 1000., p.1 * (h - 1) as f32 / 1000.);
    let mut lines = vec![];
    let mut length = 0.;
    let mut count = 0;
    let kit=path.starts_with("shape:");
    if let Some(name)=path.strip_prefix("shape:"){
        let (left,top,width,height)=work_area(scale(at),w,h);
        let size=(width.min(height) as f32*0.32).min(440.);
        let (x,y)=scale(at);
        let cx=x.clamp(left as f32+size/2.,(left+width) as f32-size/2.);
        let cy=y.clamp(top as f32+size/2.,(top+height) as f32-size/2.);
        let pt=|(x,y):Point|(cx+(x-60.)*size/120.,cy+(y-60.)*size/120.*if name=="square"{1.22}else{1.});
        for stroke in super::kit::strokes(if name=="square"{"rect"}else{name}).ok_or(err)?{
            for pair in stroke.windows(2){
                let (a,b)=(pt(pair[0]),pt(pair[1]));
                let len=(b.0-a.0).hypot(b.1-a.1);
                if len>0.{lines.push((a,b,len));length+=len;}
            }
        }
    } else if !path.trim().is_empty() {
        for stroke in path.split(';') {
            let mut prev: Option<Point> = None;
            let start = lines.len();
            for pair in stroke.split_whitespace() {
                count += 1;
                let (x, y) = pair.split_once(',').ok_or(err)?;
                let p = (x.parse().map_err(|_| err)?, y.parse().map_err(|_| err)?);
                if count > 128 || !valid(p.0) || !valid(p.1) {
                    return Err(err);
                }
                let p = scale(p);
                if let Some(a) = prev {
                    let len = (p.0 - a.0).hypot(p.1 - a.1);
                    if len > 0. {
                        length += len;
                        if length > 12000. {
                            return Err(err);
                        }
                        sketch(&mut lines, a, p, len);
                    }
                }
                prev = Some(p);
            }
            if start == lines.len() {
                return Err(err);
            }
        }
    }
    let mut rows = vec![];
    let (ax,ay,aw,ah)=work_area(scale(at),w,h);
    if aw<160 || ah<120{return Err("Monitor too small for notes")}
    let font = (ah / 39).clamp(25, 36);
    let max_width = (aw - 48).min(font * if body.len()>160{32}else{20});
    let mut width = 0;
    let mut height = 0;
    let mut duration = 0.;
    for (text, c, size, heading) in [
        (title.trim(), color, font, true),
        (body.trim(), (255, 252, 239), font - 4, false),
    ] {
        if text.is_empty() {
            continue;
        }
        let (mw, mh, mask) = caption::script_mask(text,size,max_width,h.min(360),false).or_else(|| [
            windows::core::w!("Ink Free"),
            windows::core::w!("Segoe Print"),
            windows::core::w!("Segoe UI"),
        ]
        .into_iter()
        .find_map(|face| {
            caption::render_face(
                text,
                size,
                if heading { 700 } else { 500 },
                max_width,
                h.min(360),
                false,
                face,
            )
        }))
        .ok_or("Guide font unavailable")?;
        if mh >= h.min(360) as usize {
            return Err("Use a shorter annotation");
        }
        // Split the already wrapped GDI bitmap at line breaks for a line-by-line reveal.
        let mut top = 0;
        while top < mh {
            let bottom = if mh - top <= size as usize + 14 {
                mh
            } else {
                let lo = top + size as usize - 2;
                (lo..(lo + 12).min(mh))
                    .min_by_key(|y| {
                        mask[y * mw..(y + 1) * mw]
                            .iter()
                            .map(|v| *v as u32)
                            .sum::<u32>()
                    })
                    .unwrap_or(mh)
            };
            // Shadow from the previous line must not pad the next line.
            let mut slice = vec![[0; 4]; (bottom - top) * mw];
            caption::composite_layer(
                &mut slice,
                mw,
                bottom - top,
                &mask[top * mw..bottom * mw],
                mw,
                bottom - top,
                0,
                0,
                c,
            );
            let left = (0..mw).find(|x| slice.chunks_exact(mw).any(|r| r[*x][3] > 0));
            if let Some(l) = left {
                let right = (l..mw)
                    .rev()
                    .find(|x| slice.chunks_exact(mw).any(|r| r[*x][3] > 0))
                    .unwrap_or(l)
                    + 1;
                let data = slice
                    .chunks_exact(mw)
                    .flat_map(|r| r[l..right].iter().copied())
                    .collect::<Vec<_>>();
                let rw = data.len() / (bottom - top);
                let (data, rh) = pen_row(
                    &data,
                    rw,
                    bottom - top,
                    heading && bottom == mh,
                    rows.len() as f32 * 2.5,
                    c,
                );
                let seconds = rw as f32 / 335.;
                rows.push(Row {
                    width: rw,
                    height: rh,
                    pixels: data,
                    duration: seconds,
                    color: c,
                });
                height += rh;
                width = width.max(rw);
                duration += seconds;
            }
            top = bottom;
        }
    }
    if rows.is_empty() && lines.is_empty() || height + 20 > ah as usize {
        return Err(err);
    }
    let (x, y) = scale(at);
    let origin = (
        x.clamp(ax as f32+10.,(ax+aw-10) as f32-width as f32),
        y.clamp(ay as f32+10.,(ay+ah-10) as f32-height as f32),
    );
    Ok(Note {
        born: Instant::now(),
        origin,
        anchor:at,
        color,
        rows: Arc::new(rows),
        lines: Arc::new(lines),
        length,kit,
        duration: duration + if kit{1.2}else{length / 1600.},
    })
}
fn work_area(p:Point,w:i32,h:i32)->(i32,i32,i32,i32){
    use windows::Win32::{Foundation::POINT,Graphics::Gdi::{GetMonitorInfoW,MonitorFromPoint,MONITORINFO,MONITOR_DEFAULTTONEAREST}};
    let (ox,oy,sw,sh)=crate::protocol::desktop_geometry();
    if (w,h)!=(sw,sh){return (0,0,w,h)}
    let mut info=MONITORINFO{cbSize:std::mem::size_of::<MONITORINFO>() as u32,..Default::default()};
    unsafe{
        let mon=MonitorFromPoint(POINT{x:ox+p.0 as i32,y:oy+p.1 as i32},MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(mon,&mut info).as_bool(){
            let r=info.rcWork;
            return (r.left-ox,r.top-oy,r.right-r.left,r.bottom-r.top)
        }
    }
    (0,0,w,h)
}
impl Note{
    fn extent(&self)->Point{
        (self.rows.iter().map(|r|r.width).max().unwrap_or(0) as f32,self.rows.iter().map(|r|r.height).sum::<usize>() as f32)
    }
    fn place(&mut self,notes:&[Note],area:(i32,i32,i32,i32))->bool{
        let (x,y,w,h)=area;
        let (nw,nh)=self.extent();
        let (sx,sy)=self.origin;
        for col in [sx,x as f32+10.,(x+w-10) as f32-nw]{
            for offset in 0..=(h/8){
                for top in [sy+(offset*8) as f32,sy-(offset*8) as f32]{
                    if top<y as f32+10.||top+nh>(y+h-10) as f32{continue}
                    if notes.iter().all(|n|{
                        let (a,b)=n.origin;let (dw,dh)=n.extent();
                        n.rows.is_empty()||n.anchor==self.anchor||col+nw+8.<a||a+dw+8.<col||top+nh+8.<b||b+dh+8.<top
                    }){
                        let (dx, dy) = (col - sx, top - sy);
                        if dx != 0.0 || dy != 0.0 {
                            let shifted = self
                                .lines
                                .iter()
                                .map(|&(a, b, len)| ((a.0 + dx, a.1 + dy), (b.0 + dx, b.1 + dy), len))
                                .collect();
                            self.lines = Arc::new(shifted);
                        }
                        self.origin = (col, top);
                        return true;
                    }
                }
            }
        }
        false
    }
}
impl OverlayHandle {
    pub fn guide_note(
        &self,
        at: Point,
        title: &str,
        body: &str,
        path: &str,
        color: &str,
    ) -> Result<(), &'static str> {
        let lock = || self.state.lock().map_err(|_| "Overlay unavailable");
        let (w, h) = {
            let s = lock()?;
            (s.screen_w, s.screen_h)
        };
        let mut note = build(at, title, body, path, color, w, h)?;
        let mut s = lock()?;
        if (w, h) != (s.screen_w, s.screen_h) {
            return Err("Display changed");
        }
        note.born = Instant::now();
        if !note.rows.is_empty() {
            if !note.place(&s.notes,work_area(note.origin,w,h)){return Err("Clear an existing note to make room")}
            s.notes.retain(|n| n.rows.is_empty() || n.anchor != note.anchor);
        }
        if s.notes.len() >= 8 {
            s.notes.remove(0);
        }
        s.notes.push(note);
        Ok(())
    }

    /// Clears all active floating notes immediately.
    pub fn clear_notes(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.notes.clear();
        }
    }
}
impl Note {
    fn age(&self, now: Instant) -> f32 {
        now.saturating_duration_since(self.born).as_secs_f32()
    }
    pub(super) fn alive(&self, now: Instant) -> bool {
        self.age(now) < LIFE
    }
    pub(super) fn settled(&self, now: Instant) -> bool {
        (self.duration..LIFE - 0.55).contains(&self.age(now))
    }
    pub(super) fn paint(&self, buf: &mut [u32], w: usize, h: usize, now: Instant) {
        let mut t = self.age(now);
        let fade = ((LIFE - t) / 0.55).clamp(0., 1.);
        let (r, g, b) = self.color;
        // Draw every shadow first so joins cannot darken the previous segment.
        for (thickness, cr, cg, cb, opacity) in [(4., 0, 0, 0, 120.), (2.3, r, g, b, 255.)] {
            let mut remaining = if self.kit{
                let progress=(t/1.2).clamp(0.,1.);
                let mut lo=0.;let mut hi=1.;
                for _ in 0..12{let u=(lo+hi)*0.5;let v=1.-u;
                    if 1.11*v*v*u+0.75*v*u*u+u*u*u<progress{lo=u}else{hi=u}
                }
                self.length*hi*hi*(3.-2.*hi)
            }else{t*1600.};
            for &(a, p, len) in self.lines.iter() {
                let portion = (remaining / len).min(1.);
                let end = (a.0 + (p.0 - a.0) * portion, a.1 + (p.1 - a.1) * portion);
                // Bound the area scanned by the software line rasterizer for long diagonals.
                let n = (len * portion / 28.).ceil().max(1.) as usize;
                let mut last = a;
                for j in 1..=n {
                    let u = j as f32 / n as f32;
                    let next = (a.0 + (end.0 - a.0) * u, a.1 + (end.1 - a.1) * u);
                    draw_line(
                        buf,
                        w,
                        h,
                        last.0,
                        last.1,
                        next.0,
                        next.1,
                        thickness + 0.34 * (a.0 * 0.081 + a.1 * 0.052).sin(),
                        cr,
                        cg,
                        cb,
                        (opacity * fade) as u8,
                    );
                    last = next;
                }
                if remaining < len {
                    if thickness > 3. {
                        break;
                    }
                    draw_soft_disc(buf, w, h, end.0, end.1, 6., r, g, b, 255);
                    return;
                }
                remaining -= len;
            }
        }
        t -= if self.kit{1.2}else{self.length / 1600.};
        let (x, mut y) = (self.origin.0 as usize, self.origin.1 as usize);
        for row in self.rows.iter() {
            let limit = ((t / row.duration).clamp(0., 1.) * row.width as f32) as usize;
            for (dy, line) in row.pixels.chunks_exact(row.width).enumerate() {
                for (dx, &[r, g, b, a]) in line[..limit].iter().enumerate() {
                    if a != 0 {
                        blend_px(
                            buf,
                            w,
                            h,
                            (x + dx) as i32,
                            (y + dy) as i32,
                            r,
                            g,
                            b,
                            (a as f32 * fade) as u8,
                        );
                    }
                }
            }
            if t < row.duration {
                let (r, g, b) = row.color;
                draw_soft_disc(
                    buf,
                    w,
                    h,
                    (x + limit) as f32,
                    (y + row.height / 2) as f32 + 3.5 * (limit as f32 * 0.42).sin(),
                    4.,
                    r,
                    g,
                    b,
                    255,
                );
                return;
            }
            y += row.height;
            t -= row.duration;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guide_note_route() {
        use crate::protocol::*;
        let actions = parse_quickshot_commands(
            "annotate 100 220 Layers | Select the top layer | 100,200 200,200",
        );
        assert!(
            matches!(actions.as_slice(),[ActionCommand::GuideNote{title,body,path,..}] if title=="Layers" && body=="Select the top layer" && path=="100,200 200,200")
        );
        assert!(actions[0].is_guide_only());
        for app in ["blender.exe", "mspaint.exe"] {
            let text = "Draw a circle on my screen";
            assert!(overlay_request(text));
            assert!(desktop_request(text, Some(app)).is_none());
            assert!(crate::creative::kind(text, Some(app)).is_none());
        }
        for q in ["Draw a circle on this screen","Draw an arrow over this button","Sketch a box directly on my desktop","Draw on my second screen"] {assert!(overlay_request(q));}
        assert!(!overlay_request("Draw a note on the screenshot in Paint"));
        assert!(!overlay_request("Draw a circle in Paint"));
    }
    #[test]
    fn guide_note_preview() {
        let (w, h) = (800, 300);
        let items=[
            build((75.,160.),"1. Choose a layer","Select the layer before drawing. New lines will appear on the active layer.","","cyan",w,h).unwrap(),
            build((680.,445.),"Layers","","665,490 610,490 625,460;610,490 625,520","yellow",w,h).unwrap(),
            build((740.,720.),"","","shape:heart","yellow",w,h).unwrap(),
            build((0.,0.),"","","80,570 290,570 290,870 80,870 80,570;150,720 160,665 185,640 210,665 220,720 210,775 185,800 160,775 150,720","cyan",w,h).unwrap()
        ];
        let output = std::env::var_os("QUICKSHOT_NOTE_PREVIEW");
        for i in 0..=80 {
            if output.is_none() && i != 80 {
                continue;
            }
            let mut buf = vec![0xff17212b; (w * h) as usize];
            for n in &items {
                n.paint(
                    &mut buf,
                    w as usize,
                    h as usize,
                    n.born + std::time::Duration::from_millis(i * 50),
                );
            }
            if let Some(dir) = &output {
                let img = image::RgbImage::from_fn(w as u32, h as u32, |x, y| {
                    let [_, r, g, b] = buf[(y * w as u32 + x) as usize].to_be_bytes();
                    image::Rgb([r, g, b])
                });
                img.save(std::path::Path::new(dir).join(format!("note-{i:02}.png")))
                    .unwrap();
            }
            if i == 80 {
                assert!(buf.iter().any(|v| *v == 0xff_ff_da_2b));
                assert!(buf.iter().any(|v| *v == 0xff_4c_d9_f8));
            }
        }
    }
    #[test]
    fn guide_note_rough_line_is_stable_and_hits_target() {
        let make = || build((0., 0.), "", "", "0,0 1000,0", "cyan", 800, 600).unwrap();
        let n = make();
        assert_eq!(n.lines, make().lines);
        assert_eq!(n.lines.last().unwrap().1, (799., 0.));
        assert!(n.lines.iter().any(|(_, b, _)| b.1.abs() > 0.5));
    }
    #[test]
    fn guide_note_collision(){
        let a=build((999.,999.),"First","","","",800,600).unwrap();
        let mut b=build((998.,999.),"Other","","","",800,600).unwrap();
        assert!(b.place(std::slice::from_ref(&a),(0,0,800,600)));
        assert_ne!(a.origin,b.origin);
    }
    #[test]
    fn kit_and_paragraph(){
        for name in ["circle","square","rect","heart","arrow","double-arrow","star","check","cross","bubble","triangle","underline","swirl"] {
            let note=build((500.,500.),"","",&format!("shape:{name}"),"",1920,1080).unwrap();
            assert!(note.length>50. && note.duration==1.2);
        }
        assert!(build((100.,100.),"Ankit",&"A few words about Ankit. ".repeat(12),"","",1920,1080).is_ok());
        assert!(caption::script_mask("QuickShot",28,600,150,false).is_some());
    }
    #[test]
    fn guide_note_bounds() {
        for bad in ["0,1", "1,1 NaN,4", "2,3 1001,0", "0,0 0,0", "1,2 3,4;bad"] {
            assert!(build((0., 0.), "", "", bad, "", 800, 600).is_err());
        }
    }
    #[test]
    fn guide_note_animates_and_expires() {
        let n = build(
            (990., 980.),
            "1. Layers",
            "Choose a layer to draw on.",
            "10,50 300,50",
            "cyan",
            800,
            600,
        )
        .unwrap();
        let mut buf = vec![0; 800 * 600];
        let at = |ms| n.born + std::time::Duration::from_millis(ms);
        n.paint(&mut buf, 800, 600, at(40));
        let first = buf.iter().filter(|p| **p != 0).count();
        assert!(first > 0 && !n.settled(at(40)));
        buf.fill(0);
        n.paint(&mut buf, 800, 600, at(5000));
        assert!(buf.iter().filter(|p| **p != 0).count() > first && n.settled(at(5000)));
        assert!(!n.alive(at(24000)));
    }
}
