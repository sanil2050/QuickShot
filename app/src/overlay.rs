use crate::protocol::{ease_smoothstep, ease_spring_critically_damped, CursorEasing, CAPTURE_POLL_MS};
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetSystemMetrics, PeekMessageW, RegisterClassW,
    SetWindowDisplayAffinity, ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG, PM_REMOVE,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SW_SHOWNOACTIVATE, ULW_ALPHA, WINDOW_DISPLAY_AFFINITY,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};

const WDA_EXCLUDEFROMCAPTURE_FLAG: u32 = 0x0000_0011;
const WDA_NONE_FLAG: u32 = 0x0000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RimMode {
    Hidden,
    AiActiveBlue,
    GuideCyan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiCursorStyle {
    Normal,
    Search,
    Busy,
    Hand,
    IBeam,
    Copy,
    Paste,
    ZoomIn,
    ZoomOut,
    Working,
    #[allow(dead_code)]
    Loading,
    #[allow(dead_code)]
    Grabbing,
}

#[derive(Debug, Clone)]
pub struct GlassParticle {
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
    pub size: f32,
    pub created: Instant,
    pub ttl: Duration,
}

struct CursorSprite {
    w: u32,
    h: u32,
    rgba: Vec<[u8; 4]>,
    hotspot: (f32, f32),
}

impl CursorSprite {
    fn decode(bytes: &[u8], hotspot: (f32, f32)) -> Self {
        let img = image::load_from_memory(bytes)
            .expect("embedded frosted glass cursor PNG")
            .to_rgba8();
        let (w, h) = img.dimensions();
        let rgba = img.pixels().map(|p| p.0).collect();
        Self {
            w,
            h,
            rgba,
            hotspot,
        }
    }

    fn sample_bilinear(&self, u: f32, v: f32) -> [f32; 4] {
        if u < 0.0 || v < 0.0 || u > (self.w as f32 - 1.0) || v > (self.h as f32 - 1.0) {
            return [0.0; 4];
        }
        let x0 = u.floor() as u32;
        let y0 = v.floor() as u32;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let fx = u - x0 as f32;
        let fy = v - y0 as f32;

        let p00 = self.rgba[(y0 * self.w + x0) as usize];
        let p10 = self.rgba[(y0 * self.w + x1) as usize];
        let p01 = self.rgba[(y1 * self.w + x0) as usize];
        let p11 = self.rgba[(y1 * self.w + x1) as usize];

        let w00 = (1.0 - fx) * (1.0 - fy);
        let w10 = fx * (1.0 - fy);
        let w01 = (1.0 - fx) * fy;
        let w11 = fx * fy;

        let a00 = p00[3] as f32 / 255.0;
        let a10 = p10[3] as f32 / 255.0;
        let a01 = p01[3] as f32 / 255.0;
        let a11 = p11[3] as f32 / 255.0;

        let oa = a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11;
        let mut out = [0.0f32; 4];
        out[3] = oa * 255.0;
        if oa > 0.0005 {
            for c in 0..3 {
                let num = (p00[c] as f32 * a00) * w00
                    + (p10[c] as f32 * a10) * w10
                    + (p01[c] as f32 * a01) * w01
                    + (p11[c] as f32 * a11) * w11;
                out[c] = (num / oa).clamp(0.0, 255.0);
            }
        }
        out
    }
}

mod caption;
mod kit;
mod notes;
mod motion;
mod studio;
pub use caption::CaptionKind;

#[derive(Debug, Clone)]
pub struct OverlayCircle {
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub label: Option<String>,
    pub color: (u8, u8, u8),
    pub created: Instant,
    pub ttl: Duration,
}

#[derive(Debug, Clone)]
pub struct OverlayBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub label: Option<String>,
    pub color: (u8, u8, u8),
    pub created: Instant,
    pub ttl: Duration,
}

#[derive(Debug, Clone)]
pub struct OverlayArrow {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub label: Option<String>,
    pub color: (u8, u8, u8),
    pub created: Instant,
    pub ttl: Duration,
}

#[derive(Debug, Clone)]
pub struct ClickRipple {
    pub x: f32,
    pub y: f32,
    pub color: (u8, u8, u8),
    pub created: Instant,
}

fn local_point((x, y): (i32, i32)) -> (f32, f32) {
    let (ox, oy) = crate::protocol::desktop_origin();
    ((x - ox) as f32, (y - oy) as f32)
}

// Anchor feedback inside the foreground monitor's work area. All returned
// positions are local to the virtual-desktop overlay, including negative origins.
fn feedback_area(w: i32, h: i32) -> (i32, i32, i32, i32) {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let hwnd=windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        if GetMonitorInfoW(MonitorFromWindow(hwnd,MONITOR_DEFAULTTONEAREST),&mut info).as_bool(){
            let (ox,oy)=crate::protocol::desktop_origin();
            let r=info.rcWork;
            let (x,y,r,b)=((r.left-ox).max(0),(r.top-oy).max(0),(r.right-ox).min(w),(r.bottom-oy).min(h));
            if r>x && b>y{return (x,y,r-x,b-y)}
        }
    }
    (0, 0, w, h)
}

#[derive(Clone)]
pub struct OverlayState {
    pub screen_w: i32,
    pub screen_h: i32,
    pub cursor_visible: bool,
    pub cursor_enabled: bool,
    pub hud_hwnd: isize,
    pub ai_session_active: bool,
    pub ai_owns_cursor: bool,
    pub persistent_cursor_active: bool,
    pub last_os_pos: (i32, i32),
    pub last_user_move: Instant,
    pub voice_listening_until: Instant,
    pub voice_mouse_moving_until: Instant,
    studio: studio::Studio,
    pub cursor_style: AiCursorStyle,
    pub cursor_from: (f32, f32),
    pub cursor_to: (f32, f32),
    pub cursor_current: (f32, f32),
    motion: motion::Motion,
    pub last_dust_spawn: Instant,
    pub particle_seed: u32,
    pub cursor_flight_start: Instant,
    pub cursor_flight_dur: Duration,
    pub cursor_easing: CursorEasing,
    pub cursor_last_active: Instant,
    pub rim_mode: RimMode,
    pub rim_enabled: bool,
    pub side_glow_hold_until: Instant,
    pub side_glow_alpha: f32,
    pub fast_glow_fade: bool,
    pub anim_epoch: Instant,
    pub circles: Vec<OverlayCircle>,
    pub boxes: Vec<OverlayBox>,
    notes: Vec<notes::Note>,
    pub arrows: Vec<OverlayArrow>,
    pub ripples: Vec<ClickRipple>,
    pub particles: Vec<GlassParticle>,
    caption: Option<caption::CaptionState>,
    caption_rev: u64,
    pending_caption: Option<CaptionKind>,
    desktop_origin: (i32, i32),
}

impl OverlayState {
    fn resize_surface(&mut self, (x, y, w, h): (i32, i32, i32, i32)) {
        let (dx, dy) = (
            (self.desktop_origin.0 - x) as f32,
            (self.desktop_origin.1 - y) as f32,
        );
        self.notes.clear(); // Old targets are invalid on a changed desktop.
        self.desktop_origin = (x, y);
        self.screen_w = w;
        self.screen_h = h;
        for c in &mut self.circles {
            c.x += dx;
            c.y += dy;
        }
        for b in &mut self.boxes {
            b.x += dx;
            b.y += dy;
        }
        for a in &mut self.arrows {
            a.x1 += dx;
            a.x2 += dx;
            a.y1 += dy;
            a.y2 += dy;
        }
        for r in &mut self.ripples {
            r.x += dx;
            r.y += dy;
        }
        self.particles.clear();
        self.cursor_current.0 += dx;
        self.cursor_current.1 += dy;
        self.cursor_from = self.cursor_current;
        self.cursor_to = self.cursor_current;
        self.reset_motion();
        self.cursor_flight_dur = Duration::ZERO;
    }
    fn invalidate_caption(&mut self, kind: CaptionKind) {
        if self.pending_caption == Some(kind) {
            self.caption_rev = self.caption_rev.wrapping_add(1);
            self.pending_caption = None;
        }
        if self.caption.as_ref().is_some_and(|c| c.kind == kind) {
            if self.pending_caption.is_none() {
                self.caption_rev = self.caption_rev.wrapping_add(1);
            }
            self.caption = None;
        }
    }
    fn new(w: i32, h: i32) -> Self {
        let now = Instant::now();
        let past = now - Duration::from_secs(60);
        let center = (w as f32 * 0.5, h as f32 * 0.5);
        Self {
            screen_w: w.max(1),
            screen_h: h.max(1),
            cursor_visible: false,
            cursor_enabled: true,
            hud_hwnd: 0,
            ai_session_active: false,
            ai_owns_cursor: false,
            persistent_cursor_active: false,
            last_os_pos: (w / 2, h / 2),
            last_user_move: past,
            voice_listening_until: past,
            voice_mouse_moving_until: past,
            studio: studio::Studio::default(),
            cursor_style: AiCursorStyle::Normal,
            cursor_from: center,
            cursor_to: center,
            cursor_current: center,
            motion: motion::Motion::new(center, now),
            last_dust_spawn: past,
            particle_seed: 0x9E37_79B9,
            cursor_flight_start: now,
            cursor_flight_dur: Duration::ZERO,
            cursor_easing: CursorEasing::Spring,
            cursor_last_active: past,
            rim_mode: RimMode::Hidden,
            rim_enabled: true,
            side_glow_hold_until: past,
            side_glow_alpha: 0.0,
            fast_glow_fade: false,
            anim_epoch: now,
            circles: Vec::new(),
            boxes: Vec::new(),
            notes: Vec::new(),
            arrows: Vec::new(),
            ripples: Vec::new(),
            particles: Vec::new(),
            caption: None,
            caption_rev: 0,
            pending_caption: None,
            desktop_origin: crate::protocol::desktop_origin(),
        }
    }

