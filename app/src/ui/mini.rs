//! Use the same native window for the full workspace and the minimized floating bar.
//! This keeps the event loop alive while Windows would normally suspend drawing.
use super::*;
use egui::{pos2, vec2, Pos2, Rect, ViewportCommand as Cmd, WindowLevel};
use std::{cell::Cell, f32::consts::PI, mem::size_of};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, InvalidateRect, MonitorFromWindow,
        SetWindowRgn, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    },
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GetWindowPlacement, GetWindowRect, PostMessageW, SetWindowPlacement, SC_MINIMIZE,
            SC_RESTORE, SIZE_MINIMIZED, WINDOWPLACEMENT, WM_NCDESTROY, WM_SIZE, WM_SYSCOMMAND,
        },
    },
};

// Only an active action may move our own mini bar. Never move an approval
// dialog, another process's window or the user's intended target.
static MOVABLE_PILL: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub(super) fn movable_pill(hwnd: isize) {
    MOVABLE_PILL.store(hwnd, std::sync::atomic::Ordering::Release);
}

pub(crate) fn uncover_point(root: HWND, point: POINT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, SetWindowPos, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    let is_pill = || !root.0.is_null()
        && root.0 as isize == MOVABLE_PILL.load(std::sync::atomic::Ordering::Acquire);
    if !is_pill() { return false; }
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut rect = RECT::default();
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(root, Some(&mut pid));
        if pid != std::process::id() || GetWindowRect(root,&mut rect).is_err()
            || !GetMonitorInfoW(MonitorFromWindow(root, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool() {
            return false;
        }
        let h = rect.bottom - rect.top;
        let w = rect.right - rect.left;
        if h < 1 || w < 4*h { return false; }
        let area = monitor.rcWork;
        let dest = if point.y < area.top + (area.bottom-area.top)/2 {
            area.bottom - h - 12
        } else {area.top + 12};
        if dest < area.top || dest+h > area.bottom || (dest..dest+h).contains(&point.y) || !is_pill() {
            return false;
        }
        SetWindowPos(root,None,rect.left,dest,0,0,
            SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER).is_ok()
    }
}

const MINI_W: f32 = 372.;
const MINI_H: f32 = 58.;
const SUBCLASS_ID: usize = 1;

const BAR_PLACEHOLDER_FG: Color32 = Color32::from_rgb(220, 232, 244);
const BAR_TEXT_FG: Color32 = Color32::from_rgb(248, 251, 255);

thread_local! {
    // This thread owns the single eframe viewport. Do not mutate the UI in a window callback.
    static COLLAPSE: Cell<bool> = const { Cell::new(false) };
}

#[derive(Debug, Clone, Copy)]
struct MiniBarLayout {
    q_center: Pos2,
    q_rect: Rect,
    text_rect: Rect,
    stop_rect: Option<Rect>,
    mic_center: Pos2,
    mic_rect: Rect,
}

fn compute_mini_layout(area: Rect, busy: bool) -> MiniBarLayout {
    let q_center = pos2(area.left() + 36., area.center().y);
    let q_rect = Rect::from_min_size(area.left_top(), vec2(66., area.height()));
    let mic_center = pos2(area.right() - 36., area.center().y);
    let mic_rect = Rect::from_center_size(mic_center, vec2(44., 44.));
    let stop_rect = busy.then(|| {
        Rect::from_center_size(pos2(mic_rect.left() - 16., area.center().y), vec2(24., 24.))
    });
    let right_limit = stop_rect.map_or(mic_rect.left() - 4., |sr| sr.left() - 6.);
    let text_rect = Rect::from_min_max(
        pos2(q_rect.right() + 4., area.top() + 8.),
        pos2(right_limit.max(q_rect.right() + 44.), area.bottom() - 8.),
    );
    MiniBarLayout {
        q_center,
        q_rect,
        text_rect,
        stop_rect,
        mic_center,
        mic_rect,
    }
}

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_rgb(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    (
        lerp_f32(a.0, b.0, t),
        lerp_f32(a.1, b.1, t),
        lerp_f32(a.2, b.2, t),
    )
}

/// Samples the looping horizontal frosted glass gradient matching the reference design:
/// cyan-blue -> sapphire -> royal violet -> rose-copper -> warm amber -> dusky lavender -> wrap back to cyan-blue.
fn sample_bar_gradient(u: f32) -> (f32, f32, f32) {
    const STOPS: [(f32, (f32, f32, f32)); 7] = [
        (0.00, (66.0, 132.0, 174.0)),
        (0.18, (76.0, 134.0, 200.0)),
        (0.36, (118.0, 92.0, 184.0)),
        (0.55, (168.0, 102.0, 106.0)),
        (0.72, (166.0, 118.0, 94.0)),
        (0.86, (122.0, 112.0, 122.0)),
        (1.00, (66.0, 132.0, 174.0)),
    ];
    let x = u.rem_euclid(1.0);
    for w in STOPS.windows(2) {
        if x >= w[0].0 && x <= w[1].0 {
            let t = (x - w[0].0) / (w[1].0 - w[0].0).max(0.0001);
            // Smoothstep interpolation avoids hard color creases between stops.
            let s = t * t * (3.0 - 2.0 * t);
            return lerp_rgb(w[0].1, w[1].1, s);
        }
    }
    STOPS[0].1
}

/// Signed distance to a horizontal stadium/capsule centered inside `(0..w, 0..h)`.
fn stadium_sdf(px: f32, py: f32, w: f32, h: f32) -> f32 {
    let r = h * 0.5;
    let cy = h * 0.5;
    let x_clamped = px.clamp(r, (w - r).max(r));
    (px - x_clamped).hypot(py - cy) - r
}

/// Generates a crisp animated RGBA frosted glass gradient capsule texture with a
/// smooth subpixel anti-aliased white border inset safely inside the Win32 region clip.
fn build_gradient_bar_image(pw: usize, ph: usize, phase: f32) -> egui::ColorImage {
    let wf = pw as f32;
    let hf = ph as f32;
    let mut pixels = vec![Color32::TRANSPARENT; pw * ph];
    // Inset the white border line inside the capsule so Win32's 1-bit rounded region
    // only ever clips solid gradient background pixels, never the white stroke itself.
    let border_center_d = -2.1_f32;
    let border_half_w = 0.72_f32;

    for y in 0..ph {
        let py = y as f32 + 0.5;
        let v = py / hf;
        let top_sheen = (1.0 - (v / 0.42).clamp(0.0, 1.0)).powf(2.0) * 0.22;
        let mid_shade = (1.0 - ((v - 0.62) / 0.42).abs().clamp(0.0, 1.0)) * 0.14;
        for x in 0..pw {
            let px = x as f32 + 0.5;
            let u = px / wf;
            let d = stadium_sdf(px, py, wf, hf);
            if d > 1.0 {
                continue;
            }
            let (mut r, mut g, mut b) = sample_bar_gradient(u - phase);

            // Subtle frosted vertical glass sheen (lighter top crown, deeper mid-lower body).
            r = lerp_f32(r, 232.0, top_sheen) * (1.0 - mid_shade);
            g = lerp_f32(g, 244.0, top_sheen) * (1.0 - mid_shade);
            b = lerp_f32(b, 255.0, top_sheen) * (1.0 - mid_shade);

            // Flowing soft specular highlight near top and bottom inner rim.
            let rim_band = (1.0 - ((d - border_center_d).abs() / 5.0).clamp(0.0, 1.0)).powf(2.0);
            let top_center = (0.28 + phase * 0.35).rem_euclid(1.0);
            let bot_center = (0.64 + phase * 0.35).rem_euclid(1.0);
            let d_top = (u - top_center).abs().min(1.0 - (u - top_center).abs());
            let d_bot = (u - bot_center).abs().min(1.0 - (u - bot_center).abs());
            let top_spec = (1.0 - (d_top / 0.22).clamp(0.0, 1.0)).powf(2.0)
                * (1.0 - (v / 0.20).clamp(0.0, 1.0));
            let bot_spec = (1.0 - (d_bot / 0.24).clamp(0.0, 1.0)).powf(2.0)
                * (((v - 0.80) / 0.20).clamp(0.0, 1.0));

            let top_glow = rim_band * top_spec * 0.45;
            r = lerp_f32(r, 186.0, top_glow);
            g = lerp_f32(g, 236.0, top_glow);
            b = lerp_f32(b, 255.0, top_glow);

            let bot_glow = rim_band * bot_spec * 0.42;
            r = lerp_f32(r, 255.0, bot_glow);
            g = lerp_f32(g, 212.0, bot_glow);
            b = lerp_f32(b, 186.0, bot_glow);

            // Razor-smooth subpixel anti-aliased white border line inside the clipped edge.
            let dist_to_border = (d - border_center_d).abs();
            let border_aa = ((border_half_w + 0.85) - dist_to_border).clamp(0.0, 1.0);
            let border_mix = border_aa * border_aa * (3.0 - 2.0 * border_aa) * 0.90;
            r = lerp_f32(r, 248.0, border_mix);
            g = lerp_f32(g, 252.0, border_mix);
            b = lerp_f32(b, 255.0, border_mix);

            let cov = (0.5 - d).clamp(0.0, 1.0);
            pixels[y * pw + x] = Color32::from_rgba_unmultiplied(
                r.round().clamp(0.0, 255.0) as u8,
                g.round().clamp(0.0, 255.0) as u8,
                b.round().clamp(0.0, 255.0) as u8,
                (cov * 255.0).round() as u8,
            );
        }
    }
    egui::ColorImage {
        size: [pw, ph],
        pixels,
    }
}

fn sample_mic_gradient(u: f32) -> Color32 {
    let cyan = (76.0, 224.0, 248.0);
    let violet = (146.0, 162.0, 252.0);
    let pink = (242.0, 146.0, 214.0);
    let (r, g, b) = if u < 0.5 {
        lerp_rgb(cyan, violet, (u * 2.0).clamp(0.0, 1.0))
    } else {
        lerp_rgb(violet, pink, ((u - 0.5) * 2.0).clamp(0.0, 1.0))
    };
    Color32::from_rgb(
        r.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        b.round().clamp(0.0, 255.0) as u8,
    )
}

/// Draws a smooth cyan -> blue -> pink iridescent filled microphone icon matching the reference bar.
fn draw_gradient_mic(painter: &egui::Painter, center: Pos2, size: f32, active: bool, hovered: bool) {
    let k = size / 24.0;
    let boost = if active || hovered { 1.08 } else { 1.0 };
    let head_w = 8.4 * k * boost;
    let head_h = 13.0 * k * boost;
    let head_rect = Rect::from_center_size(pos2(center.x, center.y - 2.6 * k), vec2(head_w, head_h));
    let head_r = head_w * 0.5;

    // Subtle glow only when listening or hovered (no solid grey sticker circle at rest)
    if active {
        painter.circle_filled(
            center,
            13.0 * k,
            Color32::from_rgba_unmultiplied(72, 232, 180, 62),
        );
    } else if hovered {
        painter.circle_filled(
            center,
            12.5 * k,
            Color32::from_rgba_unmultiplied(210, 232, 255, 42),
        );
    }

    // Filled capsule head built from smooth horizontal gradient slices rounded by capsule SDF
    let slices = 12usize;
    let slice_w = head_w / slices as f32;
    let r = head_r;
    let cy_top = head_rect.top() + r;
    let cy_bot = head_rect.bottom() - r;
    for i in 0..slices {
        let u = (i as f32 + 0.5) / slices as f32;
        let sx0 = head_rect.left() + i as f32 * slice_w;
        let sx1 = sx0 + slice_w + 0.35;
        let scx = (sx0 + sx1) * 0.5 - head_rect.center().x;
        let cap_dy = (r * r - scx * scx).max(0.0).sqrt();
        let col = if active {
            sample_mic_gradient(u).lerp_to_gamma(ACCENT_EMERALD, 0.35)
        } else {
            sample_mic_gradient(u)
        };
        painter.rect_filled(
            Rect::from_min_max(pos2(sx0, cy_top - cap_dy), pos2(sx1, cy_bot + cap_dy)),
            0.0,
            col,
        );
    }
    // Glossy inner highlight on the capsule head
    painter.rect_stroke(
        head_rect,
        Rounding::same(head_r),
        Stroke::new(0.85 * k, Color32::from_rgba_unmultiplied(245, 250, 255, 190)),
    );

    // Gradient U-shaped cradle arc
    let arc_cx = center.x;
    let arc_cy = center.y - 1.4 * k;
    let arc_rx = 6.9 * k;
    let arc_ry = 6.6 * k;
    let segs = 16usize;
    let stroke_w = (1.85 * k).max(1.3);
    for i in 0..segs {
        let t0 = i as f32 / segs as f32;
        let t1 = (i + 1) as f32 / segs as f32;
        let a0 = PI * t0; // PI -> 0 sweeps bottom semicircle left->right
        let a1 = PI * t1;
        let p0 = pos2(arc_cx - arc_rx * a0.cos(), arc_cy + arc_ry * a0.sin());
        let p1 = pos2(arc_cx - arc_rx * a1.cos(), arc_cy + arc_ry * a1.sin());
        let col = if active {
            sample_mic_gradient((t0 + t1) * 0.5).lerp_to_gamma(ACCENT_EMERALD, 0.35)
        } else {
            sample_mic_gradient((t0 + t1) * 0.5)
        };
        painter.line_segment([p0, p1], Stroke::new(stroke_w, col));
    }

    // Stem & base matching the gradient
    let stem_col = if active {
        ACCENT_EMERALD
    } else {
        Color32::from_rgb(148, 174, 248)
    };
    painter.line_segment(
        [
            pos2(center.x, arc_cy + arc_ry),
            pos2(center.x, center.y + 9.2 * k),
        ],
        Stroke::new(stroke_w, stem_col),
    );
    painter.line_segment(
        [
            pos2(center.x - 4.0 * k, center.y + 9.2 * k),
            pos2(center.x, center.y + 9.2 * k),
        ],
        Stroke::new(stroke_w, sample_mic_gradient(0.28)),
    );
    painter.line_segment(
        [
            pos2(center.x, center.y + 9.2 * k),
            pos2(center.x + 4.0 * k, center.y + 9.2 * k),
        ],
        Stroke::new(stroke_w, sample_mic_gradient(0.72)),
    );
}

fn clamp_mini_rect(work: RECT, pill_w: i32, pill_h: i32, pad: i32, last: Option<POINT>) -> POINT {
    let p = last.unwrap_or(POINT {
        x: work.left + ((work.right - work.left - pill_w) / 2).max(0),
        y: work.bottom - pill_h - pad,
    });
    POINT {
        x: p.x.clamp(work.left, (work.right - pill_w).max(work.left)),
        y: p.y.clamp(work.top, (work.bottom - pill_h).max(work.top)),
    }
}

unsafe extern "system" fn on_window_message(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_SYSCOMMAND if (w.0 as u32 & 0xfff0) == SC_MINIMIZE => {
            COLLAPSE.set(true);
            let _ = InvalidateRect(hwnd, None, false);
            return LRESULT(0);
        }
        // Some shell actions minimize directly, without a system command.
        WM_SIZE if w.0 as u32 == SIZE_MINIMIZED => {
            COLLAPSE.set(true);
            let _ = PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(SC_RESTORE as usize), LPARAM(0));
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(on_window_message), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, w, l)
}

