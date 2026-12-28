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
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
};

#[derive(Clone)]
#[allow(dead_code)]
pub struct CapturedFrame {
    pub captured_at: Instant,
    pub seq: u64,
    pub jpeg_bytes: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub diff_pct: f32,
}

fn pick_fresh_frame(frame: Option<CapturedFrame>, before_seq: u64) -> Option<CapturedFrame> {
    frame.filter(|f| f.seq > before_seq)
}

const MAX_PLANNER_JPEG_BYTES: usize = 512 * 1024;

fn encode_jpeg_base64_bounded(bytes: &[u8]) -> Option<String> {
    use base64::Engine;
    if bytes.is_empty() || bytes.len() > MAX_PLANNER_JPEG_BYTES {
        return None;
    }
    Some(base64::engine::general_purpose::STANDARD.encode(bytes))
}

const PREVIEW_MAX_EDGE: u32 = 1920;
const PREVIEW_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);

pub struct PreviewFrame {
    pub captured_at: Instant,
    pub detail: Option<egui::ColorImage>,
    pub seq: u64,
    pub image: egui::ColorImage,
}

pub struct CaptureConfig {
    detail: Mutex<Option<(f32, f32, usize, usize)>>,
    region: Mutex<Option<RegionRequest>>,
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

struct RegionRequest {
    local: (i32, i32),
    geometry: (i32, i32, i32, i32),
    reply: std::sync::mpsc::SyncSender<Vec<u8>>,
}

impl RegionRequest {
    fn complete(self, pixels:&[u8], sw:usize,sh:usize){
        if self.geometry!=crate::protocol::desktop_geometry() || (sw,sh)!=(self.geometry.2 as usize,self.geometry.3 as usize){return}
        let (w,h)=(640.min(sw),360.min(sh));
        let (x,y)=self.local;
        if x<0 || y<0 || x as usize>=sw || y as usize>=sh{return}
        let left=(x as usize).saturating_sub(w/2).min(sw-w);
        let top=(y as usize).saturating_sub(h/2).min(sh-h);
        let mut rgb=Vec::with_capacity(w*h*3);
        for row in top..top+h {
            let base=(row*sw+left)*4;
            for p in pixels[base..base+w*4].chunks_exact(4){rgb.extend_from_slice(&[p[2],p[1],p[0]]);}
        }
        if let Ok(data)=encode_jpeg(&rgb,w as u32,h as u32,94){let _=self.reply.try_send(data);}
    }
}

pub struct ScreenCaptureService {
    worker: Option<thread::JoinHandle<()>>,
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
            detail: Mutex::new(None),
            region: Mutex::new(None),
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

        let worker = thread::Builder::new()
            .name("quickshot-capture".into())
            .spawn(move || {
                capture_loop(
                    cfg_clone, jpeg_clone, prev_clone, tel_clone, stop_clone, seq_clone,
                );
            })
            .ok();

