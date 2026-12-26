//! Frosted Glass v3. The supplied PNGs and Windows ANI files are embedded
//! unchanged. Decode lazily once per design, never on a frame tick.
use super::*;

struct Design {
    name: &'static str,
    png: &'static [u8],
    hotspot: (f32,f32),
    ani: Option<&'static [u8]>,
    period_ms: u64,
    cache: OnceLock<Vec<CursorSprite>>,
}

macro_rules! design {
    ($name:literal,$x:literal,$y:literal) => {
        Design {
            name: $name, png: include_bytes!(concat!($name,".png")),
            hotspot: ($x,$y), ani: None, period_ms: 0, cache: OnceLock::new(),
        }
    };
    ($name:literal,$x:literal,$y:literal,$ms:literal) => {
        Design {
            ani: Some(include_bytes!(concat!($name,".ani"))),
            name: $name, png: include_bytes!(concat!($name,".png")),
            hotspot: ($x,$y), period_ms: $ms, cache: OnceLock::new(),
        }
    }
}
static DESIGNS: [Design;46] = include!("studio/v3/catalog.rs");

fn dword(bytes: &[u8], start: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(start..start+4)?.try_into().ok()?) as usize)
}

// V3 stores each frame in one bottom-up 48x48 BGRA cursor resource.
// Read only the embedded format and fall back to its static PNG on mismatch.
fn ani_frames(data: &[u8]) -> Option<Vec<CursorSprite>> {
    if data.get(..4)? != b"RIFF" || data.get(8..12)? != b"ACON" { return None; }
    let mut frames = Vec::with_capacity(12);
    let mut offset = data.windows(4).position(|b| b == b"fram")? + 4;
    for _ in 0..12 {
        if data.get(offset..offset+4)? != b"icon" { return None; }
        let size = dword(data, offset+4)?;
        offset += 8;
        let cur = data.get(offset..offset.checked_add(size)?)?;
        offset += size + (size & 1);
        if cur.get(..8)? != [0,0,2,0,1,0,48,48] { return None; }
        let hx = u16::from_le_bytes(cur.get(10..12)?.try_into().ok()?);
        let hy = u16::from_le_bytes(cur.get(12..14)?.try_into().ok()?);
        let dib = cur.get(dword(cur,18)?..)?;
        if hx >= 48 || hy >= 48 || dword(dib,0)? != 40 || dword(dib,4)? != 48
            || dword(dib,8)? != 96 || dib.get(14..16)? != [32,0] { return None; }
        let rgba = dib.get(40..40+48*48*4)?.chunks_exact(48*4).rev()
            .flat_map(|row|row.chunks_exact(4).map(|px|[px[2],px[1],px[0],px[3]]))
            .collect();
        frames.push(CursorSprite { w:48, h:48, rgba, hotspot:(hx as f32,hy as f32) });
    }
    Some(frames)
}