    fn cursor_motion_enabled(&self) -> bool {
        self.cursor_enabled && self.cursor_visible && self.ai_owns_cursor
            && self.rim_mode == RimMode::AiActiveBlue
    }

    fn reset_motion(&mut self) {
        self.motion = motion::Motion::new(self.cursor_current, Instant::now());
    }

    fn clear_cursor_effects(&mut self) {
        self.reset_motion();
        self.ripples.clear();
        self.particles.clear();
    }

    pub fn is_cursor_in_flight(&self, now: Instant) -> bool {
        self.cursor_visible
            && !self.cursor_flight_dur.is_zero()
            && now.duration_since(self.cursor_flight_start) < self.cursor_flight_dur
    }

    pub fn should_show_side_glow(&self, now: Instant) -> bool {
        if !self.rim_enabled {
            return false;
        }
        match self.rim_mode {
            RimMode::Hidden => false,
            RimMode::AiActiveBlue => {
                self.ai_session_active
                    || self.is_cursor_in_flight(now)
                    || now < self.side_glow_hold_until
            }
            RimMode::GuideCyan => {
                !self.circles.is_empty()
                    || !self.boxes.is_empty()
                    || !self.arrows.is_empty()
                    || self.is_cursor_in_flight(now)
            }
        }
    }

    fn next_rand_signed(&mut self) -> f32 {
        let mut x = self.particle_seed;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.particle_seed = x;
        ((x & 0xFFFF) as f32 / 32767.5) - 1.0
    }

    pub fn has_visible_content(&self) -> bool {
        let now = Instant::now();
        let has_glow = self.side_glow_alpha > 0.005;
        let has_voice = self.cursor_enabled
            && now < self.voice_listening_until
            && !crate::safety::is_takeover_triggered()
            && !self.ai_session_active
            && (self.hud_hwnd == 0 || crate::a11y::foreground_hwnd() != self.hud_hwnd);
        let has_cursor =
            self.cursor_enabled && (self.cursor_visible || self.studio.preview(now).is_some());
        let has_caption = self.caption.as_ref().is_some_and(|c| !c.is_expired(now));
        has_glow
            || has_voice
            || has_cursor
            || has_caption
            || !self.circles.is_empty()
            || !self.boxes.is_empty()
            || !self.arrows.is_empty()
            || !self.notes.is_empty()
            || !self.ripples.is_empty()
            || !self.particles.is_empty()
    }
}

#[derive(Clone)]
pub struct OverlayHandle {
    state: Arc<Mutex<OverlayState>>,
    excluded_from_capture: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
}

impl OverlayHandle {
    pub fn start() -> Self {
        let (sw, sh) = unsafe {
            (
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        };
        let state = Arc::new(Mutex::new(OverlayState::new(sw, sh)));
        let excluded_from_capture = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let st_clone = Arc::clone(&state);
        let ex_clone = Arc::clone(&excluded_from_capture);
        let stop_clone = Arc::clone(&stop_flag);

        thread::Builder::new()
            .name("quickshot-overlay".into())
            .spawn(move || {
                while !stop_clone.load(Ordering::Acquire) {
                    let geo=crate::protocol::desktop_geometry();
                    if let Ok(mut s)=st_clone.lock(){ s.resize_surface(geo); }
                    overlay_thread(geo.2,geo.3, st_clone.clone(), ex_clone.clone(), stop_clone.clone());
                    ex_clone.store(false,Ordering::Release);
                    if stop_clone.load(Ordering::Acquire){break}
                    if let Ok(mut s)=st_clone.lock(){
                        if s.ai_session_active {crate::safety::trigger_takeover("Display changed during input");}
                        s.ai_owns_cursor=false;
                        s.ai_session_active=false;
                        s.persistent_cursor_active=false;
                        s.cursor_visible=false;
                    }
                    thread::sleep(Duration::from_millis(500));
                }
            })
            .ok();

        Self {
            state,
            excluded_from_capture,
            stop_flag,
        }
    }

    pub fn is_excluded_from_capture(&self) -> bool {
        self.excluded_from_capture.load(Ordering::Relaxed)
    }

    pub fn shutdown(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
    }

    pub fn set_options(&self, show_cursor: bool, show_rim: bool) {
        let mut need_restore = false;
        if let Ok(mut s) = self.state.lock() {
            s.cursor_enabled = show_cursor;
            s.rim_enabled = show_rim;
            if !show_cursor {
                s.clear_cursor_effects();
                s.studio.cancel();
                s.cursor_visible = false;
                s.ai_owns_cursor = false;
                s.persistent_cursor_active = false;
                s.voice_listening_until = Instant::now();
                need_restore = true;
            } else if s.persistent_cursor_active && !crate::safety::is_takeover_triggered() {
                s.cursor_visible = true;
                s.ai_owns_cursor = true;
                crate::cursor_cloak::cloak_os_cursor();
            }
            if !show_rim {
                s.side_glow_alpha = 0.0;
                s.side_glow_hold_until = Instant::now();
            }
        }
        if need_restore {
            crate::cursor_cloak::restore_os_cursor_sync();
        }
    }

    /// Keeps the frosted-glass AI cursor active as the shared pointer for both the user
    /// and the AI until Double-Escape, Stop/Pause, Guide Only, or exit disables it.
    pub fn set_persistent_cursor(&self, active: bool) {
        let mut release_now = false;
        if let Ok(mut s) = self.state.lock() {
            if active && s.cursor_enabled && !crate::safety::is_takeover_triggered() {
                s.persistent_cursor_active = true;
                crate::cursor_cloak::take_physical_mouse_touched();
                if crate::safety::is_takeover_triggered() {
                    s.persistent_cursor_active = false;
                    release_now = true;
                } else {
                    if !s.cursor_visible {
                        let (ox, oy) = crate::executor::current_os_cursor_pos(s.screen_w, s.screen_h);
                        let p = local_point((ox, oy));
                        s.cursor_from = p;
                        s.cursor_to = p;
                        s.cursor_current = p;
                        s.reset_motion();
                        s.last_os_pos = (ox, oy);
                    }
                    s.cursor_visible = true;
                    s.ai_owns_cursor = true;
                    s.cursor_last_active = Instant::now();
                    crate::cursor_cloak::cloak_os_cursor();
                }
            } else {
                release_now = s.persistent_cursor_active || s.ai_owns_cursor;
                s.persistent_cursor_active = false;
            }
        } else if !active {
            release_now = true;
        }
        if release_now {
            if let Ok(mut s) = self.state.lock() {
                s.ai_session_active = false;
                s.ai_owns_cursor = false;
                s.cursor_visible = false;
                s.cursor_flight_dur = Duration::ZERO;
                s.reset_motion();
                if !crate::safety::is_takeover_triggered() && s.rim_mode != RimMode::Hidden {
                    s.studio.finish_animation();
                } else {
                    s.studio.cancel();
                }
            }
            crate::cursor_cloak::restore_os_cursor_sync();
        }
    }

    pub fn set_rim_mode(&self, mode: RimMode) {
        if let Ok(mut s) = self.state.lock() {
            if mode != RimMode::AiActiveBlue && s.rim_mode != mode {
                s.clear_cursor_effects();
            }
            s.rim_mode = mode;
            if mode == RimMode::Hidden {
                s.side_glow_hold_until = Instant::now();
                s.fast_glow_fade = true;
            }
        }
    }

    pub fn set_hud_hwnd(&self, hwnd: isize) {
        if let Ok(mut s) = self.state.lock() {
            s.hud_hwnd = hwnd;
        }
    }

    pub fn set_cursor_style(&self, style: AiCursorStyle) {
        if let Ok(mut s) = self.state.lock() {
            s.cursor_style = style;
            s.cursor_last_active = Instant::now();
        }
    }

    /// Shows the live animated `"listening"` waveform cursor while the user is speaking.
    pub fn set_voice_listening(&self, hold: Duration) {
        if let Ok(mut s) = self.state.lock() {
            if s.cursor_enabled {
                s.voice_listening_until = Instant::now() + hold;
            }
        }
    }

    /// Starts an active AI cursor control session: illuminates the bluish side glow and
    /// cloaks the real Windows OS cursor if custom AI cursor rendering is enabled.
    pub fn begin_ai_cursor_session(&self, initial_px: (i32, i32)) {
        if let Ok(mut s) = self.state.lock() {
            if crate::safety::is_takeover_triggered() { return; }
            // Drop stale events from Send/Approve, never the hardware stop latch.
            crate::cursor_cloak::take_physical_mouse_touched();
            if crate::safety::is_takeover_triggered() { return; }
            s.studio.cancel();
            s.ai_session_active = true;
            s.cursor_last_active = Instant::now();
            if s.cursor_enabled {
                let p = local_point(initial_px);
                if !s.cursor_visible {
                    s.cursor_from = p;
                    s.cursor_to = p;
                    s.cursor_current = p;
                    s.reset_motion();
                }
                s.cursor_visible = true;
                s.ai_owns_cursor = true;
                s.cursor_style = AiCursorStyle::Working;
                // Serialize ownership and cloaking so Stop cannot race a late hide.
                crate::cursor_cloak::cloak_os_cursor();
            }
        }
    }

    /// Ensures the real OS cursor is cloaked when a standalone glide moves the cursor.
    pub fn claim_ai_cursor_for_move(&self, initial_px: (i32, i32), style: AiCursorStyle) {
        if let Ok(mut s) = self.state.lock() {
            if crate::safety::is_takeover_triggered() { return; }
            s.cursor_last_active = Instant::now();
            if s.cursor_enabled {
                if !s.ai_owns_cursor {
                    crate::cursor_cloak::take_physical_mouse_touched();
                    if crate::safety::is_takeover_triggered() {
                        return;
                    }
                    let p = local_point(initial_px);
                    s.cursor_from = p;
                    s.cursor_to = p;
                    s.cursor_current = p;
                    s.reset_motion();
                }
                s.ai_owns_cursor = true;
                s.cursor_visible = true;
                s.cursor_style = style;
                // Serialize ownership and cloaking so Stop cannot race a late hide.
                crate::cursor_cloak::cloak_os_cursor();
            }
        }
    }

    /// Return the pointer when non-persistent; in persistent shared-cursor mode,
    /// keep the frosted-glass AI cursor active and preserve the 840 ms result animation.
    pub fn end_ai_cursor_session(&self) {
        if let Ok(mut s) = self.state.lock() {
            if s.persistent_cursor_active
                && s.cursor_enabled
                && !crate::safety::is_takeover_triggered()
            {
                s.ai_session_active = false;
                s.cursor_flight_dur = Duration::ZERO;
                s.cursor_style = AiCursorStyle::Normal;
                s.studio.clear_preview();
                let (ox, oy) = crate::executor::current_os_cursor_pos(s.screen_w, s.screen_h);
                let p = local_point((ox, oy));
                s.cursor_current = p;
                s.cursor_to = p;
                s.last_os_pos = (ox, oy);
                s.cursor_visible = true;
                s.ai_owns_cursor = true;
                s.cursor_last_active = Instant::now();
                s.side_glow_hold_until = Instant::now() + Duration::from_millis(260);
                crate::cursor_cloak::cloak_os_cursor();
                return;
            }
        }
        self.release_ai_cursor();
    }

    /// Immediately drops AI cursor ownership, clears the frosted cursor & glow,
    /// and restores the user's real OS hardware cursor.
    pub fn release_ai_cursor(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.ai_session_active = false;
            s.ai_owns_cursor = false;
            s.persistent_cursor_active = false;
            s.voice_listening_until = Instant::now();
            s.cursor_flight_dur = Duration::ZERO;
            s.cursor_style = AiCursorStyle::Normal;
            s.clear_cursor_effects();
            s.studio.cancel();
            s.cursor_visible = false;
            s.side_glow_hold_until = Instant::now();
            s.fast_glow_fade = true;
        }
        crate::cursor_cloak::restore_os_cursor_sync();
    }