#[derive(Default)]
pub(super) struct MiniWindow {
    placement: Option<WINDOWPLACEMENT>,
    last_position: Option<POINT>,
    region_size: (i32, i32),
    gradient_tex: Option<egui::TextureHandle>,
    gradient_key: (usize, usize, u64),
}

impl MiniWindow {
    pub(super) fn install(handle: isize) -> Self {
        if handle != 0 {
            unsafe {
                let _ = SetWindowSubclass(
                    HWND(handle as *mut _),
                    Some(on_window_message),
                    SUBCLASS_ID,
                    0,
                );
            }
        }
        Self::default()
    }

    fn origin(&self, hwnd: HWND, pixels_per_point: f32) -> Option<Pos2> {
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let nearest = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !GetMonitorInfoW(nearest, &mut monitor).as_bool() {
                return None;
            }
        }
        let pill_w = (MINI_W * pixels_per_point).ceil() as i32;
        let pill_h = (MINI_H * pixels_per_point).ceil() as i32;
        let pad = (28. * pixels_per_point) as i32;
        let clamped = clamp_mini_rect(monitor.rcWork, pill_w, pill_h, pad, self.last_position);
        Some(pos2(
            clamped.x as f32 / pixels_per_point,
            clamped.y as f32 / pixels_per_point,
        ))
    }
}

