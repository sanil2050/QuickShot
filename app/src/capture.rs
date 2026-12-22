use crate::protocol::{
    clamp_capture_fps, frame_send_pacing_secs, scale_to_even_max_edge, video_quality_to_jpeg,
    SpeedMode, CAPTURE_DEFAULT_FPS, CAPTURE_JPEG_MAX_DIM, CAPTURE_POLL_MS, VIDEO_QUALITY_DEFAULT,
    VIDEO_QUALITY_MAX, VIDEO_QUALITY_MIN,
};
use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, ImageEncoder};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

#[derive(Clone)]
#[allow(dead_code)]
pub struct CapturedFrame {
    pub seq: u64,
    pub jpeg_bytes: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub diff_pct: f32,
}

const PREVIEW_MAX_EDGE: u32 = 1920;
const PREVIEW_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);

pub struct PreviewFrame {
    pub seq: u64,
    pub image: egui::ColorImage,
}

pub struct CaptureConfig {
    pub enabled: AtomicBool,
    pub preview_enabled: AtomicBool,
    preview_repaint: OnceLock<egui::Context>,
    preview_handoffs: AtomicU32,
    worker: OnceLock<thread::Thread>,
    force_frame: AtomicBool,
    pub max_edge: AtomicU32,
    pub video_quality_bits: AtomicU32,
    speed_mode: Mutex<SpeedMode>,
    burst_until: Mutex<Option<Instant>>,
}

pub struct CaptureTelemetry {
    pub screen_w: u32,
    pub screen_h: u32,
    pub capture_fps: f32,
    pub preview_fps: f32,
    pub stream_fps: f32,
    pub diff_pct: f32,
    pub jpeg_kb: f32,
    pub frames_sent: u64,
    pub last_error: Option<String>,
}

pub struct ScreenCaptureService {
    config: Arc<CaptureConfig>,
    latest_jpeg: Arc<Mutex<Option<CapturedFrame>>>,
    latest_preview: Arc<Mutex<Option<PreviewFrame>>>,
    telemetry: Arc<Mutex<CaptureTelemetry>>,
    stop_flag: Arc<AtomicBool>,
    #[allow(dead_code)]
    seq_counter: Arc<AtomicU64>,
}

impl ScreenCaptureService {
    pub fn start(speed_mode: SpeedMode, max_edge: u32, video_quality: f32) -> Self {
        let clamped_q = if video_quality.is_finite() {
            video_quality.clamp(VIDEO_QUALITY_MIN, VIDEO_QUALITY_MAX)
        } else {
            VIDEO_QUALITY_DEFAULT
        };
        let config = Arc::new(CaptureConfig {
            enabled: AtomicBool::new(true),
            preview_enabled: AtomicBool::new(true),
            preview_repaint: OnceLock::new(),
            preview_handoffs: AtomicU32::new(0),
            worker: OnceLock::new(),
            force_frame: AtomicBool::new(false),
            max_edge: AtomicU32::new(max_edge.clamp(256, CAPTURE_JPEG_MAX_DIM)),
            video_quality_bits: AtomicU32::new(clamped_q.to_bits()),
            speed_mode: Mutex::new(speed_mode),
            burst_until: Mutex::new(None),
        });
        let latest_jpeg = Arc::new(Mutex::new(None));
        let latest_preview = Arc::new(Mutex::new(None));
        let telemetry = Arc::new(Mutex::new(CaptureTelemetry {
            screen_w: 1920,
            screen_h: 1080,
            capture_fps: 0.0,
            preview_fps: 0.0,
            stream_fps: 0.0,
            diff_pct: 0.0,
            jpeg_kb: 0.0,
            frames_sent: 0,
            last_error: None,
        }));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let seq_counter = Arc::new(AtomicU64::new(0));

        let cfg_clone = Arc::clone(&config);
        let jpeg_clone = Arc::clone(&latest_jpeg);
        let prev_clone = Arc::clone(&latest_preview);
        let tel_clone = Arc::clone(&telemetry);
        let stop_clone = Arc::clone(&stop_flag);
        let seq_clone = Arc::clone(&seq_counter);

        thread::Builder::new()
            .name("skydive-capture".into())
            .spawn(move || {
                capture_loop(
                    cfg_clone, jpeg_clone, prev_clone, tel_clone, stop_clone, seq_clone,
                );
            })
            .ok();

        Self {
            config,
            latest_jpeg,
            latest_preview,
            telemetry,
            stop_flag,
            seq_counter,
        }
    }