        if worker.is_none() {
            if let Ok(mut t) = telemetry.lock() {
                t.last_error = Some("Cannot start capture thread".into());
            }
        }
        Self {
            worker,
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
    pub(crate) fn read_cursor_region(&self) -> Option<std::sync::mpsc::Receiver<Vec<u8>>> {
        let mut pt = windows::Win32::Foundation::POINT::default();
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.ok()?;
        let geometry = crate::protocol::desktop_geometry();
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        *self.config.region.lock().ok()? = Some(RegionRequest {
            local: (pt.x - geometry.0, pt.y - geometry.1),
            geometry,
            reply,
        });
        self.request_fresh_frame();
        Some(rx)
    }

    pub fn request_fresh_frame(&self) {
        self.config.force_frame.store(true, Ordering::Release);
        self.wake_worker();
    }

    pub fn latest_jpeg(&self) -> Option<CapturedFrame> {
        self.latest_jpeg
            .lock()
            .ok()?
            .clone()
            .filter(|f| f.captured_at.elapsed() < Duration::from_secs(3))
    }

    #[allow(dead_code)]
    pub fn capture_zoom_crop_base64(
        &self,
        x_norm: f32,
        y_norm: f32,
    ) -> Option<(String, (f32, f32, f32, f32))> {
        with_desktop_pixels(|pixels, sw, sh| {
            let (left, top, cw, ch) = compute_zoom_crop_rect(x_norm, y_norm, sw, sh);
            let mut rgb = Vec::with_capacity(cw * ch * 3);
            for row in top..top + ch {
                let base = (row * sw + left) * 4;
                for p in pixels[base..base + cw * 4].chunks_exact(4) {
                    rgb.extend_from_slice(&[p[2], p[1], p[0]]);
                }
            }
            let jpeg = encode_jpeg(&rgb, cw as u32, ch as u32, 92)?;
            let b64 = encode_jpeg_base64_bounded(&jpeg)
                .ok_or_else(|| "Zoom crop exceeded byte cap".to_string())?;
            let bounds = (
                left as f32 * 1000.0 / sw.max(1) as f32,
                top as f32 * 1000.0 / sh.max(1) as f32,
                (left + cw) as f32 * 1000.0 / sw.max(1) as f32,
                (top + ch) as f32 * 1000.0 / sh.max(1) as f32,
            );
            Ok((b64, bounds))
        })
        .ok()
    }

    pub fn latest_jpeg_base64(&self) -> Option<String> {
        let frame = match self.latest_jpeg() {
            Some(f) => f,
            None => {
                self.request_fresh_frame();
                let deadline = Instant::now() + Duration::from_millis(350);
                loop {
                    if let Some(f) = self.latest_jpeg() {
                        break f;
                    }
                    if Instant::now() >= deadline {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        };
        encode_jpeg_base64_bounded(frame.jpeg_bytes.as_slice())
    }

    pub fn fresh_jpeg_base64(&self) -> Option<String> {
        let before_seq = self.latest_jpeg().map(|f| f.seq).unwrap_or(0);
        self.request_fresh_frame();
        let deadline = Instant::now() + Duration::from_millis(450);
        let frame = loop {
            if let Some(f) = pick_fresh_frame(self.latest_jpeg(), before_seq) {
                break f;
            }
            if Instant::now() >= deadline {
                // Static screen fallback: reuse the latest fresh-enough (<3s) frame if any.
                break self.latest_jpeg()?;
            }
            thread::sleep(Duration::from_millis(25));
        };
        encode_jpeg_base64_bounded(frame.jpeg_bytes.as_slice())
    }

    pub fn request_detail(&self, point: Option<(f32, f32, usize, usize)>) {
        if let Ok(mut p) = self.config.detail.lock() {
            *p = point;
        }
    }

    pub fn take_preview_if_newer(&self, last_seq: u64) -> Option<PreviewFrame> {
        let mut slot = self.latest_preview.lock().ok()?;
        if slot.as_ref()?.captured_at.elapsed() > Duration::from_secs(1)
            || slot.as_ref()?.seq <= last_seq
        {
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
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            (w, h)
        }
    }
}

impl Drop for ScreenCaptureService {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.wake_worker();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct JpegJob {
    captured_at: Instant,
    generation: (Arc<AtomicU64>, u64),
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
            if job.generation.0.load(Ordering::Acquire)!=job.generation.1 {continue}
            *frame = Some(CapturedFrame {
                captured_at: job.captured_at,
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
    let output = latest_jpeg.clone();
    let generation = Arc::new(AtomicU64::new(0));
    let Ok(encoder) = thread::Builder::new()
        .name("quickshot-jpeg".into())
        .spawn(move || jpeg_worker(inbox, output, jpeg_stats, seq_counter))
    else {
        if let Ok(mut t) = telemetry.lock() {
            t.last_error = Some("Cannot start JPEG encoder".into());
        }
        return;
    };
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
        let region = config.region.lock().ok().and_then(|mut r| r.take());
        match capture_desktop_bgra(&mut surface) {
            Ok((bgra, sw, sh)) => {
                if let Some(request) = region {
                    request.complete(bgra, sw, sh);
                }
                stat_captures += 1;
                if preview && config.preview_enabled.load(Ordering::Relaxed) {
                    let image = preview_image(bgra, sw, sh);
                    // Optional native-resolution loupe stays local, never enters the JPEG queue.
                    let detail = config.detail.lock().ok().and_then(|p| *p).map(|(u, v, max_w, max_h)| {
                        let (w, h) = (sw.min(max_w.clamp(1,320)), sh.min(max_h.clamp(1,180)));
                        let x = ((sw as f32 * u) as usize).saturating_sub(w / 2).min(sw - w);
                        let y = ((sh as f32 * v) as usize).saturating_sub(h / 2).min(sh - h);
                        let mut pixels = Vec::with_capacity(w * h);
                        for row in y..y + h {
                            let i = (row * sw + x) * 4;
                            pixels.extend(
                                bgra[i..i + w * 4]
                                    .chunks_exact(4)
                                    .map(|p| egui::Color32::from_rgb(p[2], p[1], p[0])),
                            );
                        }
                        egui::ColorImage { size: [w, h], pixels }
                    });
                    if let Ok(mut slot) = latest_preview.lock() {
                        if config.preview_enabled.load(Ordering::Relaxed) {
                            preview_seq += 1;
                            *slot = Some(PreviewFrame {
                                captured_at: loop_start,
                                detail,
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
                                captured_at: loop_start,
                                generation: (generation.clone(), generation.load(Ordering::Acquire)),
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
                generation.fetch_add(1, Ordering::AcqRel);
                if let Ok(mut slot) = latest_jpeg.lock() {
                    *slot = None;
                }
                if let Ok(mut slot) = latest_preview.lock() {
                    *slot = None;
                }
                if let Some(ctx) = config.preview_repaint.get() {
                    ctx.request_repaint();
                }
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
    drop(jobs);
    let _ = encoder.join();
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
            let (ox, oy) = crate::protocol::desktop_origin();
            let blt = BitBlt(self.dc, 0, 0, self.width, self.height, screen, ox, oy, SRCCOPY);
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

#[derive(Debug, Clone)]
pub struct CropSnapshot {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct CropDiff {
    pub changed_pixels: usize,
    pub total_pixels: usize,
    pub changed_ratio: f32,
    pub visually_changed: bool,
}

/// Captures a small BGRA crop centered around screen point `(center_x, center_y)`.
pub fn capture_region_bgra(
    center_x: i32,
    center_y: i32,
    half_extent: i32,
) -> Result<CropSnapshot, String> {
    let half = half_extent.clamp(8, 160);
    let (ox, oy) = crate::protocol::desktop_origin();
    let (sw, sh) = unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    };
    let left = (center_x - half).clamp(ox, ox + sw - 1);
    let top = (center_y - half).clamp(oy, oy + sh - 1);
    let right = (center_x + half).clamp(left + 1, ox + sw);
    let bottom = (center_y + half).clamp(top + 1, oy + sh);
    let width = right - left;
    let height = bottom - top;
    let dib = ScreenDib::new(width, height)?;
    let byte_len = (width as usize) * (height as usize) * 4;
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("GetDC returned invalid handle".into());
        }
        let blt = BitBlt(dib.dc, 0, 0, width, height, screen, left, top, SRCCOPY);
        let flushed = GdiFlush().as_bool();
        let _ = ReleaseDC(None, screen);
        if blt.is_err() || !flushed {
            return Err("Crop capture BitBlt failed".into());
        }
        let pixels = std::slice::from_raw_parts(dib.bits, byte_len).to_vec();
        Ok(CropSnapshot {
            width: width as usize,
            height: height as usize,
            pixels,
        })
    }
}

/// Compares two same-sized BGRA crop snapshots to report whether the target region visibly changed.
pub fn compare_crops(before: &CropSnapshot, after: &CropSnapshot) -> CropDiff {
    const CHANNEL_DELTA_THRESHOLD: i32 = 16;
    const CHANGED_RATIO_THRESHOLD: f32 = 0.015;
    if before.width == 0
        || before.height == 0
        || before.width != after.width
        || before.height != after.height
        || before.pixels.len() != after.pixels.len()
        || before.pixels.len() < before.width * before.height * 4
    {
        return CropDiff {
            changed_pixels: 0,
            total_pixels: 0,
            changed_ratio: 0.0,
            visually_changed: false,
        };
    }
    let total_pixels = before.width * before.height;
    let mut changed_pixels = 0usize;
    for (a, b) in before
        .pixels
        .chunks_exact(4)
        .zip(after.pixels.chunks_exact(4))
        .take(total_pixels)
    {
        let db = (a[0] as i32 - b[0] as i32).abs();
        let dg = (a[1] as i32 - b[1] as i32).abs();
        let dr = (a[2] as i32 - b[2] as i32).abs();
        if db.max(dg).max(dr) >= CHANNEL_DELTA_THRESHOLD {
            changed_pixels += 1;
        }
    }
    let changed_ratio = changed_pixels as f32 / total_pixels as f32;
    CropDiff {
        changed_pixels,
        total_pixels,
        changed_ratio,
        visually_changed: changed_ratio >= CHANGED_RATIO_THRESHOLD,
    }
}

fn capture_desktop_bgra(surface: &mut Option<ScreenDib>) -> Result<(&[u8], usize, usize), String> {
    let w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    if w <= 0 || h <= 0 {
        return Err("Invalid screen dimensions".into());
    }
    if surface.as_ref().map(|buf| (buf.width, buf.height)) != Some((w, h)) {
        *surface = Some(ScreenDib::new(w, h)?);
    }
    surface.as_mut().unwrap().read()
}

#[allow(dead_code)]
fn compute_zoom_crop_rect(
    x_norm: f32,
    y_norm: f32,
    sw: usize,
    sh: usize,
) -> (usize, usize, usize, usize) {
    let cw = 640.min(sw).max(1);
    let ch = 360.min(sh).max(1);
    let cx = ((x_norm.clamp(0.0, 1000.0) / 1000.0) * sw as f32).round() as usize;
    let cy = ((y_norm.clamp(0.0, 1000.0) / 1000.0) * sh as f32).round() as usize;
    let left = cx.saturating_sub(cw / 2).min(sw.saturating_sub(cw));
    let top = cy.saturating_sub(ch / 2).min(sh.saturating_sub(ch));
    (left, top, cw, ch)
}

/// The frame stays in the worker and is dropped immediately after the local check.
pub(crate) fn with_desktop_pixels<T>(
    check: impl FnOnce(&[u8], usize, usize) -> Result<T, String>,
) -> Result<T, String> {
    let mut surface = None;
    let (bgra, w, h) = capture_desktop_bgra(&mut surface)?;
    check(bgra, w, h)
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
    let mut rgb = Vec::with_capacity(dw * dh * 3);
    let scaled;
    let pixels = if (sw, sh) == (dw, dh) {
        bgra
    } else {
        let raw = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(sw as u32, sh as u32, bgra)
            .expect("complete 32-bit screen buffer");
        scaled = image::imageops::thumbnail(&raw, dw_u32, dh_u32);
        scaled.as_raw().as_slice()
    };
    for p in pixels.chunks_exact(4) {
        rgb.extend_from_slice(&[p[2], p[1], p[0]]);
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
            captured_at: Instant::now(),
            generation: (Arc::new(AtomicU64::new(0)), 0),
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

    #[test]
    fn compare_crops_reports_unchanged_changed_and_mismatch() {
        let base = CropSnapshot {
            width: 10,
            height: 10,
            pixels: vec![40u8; 10 * 10 * 4],
        };
        let same = base.clone();
        let d_same = compare_crops(&base, &same);
        assert_eq!(d_same.total_pixels, 100);
        assert_eq!(d_same.changed_pixels, 0);
        assert!(!d_same.visually_changed);

        // Single pixel change (1% < 1.5% threshold) -> unchanged
        let mut tiny = base.clone();
        tiny.pixels[0] = 200;
        let d_tiny = compare_crops(&base, &tiny);
        assert_eq!(d_tiny.changed_pixels, 1);
        assert!(!d_tiny.visually_changed);

        // 5 pixels changed (5% >= 1.5% threshold) -> visually changed
        let mut changed = base.clone();
        for p in 0..5 {
            changed.pixels[p * 4] = 220;
        }
        let d_changed = compare_crops(&base, &changed);
        assert_eq!(d_changed.changed_pixels, 5);
        assert!(d_changed.visually_changed);

        // Mismatched dimensions -> safe zero diff
        let small = CropSnapshot {
            width: 4,
            height: 4,
            pixels: vec![0u8; 4 * 4 * 4],
        };
        let d_mis = compare_crops(&base, &small);
        assert_eq!(d_mis.total_pixels, 0);
        assert!(!d_mis.visually_changed);
    }

    #[test]
    fn jpeg_base64_cap_and_round_trip() {
        use base64::Engine;
        assert!(encode_jpeg_base64_bounded(&[]).is_none());
        let oversized = vec![0xFFu8; MAX_PLANNER_JPEG_BYTES + 1];
        assert!(encode_jpeg_base64_bounded(&oversized).is_none());

        let exact = vec![0xABu8; MAX_PLANNER_JPEG_BYTES];
        let b64_exact = encode_jpeg_base64_bounded(&exact).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&b64_exact)
                .unwrap(),
            exact
        );

        let sample = vec![0xFFu8, 0xD8, 0xFF, 0xE0, 0x01, 0x02, 0xFF, 0xD9];
        let b64 = encode_jpeg_base64_bounded(&sample).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&b64)
                .unwrap(),
            sample
        );
    }

    #[test]
    fn fresh_frame_selection_requires_strictly_newer_seq() {
        let mk = |seq: u64| CapturedFrame {
            captured_at: Instant::now(),
            seq,
            jpeg_bytes: Arc::new(vec![1, 2, 3]),
            width: 10,
            height: 10,
            diff_pct: 0.0,
        };
        assert!(pick_fresh_frame(None, 5).is_none());
        assert!(pick_fresh_frame(Some(mk(5)), 5).is_none());
        assert!(pick_fresh_frame(Some(mk(4)), 5).is_none());
        assert_eq!(pick_fresh_frame(Some(mk(6)), 5).unwrap().seq, 6);
        assert_eq!(pick_fresh_frame(Some(mk(1)), 0).unwrap().seq, 1);
    }
}