impl QuickShotApp {
    pub(super) fn collapse(&mut self, ctx: &egui::Context) {
        if self.mini_pill {
            return;
        }
        let hwnd = HWND(self.hud_hwnd as *mut _);
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        self.mini.placement = unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok().map(|_| {
            if matches!(placement.showCmd, 2 | 6 | 7 | 11) {
                placement.showCmd = if placement.flags.0 & 2 != 0 { 3 } else { 1 };
            }
            placement
        });
        self.mini_pill = true;
        self.capture.set_preview_enabled(false);
        ctx.send_viewport_cmd(Cmd::Maximized(false));
        ctx.send_viewport_cmd(Cmd::MinInnerSize(Vec2::ZERO));
        ctx.send_viewport_cmd(Cmd::Decorations(false));
        ctx.send_viewport_cmd(Cmd::Resizable(false));
        ctx.send_viewport_cmd(Cmd::InnerSize(vec2(MINI_W, MINI_H)));
        if let Some(position) = self.mini.origin(hwnd, ctx.pixels_per_point()) {
            ctx.send_viewport_cmd(Cmd::OuterPosition(position));
        }
        ctx.send_viewport_cmd(Cmd::WindowLevel(WindowLevel::AlwaysOnTop));
        ctx.request_repaint();
    }