    pub fn current_cursor_pos(&self) -> (f32, f32) {
        if let Ok(s) = self.state.lock() {
            let (x, y) = crate::protocol::desktop_origin();
            if s.cursor_visible {
                return (s.cursor_current.0 + x as f32, s.cursor_current.1 + y as f32);
            }
            return (
                x as f32 + s.screen_w as f32 * 0.5,
                y as f32 + s.screen_h as f32 * 0.5,
            );
        }
        (0.0, 0.0)
    }

    pub fn start_cursor_flight_from(
        &self,
        from_px: (i32, i32),
        target_px: (i32, i32),
        duration: Duration,
        easing: CursorEasing,
    ) {
        if let Ok(mut s) = self.state.lock() {
            s.studio.cancel();
            let from = local_point(from_px);
            let target = local_point(target_px);
            s.cursor_from = from;
            s.cursor_to = target;
            if duration.is_zero() {
                s.cursor_current = target;
                s.cursor_flight_dur = Duration::ZERO;
            } else {
                if !s.cursor_visible {
                    s.motion = motion::Motion::new(from, Instant::now());
                }
                s.cursor_current = from;
                s.cursor_flight_start = Instant::now();
                s.cursor_flight_dur = duration;
            }
            s.cursor_easing = easing;
            s.cursor_visible = s.cursor_enabled;
            s.cursor_last_active = Instant::now();
        }
    }

    pub fn start_cursor_flight(
        &self,
        target_px: (i32, i32),
        duration: Duration,
        easing: CursorEasing,
    ) {
        let from_px = {
            let cur = self.current_cursor_pos();
            (cur.0.round() as i32, cur.1.round() as i32)
        };
        self.start_cursor_flight_from(from_px, target_px, duration, easing);
    }

    pub fn add_ripple(&self, px: (i32, i32), color: (u8, u8, u8)) {
        if let Ok(mut s) = self.state.lock() {
            if !s.cursor_motion_enabled() || crate::safety::is_takeover_triggered() { return; }
            s.ripples.push(ClickRipple {
                x: local_point(px).0,
                y: local_point(px).1,
                color,
                created: Instant::now(),
            });
            s.cursor_last_active = Instant::now();
        }
    }

    /// Triggers the frosted glass click studio animation: squish, dual ice-blue ripple,
    /// and a 6-spark radial frosted glass burst.
    pub fn trigger_click_fx(&self, px: (i32, i32)) {
        if let Ok(mut s) = self.state.lock() {
            let now = Instant::now();
            if !s.cursor_motion_enabled() || crate::safety::is_takeover_triggered() { return; }
            let (fx, fy) = local_point(px);
            s.motion.click(now);
            s.cursor_last_active = now;
            s.ripples.push(ClickRipple {
                x: fx,
                y: fy,
                color: (56, 189, 248),
                created: now,
            });
            for i in 0..6 {
                let jitter = s.next_rand_signed() * 0.2;
                let angle = (TAU * i as f32) / 6.0 + jitter;
                let dist = 33.0 + s.next_rand_signed() * 9.0;
                s.particles.push(GlassParticle {
                    x: fx,
                    y: fy,
                    dx: angle.cos() * dist,
                    dy: angle.sin() * dist,
                    size: 4.5,
                    created: now,
                    ttl: Duration::from_millis(540),
                });
            }
            if s.particles.len() > 64 {
                let excess = s.particles.len() - 64;
                s.particles.drain(0..excess);
            }
        }
    }

    pub fn add_circle(
        &self,
        px: (i32, i32),
        radius: f32,
        label: Option<String>,
        color_hex: Option<&str>,
    ) {
        let color = parse_color_hex(color_hex).unwrap_or((34, 211, 238));
        if let Ok(mut s) = self.state.lock() {
            s.circles.push(OverlayCircle {
                x: local_point(px).0,
                y: local_point(px).1,
                radius: radius.clamp(16.0, 220.0),
                label,
                color,
                created: Instant::now(),
                ttl: Duration::from_secs(7),
            });
            if s.circles.len() > 24 {
                s.circles.remove(0);
            }
        }
    }

    pub fn add_target_box(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: Option<String>,
        color_hex: Option<&str>,
        ttl: Duration,
    ) {
        let color = parse_color_hex(color_hex).unwrap_or((34, 211, 238));
        if let Ok(mut s) = self.state.lock() {
            s.boxes.push(OverlayBox {
                x,
                y,
                w: w.max(12.0),
                h: h.max(12.0),
                label,
                color,
                created: Instant::now(),
                ttl,
            });
            if s.boxes.len() > 24 {
                s.boxes.remove(0);
            }
        }
    }

    /// Highlights the exact candidate screen pixel with a red crosshair/target indicator
    /// before visual-click approval so the user can verify the point.
    pub fn show_visual_target(&self, px: (i32, i32), label: &str) {
        let (lx, ly) = local_point(px);
        let red = (239u8, 68u8, 68u8);
        let ttl = Duration::from_secs(60);
        if let Ok(mut s) = self.state.lock() {
            s.circles.clear();
            s.boxes.clear();
            let caption = if label.trim().is_empty() {
                "Visual click target".to_string()
            } else {
                format!("Target: {}", label.trim())
            };
            s.circles.push(OverlayCircle {
                x: lx,
                y: ly,
                radius: 18.0,
                label: Some(caption),
                color: red,
                created: Instant::now(),
                ttl,
            });
            s.boxes.push(OverlayBox {
                x: lx - 20.0,
                y: ly - 20.0,
                w: 40.0,
                h: 40.0,
                label: None,
                color: red,
                created: Instant::now(),
                ttl,
            });
        }
    }

    pub fn add_box(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: Option<String>,
        color_hex: Option<&str>,
    ) {
        let (ox, oy) = crate::protocol::desktop_origin();
        self.add_target_box(
            x - ox as f32,
            y - oy as f32,
            w,
            h,
            label,
            color_hex,
            Duration::from_secs(7),
        );
    }

