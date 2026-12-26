//! Transparent live on-screen captions for agent questions, replies, and permission prompts.
//! Text is rasterized once per update via Win32 GDI (private OSD face, anti-aliased) with a soft dark
//! halo so it stays crisp over both light and dark apps with zero background box.
use super::*;
use std::ptr::null_mut;
use windows::core::{w, PCWSTR};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK, FF_SWISS,
    FW_BOLD, FW_SEMIBOLD, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::Foundation::RECT;

const FADE_IN_SECS: f32 = 0.22;
const FADE_OUT_SECS: f32 = 0.65;
const STREAM_APPEND_WINDOW: Duration = Duration::from_millis(1800);
const MAX_CAPTION_CHARS: usize = 210;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionKind {
    Agent,
    Permission,
    Notice,
    Recording,
}

impl CaptionKind {
    fn tag_color(self) -> (u8, u8, u8) {
        match self {
            CaptionKind::Agent => (56, 189, 248),      // sky-cyan
            CaptionKind::Permission => (251, 191, 36), // warm amber
            CaptionKind::Notice | CaptionKind::Recording => (248, 113, 113),    // soft rose
        }
    }

    fn text_color(self) -> (u8, u8, u8) {
        match self {
            CaptionKind::Agent => (248, 252, 255),
            CaptionKind::Permission => (255, 249, 232),
            CaptionKind::Notice | CaptionKind::Recording => (255, 244, 246),
        }
    }
}

/// Computes display duration strictly within `[5 s, 10 s]` based on text length.
pub fn caption_duration(text: &str) -> Duration {
    let chars = text.chars().count() as u64;
    let ms = (2500 + chars.saturating_mul(55)).clamp(5000, 10_000);
    Duration::from_millis(ms)
}

/// Cleans whitespace and trims older words from the front when streaming long text.
pub fn normalize_caption_text(raw: &str, max_chars: usize) -> String {
    let clean = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.chars().count() <= max_chars {
        return clean;
    }
    let words: Vec<&str> = clean.split(' ').collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut len = 0usize;
    for w in words.into_iter().rev() {
        let add = if kept.is_empty() { w.chars().count() } else { w.chars().count() + 1 };
        if len + add + 1 > max_chars && !kept.is_empty() {
            break;
        }
        kept.push(w);
        len += add;
    }
    kept.reverse();
    let mut out = String::from("…");
    out.push_str(&kept.join(" "));
    out
}

pub(super) struct CaptionBitmap {
    w: usize,
    h: usize,
    // Straight [r, g, b, a] pixels on a fully transparent canvas.
    rgba: Vec<[u8; 4]>,
}

#[derive(Clone)]
pub(super) struct CaptionState {
    pub(super) kind: CaptionKind,
    pub(super) text: String,
    tag: String,
    layout: (i32,i32,i32,i32,u32),
    pub(super) created: Instant,
    pub(super) expires: Instant,
    pub(super) last_chunk: Instant,
    pub(super) revision: u64,
    bitmap: Option<Arc<CaptionBitmap>>,
    trailing_space: bool,
}

fn caption_layout(w:i32,h:i32) -> (i32,i32,i32,i32,u32) {
    use windows::Win32::UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::GetForegroundWindow};
    let (x,y,mw,mh) = feedback_area(w,h);
    let dpi = unsafe { GetDpiForWindow(GetForegroundWindow()) };
    (x,y,mw,mh,if dpi == 0 {96} else {dpi})
}

impl CaptionState {
    // Called on an overlay snapshot, outside the shared render lock.
    pub(super) fn refresh_layout(&mut self, w:i32, h:i32) -> bool {
        let layout = caption_layout(w,h);
        if self.layout == layout {return false;}
        if self.layout.2 != layout.2 || self.layout.3 != layout.3 || self.layout.4 != layout.4 {
            let Some(bitmap) = rasterize_caption(self.kind,&self.tag,&self.text,layout.2,layout.3,layout.4)
                else {return false;};
            self.bitmap = Some(Arc::new(bitmap));
        }
        self.layout = layout;
        true
    }

    pub(super) fn copy_layout(&mut self, source: &Self) {
        self.layout = source.layout;
        self.bitmap = source.bitmap.clone();
    }

    pub(super) fn new(
        kind: CaptionKind,
        tag: &str,
        text: String,
        revision: u64,
        now: Instant,
        screen_w: i32,
        screen_h: i32,
    ) -> Self {
        let dur = caption_duration(&text);
        let layout = caption_layout(screen_w,screen_h);
        let bitmap = rasterize_caption(kind, tag, &text, layout.2, layout.3, layout.4);
        Self {
            kind,
            text,
            tag: tag.to_owned(),
            layout,
            created: now,
            expires: now + dur,
            last_chunk: now,
            revision,
            bitmap: bitmap.map(Arc::new),
            trailing_space: false,
        }
    }