    pub(super) fn expand(&mut self, ctx: &egui::Context) {
        if !self.mini_pill {
            return;
        }
        let hwnd = HWND(self.hud_hwnd as *mut _);
        let mut r = RECT::default();
        unsafe {
            if GetWindowRect(hwnd, &mut r).is_ok() {
                self.mini.last_position = Some(POINT {
                    x: r.left,
                    y: r.top,
                });
            }
            SetWindowRgn(hwnd, None, true);
        }
        self.mini.region_size = (0, 0);
        self.mini_pill = false;
        ctx.send_viewport_cmd(Cmd::WindowLevel(if self.pending_approval.is_some() {WindowLevel::AlwaysOnTop} else {WindowLevel::Normal}));
        ctx.send_viewport_cmd(Cmd::Resizable(true));
        ctx.send_viewport_cmd(Cmd::Decorations(true));
        ctx.send_viewport_cmd(Cmd::MinInnerSize(vec2(420., 64.)));
        ctx.send_viewport_cmd(Cmd::InnerSize(WORKSPACE_SIZE));
        ctx.request_repaint();
    }

    pub(super) fn sync_window(&mut self, ctx: &egui::Context) {
        // Apply saved native placement after winit has restored decorations and resize flags.
        if !self.mini_pill {
            if let Some(placement) = self.mini.placement.take() {
                unsafe {
                    let _ = SetWindowPlacement(HWND(self.hud_hwnd as *mut _), &placement);
                }
                ctx.request_repaint();
            }
        }
        if COLLAPSE.replace(false) {
            self.collapse(ctx);
        }
    }