    pub fn add_arrow(&self, x1: f32, y1: f32, x2: f32, y2: f32, label: Option<String>) {
        if let Ok(mut s) = self.state.lock() {
            let (ox, oy) = crate::protocol::desktop_origin();
            s.arrows.push(OverlayArrow {
                x1: x1 - ox as f32,
                y1: y1 - oy as f32,
                x2: x2 - ox as f32,
                y2: y2 - oy as f32,
                label,
                color: (56, 189, 248),
                created: Instant::now(),
                ttl: Duration::from_secs(7),
            });
            if s.arrows.len() > 16 {
                s.arrows.remove(0);
            }
        }
    }

    pub fn clear_annotations(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.circles.clear();
            s.boxes.clear();
            s.arrows.clear();
            s.notes.clear();
            s.clear_cursor_effects();
            s.invalidate_caption(CaptionKind::Agent);
            s.persistent_cursor_active = false;
            s.cursor_flight_dur = Duration::ZERO;
            s.voice_listening_until = Instant::now();
            s.studio.cancel();
            s.cursor_visible = false;
            s.ai_owns_cursor = false;
            s.ai_session_active = false;
        }
        crate::cursor_cloak::restore_os_cursor_sync();
    }
}

/// Excludes or includes any Win32 window handle from screen capture (`WDA_EXCLUDEFROMCAPTURE`).
pub fn set_window_capture_excluded(hwnd_raw: isize, exclude: bool) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    unsafe {
        let hwnd = HWND(hwnd_raw as *mut _);
        let flag = if exclude {
            WDA_EXCLUDEFROMCAPTURE_FLAG
        } else {
            WDA_NONE_FLAG
        };
        SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(flag)).is_ok()
    }
}

fn parse_color_hex(s: Option<&str>) -> Option<(u8, u8, u8)> {
    let raw = s?.trim().trim_start_matches('#');
    match raw.to_ascii_lowercase().as_str() {
        "cyan" => return Some((34, 211, 238)),
        "green" | "emerald" => return Some((52, 211, 153)),
        "amber" | "yellow" => return Some((251, 191, 36)),
        "red" | "rose" => return Some((248, 113, 113)),
        "purple" | "violet" => return Some((167, 139, 250)),
        _ => {}
    }
    if raw.len() == 6 && raw.is_ascii() {
        let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
        let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
        let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
        return Some((r, g, b));
    }
    None
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, w_param, l_param)
}