    #[allow(dead_code)]
    pub fn set_enabled(&self, enabled: bool) {
        self.config.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn set_preview_repaint(&self, ctx: egui::Context) {
        let _ = self.config.preview_repaint.set(ctx);
    }

    fn wake_worker(&self) {
        if let Some(worker) = self.config.worker.get() {
            worker.unpark();
        }
    }

    pub fn set_preview_enabled(&self, enabled: bool) {
        if self.config.preview_enabled.swap(enabled, Ordering::Relaxed) == enabled {
            return;
        }
        if enabled {
            self.wake_worker();
        } else {
            if let Ok(mut slot) = self.latest_preview.lock() {
                *slot = None;
            }
            self.config.preview_handoffs.store(0, Ordering::Relaxed);
            if let Ok(mut t) = self.telemetry.lock() {
                t.preview_fps = 0.0;
            }
        }
    }

    pub fn set_speed_mode(&self, mode: SpeedMode) {
        if let Ok(mut g) = self.config.speed_mode.lock() {
            *g = mode;
        }
    }

    pub fn set_encoding(&self, max_edge: u32, video_quality: f32) {
        let clamped_q = if video_quality.is_finite() {
            video_quality.clamp(VIDEO_QUALITY_MIN, VIDEO_QUALITY_MAX)
        } else {
            VIDEO_QUALITY_DEFAULT
        };
        self.config
            .max_edge
            .store(max_edge.clamp(256, CAPTURE_JPEG_MAX_DIM), Ordering::Relaxed);
        self.config
            .video_quality_bits
            .store(clamped_q.to_bits(), Ordering::Relaxed);
    }

    /// Triggers high-FPS burst streaming for 1.5 seconds after an action or UI change.
    pub fn trigger_burst(&self, duration: Duration) {
        if let Ok(mut g) = self.config.burst_until.lock() {
            *g = Some(Instant::now() + duration);
        }
        if !self.config.preview_enabled.load(Ordering::Relaxed) {
            self.wake_worker();
        }
    }

    /// Coalesce requests and sample *after* the request, even while minimized.
    pub fn request_fresh_frame(&self) {
        self.config.force_frame.store(true, Ordering::Release);
        self.wake_worker();
    }

    pub fn latest_jpeg(&self) -> Option<CapturedFrame> {
        self.latest_jpeg.lock().ok()?.clone()
    }

    pub fn take_preview_if_newer(&self, last_seq: u64) -> Option<PreviewFrame> {
        let mut slot = self.latest_preview.lock().ok()?;
        if slot.as_ref()?.seq <= last_seq {
            return None;
        }
        // Count only frames handed to the UI, never overwritten frames.
        self.config.preview_handoffs.fetch_add(1, Ordering::Relaxed);
        slot.take()
    }

    pub fn telemetry(&self) -> CaptureTelemetry {
        match self.telemetry.lock() {
            Ok(g) => CaptureTelemetry {
                screen_w: g.screen_w,
                screen_h: g.screen_h,
                capture_fps: g.capture_fps,
                preview_fps: g.preview_fps,
                stream_fps: g.stream_fps,
                diff_pct: g.diff_pct,
                jpeg_kb: g.jpeg_kb,
                frames_sent: g.frames_sent,
                last_error: g.last_error.clone(),
            },
            Err(_) => CaptureTelemetry {
                screen_w: 0,
                screen_h: 0,
                capture_fps: 0.0,
                preview_fps: 0.0,
                stream_fps: 0.0,
                diff_pct: 0.0,
                jpeg_kb: 0.0,
                frames_sent: 0,
                last_error: Some("Telemetry unavailable".into()),
            },
        }
    }

    pub fn screen_size(&self) -> (i32, i32) {
        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYSCREEN).max(1);
            (w, h)
        }
    }
}