    pub(super) fn render_mini_pill(&mut self, ctx: &egui::Context) {
        let hwnd = HWND(self.hud_hwnd as *mut _);
        unsafe {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_ok() {
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                // Ignore the intermediate frame before the deferred resize takes effect.
                if w > 0 && h > 0 && w >= h * 4 && self.mini.region_size != (w, h) {
                    let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, h, h);
                    if !region.is_invalid() {
                        if SetWindowRgn(hwnd, region, true) != 0 {
                            // Windows takes ownership on success.
                            self.mini.region_size = (w, h);
                        } else {
                            let _ = DeleteObject(region);
                        }
                    }
                }
            }
        }

        let dpi = ctx.pixels_per_point().clamp(0.75, 4.);
        let key = (
            (MINI_W * dpi).round() as usize,
            (MINI_H * dpi).round() as usize,
            self.opened_at.elapsed().as_millis() as u64 / 100,
        );
        let bg_tex = match &mut self.mini.gradient_tex {
            Some(tex) if self.mini.gradient_key == key => tex.clone(),
            slot => {
                let image =
                    build_gradient_bar_image(key.0, key.1, (key.2 as f32 * 0.014).rem_euclid(1.));
                self.mini.gradient_key = key;
                if let Some(tex) = slot {
                    tex.set(image, egui::TextureOptions::LINEAR);
                    tex.clone()
                } else {
                    let tex =
                        ctx.load_texture("quickshot_mini_gradient", image, egui::TextureOptions::LINEAR);
                    *slot = Some(tex.clone());
                    tex
                }
            }
        };
        ctx.request_repaint_after(Duration::from_millis(100));

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::from_rgb(66, 132, 174)))
            .show(ctx, |ui| {
                let area = ui.max_rect();
                let busy = self.is_busy()
                    || self.mic.is_active()
                    || self.talking
                    || self.session_state == SessionState::Live;
                let mic_active = self.mic.is_active() || self.talking;
                let layout = compute_mini_layout(area, busy);
                let input_id = ui.id().with("mini_control_input");

                // Smoothly flowing frosted gradient capsule with baked anti-aliased white border
                egui::Image::from_texture(&bg_tex).paint_at(ui, area);

                let painter = ui.painter();

                // Transparent Sapphire Shutter Q logo directly on the left with crisp dark silhouette
                // drop shadow so the blades pop clearly over any part of the flowing gradient.
                let q_resp = ui.interact(
                    layout.q_rect,
                    ui.id().with("expand_q"),
                    egui::Sense::click_and_drag(),
                );
                q_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Restore QuickShot")
                });
                if q_resp.hovered() {
                    painter.circle_filled(
                        layout.q_center,
                        21.0,
                        Color32::from_rgba_unmultiplied(220, 245, 255, 38),
                    );
                }
                let q_size = Vec2::splat(40.0);
                egui::Image::from_texture(&self.mini_logo)
                    .tint(Color32::from_rgba_unmultiplied(6, 12, 28, 165))
                    .paint_at(
                        ui,
                        Rect::from_center_size(layout.q_center + vec2(0.8, 1.4), q_size),
                    );
                egui::Image::from_texture(&self.mini_logo)
                    .paint_at(ui, Rect::from_center_size(layout.q_center, q_size));
                let q_resp = q_resp
                    .on_hover_text("Click to expand QuickShot · Drag to move · Right-click to stop");
                if q_resp.hovered() {
                    q_resp.clone().on_hover_cursor(egui::CursorIcon::Grab);
                }

                // Centered "Control computer" command input (shows live plan status when active)
                let needs_profile = self.needs_profile();
                let plan_status = (!needs_profile)
                    .then(|| self.active_plan_pill_status())
                    .flatten();
                let hint_str = if needs_profile {
                    "Choose Chrome profile, then retry"
                } else if let Some(ref s) = plan_status {
                    s.as_str()
                } else {
                    "Control computer"
                };
                let hint_size = if plan_status.is_some() { 14.5 } else { 18.0 };
                let text_resp = ui.put(
                    layout.text_rect,
                    egui::TextEdit::singleline(&mut self.command_input)
                        .id(input_id)
                        .frame(false)
                        .margin(egui::Margin::ZERO)
                        .font(egui::FontId::proportional(18.0))
                        .text_color(BAR_TEXT_FG)
                        .hint_text(
                            RichText::new(hint_str)
                                .color(BAR_PLACEHOLDER_FG)
                                .size(hint_size),
                        )
                        .desired_width(layout.text_rect.width())
                        .min_size(layout.text_rect.size())
                        .horizontal_align(egui::Align::Center)
                        .vertical_align(egui::Align::Center),
                );
                ui.ctx().accesskit_node_builder(text_resp.id, |node| node.set_name("Control computer command input"));
                if text_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.submit_command_text(true);
                }

                // Contextual red stop button when an AI action is actively running or queued
                if let Some(stop_rect) = layout.stop_rect {
                    let stop_resp = click(ui, stop_rect, "Stop session");
                    let p = ui.painter();
                    p.circle(
                        stop_rect.center(),
                        10.5,
                        if stop_resp.hovered() {
                            ACCENT_RED
                        } else {
                            Color32::from_rgb(208, 46, 57)
                        },
                        Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 95)),
                    );
                    draw(p, Icon::Stop, stop_rect.center(), 10.5, Color32::WHITE);
                    if stop_resp.on_hover_text("Stop active session").clicked() {
                        self.emergency_stop("Stopped from QuickShot mini bar");
                    }
                }

                // Right larger iridescent gradient microphone icon inside the bar (no sticker circle)
                let mic_resp = click(ui, layout.mic_rect, "Toggle microphone");
                draw_gradient_mic(
                    ui.painter(),
                    layout.mic_center,
                    35.0,
                    mic_active,
                    mic_resp.hovered(),
                );
                if mic_resp.on_hover_text("Voice control").clicked() {
                    self.toggle_voice_input(true);
                }

                // Handle Q logo interactions last so clicking Stop/Mic never triggers expand
                if q_resp.drag_started() {
                    ctx.send_viewport_cmd(Cmd::StartDrag);
                } else if q_resp.secondary_clicked() {
                    self.emergency_stop("Stopped from QuickShot mini bar");
                } else if q_resp.clicked() {
                    self.expand(ctx);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlaps(a: Rect, b: Rect) -> bool {
        a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
    }

    #[test]
    fn mini_layout_keeps_q_input_and_controls_disjoint() {
        let area = Rect::from_min_size(pos2(0., 0.), vec2(MINI_W, MINI_H));
        for busy in [false, true] {
            let layout = compute_mini_layout(area, busy);
            assert!(area.contains_rect(layout.q_rect));
            assert!(area.contains_rect(layout.text_rect));
            assert!(area.contains_rect(layout.mic_rect));
            assert!(!overlaps(layout.q_rect, layout.text_rect));
            assert!(!overlaps(layout.text_rect, layout.mic_rect));
            assert!(!overlaps(layout.q_rect, layout.mic_rect));
            if let Some(stop) = layout.stop_rect {
                assert!(area.contains_rect(stop));
                assert!(!overlaps(stop, layout.text_rect));
                assert!(!overlaps(stop, layout.mic_rect));
            } else {
                assert!(!busy);
            }
        }
    }

    #[test]
    fn mini_origin_clamps_wide_bar_inside_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let default_pt = clamp_mini_rect(work, 372, 58, 28, None);
        assert_eq!(default_pt.x, (1920 - 372) / 2);
        assert_eq!(default_pt.y, 1032 - 58 - 28);

        let too_right = clamp_mini_rect(work, 372, 58, 28, Some(POINT { x: 1850, y: 1200 }));
        assert_eq!(too_right.x, 1920 - 372);
        assert_eq!(too_right.y, 1032 - 58);

        let too_left = clamp_mini_rect(work, 372, 58, 28, Some(POINT { x: -120, y: -40 }));
        assert_eq!(too_left.x, 0);
        assert_eq!(too_left.y, 0);
    }

    #[test]
    fn gradient_bar_renders_smooth_spectrum_and_rounded_corners() {
        let img = build_gradient_bar_image(372, 58, 0.0);
        let shifted = build_gradient_bar_image(372, 58, 0.25);
        assert_eq!(img.size, [372, 58]);
        assert_eq!(img.pixels[0].a(), 0); // outer rounded corner transparent
        let left = img.pixels[29 * 372 + 24];
        let mid = img.pixels[29 * 372 + 135];
        let warm = img.pixels[29 * 372 + 235];
        assert!(left.b() > left.r(), "left side should be cool blue");
        assert!(mid.b() > mid.g(), "center should be violet/indigo");
        assert!(warm.r() > warm.b(), "right-center should be warm peach/copper");
        assert_eq!(left.a(), 255);
        assert_eq!(mid.a(), 255);
        assert_eq!(warm.a(), 255);
        assert_ne!(img.pixels[29 * 372 + 24], shifted.pixels[29 * 372 + 24]);
    }
}