fn overlay_thread(
    w: i32,
    h: i32,
    state: Arc<Mutex<OverlayState>>,
    excluded: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
) {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("QuickShotOverlayWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let (ox, oy) = crate::protocol::desktop_origin();
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("QuickShot Overlay"),
            WS_POPUP,
            ox,
            oy,
            w,
            h,
            None,
            None,
            hinstance,
            None,
        ) else {
            return;
        };

        struct Surface(HWND);
        impl Drop for Surface {
            fn drop(&mut self) {
                crate::cursor_cloak::overlay_ready(false);
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
                }
            }
        }
        let _surface = Surface(hwnd);
        // Always exclude the transparent overlay itself from screen capture!
        let ok = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(WDA_EXCLUDEFROMCAPTURE_FLAG))
            .is_ok();
        excluded.store(ok, Ordering::Relaxed);

        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return;
        }
        let old_obj = SelectObject(mem_dc, dib);
        let pixel_count = (w as usize) * (h as usize);
        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u32, pixel_count);
        let mut last_had_content = true;

        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let pt_dst = POINT { x: ox, y: oy };
        let pt_src = POINT { x: 0, y: 0 };
        let size = SIZE { cx: w, cy: h };

        let mut msg = MSG::default();
        let mut last_tick = Instant::now();
        let mut caption_check = Instant::now();
        let mut last_static_key: Option<(i32, i32, &'static str, u64, usize)> = None;
        while !stop_flag.load(Ordering::Relaxed) && crate::protocol::desktop_geometry() == (ox, oy, w, h)
        {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f32().clamp(0.001, 0.05);
            last_tick = now;
            let (has_content, did_render) = if let Ok(mut s) = state.lock() {
                // Consume handoff events under the same lock as a new cursor claim.
                let touched = crate::cursor_cloak::take_physical_mouse_touched()
                    || crate::safety::is_takeover_triggered();
                let mut need_restore_cursor = false;
                // Prune expired items
                s.circles.retain(|c| now.duration_since(c.created) < c.ttl);
                s.boxes.retain(|b| now.duration_since(b.created) < b.ttl);
                let before = s.notes.len();
                s.notes.retain(|n| n.alive(now));
                if before != s.notes.len() {last_static_key = None;}
                s.arrows.retain(|a| now.duration_since(a.created) < a.ttl);
                s.ripples
                    .retain(|r| now.duration_since(r.created) < motion::RIPPLE_LIFE);
                s.particles
                    .retain(|p| now.duration_since(p.created) < p.ttl);
                if s.caption.as_ref().is_some_and(|c| c.is_expired(now)) {
                    s.caption = None;
                }

                if touched {
                    if s.ai_owns_cursor
                        || s.ai_session_active
                        || s.persistent_cursor_active
                        || s.cursor_visible
                    {
                        need_restore_cursor = true;
                    }
                    s.ai_owns_cursor = false;
                    s.ai_session_active = false;
                    s.persistent_cursor_active = false;
                    s.clear_cursor_effects();
                    s.studio.cancel();
                    s.cursor_visible = false;
                    s.side_glow_hold_until = now;
                    s.fast_glow_fade = true;
                    if now < s.voice_listening_until {
                        s.voice_mouse_moving_until = now + Duration::from_millis(380);
                    }
                } else if s.persistent_cursor_active && s.cursor_enabled {
                    s.cursor_visible = true;
                    s.ai_owns_cursor = true;
                    crate::cursor_cloak::cloak_os_cursor();
                }

                // Listening is visual feedback only. It never owns the Windows pointer.
                // Advance AI cursor flight + frosted glass studio physics
                if s.cursor_visible {
                    if s.is_cursor_in_flight(now) {
                        let t = (now.duration_since(s.cursor_flight_start).as_secs_f64()
                            / s.cursor_flight_dur.as_secs_f64().max(0.0001))
                        .clamp(0.0, 1.0);
                        let eased = match s.cursor_easing {
                            CursorEasing::Spring => ease_spring_critically_damped(t) as f32,
                            CursorEasing::Smoothstep => ease_smoothstep(t) as f32,
                        };
                        s.cursor_current = (
                            s.cursor_from.0 + (s.cursor_to.0 - s.cursor_from.0) * eased,
                            s.cursor_from.1 + (s.cursor_to.1 - s.cursor_from.1) * eased,
                        );
                    } else if s.persistent_cursor_active {
                        let (ox, oy) = crate::executor::current_os_cursor_pos(w, h);
                        s.cursor_current = local_point((ox, oy));
                        s.cursor_to = s.cursor_current;
                        if (ox, oy) != s.last_os_pos {
                            s.last_os_pos = (ox, oy);
                            s.last_user_move = now;
                        }
                    } else {
                        s.cursor_current = s.cursor_to;
                    }

                    let target = s.cursor_current;
                    let speed = if s.cursor_motion_enabled() {
                        s.motion.advance(target, now)
                    } else {
                        0.0
                    };

                    // Use movement per 60 Hz tick so particles have the same
                    // speed threshold even when Windows skips a frame.
                    if speed > 3.5 && now.duration_since(s.last_dust_spawn) > Duration::from_millis(32) {
                        s.last_dust_spawn = now;
                        let dx = s.next_rand_signed() * 14.0;
                        let dy = s.next_rand_signed() * 14.0;
                        let cx = s.cursor_current.0;
                        let cy = s.cursor_current.1;
                        s.particles.push(GlassParticle {
                            x: cx,
                            y: cy,
                            dx,
                            dy,
                            size: 3.4,
                            created: now,
                            ttl: Duration::from_millis(380),
                        });
                        if s.particles.len() > 64 {
                            let excess = s.particles.len() - 64;
                            s.particles.drain(0..excess);
                        }
                    }

                    if !s.cursor_enabled
                        || (!s.ai_session_active
                            && !s.persistent_cursor_active
                            && now.duration_since(s.cursor_last_active) > Duration::from_secs(12))
                    {
                        s.ai_owns_cursor = false;
                        s.studio.cancel();
                        s.cursor_visible = false;
                        need_restore_cursor = true;
                    }
                } else if s.ai_owns_cursor && !s.cursor_enabled {
                    s.ai_owns_cursor = false;
                    need_restore_cursor = true;
                }

                // Smoothly ease animated bluish side-screen glow opacity
                let want_glow = s.should_show_side_glow(now);
                if want_glow {
                    s.side_glow_alpha = (s.side_glow_alpha + dt / 0.18).min(1.0);
                    s.fast_glow_fade = false;
                } else {
                    let fade_dur = if s.fast_glow_fade { 0.12 } else { 0.42 };
                    s.side_glow_alpha = (s.side_glow_alpha - dt / fade_dur).max(0.0);
                    if s.side_glow_alpha <= 0.001 {
                        s.fast_glow_fade = false;
                    }
                }

                let snapshot = s.clone();
                drop(s);
                if need_restore_cursor {
                    crate::cursor_cloak::restore_os_cursor_sync();
                }
                let mut s = snapshot;
                if now >= caption_check {
                    if let Some(caption) = s.caption.as_mut() {
                        caption_check = now + Duration::from_millis(180);
                        if caption.refresh_layout(w,h) {
                            last_static_key = None;
                            if let Ok(mut shared) = state.lock() {
                                if let Some(live) = shared.caption.as_mut().filter(|v|v.revision==caption.revision) {
                                    live.copy_layout(caption);
                                }
                            }
                        }
                    }
                }
                let active = s.has_visible_content();
                let rendered = if active {
                    let motion_settled = !s.cursor_motion_enabled() || !s.motion.moving();
                    let caption_static = s
                        .caption
                        .as_ref()
                        .is_none_or(|c| c.is_static_phase(now));
                    let cursor_static = !s.cursor_visible
                        || (s.cursor_enabled
                            && motion_settled
                            && !s.is_cursor_in_flight(now)
                            && studio::is_static(&s, now));
                    let is_static_frame = caption_static
                        && cursor_static
                        && (s.cursor_visible || s.caption.is_some() || !s.notes.is_empty())
                        && s.notes.iter().all(|n| n.settled(now))
                        && s.side_glow_alpha <= 0.005
                        && now >= s.voice_listening_until
                        && s.studio.preview(now).is_none()
                        && s.circles.is_empty()
                        && s.boxes.is_empty()
                        && s.arrows.is_empty()
                        && s.ripples.is_empty()
                        && s.particles.is_empty();
                    if is_static_frame {
                        let cap_rev = s.caption.as_ref().map_or(0, |c| c.revision);
                        let key = if s.cursor_visible {
                            (
                                s.cursor_current.0.round() as i32,
                                s.cursor_current.1.round() as i32,
                                studio::active_id(&s, now),
                                cap_rev, s.notes.len(),
                            )
                        } else {
                            (-1, -1, "caption-only", cap_rev, s.notes.len())
                        };
                        if last_static_key == Some(key) && last_had_content {
                            false
                        } else {
                            last_static_key = Some(key);
                            pixels.fill(0);
                            render_overlay(pixels, w as usize, h as usize, &s, now);
                            true
                        }
                    } else {
                        last_static_key = None;
                        pixels.fill(0);
                        render_overlay(pixels, w as usize, h as usize, &s, now);
                        true
                    }
                } else if last_had_content {
                    last_static_key = None;
                    pixels.fill(0);
                    true
                } else {
                    last_static_key = None;
                    false
                };
                (active, rendered)
            } else {
                last_static_key = None;
                (false, false)
            };

            if did_render {
                if UpdateLayeredWindow(
                    hwnd,
                    screen_dc,
                    Some(&pt_dst),
                    Some(&size),
                    mem_dc,
                    Some(&pt_src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                ).is_err(){break}
                crate::cursor_cloak::overlay_ready(true);
                last_had_content = has_content;
            }

            let (high_rate, idle_static) = state
                .lock()
                .map(|s| {
                    let hr = s.is_cursor_in_flight(now)
                        || (s.cursor_motion_enabled() && s.motion.moving())
                        || !s.ripples.is_empty()
                        || (s.persistent_cursor_active
                            && now.duration_since(s.last_user_move) < Duration::from_millis(180));
                    (hr, last_static_key.is_some() || !has_content)
                })
                .unwrap_or((false, true));
            let delay = if high_rate {
                // Include rasterization and UpdateLayeredWindow in the frame budget.
                motion::FRAME.saturating_sub(now.elapsed())
            } else if idle_static {
                Duration::from_millis(28)
            } else {
                Duration::from_millis(CAPTURE_POLL_MS.max(24))
            };
            if !delay.is_zero() { thread::sleep(delay); }
        }

        crate::cursor_cloak::restore_os_cursor_sync();
        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
}

fn render_overlay(buf: &mut [u32], w: usize, h: usize, state: &OverlayState, now: Instant) {
    let anim_secs = now.duration_since(state.anim_epoch).as_secs_f32();

    // 1. Animated bluish side-screen aurora glow (no red or box rectangle border)
    if state.side_glow_alpha > 0.005 {
        draw_side_screen_glow(buf, w, h, state.side_glow_alpha, anim_secs, state.rim_mode);
    }

    for note in &state.notes { note.paint(buf,w,h,now); }
    let mut labels = LabelLayout::new(state, now);
    // 2. Guide boxes (corner brackets + soft outline)
    for b in &state.boxes {
        let age = now.duration_since(b.created).as_secs_f32();
        let fade = ((b.ttl.as_secs_f32() - age) / 0.8).clamp(0.0, 1.0);
        let (cr, cg, cb) = b.color;
        let x0 = b.x as i32;
        let y0 = b.y as i32;
        let x1 = (b.x + b.w) as i32;
        let y1 = (b.y + b.h) as i32;
        let alpha = (230.0 * fade) as u8;
        let soft = (70.0 * fade) as u8;

        draw_line(buf, w, h, x0 as f32, y0 as f32, x1 as f32, y0 as f32, 2.0, cr, cg, cb, soft);
        draw_line(buf, w, h, x1 as f32, y0 as f32, x1 as f32, y1 as f32, 2.0, cr, cg, cb, soft);
        draw_line(buf, w, h, x1 as f32, y1 as f32, x0 as f32, y1 as f32, 2.0, cr, cg, cb, soft);
        draw_line(buf, w, h, x0 as f32, y1 as f32, x0 as f32, y0 as f32, 2.0, cr, cg, cb, soft);

        let corner = 18.0f32.min(b.w * 0.35).min(b.h * 0.35);
        // Top-left
        draw_line(buf, w, h, b.x, b.y, b.x + corner, b.y, 4.0, cr, cg, cb, alpha);
        draw_line(buf, w, h, b.x, b.y, b.x, b.y + corner, 4.0, cr, cg, cb, alpha);
        // Top-right
        draw_line(buf, w, h, b.x + b.w - corner, b.y, b.x + b.w, b.y, 4.0, cr, cg, cb, alpha);
        draw_line(buf, w, h, b.x + b.w, b.y, b.x + b.w, b.y + corner, 4.0, cr, cg, cb, alpha);
        // Bottom-left
        draw_line(buf, w, h, b.x, b.y + b.h, b.x + corner, b.y + b.h, 4.0, cr, cg, cb, alpha);
        draw_line(buf, w, h, b.x, b.y + b.h - corner, b.x, b.y + b.h, 4.0, cr, cg, cb, alpha);
        // Bottom-right
        draw_line(buf, w, h, b.x + b.w - corner, b.y + b.h, b.x + b.w, b.y + b.h, 4.0, cr, cg, cb, alpha);
        draw_line(buf, w, h, b.x + b.w, b.y + b.h - corner, b.x + b.w, b.y + b.h, 4.0, cr, cg, cb, alpha);

        if let Some(ref lbl) = b.label {
            draw_label_pill(&mut labels, buf, w, h, x0, (y0 - 28).max(8), lbl, cr, cg, cb, fade);
        }
    }

    // 3. Guide circles (pulsing double-ring)
    for c in &state.circles {
        let age = now.duration_since(c.created).as_secs_f32();
        let fade = ((c.ttl.as_secs_f32() - age) / 0.8).clamp(0.0, 1.0);
        let pulse = (age * 4.2).sin() * 5.0;
        let r_inner = (c.radius + pulse).max(12.0);
        let r_outer = r_inner + 9.0;
        let (cr, cg, cb) = c.color;
        draw_ring(buf, w, h, c.x, c.y, r_inner, 4.0, cr, cg, cb, (240.0 * fade) as u8);
        draw_ring(buf, w, h, c.x, c.y, r_outer, 2.5, cr, cg, cb, (95.0 * fade) as u8);
        if let Some(ref lbl) = c.label {
            draw_label_pill(
                &mut labels, buf,
                w,
                h,
                (c.x - 40.0).max(8.0) as i32,
                (c.y - r_outer - 28.0).max(8.0) as i32,
                lbl,
                cr,
                cg,
                cb,
                fade,
            );
        }
    }

    // 4. Guide arrows
    for a in &state.arrows {
        let age = now.duration_since(a.created).as_secs_f32();
        let fade = ((a.ttl.as_secs_f32() - age) / 0.8).clamp(0.0, 1.0);
        let (cr, cg, cb) = a.color;
        let alpha = (235.0 * fade) as u8;
        draw_line(buf, w, h, a.x1, a.y1, a.x2, a.y2, 4.0, cr, cg, cb, alpha);
        let dx = a.x2 - a.x1;
        let dy = a.y2 - a.y1;
        let len = (dx * dx + dy * dy).sqrt().max(1.0);
        let ux = dx / len;
        let uy = dy / len;
        let head_len = 22.0f32;
        let wing = 11.0f32;
        let bx = a.x2 - ux * head_len;
        let by = a.y2 - uy * head_len;
        draw_line(buf, w, h, a.x2, a.y2, bx - uy * wing, by + ux * wing, 4.0, cr, cg, cb, alpha);
        draw_line(buf, w, h, a.x2, a.y2, bx + uy * wing, by - ux * wing, 4.0, cr, cg, cb, alpha);
        if let Some(ref lbl) = a.label {
            let mx = ((a.x1 + a.x2) * 0.5) as i32;
            let my = ((a.y1 + a.y2) * 0.5 - 24.0).max(8.0) as i32;
            draw_label_pill(&mut labels, buf, w, h, mx, my, lbl, cr, cg, cb, fade);
        }
    }

    // 5. Click ripples (frosted ice-blue dual ring)
    for r in &state.ripples {
        let t = (now.saturating_duration_since(r.created).as_secs_f32()
            / motion::RIPPLE_LIFE.as_secs_f32()).clamp(0., 1.);
        let rad = 8.0 + 72.0 * t;
        let a = ((1.0 - t) * 198.0) as u8;
        let (cr, cg, cb) = r.color;
        draw_soft_disc(buf, w, h, r.x, r.y, rad, 186, 230, 253, a / 5);
        draw_ring(buf, w, h, r.x, r.y, rad, 2.0, 186, 230, 253, a);
        draw_ring(buf, w, h, r.x, r.y, rad * 0.62, 1.4, cr, cg, cb, a / 2);
    }

    // 5b. Frosted glass stardust & click-burst particles
    for p in &state.particles {
        let t = (now.duration_since(p.created).as_secs_f32() / p.ttl.as_secs_f32().max(0.001))
            .clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t).powi(2);
        let px = p.x + p.dx * ease;
        let py = p.y + p.dy * ease;
        let rad = (p.size * (1.0 - t * 0.65)).max(1.0);
        let alpha = ((1.0 - t) * 225.0) as u8;
        draw_soft_disc(buf, w, h, px, py, rad + 1.8, 125, 211, 252, alpha / 3);
        draw_soft_disc(buf, w, h, px, py, rad, 240, 249, 255, alpha);
    }

    // 6. Live voice listening cursor (listening.ani) when outside QuickShot focus
    let outside_quickshot =
        state.hud_hwnd == 0 || crate::a11y::foreground_hwnd() != state.hud_hwnd;
    if state.cursor_enabled
        && outside_quickshot
        && !crate::safety::is_takeover_triggered()
        && now < state.voice_listening_until
        && !state.ai_session_active
        && !state.is_cursor_in_flight(now)
    {
        studio::draw_voice_listening(buf, w, h, state, now);
    } else if studio::preview_pos(state, now).is_some() {
        studio::draw_preview(buf, w, h, state, now);
    } else if state.cursor_enabled && state.cursor_visible {
        draw_frosted_ai_cursor(buf, w, h, state, now, anim_secs);
    }

    // 7. Transparent live caption for agent questions, replies, and permission requests
    caption::paint_caption(buf, w, h, state, now);
}