    pub(super) fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires
    }

    pub(super) fn fade_alpha(&self, now: Instant) -> f32 {
        if now >= self.expires {
            return 0.0;
        }
        let age = now.saturating_duration_since(self.created).as_secs_f32();
        let rem = self.expires.duration_since(now).as_secs_f32();
        let fi = if age < FADE_IN_SECS {
            let t = (age / FADE_IN_SECS).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        } else {
            1.0
        };
        let fo = if rem < FADE_OUT_SECS {
            let t = (rem / FADE_OUT_SECS).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        } else {
            1.0
        };
        fi.min(fo)
    }

    pub(super) fn is_static_phase(&self, now: Instant) -> bool {
        if now >= self.expires {
            return false;
        }
        let age = now.saturating_duration_since(self.created).as_secs_f32();
        let rem = self.expires.duration_since(now).as_secs_f32();
        age >= FADE_IN_SECS && rem >= FADE_OUT_SECS
    }

    pub(super) fn can_append_stream(&self, kind: CaptionKind, now: Instant) -> bool {
        self.kind == kind && now.saturating_duration_since(self.last_chunk) <= STREAM_APPEND_WINDOW && !self.is_expired(now)
    }
}

impl OverlayHandle {
    pub fn workflow_indicator(&self, enabled: bool) {
        let text = "Learning selected windows · Stop in Brain";
        if let Ok(mut s) = self.state.lock() {
            let visible = s.caption.as_ref().is_some_and(|c| c.kind == CaptionKind::Recording && !c.is_expired(Instant::now()));
            if !enabled {
                s.invalidate_caption(CaptionKind::Recording);
                return
            }
            if visible || s.pending_caption.is_some() || s.caption.as_ref().is_some_and(|c|!c.is_expired(Instant::now()) && c.kind!=CaptionKind::Agent){return}
        }
        self.show_caption("REC", text, CaptionKind::Recording);
    }
    pub fn show_caption(&self, tag: &str, text: impl AsRef<str>, kind: CaptionKind) {
        self.update_caption(tag, text.as_ref(), kind, false);
    }
    pub fn append_agent_caption(&self, chunk: &str) {
        self.update_caption("AGENT", chunk, CaptionKind::Agent, true);
    }
    fn update_caption(&self,tag:&str,text:&str,kind:CaptionKind,stream:bool){
        let Ok(mut s)=self.state.lock() else{return};
        let now=Instant::now();
        let priority = |k| match k {
            CaptionKind::Agent => 0, CaptionKind::Recording => 1,
            CaptionKind::Notice => 2, CaptionKind::Permission => 3,
        };
        if s.pending_caption.is_some_and(|p|priority(p)>priority(kind)) {return;}
        let mut combined=String::new();
        let mut created=now;
        if let Some(old)=s.caption.as_mut().filter(|c|!c.is_expired(now)) {
            if priority(old.kind)>priority(kind) {return;}
            if stream && old.can_append_stream(kind,now) {
                if text.trim().is_empty(){old.trailing_space=true; return}
                combined.push_str(old.text.trim_start_matches('…'));
                if old.trailing_space {
                    combined.push(' ');
                }
                created = old.created;
            }
        }
        combined.push_str(text);
        let normalized=normalize_caption_text(&combined,MAX_CAPTION_CHARS);
        if normalized.is_empty(){return}
        s.caption_rev=s.caption_rev.wrapping_add(1).max(1);
        s.pending_caption=Some(kind);
        let (rev,w,h)=(s.caption_rev,s.screen_w,s.screen_h);
        drop(s);
        let mut next = CaptionState::new(kind, tag, normalized, rev, now, w, h);
        next.created = created;
        next.trailing_space = text.ends_with(char::is_whitespace);
        if kind == CaptionKind::Recording {
            next.expires = now + Duration::from_secs(301);
        }
        if tag == "PERMISSION REQUIRED" {
            next.expires = now + Duration::from_secs(60);
        }
        if let Ok(mut s) = self.state.lock() {
            if s.caption_rev == rev {
                s.pending_caption = None;
                s.caption = Some(next);
            }
        }
    }

    /// Dismisses an active permission caption once approved, denied, or resolved.
    pub fn clear_permission_caption(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.invalidate_caption(CaptionKind::Permission);
        }
    }
}