impl Drop for ScreenCaptureService {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.wake_worker();
    }
}

struct JpegJob {
    rgb: Vec<u8>,
    width: usize,
    height: usize,
    quality: u8,
    diff_pct: f32,
}

fn jpeg_worker(
    inbox: std::sync::mpsc::Receiver<JpegJob>,
    latest: Arc<Mutex<Option<CapturedFrame>>>,
    telemetry: Arc<Mutex<CaptureTelemetry>>,
    seq_counter: Arc<AtomicU64>,
) {
    while let Ok(job) = inbox.recv() {
        let Ok(jpeg) = encode_jpeg(&job.rgb, job.width as u32, job.height as u32, job.quality)
        else {
            continue;
        };
        let kb = jpeg.len() as f32 / 1024.0;
        let seq = seq_counter.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut frame) = latest.lock() {
            *frame = Some(CapturedFrame {
                seq,
                jpeg_bytes: Arc::new(jpeg),
                width: job.width as u32,
                height: job.height as u32,
                diff_pct: job.diff_pct,
            });
        }
        if let Ok(mut t) = telemetry.lock() {
            t.jpeg_kb = kb;
            t.frames_sent = seq;
        }
    }
}

fn capture_loop(
    config: Arc<CaptureConfig>,
    latest_jpeg: Arc<Mutex<Option<CapturedFrame>>>,
    latest_preview: Arc<Mutex<Option<PreviewFrame>>>,
    telemetry: Arc<Mutex<CaptureTelemetry>>,
    stop_flag: Arc<AtomicBool>,
    seq_counter: Arc<AtomicU64>,
) {
    let mut prev_sample: Vec<u8> = Vec::new();
    let _ = config.worker.set(thread::current());
    let mut surface = None;
    let mut last_stream_emit = Instant::now() - Duration::from_secs(10);
    let mut next_stream_poll = Instant::now();
    let mut preview_tick = Instant::now();
    let mut was_in_burst = false;
    let mut diff_pct = 0.0;
    let mut preview_seq: u64 = 0;

    let mut stat_window_start = Instant::now();
    let mut stat_captures: u32 = 0;
    // Compress on a separate thread. At most one frame waits behind an encode,
    // so a busy machine can drop a sample instead of delaying the screen feed.
    let (jobs, inbox) = std::sync::mpsc::sync_channel::<JpegJob>(1);
    let jpeg_stats = Arc::clone(&telemetry);
    let _encoder = thread::Builder::new()
        .name("quickshot-jpeg".into())
        .spawn(move || jpeg_worker(inbox, latest_jpeg, jpeg_stats, seq_counter))
        .expect("start JPEG encoder");
    let mut last_encoded = 0;

    while !stop_flag.load(Ordering::Relaxed) {
        if !config.enabled.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(120));
            continue;
        }

        let loop_start = Instant::now();
        let speed = config
            .speed_mode
            .lock()
            .map(|g| *g)
            .unwrap_or(SpeedMode::Balanced);
        let in_burst = config
            .burst_until
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|t| Instant::now() < t)
            .unwrap_or(false);

        let stream_poll = Duration::from_millis(match (speed, in_burst) {
            (SpeedMode::Fast, true) => CAPTURE_POLL_MS * 4,
            (SpeedMode::Fast, false) => 160,
            (SpeedMode::Balanced, true) => CAPTURE_POLL_MS * 6,
            (SpeedMode::Balanced, false) => 220,
            (SpeedMode::Deliberate, true) => 150,
            (SpeedMode::Deliberate, false) => 280,
        });
        let preview = config.preview_enabled.load(Ordering::Relaxed);

        let fresh = config.force_frame.swap(false, Ordering::AcqRel);
        match capture_primary_bgra(&mut surface) {
            Ok((bgra, sw, sh)) => {
                stat_captures += 1;
                if preview && config.preview_enabled.load(Ordering::Relaxed) {
                    let image = preview_image(bgra, sw, sh);
                    if let Ok(mut slot) = latest_preview.lock() {
                        if config.preview_enabled.load(Ordering::Relaxed) {
                            preview_seq += 1;
                            *slot = Some(PreviewFrame {
                                seq: preview_seq,
                                image,
                            });
                            drop(slot);
                            if let Some(ctx) = config.preview_repaint.get() {
                                ctx.request_repaint();
                            }
                        }
                    }
                }

                // Keep the model's change sampling and JPEG rate limits independent
                // of the faster local preview. A new burst can wake an idle poll.

                if fresh
                    || !preview
                    || loop_start >= next_stream_poll
                    || (in_burst && !was_in_burst)
                {
                    next_stream_poll = loop_start + stream_poll;
                    diff_pct = compute_diff_pct(bgra, sw, sh, &mut prev_sample);
                    let active = in_burst || diff_pct >= 0.8;
                    let desired_fps = clamp_capture_fps(if active {
                        speed.burst_fps()
                    } else {
                        speed.idle_fps()
                    });
                    let (min_send_interval, jitter) =
                        frame_send_pacing_secs(desired_fps, CAPTURE_DEFAULT_FPS);
                    let min_interval = Duration::from_secs_f32(
                        (min_send_interval - jitter).max(1.0 / CAPTURE_DEFAULT_FPS),
                    );

                    // JPEG stream frame (frame-diff throttled, edge:1024 default, even dims <= 8192)
                    if fresh || last_stream_emit.elapsed() >= min_interval {
                        last_stream_emit = Instant::now();
                        let max_edge = config.max_edge.load(Ordering::Relaxed);
                        let q_mult =
                            f32::from_bits(config.video_quality_bits.load(Ordering::Relaxed));
                        let quality = video_quality_to_jpeg(q_mult);
                        let (rw, rh, rgb) = downscale_bgra_to_rgb(bgra, sw, sh, max_edge);
                        if jobs
                            .try_send(JpegJob {
                                rgb,
                                width: rw,
                                height: rh,
                                quality,
                                diff_pct,
                            })
                            .is_err()
                            && fresh
                        {
                            config.force_frame.store(true, Ordering::Release);
                        }
                    }
                }
                was_in_burst = in_burst;

                if let Ok(mut t) = telemetry.lock() {
                    t.screen_w = sw as u32;
                    t.screen_h = sh as u32;
                    t.diff_pct = diff_pct;
                    t.last_error = None;
                    let dt = stat_window_start.elapsed().as_secs_f32();
                    if dt >= 1.0 {
                        t.capture_fps = stat_captures as f32 / dt;
                        t.preview_fps =
                            config.preview_handoffs.swap(0, Ordering::Relaxed) as f32 / dt;
                        t.stream_fps = (t.frames_sent - last_encoded) as f32 / dt;
                        stat_captures = 0;
                        last_encoded = t.frames_sent;
                        stat_window_start = Instant::now();
                    }
                }
            }
            Err(err) => {
                if fresh {
                    config.force_frame.store(true, Ordering::Release);
                }
                surface = None;
                if let Ok(mut t) = telemetry.lock() {
                    t.last_error = Some(err);
                    t.preview_fps = 0.0;
                    t.capture_fps = 0.0;
                    t.stream_fps = 0.0;
                }
                thread::park_timeout(Duration::from_millis(500));
                continue;
            }
        }

        if preview {
            // Keep a steady 30 Hz deadline. Windows park_timeout can round short waits
            // to a coarse scheduler tick, reducing the preview to roughly 22 Hz.
            preview_tick += PREVIEW_INTERVAL;
            let now = Instant::now();
            if preview_tick > now {
                thread::sleep(preview_tick - now);
            } else {
                // Drop missed frames instead of racing to catch up.
                preview_tick = now;
            }
        } else {
            // Let a new action or a restored window wake the longer idle wait.
            if let Some(wait) = stream_poll.checked_sub(loop_start.elapsed()) {
                thread::park_timeout(wait);
            }
            preview_tick = Instant::now();
        }
    }
}