fn draw_side_screen_glow(
    buf: &mut [u32],
    w: usize,
    h: usize,
    alpha: f32,
    anim_secs: f32,
    mode: RimMode,
) {
    const MAX_SIDE_WIDTH: usize = 68;
    let side_w = MAX_SIDE_WIDTH.min((w / 4).max(1));
    let mut horiz = [0.0f32; MAX_SIDE_WIDTH];
    let mut edge_boost = [0.0f32; MAX_SIDE_WIDTH];
    for dx in 0..side_w {
        let u = dx as f32 / side_w as f32;
        horiz[dx] = (1.0 - u).powf(2.55);
        edge_boost[dx] = (1.0 - (dx as f32 / 5.0).min(1.0)) * 0.35;
    }

    let guide_tint = mode == RimMode::GuideCyan;
    let breath = 0.84 + 0.16 * (anim_secs * 2.3).sin();
    let base_peak = 175.0 * alpha * breath;

    for y in 0..h {
        let edge_y = (y as f32).min((h - 1 - y) as f32);
        let yt = (edge_y / 72.0).clamp(0.0, 1.0);
        let v_taper = 0.25 + 0.75 * (yt * yt * (3.0 - 2.0 * yt));

        let yf = y as f32;
        let w1 = (yf * 0.0065 - anim_secs * 2.8).sin() * 0.5 + 0.5;
        let w2 = (yf * 0.0135 + anim_secs * 1.9).sin() * 0.5 + 0.5;
        let row_wave = 0.58 + 0.42 * (w1 * 0.65 + w2 * 0.35);
        let mix = (w1 * 0.7 + w2 * 0.3).clamp(0.0, 1.0);

        let (br, bg, bb) = if guide_tint {
            (
                lerp_u8(14.0, 56.0, mix),
                lerp_u8(165.0, 211.0, mix),
                lerp_u8(233.0, 248.0, mix),
            )
        } else if mix < 0.5 {
            let k = mix * 2.0;
            (
                lerp_u8(37.0, 14.0, k),
                lerp_u8(99.0, 165.0, k),
                lerp_u8(235.0, 233.0, k),
            )
        } else {
            let k = (mix - 0.5) * 2.0;
            (
                lerp_u8(14.0, 56.0, k),
                lerp_u8(165.0, 189.0, k),
                lerp_u8(233.0, 248.0, k),
            )
        };

        let row_alpha = base_peak * row_wave * v_taper;
        for dx in 0..side_w {
            let strength = (horiz[dx] + edge_boost[dx]).min(1.0);
            let a = (row_alpha * strength).round().clamp(0.0, 255.0) as u8;
            if a == 0 {
                continue;
            }
            let (r, g, b) = if dx < 4 {
                let ice = (1.0 - dx as f32 / 4.0) * 0.55;
                (
                    lerp_u8(br as f32, 186.0, ice),
                    lerp_u8(bg as f32, 230.0, ice),
                    lerp_u8(bb as f32, 253.0, ice),
                )
            } else {
                (br, bg, bb)
            };
            blend_px(buf, w, h, dx as i32, y as i32, r, g, b, a);
            blend_px(buf, w, h, (w - 1 - dx) as i32, y as i32, r, g, b, a);
        }
    }
}

#[inline]
fn lerp_u8(a: f32, b: f32, t: f32) -> u8 {
    (a + (b - a) * t).round().clamp(0.0, 255.0) as u8
}

#[allow(clippy::too_many_arguments)]
fn draw_soft_disc(
    buf: &mut [u32],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    radius: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let pad = (radius + 1.5).ceil() as i32;
    let x0 = (cx as i32 - pad).max(0);
    let x1 = (cx as i32 + pad).min(w as i32 - 1);
    let y0 = (cy as i32 - pad).max(0);
    let y1 = (cy as i32 + pad).min(h as i32 - 1);
    let r_safe = radius.max(0.5);
    for y in y0..=y1 {
        let dy = y as f32 - cy;
        for x in x0..=x1 {
            let dx = x as f32 - cx;
            let dist = dx.hypot(dy);
            if dist <= r_safe + 1.0 {
                let fall = (1.0 - (dist / (r_safe + 1.0))).clamp(0.0, 1.0);
                let pa = (a as f32 * fall * fall) as u8;
                blend_px(buf, w, h, x, y, r, g, b, pa);
            }
        }
    }
}

fn draw_sprite_transformed(
    buf: &mut [u32],
    w: usize,
    h: usize,
    sprite: &CursorSprite,
    dst_x: f32,
    dst_y: f32,
    display_size: f32,
    angle_rad: f32,
) {
    let scale = display_size / sprite.w.max(1) as f32;
    let cos_a = angle_rad.cos();
    let sin_a = angle_rad.sin();
    let inv_scale = 1.0 / scale.max(0.001);

    let (hx, hy) = sprite.hotspot;
    let sw = sprite.w as f32;
    let sh = sprite.h as f32;
    let corners = [(0.0, 0.0), (sw, 0.0), (0.0, sh), (sw, sh)];
    let mut min_x = dst_x;
    let mut max_x = dst_x;
    let mut min_y = dst_y;
    let mut max_y = dst_y;
    for (cx, cy) in corners {
        let lx = (cx - hx) * scale;
        let ly = (cy - hy) * scale;
        let sx = dst_x + lx * cos_a - ly * sin_a;
        let sy = dst_y + lx * sin_a + ly * cos_a;
        min_x = min_x.min(sx);
        max_x = max_x.max(sx);
        min_y = min_y.min(sy);
        max_y = max_y.max(sy);
    }

    let x0 = (min_x.floor() as i32 - 3).max(0);
    let x1 = (max_x.ceil() as i32 + 4).min(w as i32 - 1);
    let y0 = (min_y.floor() as i32 - 3).max(0);
    let y1 = (max_y.ceil() as i32 + 4).min(h as i32 - 1);

    for py in y0..=y1 {
        for px in x0..=x1 {
            // Subtle cool slate drop shadow at (+1.5, +2.0) for crisp glass visibility on light UI
            let sdx = px as f32 - (dst_x + 1.5);
            let sdy = py as f32 - (dst_y + 2.0);
            let su = (sdx * cos_a + sdy * sin_a) * inv_scale + hx;
            let sv = (-sdx * sin_a + sdy * cos_a) * inv_scale + hy;
            let shd = sprite.sample_bilinear(su, sv);
            if shd[3] > 8.0 {
                blend_px(buf, w, h, px, py, 12, 24, 46, (shd[3] * 0.34) as u8);
            }

            // Frosted glass sprite pixel
            let dx = px as f32 - dst_x;
            let dy = py as f32 - dst_y;
            let u = (dx * cos_a + dy * sin_a) * inv_scale + hx;
            let v = (-dx * sin_a + dy * cos_a) * inv_scale + hy;
            let p = sprite.sample_bilinear(u, v);
            if p[3] > 1.0 {
                blend_px(buf, w, h, px, py, p[0] as u8, p[1] as u8, p[2] as u8, p[3] as u8);
            }
        }
    }
}