pub(super) fn paint_caption(buf: &mut [u32], w: usize, h: usize, state: &OverlayState, now: Instant) {
    let Some(cap) = state.caption.as_ref() else {
        return;
    };
    let alpha_scale = cap.fade_alpha(now);
    if alpha_scale <= 0.004 {
        return;
    }
    let Some(bmp) = cap.bitmap.as_ref() else {
        return;
    };
    let (mx, my, mw, mh, _) = cap.layout;
    let bottom_margin = (mh as f32 * 0.165).clamp(155.0, 210.0) as i32;
    let x0 = mx + ((mw - bmp.w as i32) / 2).max(12);
    let y0 = my + (mh - bottom_margin - bmp.h as i32).max(24);
    for sy in 0..bmp.h {
        let dy = y0 + sy as i32;
        if dy < 0 || dy >= h as i32 {
            continue;
        }
        let row = sy * bmp.w;
        for sx in 0..bmp.w {
            let px = bmp.rgba[row + sx];
            let a = (px[3] as f32 * alpha_scale).round() as u8;
            if a == 0 {
                continue;
            }
            let dx = x0 + sx as i32;
            if dx < 0 || dx >= w as i32 {
                continue;
            }
            blend_px(buf, w, h, dx, dy, px[0], px[1], px[2], a);
        }
    }
}

const SCRIPT: PCWSTR = w!("HandwrittenScript");

fn private_script()->bool{
    static LOADED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    *LOADED.get_or_init(||{
        let data=include_bytes!("../../assets/HandwrittenScript.ttf");
        let mut count=0u32;
        let font=unsafe{windows::Win32::Graphics::Gdi::AddFontMemResourceEx(data.as_ptr().cast(),data.len() as u32,None,&mut count)};
        !font.is_invalid() && count>0
    })
}

pub(super) fn script_mask(text:&str, px:i32, max_w:i32, max_h:i32, single:bool)
    -> Option<(usize,usize,Vec<u8>)> {
    if !private_script() { return None; }
    render_face(text,px,400,max_w,max_h,single,SCRIPT)
}

#[cfg(test)]
#[test]
fn private_osd_face_and_fallback() {
    if std::env::var_os("QUICKSHOT_NOTE_PREVIEW").is_some() {
        assert!(script_mask("1. Select the layer",26,640,180,false).is_some());
    }
    assert!(render_mask("Overlay",26,500,640,180,false).is_some());
}

pub(super) fn render_mask(
    text: &str,
    font_px: i32,
    weight: i32,
    max_w: i32,
    max_h: i32,
    single_line: bool,
) -> Option<(usize, usize, Vec<u8>)> {
    script_mask(text,font_px,max_w,max_h,single_line)
        .or_else(||render_face(text,font_px,weight,max_w,max_h,single_line,w!("Segoe UI")))
}