// Retain a top-down 32-bit DIB on the capture thread. BitBlt writes directly
// into readable memory, avoiding a bitmap allocation and GetDIBits copy per frame.
struct ScreenDib {
    width: i32,
    height: i32,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

impl ScreenDib {
    fn new(width: i32, height: i32) -> Result<Self, String> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => bitmap,
                Err(err) => {
                    let _ = DeleteDC(dc);
                    return Err(format!("CreateDIBSection failed: {}", err));
                }
            };
            let old = SelectObject(dc, bitmap);
            let surface = Self {
                width,
                height,
                dc,
                bitmap,
                old,
                bits: bits.cast(),
            };
            if bits.is_null() || old.is_invalid() {
                return Err("Cannot select capture bitmap".into());
            }
            Ok(surface)
        }
    }

    fn read(&mut self) -> Result<(&[u8], usize, usize), String> {
        let (w, h) = (self.width as usize, self.height as usize);
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err("GetDC returned invalid handle".into());
            }
            let blt = BitBlt(
                self.dc,
                0,
                0,
                self.width,
                self.height,
                screen,
                0,
                0,
                SRCCOPY,
            );
            let flushed = GdiFlush().as_bool();
            let _ = ReleaseDC(None, screen);
            if blt.is_err() || !flushed {
                return Err("Screen capture BitBlt failed".into());
            }
            // GDI has finished writing to the 4-byte-aligned 32-bpp rows. The
            // mutable borrow prevents another blit or destruction during use.
            Ok((std::slice::from_raw_parts(self.bits, w * h * 4), w, h))
        }
    }
}