fn draw_frosted_ai_cursor(
    buf: &mut [u32],
    w: usize,
    h: usize,
    state: &OverlayState,
    now: Instant,
    anim_secs: f32,
) {
    if !state.cursor_motion_enabled() {
        studio::paint(buf, w, h, state, now, 42., 0.);
        return;
    }
    let motion = &state.motion;
    let (hx, hy) = motion.halo;
    let (dx, dy) = motion.dot;
    let halo_r = 22.0 + (anim_secs * 3.2).sin() * 0.8;
    draw_soft_disc(buf, w, h, hx, hy, halo_r, 186, 230, 253, 38);
    draw_ring(buf, w, h, hx, hy, halo_r, 1.4, 224, 242, 254, 115);

    // Fade the bead near the hotspot so it never masks a precise click.
    // A manually pinned dot-follower ANI has its own bead.
    let separation = (dx-state.cursor_current.0).hypot(dy-state.cursor_current.1);
    let fade = ((separation - 4.) / 6.).clamp(0., 1.);
    if fade > 0. && studio::active_id(state, now) != "dot-follower" {
        draw_soft_disc(buf, w, h, dx, dy, 6.0, 240, 249, 255, (210.*fade) as u8);
        draw_ring(buf, w, h, dx, dy, 4.5, 1.0, 255, 255, 255, (220.*fade) as u8);
    }

    studio::paint(buf, w, h, state, now, 42.0 * motion.scale(), motion.tilt());
}

fn blend_px(buf: &mut [u32], w: usize, h: usize, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if a == 0 || x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let idx = (y as usize) * w + (x as usize);
    let dst = buf[idx];
    let da = ((dst >> 24) & 0xFF) as f32 / 255.0;
    let dr = ((dst >> 16) & 0xFF) as f32;
    let dg = ((dst >> 8) & 0xFF) as f32;
    let db = (dst & 0xFF) as f32;

    let sa = a as f32 / 255.0;
    let sr_p = r as f32 * sa;
    let sg_p = g as f32 * sa;
    let sb_p = b as f32 * sa;

    let inv = 1.0 - sa;
    let oa = (sa + da * inv).clamp(0.0, 1.0);
    let or_p = (sr_p + dr * inv).clamp(0.0, 255.0) as u32;
    let og_p = (sg_p + dg * inv).clamp(0.0, 255.0) as u32;
    let ob_p = (sb_p + db * inv).clamp(0.0, 255.0) as u32;
    let oa_u = (oa * 255.0).round() as u32;

    buf[idx] = (oa_u << 24) | (or_p << 16) | (og_p << 8) | ob_p;
}