pub(super) fn render_face(
    text: &str,
    font_px: i32,
    weight: i32,
    max_w: i32,
    max_h: i32,
    single_line: bool,
    face: PCWSTR,
) -> Option<(usize, usize, Vec<u8>)> {
    if text.is_empty() || max_w < 32 {
        return None;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return None;
        }
        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            face,
        );
        if font.0.is_null() {
            let _ = DeleteDC(dc);
            return None;
        }
        let old_font = SelectObject(dc, font);
        if face == SCRIPT {
            use windows::Win32::Graphics::Gdi::{GetTextFaceW,GetGlyphIndicesW,GGI_MARK_NONEXISTING_GLYPHS};
            let mut name=[0u16;64];
            let mut glyphs=vec![0u16;wide.len()];
            let actual=GetTextFaceW(dc,Some(&mut name));
            let len=name.iter().position(|c|*c==0).unwrap_or(name.len());
            let copied=GetGlyphIndicesW(dc,PCWSTR(wide.as_ptr()),wide.len() as i32,glyphs.as_mut_ptr(),GGI_MARK_NONEXISTING_GLYPHS);
            if actual<=0 || String::from_utf16_lossy(&name[..len])!="HandwrittenScript"
                || copied!=wide.len() as u32 || glyphs.iter().zip(&wide).any(|(&g,&c)|g==u16::MAX && !matches!(c,9|10|13)) {
                SelectObject(dc,old_font);
                let _=DeleteObject(font);
                let _=DeleteDC(dc);
                return None;
            }
        }
        let mut measure = RECT {
            left: 0,
            top: 0,
            right: max_w,
            bottom: 0,
        };
        let mut wide_mut = wide;
        let flags = if single_line {
            DT_CALCRECT | DT_CENTER | DT_SINGLELINE | DT_NOPREFIX
        } else {
            DT_CALCRECT | DT_CENTER | DT_WORDBREAK | DT_NOPREFIX
        };
        DrawTextW(dc, &mut wide_mut, &mut measure, flags);
        let tw = (measure.right - measure.left + 8).clamp(8, max_w + 8) as usize;
        let th = (measure.bottom - measure.top + 8).clamp(8, max_h.max(8)) as usize;

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw as i32,
                biHeight: -(th as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut core::ffi::c_void = null_mut();
        let Ok(dib) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            SelectObject(dc, old_font);
            let _ = DeleteObject(font);
            let _ = DeleteDC(dc);
            return None;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(dib);
            SelectObject(dc, old_font);
            let _ = DeleteObject(font);
            let _ = DeleteDC(dc);
            return None;
        }
        let old_bmp = SelectObject(dc, dib);
        let slice = std::slice::from_raw_parts_mut(bits_ptr as *mut u32, tw * th);
        slice.fill(0);
        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = SetBkColor(dc, COLORREF(0));
        let _ = SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let mut draw_rect = RECT {
            left: 4,
            top: 4,
            right: tw as i32 - 4,
            bottom: th as i32 - 4,
        };
        let draw_flags = if single_line {
            DT_CENTER | DT_SINGLELINE | DT_NOPREFIX
        } else {
            DT_CENTER | DT_WORDBREAK | DT_NOPREFIX
        };
        DrawTextW(dc, &mut wide_mut, &mut draw_rect, draw_flags);

        let mut alpha = Vec::with_capacity(tw * th);
        for &px in slice.iter() {
            let r = ((px >> 16) & 0xFF) as u8;
            let g = ((px >> 8) & 0xFF) as u8;
            let b = (px & 0xFF) as u8;
            alpha.push(r.max(g).max(b));
        }

        SelectObject(dc, old_bmp);
        let _ = DeleteObject(dib);
        SelectObject(dc, old_font);
        let _ = DeleteObject(font);
        let _ = DeleteDC(dc);
        let _ = PCWSTR::null();
        Some((tw, th, alpha))
    }
}