impl Drop for ScreenDib {
    fn drop(&mut self) {
        unsafe {
            if !self.old.is_invalid() {
                let _ = SelectObject(self.dc, self.old);
            }
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

fn capture_primary_bgra(surface: &mut Option<ScreenDib>) -> Result<(&[u8], usize, usize), String> {
    let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if w <= 0 || h <= 0 {
        return Err("Invalid screen dimensions".into());
    }
    if surface.as_ref().map(|buf| (buf.width, buf.height)) != Some((w, h)) {
        *surface = Some(ScreenDib::new(w, h)?);
    }
    surface.as_mut().unwrap().read()
}

fn compute_diff_pct(bgra: &[u8], w: usize, h: usize, prev: &mut Vec<u8>) -> f32 {
    let step_x = (w / 64).max(1);
    let step_y = (h / 36).max(1);
    let mut cur = Vec::with_capacity(64 * 36 * 3);
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let idx = (y * w + x) * 4;
            if idx + 2 < bgra.len() {
                cur.push(bgra[idx + 2]);
                cur.push(bgra[idx + 1]);
                cur.push(bgra[idx]);
            }
            x += step_x;
        }
        y += step_y;
    }

    if prev.len() != cur.len() || cur.is_empty() {
        *prev = cur;
        return 100.0;
    }

    let mut sum: u64 = 0;
    for (a, b) in cur.iter().zip(prev.iter()) {
        sum += (*a as i32 - *b as i32).unsigned_abs() as u64;
    }
    *prev = cur;
    let avg = sum as f32 / prev.len() as f32;
    (avg / 255.0) * 100.0
}

fn downscale_bgra_to_rgb(
    bgra: &[u8],
    sw: usize,
    sh: usize,
    max_edge: u32,
) -> (usize, usize, Vec<u8>) {
    let (dw_u32, dh_u32) = scale_to_even_max_edge(sw as u32, sh as u32, max_edge);
    let dw = dw_u32 as usize;
    let dh = dh_u32 as usize;
    let mut rgb = vec![0u8; dw * dh * 3];
    for dy in 0..dh {
        let sy = (dy * sh) / dh;
        let row_off = sy * sw;
        for dx in 0..dw {
            let sx = (dx * sw) / dw;
            let src = (row_off + sx) * 4;
            let dst = (dy * dw + dx) * 3;
            rgb[dst] = bgra[src + 2];
            rgb[dst + 1] = bgra[src + 1];
            rgb[dst + 2] = bgra[src];
        }
    }
    (dw, dh, rgb)
}

fn preview_image(bgra: &[u8], sw: usize, sh: usize) -> egui::ColorImage {
    // No resampling on a 1080p display. Use an area filter for larger
    // desktops, including portrait displays, to keep thin text legible.
    let resized;
    let (pixels, size) = if sw.max(sh) > PREVIEW_MAX_EDGE as usize {
        let (w, h) = scale_to_even_max_edge(sw as u32, sh as u32, PREVIEW_MAX_EDGE);
        // thumbnail averages each channel independently. The bytes stay in
        // BGRA order until the final conversion to opaque Color32 below.
        let raw = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(sw as u32, sh as u32, bgra)
            .expect("complete 32-bit screen buffer");
        resized = image::imageops::thumbnail(&raw, w, h);
        (resized.as_raw().as_slice(), [w as usize, h as usize])
    } else {
        (bgra, [sw, sh])
    };
    egui::ColorImage {
        size,
        pixels: pixels
            .chunks_exact(4)
            .map(|p| egui::Color32::from_rgb(p[2], p[1], p[0]))
            .collect(),
    }
}

fn encode_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    let mut buf = Cursor::new(Vec::new());
    let encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    encoder
        .write_image(rgb, width, height, ColorType::Rgb8.into())
        .map_err(|e| e.to_string())?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::CAPTURE_DEFAULT_MAX_EDGE;