fn draw_ring(
    buf: &mut [u32],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    radius: f32,
    thickness: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let half = thickness * 0.5;
    let pad = (radius + half + 2.0) as i32;
    let x0 = (cx as i32 - pad).max(0);
    let x1 = (cx as i32 + pad).min(w as i32 - 1);
    let y0 = (cy as i32 - pad).max(0);
    let y1 = (cy as i32 + pad).min(h as i32 - 1);
    for y in y0..=y1 {
        let dy = y as f32 - cy;
        for x in x0..=x1 {
            let dx = x as f32 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let edge = (dist - radius).abs();
            if edge <= half + 1.0 {
                let cov = (half + 1.0 - edge).clamp(0.0, 1.0);
                blend_px(buf, w, h, x, y, r, g, b, (a as f32 * cov) as u8);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_line(
    buf: &mut [u32],
    w: usize,
    h: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let half = thickness * 0.5;
    let pad = half + 2.0;
    let min_x = (x0.min(x1) - pad).floor().max(0.0) as i32;
    let max_x = (x0.max(x1) + pad).ceil().min(w as f32 - 1.0) as i32;
    let min_y = (y0.min(y1) - pad).floor().max(0.0) as i32;
    let max_y = (y0.max(y1) + pad).ceil().min(h as f32 - 1.0) as i32;
    let vx = x1 - x0;
    let vy = y1 - y0;
    let len_sq = (vx * vx + vy * vy).max(0.0001);

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let wx = x as f32 - x0;
            let wy = y as f32 - y0;
            let t = ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0);
            let px = x0 + t * vx;
            let py = y0 + t * vy;
            let d = ((x as f32 - px).powi(2) + (y as f32 - py).powi(2)).sqrt();
            if d <= half + 1.0 {
                let cov = (half + 1.0 - d).clamp(0.0, 1.0);
                blend_px(buf, w, h, x, y, r, g, b, (a as f32 * cov) as u8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_effects_require_live_pointer_ownership() {
        let mut s = OverlayState::new(320, 200);
        s.cursor_visible = true;
        s.rim_mode = RimMode::AiActiveBlue;
        assert!(!s.cursor_motion_enabled());
        s.ai_owns_cursor = true;
        assert!(s.cursor_motion_enabled());
        s.cursor_enabled = false;
        assert!(!s.cursor_motion_enabled());
        s.cursor_enabled = true;
        for mode in [RimMode::GuideCyan, RimMode::Hidden] {
            s.rim_mode = mode;
            assert!(!s.cursor_motion_enabled());
        }
    }

    #[test]
    fn elastic_landing_stays_on_target_and_clears_on_pause() {
        let mut s = OverlayState::new(320, 200);
        let start = Instant::now();
        s.cursor_enabled = true;
        s.cursor_visible = true;
        s.ai_owns_cursor = true;
        s.rim_mode = RimMode::AiActiveBlue;
        s.cursor_style = AiCursorStyle::Hand;
        s.motion = motion::Motion::new((12., 20.), start);
        let target = s.cursor_current;
        let now = start + motion::FRAME;
        s.motion.advance(target, now);
        s.motion.click(now);
        assert!(s.motion.tilt() > 0. && s.motion.scale() < 1.);
        let mut tilted = vec![0; 320*200];
        let mut plain = tilted.clone();
        studio::paint(&mut tilted, 320, 200, &s, now, 42., s.motion.tilt());
        studio::paint(&mut plain, 320, 200, &s, now, 42., 0.);
        assert_ne!(tilted, plain);
        assert_eq!(target, s.cursor_current);
        s.ripples.push(ClickRipple { x:target.0, y:target.1, color:(56,189,248), created:now });
        let state = Arc::new(Mutex::new(s));
        let handle = OverlayHandle {
            state: Arc::clone(&state),
            excluded_from_capture: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(false)),
        };
        handle.set_rim_mode(RimMode::Hidden);
        let s = state.lock().unwrap();
        assert!(!s.motion.moving());
        assert!(s.ripples.is_empty());
        assert_eq!(s.cursor_current, target);
    }

    #[test]
    fn side_glow_renders_edges_without_top_or_bottom_bar() {
        let w = 400usize;
        let h = 240usize;
        let mut buf = vec![0u32; w * h];
        draw_side_screen_glow(&mut buf, w, h, 1.0, 0.5, RimMode::AiActiveBlue);

        // Left & right side edges glow bluish.
        let left_mid = buf[(h / 2) * w + 2];
        let right_mid = buf[(h / 2) * w + (w - 3)];
        let center = buf[(h / 2) * w + (w / 2)];
        let top_center = buf[w / 2];
        let bottom_center = buf[(h - 1) * w + (w / 2)];

        assert!((left_mid >> 24) > 20);
        assert!((right_mid >> 24) > 20);
        assert!((left_mid & 0xFF) >= ((left_mid >> 16) & 0xFF)); // blue channel dominates
        assert_eq!(center, 0);
        assert_eq!(top_center, 0);
        assert_eq!(bottom_center, 0);
    }

    #[test]
    fn side_glow_only_triggers_when_active_or_guiding() {
        let mut s = OverlayState::new(1920, 1080);
        let now = Instant::now();
        s.rim_mode = RimMode::AiActiveBlue;
        assert!(!s.should_show_side_glow(now));
        s.ai_session_active = true;
        assert!(s.should_show_side_glow(now));
        s.ai_session_active = false;
        s.side_glow_hold_until = now + Duration::from_millis(400);
        assert!(s.should_show_side_glow(now));
        s.rim_mode = RimMode::Hidden;
        assert!(!s.should_show_side_glow(now));
    }
}

#[allow(clippy::too_many_arguments)]
// Reserve the whole cursor footprint and each arrow shaft and head.
// Try nearby rows first. Omit an annotation if no safe location fits.
struct LabelLayout<'a> {
    cursor: Option<(f32,f32)>,
    arrows: &'a [OverlayArrow],
    used: Vec<(i32,i32,i32,i32)>,
}

impl<'a> LabelLayout<'a> {
    fn new(state: &'a OverlayState, now: Instant) -> Self {
        let cursor = studio::preview_pos(state,now).or_else(||
            (state.cursor_enabled && state.cursor_visible).then_some(state.cursor_current));
        Self { cursor, arrows:&state.arrows, used:Vec::new() }
    }

    fn place(&mut self, screen:(i32,i32), anchor:(i32,i32), size:(i32,i32)) -> Option<(i32,i32)> {
        let (width,height) = size;
        let max_x = screen.0 - width - 6;
        let max_y = screen.1 - height - 6;
        if max_x < 6 || max_y < 6 { return None; }
        let (x,y) = anchor;
        for row in [0,-1,1,-2,2,-3,3,-4,4] {
            for col in [0,-width/2,-width-24,24] {
                let l = (x+col).clamp(6,max_x);
                let t = (y+row*(height+8)).clamp(6,max_y);
                let (r,b) = (l+width,t+height);
                if self.cursor.is_some_and(|(cx,cy)|
                    (l-64..=r+64).contains(&(cx as i32)) && (t-64..=b+64).contains(&(cy as i32))) {
                    continue;
                }
                if self.used.iter().any(|&(a,c,d,e)| l<d+4 && r+4>a && t<e+4 && b+4>c) { continue; }
                if self.arrows.iter().any(|a| {
                    // Intersect the segment with the label expanded by the arrow wing.
                    let mut lo = 0f32;
                    let mut hi = 1f32;
                    for (v,delta,min,max) in [(a.x1,a.x2-a.x1,l-16,r+16),(a.y1,a.y2-a.y1,t-16,b+16)] {
                        if delta.abs() < 0.001 {
                            if v < min as f32 || v > max as f32 { return false; }
                        } else {
                            let p = (min as f32-v)/delta;
                            let q = (max as f32-v)/delta;
                            lo = lo.max(p.min(q));
                            hi = hi.min(p.max(q));
                        }
                    }
                    lo <= hi
                }) { continue; }
                self.used.push((l,t,r,b));
                return Some((l,t));
            }
        }
        None
    }
}

#[test]
fn labels_clear_cursor_and_edges() {
    let mut state = OverlayState::new(640,360);
    state.cursor_visible = true;
    state.cursor_enabled = true;
    for (x,y) in [(0,0),(320,180),(639,359)] {
        state.cursor_current = (x as f32,y as f32);
        let mut layout = LabelLayout::new(&state,Instant::now());
        let (a,b) = layout.place((640,360),(x,y),(240,24)).unwrap();
        assert!(x<a-64 || x>a+304 || y<b-64 || y>b+88);
        assert!(layout.place((80,40),(x,y),(240,24)).is_none());
    }
}

fn draw_label_pill(
    layout: &mut LabelLayout<'_>,
    buf: &mut [u32],
    w: usize,
    h: usize,
    x: i32,
    y: i32,
    text: &str,
    accent_r: u8,
    accent_g: u8,
    accent_b: u8,
    fade: f32,
) {
    let clean: String = text.chars().take(28).collect();
    if clean.is_empty() {
        return;
    }
    let scale = 2i32;
    let char_w = 6 * scale;
    let pad_x = 8;
    let pad_y = 5;
    // Keep GDI out of the animation loop after the first frame of a label.
    type Mask = std::rc::Rc<(usize,usize,Vec<u8>)>;
    thread_local! {
        static LABELS: std::cell::RefCell<std::collections::VecDeque<(String, Mask)>> = Default::default();
    }
    let mask=LABELS.with(|cache|{
        let mut entries=cache.borrow_mut();
        if let Some((_,m))=entries.iter().find(|(k,_)|k==&clean){return Some(m.clone())}
        let m=std::rc::Rc::new(caption::render_mask(&clean,21,500,640,48,true)?);
        if entries.len()>=16{entries.pop_front();}
        entries.push_back((clean.clone(),m.clone()));
        Some(m)
    });
    let pill_w = mask.as_ref().map_or(clean.chars().count() as i32*char_w,|m|m.0 as i32) + pad_x * 2;
    let pill_h = mask.as_ref().map_or(7*scale,|m|m.1 as i32) + pad_y * 2;
    let Some((x0,y0)) = layout.place((w as i32,h as i32),(x,y),(pill_w,pill_h)) else { return; };

    let bg_a = (218.0 * fade) as u8;
    for py in y0..(y0 + pill_h) {
        for px in x0..(x0 + pill_w) {
            let border = px == x0 || px == x0 + pill_w - 1 || py == y0 || py == y0 + pill_h - 1;
            if border {
                blend_px(buf, w, h, px, py, accent_r, accent_g, accent_b, (210.0 * fade) as u8);
            } else {
                blend_px(buf, w, h, px, py, 10, 14, 24, bg_a);
            }
        }
    }

    if let Some(mask)=mask {
        for (i,&alpha) in mask.2.iter().enumerate(){
            if alpha!=0 {
                blend_px(buf,w,h,x0+pad_x+(i%mask.0) as i32,y0+pad_y+(i/mask.0) as i32,
                    235,245,255,(alpha as f32*fade) as u8);
            }
        }
        return;
    }
    let text_a = (250.0 * fade) as u8;
    for (ci, ch) in clean.chars().enumerate() {
        let glyph = glyph_5x7(ch);
        let gx = x0 + pad_x + (ci as i32) * char_w;
        let gy = y0 + pad_y;
        for (row_idx, row_bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (row_bits & (1 << (4 - col))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            blend_px(
                                buf,
                                w,
                                h,
                                gx + col * scale + sx,
                                gy + (row_idx as i32) * scale + sy,
                                235,
                                245,
                                255,
                                text_a,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Compact built-in 5×7 bitmap font for zero-dependency overlay pill labels.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0b00000],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        ' ' => [0; 7],
        _ => [0b00000, 0b00000, 0b01110, 0b01110, 0b01110, 0b00000, 0b00000],
    }
}

#[test]
fn guide_label_clears_diagonal_shaft_and_tip() {
    let mut state = OverlayState::new(720,480);
    let now = Instant::now();
    state.arrows.push(OverlayArrow {
        x1:100., y1:100., x2:400., y2:400., label:Some("Target".into()),
        color:(80,150,255),created:now,ttl:Duration::from_secs(1),
    });
    let mut layout = LabelLayout::new(&state,now);
    for p in [(240,240),(400,400)] {
        let (x,y) = layout.place((720,480),p,(94,24)).unwrap();
        assert!(x > y+24+30 || y > x+94+30 || x>416 || y>416);
    }
}

#[test]
fn animated_overlay_renders_with_a_stationary_hotspot() {
    let mut state = OverlayState::new(240,180);
    state.cursor_enabled = true;
    state.cursor_visible = true;
    state.cursor_style = AiCursorStyle::Busy;
    let origin = state.cursor_current;
    let mut first = vec![0;240*180];
    let mut second = first.clone();
    render_overlay(&mut first,240,180,&state,state.anim_epoch);
    render_overlay(&mut second,240,180,&state,state.anim_epoch+Duration::from_millis(300));
    assert_ne!(first,second);
    assert_eq!(origin,state.cursor_current);
}

#[test]
fn persistent_cursor_survives_end_session_until_release() {
    let state = Arc::new(Mutex::new(OverlayState::new(320, 200)));
    let handle = OverlayHandle {
        state: Arc::clone(&state),
        excluded_from_capture: Arc::new(AtomicBool::new(false)),
        stop_flag: Arc::new(AtomicBool::new(false)),
    };
    {
        let mut s = state.lock().unwrap();
        s.cursor_enabled = true;
        s.persistent_cursor_active = true;
        s.ai_session_active = true;
        s.ai_owns_cursor = true;
        s.cursor_visible = true;
        s.cursor_style = AiCursorStyle::Hand;
    }
    handle.pointer_result(true);
    handle.end_ai_cursor_session();
    {
        let s = state.lock().unwrap();
        assert!(s.persistent_cursor_active);
        assert!(s.cursor_visible);
        assert!(s.ai_owns_cursor);
        assert!(!s.ai_session_active);
        assert_eq!(s.cursor_style, AiCursorStyle::Normal);
    }
    handle.set_persistent_cursor(false);
    {
        let s = state.lock().unwrap();
        assert!(!s.persistent_cursor_active);
        assert!(!s.cursor_visible);
        assert!(!s.ai_owns_cursor);
    }
}

#[test]
fn invalid_unicode_color_is_ignored() {
    assert!(parse_color_hex(Some("aébcd")).is_none());
}

#[test]
fn stopping_recording_preserves_pending_notice() {
    let mut s = OverlayState::new(1920,1080);
    s.pending_caption = Some(CaptionKind::Notice);
    s.caption_rev = 7;
    s.invalidate_caption(CaptionKind::Recording);
    assert_eq!(s.pending_caption,Some(CaptionKind::Notice));
    assert_eq!(s.caption_rev,7);
    s.pending_caption = Some(CaptionKind::Recording);
    s.invalidate_caption(CaptionKind::Recording);
    assert!(s.pending_caption.is_none());
    assert_ne!(s.caption_rev,7);
}

#[test]
fn display_restart_keeps_overlay_preferences() {
    let mut s = OverlayState::new(1920, 1080);
    s.desktop_origin = (0, 0);
    s.rim_enabled = false;
    s.rim_mode = RimMode::GuideCyan;
    s.circles.push(OverlayCircle {
        x: 25.,
        y: 40.,
        radius: 26.,
        label: None,
        color: (0, 0, 0),
        created: Instant::now(),
        ttl: Duration::from_secs(1),
    });
    s.resize_surface((-1920, 0, 3840, 1080));
    assert_eq!(s.circles[0].x, 1945.);
    assert_eq!(s.rim_mode, RimMode::GuideCyan);
    assert!(!s.rim_enabled);
}