/// Composites a mask onto a transparent canvas with a soft dark readability halo (zero box bg).
pub(super) fn composite_layer(
    dst: &mut [[u8; 4]],
    dst_w: usize,
    dst_h: usize,
    mask: &[u8],
    mw: usize,
    mh: usize,
    ox: usize,
    oy: usize,
    fg: (u8, u8, u8),
) {
    // 1. Soft dark shadow halo (keeps transparent caption readable over pure white AND dark apps).
    for y in 0..mh {
        for x in 0..mw {
            let ma = mask[y * mw + x];
            if ma < 16 {
                continue;
            }
            let base = ma as f32 / 255.0;
            for ky in -3i32..=4 {
                for kx in -3i32..=3 {
                    let dist = ((kx as f32).powi(2) + ((ky as f32 - 1.0)).powi(2)).sqrt();
                    if dist > 3.6 {
                        continue;
                    }
                    let falloff = (1.0 - dist / 3.8).powf(1.35);
                    let sa = (base * falloff * 185.0).round().clamp(0.0, 220.0) as u8;
                    if sa == 0 {
                        continue;
                    }
                    let dx = ox as i32 + x as i32 + kx;
                    let dy = oy as i32 + y as i32 + ky;
                    if dx < 0 || dy < 0 || dx >= dst_w as i32 || dy >= dst_h as i32 {
                        continue;
                    }
                    let cell = &mut dst[dy as usize * dst_w + dx as usize];
                    let da = cell[3] as f32 / 255.0;
                    let s = sa as f32 / 255.0;
                    let oa = (s + da * (1.0 - s)).clamp(0.0, 1.0);
                    if oa > 0.001 {
                        let inv = da * (1.0 - s);
                        cell[0] = ((6.0 * s + cell[0] as f32 * inv) / oa).clamp(0.0, 255.0) as u8;
                        cell[1] = ((10.0 * s + cell[1] as f32 * inv) / oa).clamp(0.0, 255.0) as u8;
                        cell[2] = ((18.0 * s + cell[2] as f32 * inv) / oa).clamp(0.0, 255.0) as u8;
                        cell[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
    // 2. Crisp anti-aliased foreground glyph pixels.
    for y in 0..mh {
        let dy = oy + y;
        if dy >= dst_h {
            continue;
        }
        for x in 0..mw {
            let ma = mask[y * mw + x];
            if ma == 0 {
                continue;
            }
            let dx = ox + x;
            if dx >= dst_w {
                continue;
            }
            let cell = &mut dst[dy * dst_w + dx];
            let s = ma as f32 / 255.0;
            let da = cell[3] as f32 / 255.0;
            let oa = (s + da * (1.0 - s)).clamp(0.0, 1.0);
            if oa > 0.001 {
                let inv = da * (1.0 - s);
                cell[0] = ((fg.0 as f32 * s + cell[0] as f32 * inv) / oa).clamp(0.0, 255.0) as u8;
                cell[1] = ((fg.1 as f32 * s + cell[1] as f32 * inv) / oa).clamp(0.0, 255.0) as u8;
                cell[2] = ((fg.2 as f32 * s + cell[2] as f32 * inv) / oa).clamp(0.0, 255.0) as u8;
                cell[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn rasterize_caption(
    kind: CaptionKind,
    tag: &str,
    text: &str,
    screen_w: i32,
    screen_h: i32,
    dpi: u32,
) -> Option<CaptionBitmap> {
    let scale = ((screen_h as f32 / 1080.0).sqrt() * (dpi as f32 / 120.0).sqrt()).clamp(0.8, 2.25);
    let max_w = ((screen_w as f32 * 0.66) as i32).clamp(420, 1220);
    let tag_upper = tag.trim().to_ascii_uppercase();
    let tag_layer = (!tag_upper.is_empty())
        .then(|| {
            render_mask(
                &tag_upper,
                (15.0 * scale).round() as i32,
                FW_BOLD.0 as i32,
                max_w,
                screen_h * 2 / 3,
                true,
            )
        })
        .flatten();
    let body_layer = render_mask(
        text,
        (26.0 * scale).round() as i32,
        FW_SEMIBOLD.0 as i32,
        max_w,
        screen_h * 2 / 3,
        false,
    )?;

    let pad = 8usize;
    let gap = if tag_layer.is_some() { 2usize } else { 0 };
    let tw = body_layer
        .0
        .max(tag_layer.as_ref().map_or(0, |(w, _, _)| *w))
        + pad * 2;
    let tag_h = tag_layer.as_ref().map_or(0, |(_, h, _)| *h);
    let th = tag_h + gap + body_layer.1 + pad * 2;
    let mut rgba = vec![[0u8; 4]; tw * th];

    if let Some((lw, lh, lmask)) = tag_layer {
        let ox = (tw - lw) / 2;
        composite_layer(&mut rgba, tw, th, &lmask, lw, lh, ox, pad, kind.tag_color());
    }
    let body_ox = (tw - body_layer.0) / 2;
    let body_oy = pad + tag_h + gap;
    composite_layer(
        &mut rgba,
        tw,
        th,
        &body_layer.2,
        body_layer.0,
        body_layer.1,
        body_ox,
        body_oy,
        kind.text_color(),
    );
    Some(CaptionBitmap { w: tw, h: th, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_duration_clamps_between_5s_and_10s() {
        assert_eq!(caption_duration("Allow?"), Duration::from_secs(5));
        assert_eq!(caption_duration("Choose a Chrome profile"), Duration::from_secs(5));
        let mid = caption_duration(&"a".repeat(80));
        assert!(mid > Duration::from_secs(5) && mid < Duration::from_secs(10));
        assert_eq!(caption_duration(&"a".repeat(220)), Duration::from_secs(10));
    }

    #[test]
    fn normalize_caption_keeps_latest_complete_words() {
        let short = normalize_caption_text("  Allow   click?\nPlease confirm. ", 120);
        assert_eq!(short, "Allow click? Please confirm.");
        let long = normalize_caption_text("one two three four five six seven eight nine ten", 20);
        assert!(long.starts_with('…'));
        assert!(long.ends_with("ten"));
        assert!(long.chars().count() <= 21);
    }

    #[test]
    fn caption_rasterizes_transparent_background_with_visible_text() {
        let bmp = rasterize_caption(
            CaptionKind::Permission,
            "PERMISSION REQUIRED",
            "Allow clicking Submit?",
            1920,
            1080,
            120,
        )
        .expect("GDI caption rasterizer should succeed on Windows");
        assert!(bmp.w > 100 && bmp.h > 40);
        // Corner pixel stays completely transparent (no opaque rectangle box).
        assert_eq!(bmp.rgba[0][3], 0);
        assert_eq!(bmp.rgba[bmp.w - 1][3], 0);
        // Actual text pixels are drawn visibly.
        assert!(bmp.rgba.iter().any(|p| p[3] > 200));
    }
}