    #[test]
    fn preview_preserves_native_pixels_and_ignores_gdi_alpha() {
        let mut bgra = vec![0u8; 1920 * 2 * 4];
        bgra[0..4].copy_from_slice(&[0x90, 0x50, 0x20, 0]);
        bgra[4..8].copy_from_slice(&[0x11, 0x22, 0x33, 0x80]);
        let frame = preview_image(&bgra, 1920, 2);
        assert_eq!(frame.size, [1920, 2]);
        assert_eq!(frame.pixels[0].to_array(), [0x20, 0x50, 0x90, 255]);
        assert_eq!(frame.pixels[1].to_array(), [0x33, 0x22, 0x11, 255]);
    }

    #[test]
    fn larger_previews_average_fine_detail_and_cap_the_long_edge() {
        let bgra = [0u8, 0, 0, 0, 255, 255, 255, 0].repeat(3840 * 2);
        let frame = preview_image(&bgra, 3840, 4);
        assert_eq!(frame.size, [1920, 2]);
        assert!((127..=128).contains(&frame.pixels[0].r()));
        assert_eq!(preview_image(&bgra, 4, 3840).size, [2, 1920]);
    }

    #[test]
    fn test_downscale_bgra_even_dims() {
        let sw = 100usize;
        let sh = 51usize;
        let bgra = vec![0u8; sw * sh * 4];
        let (dw, dh, rgb) = downscale_bgra_to_rgb(&bgra, sw, sh, CAPTURE_DEFAULT_MAX_EDGE);
        assert_eq!(dw % 2, 0);
        assert_eq!(dh % 2, 0);
        assert!(dw <= CAPTURE_DEFAULT_MAX_EDGE as usize && dh <= CAPTURE_DEFAULT_MAX_EDGE as usize);
        assert_eq!(rgb.len(), dw * dh * 3);
    }
}

#[cfg(test)]
mod jpeg_tests {
    use super::*;

    #[test]
    fn jpeg_handoff_preserves_size_and_counts_completed_frames() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let latest = Arc::new(Mutex::new(None));
        let stats = Arc::new(Mutex::new(CaptureTelemetry {
            screen_w: 16,
            screen_h: 10,
            capture_fps: 0.,
            preview_fps: 0.,
            stream_fps: 0.,
            diff_pct: 0.,
            jpeg_kb: 0.,
            frames_sent: 0,
            last_error: None,
        }));
        tx.send(JpegJob {
            rgb: vec![129; 16 * 10 * 3],
            width: 16,
            height: 10,
            quality: 75,
            diff_pct: 2.5,
        })
        .unwrap();
        drop(tx);
        jpeg_worker(
            rx,
            Arc::clone(&latest),
            Arc::clone(&stats),
            Arc::new(AtomicU64::new(0)),
        );
        let frame = latest.lock().unwrap().take().unwrap();
        assert_eq!(frame.diff_pct, 2.5);
        assert_eq!(frame.seq, 1);
        let decoded = image::load_from_memory(&frame.jpeg_bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (16, 10));
        assert_eq!(stats.lock().unwrap().frames_sent, 1);
    }
}