impl Design {
    fn frames(&self) -> &[CursorSprite] {
        self.cache.get_or_init(|| self.ani.and_then(ani_frames)
            .unwrap_or_else(|| vec![CursorSprite::decode(self.png, self.hotspot)]))
    }
    fn frame(&self, age: Duration) -> &CursorSprite {
        let frames = self.frames();
        let period = self.period_ms.max(1);
        let index = (age.as_millis() as u64 % period) * frames.len() as u64 / period;
        &frames[index as usize]
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Studio {
    pinned: Option<&'static str>,
    preview: Option<(&'static str,Instant,Duration)>,
    result: Option<(&'static str, Instant)>,
}

impl Studio {
    pub(super) fn cancel(&mut self) {
        self.preview = None;
        self.result = None;
    }
    pub(super) fn finish_animation(&mut self) {
        self.preview = self.result.take().map(|(id, t)| {
            let duration = DESIGNS
                .iter()
                .find(|d| d.name == id)
                .map_or(1800, |d| d.period_ms);
            (id, t, Duration::from_millis(duration))
        });
    }
    pub(super) fn clear_preview(&mut self) {
        self.preview = None;
    }
    pub(super) fn preview(&self, now: Instant) -> Option<(&'static str,Duration)> {
        self.preview.and_then(|(id,t,ttl)| {
            let age = now.saturating_duration_since(t);
            (age < ttl).then_some((id,age))
        })
    }
    fn active(&self, state: &OverlayState, now: Instant) -> (&'static str,Duration) {
        if !state.ai_session_active && !state.is_cursor_in_flight(now) {
            if let Some((id,t)) = self.result {
                let age = now.saturating_duration_since(t);
                if age
                    < Duration::from_millis(
                        DESIGNS
                            .iter()
                            .find(|d| d.name == id)
                            .map_or(1800, |d| d.period_ms),
                    )
                {
                    return (id, age);
                }
            }
        }
        let id = match state.cursor_style {
            AiCursorStyle::Normal => self.pinned.unwrap_or("normal"),
            AiCursorStyle::IBeam => "select-text",
            AiCursorStyle::Copy => "copy",
            AiCursorStyle::Paste => "paste",
            AiCursorStyle::ZoomIn => "zoom-in",
            AiCursorStyle::ZoomOut => "zoom-out",
            AiCursorStyle::Hand => "hand",
            AiCursorStyle::Grabbing => "grabbing",
            AiCursorStyle::Loading => "loading",
            AiCursorStyle::Working => "working",
            AiCursorStyle::Search => "search",
            AiCursorStyle::Busy => "working-ai",
        };
        (id,now.saturating_duration_since(state.anim_epoch))
    }
}

pub(super) fn is_static(state: &OverlayState, now: Instant) -> bool {
    if !state.ai_session_active && !state.is_cursor_in_flight(now) {
        if let Some((id, t)) = state.studio.result {
            if now.saturating_duration_since(t)
                < Duration::from_millis(
                    DESIGNS
                        .iter()
                        .find(|d| d.name == id)
                        .map_or(1800, |d| d.period_ms),
                )
            {
                return false;
            }
        }
    }
    let (id, _) = state.studio.active(state, now);
    DESIGNS
        .iter()
        .find(|d| d.name == id)
        .is_some_and(|d| d.period_ms == 0)
}

pub(super) fn active_id(state: &OverlayState, now: Instant) -> &'static str {
    state.studio.active(state, now).0
}

impl OverlayHandle {
    // Local HUD only. Preview never claims the OS cursor, moves it or sends input.
    pub fn choose_pointer(&self, name: &str) -> Result<(), &'static str> {
        let mut state = self.state.lock().map_err(|_| "Overlay unavailable")?;
        if name == "auto" {
            state.studio = Studio::default();
            return Ok(());
        }
        let design = DESIGNS.iter().find(|d| d.name == name).ok_or("Unknown pointer design")?;
        if !state.cursor_enabled { return Err("AI cursor is disabled"); }
        state.studio.pinned = Some(design.name);
        state.studio.preview = Some((design.name,Instant::now(),Duration::from_secs(3)));
        Ok(())
    }
    pub fn hint_pointer(&self, id: &'static str, duration_ms: u64) {
        if let Ok(mut state) = self.state.lock() {
            if state.rim_mode != RimMode::Hidden
                && !crate::safety::is_takeover_triggered()
                && !state.ai_session_active
                && state.cursor_enabled
            {
                state.studio.preview = Some((id, Instant::now(), Duration::from_millis(duration_ms)));
            }
        }
    }
    pub fn pointer_result(&self, ok: bool) {
        if let Ok(mut state) = self.state.lock() {
            if state.ai_session_active {
                state.studio.result = Some((if ok { "done" } else { "cant-find" }, Instant::now()));
            }
        }
    }
}

fn sprite(id: &str, age: Duration) -> &'static CursorSprite {
    DESIGNS.iter().find(|d| d.name == id).unwrap_or(&DESIGNS[0]).frame(age)
}

pub(super) fn paint(buf:&mut [u32], w:usize, h:usize, state:&OverlayState,
                    now:Instant, size:f32, angle:f32) {
    let (id,age) = state.studio.active(state,now);
    let (x,y) = state.cursor_current;
    // Keep rotating through the hover transition and the spring's return
    // to rest. Text carets and progress symbols remain upright.
    let tilt = match state.cursor_style {
        AiCursorStyle::Normal | AiCursorStyle::Hand | AiCursorStyle::Search |
        AiCursorStyle::Grabbing | AiCursorStyle::Working => angle,
        _ => 0.,
    };
    draw_sprite_transformed(buf,w,h,sprite(id,age),x,y,size,tilt);
}

pub(super) fn preview_pos(state:&OverlayState, now:Instant) -> Option<(f32,f32)> {
    if !state.cursor_enabled || state.ai_session_active || state.is_cursor_in_flight(now) {
        return None;
    }
    if state.cursor_visible {
        return state.studio.preview(now).map(|_| state.cursor_current);
    }
    state.studio.preview(now).map(|(id, age)| {
        if matches!(id, "done" | "cant-find") {
            return state.cursor_current;
        }
        if matches!(id, "listening" | "thinking") {
            let (ox, oy) = crate::executor::current_os_cursor_pos(state.screen_w, state.screen_h);
            return local_point((ox, oy));
        }
        // A short glide in the preview only. Never move the physical pointer.
        let u = (age.as_secs_f32() / 0.45).min(1.);
        let (mx, my, w, h) = feedback_area(state.screen_w, state.screen_h);
        let x = (mx + w / 2) as f32 - 82. * (1. - u).powi(3);
        (x, (my + h / 2) as f32)
    })
}

pub(super) fn draw_voice_listening(
    buf: &mut [u32],
    w: usize,
    h: usize,
    state: &OverlayState,
    now: Instant,
) {
    let (ox, oy) = crate::executor::current_os_cursor_pos(w as i32, h as i32);
    let age = now.saturating_duration_since(state.anim_epoch);
    let moving = now < state.voice_mouse_moving_until;
    let (lx, ly) = local_point((ox, oy));
    let (x, y) = if moving {
        (
            (lx + 26.).clamp(26., (w as f32 - 26.).max(26.)),
            (ly + 24.).clamp(26., (h as f32 - 26.).max(26.)),
        )
    } else {
        local_point((ox, oy))
    };
    let pulse = (age.as_secs_f32() * 5.0).sin() * 2.0;
    draw_soft_disc(buf, w, h, x, y, 24.0 + pulse, 56, 189, 248, 38);
    draw_sprite_transformed(buf, w, h, sprite("listening", age), x, y, 48.0, 0.0);
}

pub(super) fn draw_preview(buf:&mut [u32], w:usize, h:usize, state:&OverlayState, now:Instant) {
    if let (Some((x,y)),Some((id,age))) = (preview_pos(state,now),state.studio.preview(now)) {
        draw_soft_disc(buf,w,h,x,y,34.,8,27,55,155);
        let (dx,tilt) = if id == "forbidden" && !state.cursor_visible {
            let t = (age.as_secs_f32()-0.45)/0.34;
            let keys = [(0.,0.,0.),(0.20,-5.,-6.),(0.45,5.,6.),(0.70,-3.,-3.),(1.,0.,0.)];
            keys.windows(2).find(|p| t>=p[0].0 && t<=p[1].0).map(|p| {
                let f = (t-p[0].0)/(p[1].0-p[0].0);
                (p[0].1+f*(p[1].1-p[0].1), (p[0].2+f*(p[1].2-p[0].2)).to_radians())
            }).unwrap_or_default()
        } else { (0.,0.) };
        draw_sprite_transformed(buf,w,h,sprite(id,age),x+dx,y,48.,tilt);
    }
}

#[test]
fn complete_studio_and_animation_loops() {
    assert_eq!(DESIGNS.iter().filter(|d| d.ani.is_some()).count(),13);
    assert!(ani_frames(b"RIFF").is_none());
    let mut unique = std::collections::HashSet::new();
    for d in &DESIGNS {
        assert!(unique.insert(d.name));
        let f = d.frames();
        let size = if d.ani.is_some(){48}else{128};
        assert_eq!(f.len(), if d.ani.is_some(){12}else{1}, "{}", d.name);
        assert!(f.iter().all(|s| s.w==size && s.h==size && s.hotspot.0 < size as f32
            && s.hotspot.1 < size as f32 && s.rgba.iter().any(|p|p[3]>80)), "{}", d.name);
        if d.period_ms != 0 {
            assert!(f.len()>1 && f.iter().any(|s|s.rgba != f[0].rgba), "{}", d.name);
            assert_eq!(d.frame(Duration::from_millis(d.period_ms)).rgba, f[0].rgba);
        }
    }
}

#[test]
fn zoom_cursor_styles_map_to_catalog_assets() {
    let mut s = OverlayState::new(100, 100);
    let now = Instant::now();
    s.cursor_style = AiCursorStyle::ZoomIn;
    assert_eq!(s.studio.active(&s, now).0, "zoom-in");
    s.cursor_style = AiCursorStyle::ZoomOut;
    assert_eq!(s.studio.active(&s, now).0, "zoom-out");
    assert!(DESIGNS.iter().any(|d| d.name == "zoom-in"));
    assert!(DESIGNS.iter().any(|d| d.name == "zoom-out"));
}
