use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// === Timing, capture, and audio constants ===
pub const CURSOR_SPEED_DELIBERATE_PTS_PER_SEC: f64 = 2600.0;
pub const CURSOR_SPEED_BALANCED_PTS_PER_SEC: f64 = 5200.0;
pub const CURSOR_SPEED_MIN_PTS_PER_SEC: f64 = 1.0;
pub const CURSOR_IMMEDIATE_CUTOFF_PTS_PER_SEC: f64 = 5200.0;
pub const CURSOR_LOG_SCALE_PTS: f64 = 100.0;
pub const CURSOR_LOG_REF_PTS: f64 = 600.0;
pub const CURSOR_LOG_DENOM: f64 = 1.9459101490553132; // ln(7) = log1p(600/100)
pub const CURSOR_SPRING_OMEGA: f64 = 7.0;
pub const CURSOR_SPRING_NORM: f64 = 0.9927049442755639; // 1 - 8*exp(-7)

pub const CAPTURE_DEFAULT_FPS: f32 = 60.0;
pub const CAPTURE_MIN_FPS: f32 = 0.2;
pub const CAPTURE_MAX_FPS: f32 = 1000.0;
pub const CAPTURE_POLL_MS: u64 = 16;
pub const CAPTURE_DEFAULT_MAX_EDGE: u32 = 1024;
pub const CAPTURE_EDGE_TIERS: [u32; 6] = [256, 512, 1024, 2048, 4096, 8192];
pub const CAPTURE_JPEG_MAX_DIM: u32 = 8192;
pub const VIDEO_QUALITY_DEFAULT: f32 = 1.0;
pub const VIDEO_QUALITY_MIN: f32 = 0.1;
pub const VIDEO_QUALITY_MAX: f32 = 4.0;

pub const AUDIO_DEFAULT_SAMPLE_RATE: u32 = 24_000;
#[allow(dead_code)]
pub const AUDIO_OPUS_PACKET_MS_DEFAULT: f32 = 10.0;
#[allow(dead_code)]
pub const AUDIO_OPUS_PACKET_MS_ALLOWED: [f32; 4] = [2.5, 5.0, 10.0, 20.0];
#[allow(dead_code)]
pub const AUDIO_WINDOW_SECONDS_DEFAULT: f32 = 5.0;
#[allow(dead_code)]
pub const AUDIO_WINDOW_SECONDS_MIN: f32 = 0.5;
#[allow(dead_code)]
pub const AUDIO_WINDOW_SECONDS_MAX: f32 = 30.0;
pub const MIC_VOLUME_DEFAULT: f32 = 1.0;
pub const MIC_VOLUME_MIN: f32 = 0.0;
pub const MIC_VOLUME_MAX: f32 = 2.0;
#[allow(dead_code)]
pub const QUIET_PERIOD_DEFAULT_MS: u64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrainMode {
    GeminiBrowser,
    GeminiLiveApi,
    LocalSandbox,
}

impl Default for BrainMode {
    fn default() -> Self {
        Self::GeminiBrowser
    }
}

impl BrainMode {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::GeminiBrowser => "Gemini Live (Browser)",
            Self::GeminiLiveApi => "Gemini Live API",
            Self::LocalSandbox => "Local Sandbox",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMode {
    GuideOnly,
    ActWithGuardrails,
}

impl Default for ControlMode {
    fn default() -> Self {
        Self::GuideOnly
    }
}

impl ControlMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::GuideOnly => "Guide Only",
            Self::ActWithGuardrails => "Act + Guardrails",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeedMode {
    Deliberate,
    #[serde(alias = "Default")]
    Balanced,
    #[serde(alias = "Fastest")]
    Fast,
}

impl Default for SpeedMode {
    fn default() -> Self {
        Self::Balanced
    }
}

impl SpeedMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Deliberate => "Deliberate (2600 pt/s)",
            Self::Balanced => "Balanced (5200 pt/s)",
            Self::Fast => "Fast (Instant)",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Deliberate => Self::Balanced,
            Self::Balanced => Self::Fast,
            Self::Fast => Self::Deliberate,
        }
    }

    pub fn points_per_sec(self) -> Option<f64> {
        match self {
            Self::Deliberate => Some(CURSOR_SPEED_DELIBERATE_PTS_PER_SEC),
            Self::Balanced => Some(CURSOR_SPEED_BALANCED_PTS_PER_SEC),
            Self::Fast => None,
        }
    }

    pub fn idle_fps(self) -> f32 {
        match self {
            Self::Deliberate => 1.0,
            Self::Balanced => 1.5,
            Self::Fast => 2.0,
        }
    }

    pub fn burst_fps(self) -> f32 {
        match self {
            Self::Deliberate => 5.0,
            Self::Balanced => 8.0,
            Self::Fast => 12.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorEasing {
    Spring,
    Smoothstep,
}

/// Computes cursor flight duration and easing curve for pointer glides..
pub fn cursor_flight_plan(
    dist_px: f64,
    dpi_scale: f64,
    preset: SpeedMode,
    explicit_speed: Option<f64>,
    is_dragging: bool,
) -> (Duration, CursorEasing) {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    let d_pts = dist_px.max(0.0) / scale;
    if d_pts <= 0.0 {
        return (Duration::ZERO, CursorEasing::Spring);
    }

    if let Some(raw_speed) = explicit_speed {
        let speed = if raw_speed.is_finite() {
            raw_speed.max(CURSOR_SPEED_MIN_PTS_PER_SEC)
        } else {
            CURSOR_SPEED_BALANCED_PTS_PER_SEC
        };
        if !is_dragging && speed > CURSOR_IMMEDIATE_CUTOFF_PTS_PER_SEC {
            return (Duration::ZERO, CursorEasing::Smoothstep);
        }
        let secs = d_pts / speed;
        return (
            Duration::from_secs_f64(secs.max(0.0)),
            CursorEasing::Smoothstep,
        );
    }

    let Some(speed) = preset.points_per_sec() else {
        return (Duration::ZERO, CursorEasing::Spring);
    };

    if is_dragging {
        let secs = d_pts / speed;
        return (
            Duration::from_secs_f64(secs.max(0.0)),
            CursorEasing::Smoothstep,
        );
    }

    let effective_dist =
        (d_pts / CURSOR_LOG_SCALE_PTS).ln_1p() * CURSOR_LOG_REF_PTS / CURSOR_LOG_DENOM;
    let secs = effective_dist / speed;
    (Duration::from_secs_f64(secs.max(0.0)), CursorEasing::Spring)
}

/// Critically-damped spring ease-out.
pub fn ease_spring_critically_damped(t: f64) -> f64 {
    let u = t.clamp(0.0, 1.0);
    let wt = CURSOR_SPRING_OMEGA * u;
    ((1.0 - (-wt).exp() * (1.0 + wt)) / CURSOR_SPRING_NORM).clamp(0.0, 1.0)
}

/// Cubic smoothstep ease used for drags and explicit-speed moves.
pub fn ease_smoothstep(t: f64) -> f64 {
    let u = t.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// Clamps capture frame rate to `[0.2, 1000.0]` with NaN/Inf fallback to `60.0`.
pub fn clamp_capture_fps(fps: f32) -> f32 {
    if !fps.is_finite() {
        CAPTURE_DEFAULT_FPS
    } else {
        fps.clamp(CAPTURE_MIN_FPS, CAPTURE_MAX_FPS)
    }
}

/// Effective display-capped FPS.
#[allow(dead_code)]
pub fn effective_capture_fps(configured_fps: f32, display_hz: f32) -> f32 {
    let cfg = clamp_capture_fps(configured_fps);
    let hz = if display_hz.is_finite() && display_hz > 0.0 {
        display_hz
    } else {
        CAPTURE_DEFAULT_FPS
    };
    cfg.min(CAPTURE_DEFAULT_FPS.min(hz)).floor().max(1.0)
}

/// Returns `(min_interval_secs, jitter_tolerance_secs)`.
pub fn frame_send_pacing_secs(target_fps: f32, capture_fps: f32) -> (f32, f32) {
    let tf = clamp_capture_fps(target_fps);
    let cf = clamp_capture_fps(capture_fps).max(1.0);
    (1.0 / tf, 0.5 / cf)
}

/// Scales dimensions so max edge <= `max_edge.clamp(256, 8192)`, both even and <= `8192`.
pub fn scale_to_even_max_edge(src_w: u32, src_h: u32, max_edge: u32) -> (u32, u32) {
    let sw = src_w.max(2) as f64;
    let sh = src_h.max(2) as f64;
    let edge = max_edge.clamp(256, CAPTURE_JPEG_MAX_DIM) as f64;
    let longest = sw.max(sh);
    let scale = if longest > edge { edge / longest } else { 1.0 };
    let mut dw = (sw * scale).round() as u32;
    let mut dh = (sh * scale).round() as u32;
    dw = dw.clamp(2, CAPTURE_JPEG_MAX_DIM) & !1;
    dh = dh.clamp(2, CAPTURE_JPEG_MAX_DIM) & !1;
    (dw.max(2), dh.max(2))
}

/// Maps `videoQuality` multiplier (`0.1..=4.0`, default `1.0`) to a JPEG quality (`30..=95`).
pub fn video_quality_to_jpeg(multiplier: f32) -> u8 {
    let m = if multiplier.is_finite() {
        multiplier.clamp(VIDEO_QUALITY_MIN, VIDEO_QUALITY_MAX)
    } else {
        VIDEO_QUALITY_DEFAULT
    };
    let q = if m <= 1.0 {
        30.0 + ((m - VIDEO_QUALITY_MIN) / (1.0 - VIDEO_QUALITY_MIN)) * 45.0
    } else {
        75.0 + ((m - 1.0) / (VIDEO_QUALITY_MAX - 1.0)) * 20.0
    };
    q.round().clamp(30.0, 95.0) as u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Idle,
    Live,
    PausedTakeover,
    AwaitingApproval,
}

impl SessionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Live => "Live",
            Self::PausedTakeover => "Paused · Takeover",
            Self::AwaitingApproval => "Approval Needed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ActionCommand {
    Click {
        x: f32,
        y: f32,
        #[serde(default)]
        label: Option<String>,
    },
    DoubleClick {
        x: f32,
        y: f32,
        #[serde(default)]
        label: Option<String>,
    },
    RightClick {
        x: f32,
        y: f32,
        #[serde(default)]
        label: Option<String>,
    },
    MoveCursor {
        x: f32,
        y: f32,
    },
    TypeText {
        text: String,
        #[serde(default)]
        press_enter: Option<bool>,
        #[serde(default)]
        window_id: Option<String>,
    },
    Hotkey {
        keys: Vec<String>,
        #[serde(default)]
        window_id: Option<String>,
    },
    Scroll {
        x: f32,
        y: f32,
        delta_y: i32,
    },
    ClickElement {
        element_id: usize,
    },
    ClickTarget {
        name: String,
    },
    ListWindows,
    OpenApp {
        app: String,
    },
    OpenFolder {
        path: String,
    },
    FocusWindow {
        #[serde(default)]
        window_id: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    OpenUrl {
        url: String,
    },
    NewTab,
    CloseTab,
    CloseWindow {
        #[serde(default)]
        window_id: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    BrowserSearch {
        query: String,
    },
    BatchActions {
        actions: Vec<ActionCommand>,
    },
    GuideCircle {
        x: f32,
        y: f32,
        #[serde(default)]
        radius: Option<f32>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        color: Option<String>,
    },
    GuideBox {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        color: Option<String>,
    },
    GuideArrow {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        #[serde(default)]
        label: Option<String>,
    },
    ClearOverlay,
    InspectUi,
    Stop,
}

impl ActionCommand {
    pub fn summary(&self) -> String {
        match self {
            Self::Click { x, y, label } => match label {
                Some(l) if !l.is_empty() => format!("Click \"{}\" at ({:.0}, {:.0})", l, x, y),
                _ => format!("Click at ({:.0}, {:.0})", x, y),
            },
            Self::DoubleClick { x, y, label } => match label {
                Some(l) if !l.is_empty() => {
                    format!("Double-click \"{}\" at ({:.0}, {:.0})", l, x, y)
                }
                _ => format!("Double-click at ({:.0}, {:.0})", x, y),
            },
            Self::RightClick { x, y, label } => match label {
                Some(l) if !l.is_empty() => {
                    format!("Right-click \"{}\" at ({:.0}, {:.0})", l, x, y)
                }
                _ => format!("Right-click at ({:.0}, {:.0})", x, y),
            },
            Self::MoveCursor { x, y } => format!("Move AI cursor to ({:.0}, {:.0})", x, y),
            Self::TypeText {
                text,
                press_enter,
                window_id,
            } => {
                let preview = if text.chars().nth(60).is_some() {
                    format!("{}…", text.chars().take(59).collect::<String>())
                } else {
                    text.clone()
                };
                let suffix = match window_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(id) => format!(" in {id}"),
                    None => String::new(),
                };
                if press_enter.unwrap_or(false) {
                    format!("Type \"{}\" + Enter{}", preview, suffix)
                } else {
                    format!("Type \"{}\"{}", preview, suffix)
                }
            }
            Self::Hotkey { keys, window_id } => match window_id.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(id) => format!("Hotkey {} in {}", keys.join("+"), id),
                None => format!("Hotkey {}", keys.join("+")),
            },
            Self::Scroll { x, y, delta_y } => {
                format!("Scroll {} at ({:.0}, {:.0})", delta_y, x, y)
            }
            Self::ListWindows => "List visible windows".to_string(),
            Self::OpenApp { app } => format!("Open {app}"),
            Self::OpenFolder { path } => format!("Open folder “{path}”"),
            Self::OpenUrl { url } => format!("Open {url}"),
            Self::NewTab => "Click New Tab button".to_string(),
            Self::CloseTab => "Click active tab Close button".to_string(),
            Self::CloseWindow { window_id, title } => match (
                window_id.as_deref().filter(|s| !s.trim().is_empty()),
                title.as_deref().filter(|s| !s.trim().is_empty()),
            ) {
                (Some(id), Some(t)) => format!("Click Close on “{t}” ({id})"),
                (Some(id), None) => format!("Click Close on {id}"),
                (None, Some(t)) => format!("Click Close on “{t}”"),
                (None, None) => "Click window Close button".to_string(),
            },
            Self::BrowserSearch { query } => format!("Search browser for “{query}”"),
            Self::FocusWindow { window_id, title } => match (
                window_id.as_deref().filter(|s| !s.trim().is_empty()),
                title.as_deref().filter(|s| !s.trim().is_empty()),
            ) {
                (Some(id), Some(t)) => format!("Focus window “{t}” ({id})"),
                (Some(id), None) => format!("Focus window {id}"),
                (None, Some(t)) => format!("Focus window “{t}”"),
                (None, None) => "Focus window (unspecified)".to_string(),
            },
            Self::ClickTarget { name } => format!("Click control “{name}”"),
            Self::BatchActions { actions } => format!("Run {} steps", actions.len()),
            Self::ClickElement { element_id } => format!("Click UI element #{}", element_id),
            Self::GuideCircle { x, y, label, .. } => match label {
                Some(l) if !l.is_empty() => {
                    format!("Guide circle \"{}\" at ({:.0}, {:.0})", l, x, y)
                }
                _ => format!("Guide circle at ({:.0}, {:.0})", x, y),
            },
            Self::GuideBox {
                x, y, w, h, label, ..
            } => match label {
                Some(l) if !l.is_empty() => {
                    format!("Guide box \"{}\" ({:.0},{:.0} {:.0}×{:.0})", l, x, y, w, h)
                }
                _ => format!("Guide box ({:.0},{:.0} {:.0}×{:.0})", x, y, w, h),
            },
            Self::GuideArrow {
                from_x,
                from_y,
                to_x,
                to_y,
                label,
            } => match label {
                Some(l) if !l.is_empty() => format!(
                    "Guide arrow \"{}\" ({:.0},{:.0}) → ({:.0},{:.0})",
                    l, from_x, from_y, to_x, to_y
                ),
                _ => format!(
                    "Guide arrow ({:.0},{:.0}) → ({:.0},{:.0})",
                    from_x, from_y, to_x, to_y
                ),
            },
            Self::ClearOverlay => "Clear screen overlay".to_string(),
            Self::InspectUi => "Scan foreground UI tree".to_string(),
            Self::Stop => "Emergency Stop".to_string(),
        }
    }

    pub fn is_guide_only(&self) -> bool {
        matches!(
            self,
            Self::GuideCircle { .. }
                | Self::GuideBox { .. }
                | Self::GuideArrow { .. }
                | Self::ClearOverlay
                | Self::InspectUi
                | Self::ListWindows
                | Self::MoveCursor { .. }
                | Self::Stop
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowIdentity {
    pub window_id: String,
    pub hwnd: isize,
    pub pid: u32,
    pub create_time: u64,
    pub process: String,
    pub title: String,
    pub is_foreground: bool,
}

impl WindowIdentity {
    pub fn encode_id(hwnd: isize, pid: u32, create_time: u64) -> String {
        format!("w:{:x}:{}:{:x}", hwnd as usize, pid, create_time)
    }

    pub fn parse_id(raw: &str) -> Option<(isize, u32, u64)> {
        let trimmed = raw.trim();
        let mut parts = trimmed.split(':');
        if parts.next()? != "w" {
            return None;
        }
        let hwnd_raw = parts.next()?;
        let pid_raw = parts.next()?;
        let ctime_raw = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let hwnd_u = usize::from_str_radix(hwnd_raw, 16).ok()?;
        let pid = pid_raw.parse::<u32>().ok()?;
        let ctime = u64::from_str_radix(ctime_raw, 16).ok()?;
        if hwnd_u == 0 || pid == 0 {
            return None;
        }
        Some((hwnd_u as isize, pid, ctime))
    }
}

#[derive(Debug, Clone)]
pub struct TraceTimestamps {
    pub trace_id: u64,
    pub action: String,
    pub source: String,
    pub t0: Instant,
    pub t1_ws_send: Option<Instant>,
    pub t2_gemini_call: Option<Instant>,
    pub t3_dispatch_start: Option<Instant>,
    pub t4_os_accepted: Option<Instant>,
    pub completed: Option<Instant>,
    pub step_end_ms: Vec<f64>,
    pub t5_verified: Option<Instant>,
    pub t6_reply_sent: Option<Instant>,
    pub t7_confirm_start: Option<Instant>,
}

impl TraceTimestamps {
    pub fn new(trace_id: u64, source: impl Into<String>, action: impl Into<String>, t0: Instant) -> Self {
        Self {
            trace_id,
            action: action.into(),
            source: source.into(),
            t0,
            t1_ws_send: None,
            t2_gemini_call: None,
            t3_dispatch_start: None,
            t4_os_accepted: None,
            completed: None,
            step_end_ms: Vec::new(),
            t5_verified: None,
            t6_reply_sent: None,
            t7_confirm_start: None,
        }
    }

    fn delta_ms(start: Option<Instant>, end: Option<Instant>) -> Option<f64> {
        let (s, e) = (start?, end?);
        Some(e.saturating_duration_since(s).as_secs_f64() * 1000.0)
    }

    pub fn to_trace(&self, ok: bool) -> LatencyTrace {
        let end = self.completed.unwrap_or(self.t0);
        LatencyTrace {
            trace_id: self.trace_id,
            action: self.action.clone(),
            source: self.source.clone(),
            ok,
            t0_to_t1_ws_send_ms: Self::delta_ms(Some(self.t0), self.t1_ws_send),
            t1_to_t2_gemini_call_ms: Self::delta_ms(self.t1_ws_send, self.t2_gemini_call),
            t2_to_t3_dispatch_ms: Self::delta_ms(self.t2_gemini_call, self.t3_dispatch_start),
            t3_to_t4_os_accept_ms: Self::delta_ms(self.t3_dispatch_start, self.t4_os_accepted),
            t4_to_t5_verify_ms: Self::delta_ms(self.t4_os_accepted, self.t5_verified),
            t5_to_t6_reply_ms: Self::delta_ms(self.t5_verified, self.t6_reply_sent),
            t6_to_t7_confirm_ms: Self::delta_ms(self.t6_reply_sent, self.t7_confirm_start),
            total_to_verified_ms: Self::delta_ms(Some(self.t0),self.t5_verified),
            total_to_completed_ms: end.saturating_duration_since(self.t0).as_secs_f64()*1000.,
            total_to_reply_ms: Self::delta_ms(Some(self.t0),self.t6_reply_sent),
            step_end_ms: self.step_end_ms.clone(),
            total_with_confirm_ms: Self::delta_ms(Some(self.t0), self.t7_confirm_start),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LatencyTrace {
    pub trace_id: u64,
    pub action: String,
    pub source: String,
    pub ok: bool,
    pub t0_to_t1_ws_send_ms: Option<f64>,
    pub t1_to_t2_gemini_call_ms: Option<f64>,
    pub t2_to_t3_dispatch_ms: Option<f64>,
    pub t3_to_t4_os_accept_ms: Option<f64>,
    pub t4_to_t5_verify_ms: Option<f64>,
    pub t5_to_t6_reply_ms: Option<f64>,
    pub t6_to_t7_confirm_ms: Option<f64>,
    pub total_to_verified_ms: Option<f64>,
    pub total_to_completed_ms: f64,
    pub total_to_reply_ms: Option<f64>,
    pub step_end_ms: Vec<f64>,
    pub total_with_confirm_ms: Option<f64>,
}

impl LatencyTrace {
    pub fn format_summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(v) = self.t0_to_t1_ws_send_ms {
            parts.push(format!("ws={v:.1}ms"));
        }
        if let Some(v) = self.t1_to_t2_gemini_call_ms {
            parts.push(format!("gemini={v:.1}ms"));
        }
        if let Some(v) = self.t2_to_t3_dispatch_ms {
            parts.push(format!("dispatch={v:.1}ms"));
        }
        if let Some(v) = self.t3_to_t4_os_accept_ms {
            parts.push(format!("os={v:.1}ms"));
        }
        if let Some(v) = self.t4_to_t5_verify_ms {
            parts.push(format!("verify={v:.1}ms"));
        }
        if let Some(v) = self.t5_to_t6_reply_ms {
            parts.push(format!("reply={v:.1}ms"));
        }
        if let Some(v) = self.t6_to_t7_confirm_ms {
            parts.push(format!("confirm={v:.1}ms"));
        }
        let status = if self.ok { "ok" } else { "err" };
        let mut total = format!("done={:.1}ms",self.total_to_completed_ms);
        if let Some(v)=self.total_to_verified_ms {total.push_str(&format!(" verified={v:.1}ms"));}
        if let Some(v)=self.total_to_reply_ms {total.push_str(&format!(" sent={v:.1}ms"));}
        if let Some(v)=self.total_with_confirm_ms {total.push_str(&format!(" output={v:.1}ms"));}
        format!(
            "Latency #{} [{} · {}] {} ({})",
            self.trace_id,
            self.action,
            status,
            total,
            parts.join(", ")
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiElement {
    pub id: usize,
    pub role: String,
    pub name: String,
    /// Normalized 0..=1000 coordinates
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl UiElement {
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskLevel {
    Safe,
    Caution,
    HighRisk,
}

#[derive(Debug, Clone)]
pub struct RiskAssessment {
    pub level: RiskLevel,
    pub reason: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PendingApproval {
    pub id: u64,
    pub command: ActionCommand,
    pub summary: String,
    pub reason: String,
    pub target_window: String,
    pub created_label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityKind {
    Info,
    Guide,
    Action,
    Warning,
    Safety,
    Error,
}

#[derive(Debug, Clone)]
pub struct ActivityEntry {
    pub time: String,
    pub source: String,
    pub message: String,
    pub kind: ActivityKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub brain_mode: BrainMode,
    pub control_mode: ControlMode,
    pub speed_mode: SpeedMode,
    pub gemini_api_key: String,
    pub gemini_model: String,
    pub dual_model_mode: bool,
    pub push_to_talk: bool,
    #[serde(alias = "capture_width")]
    pub capture_max_edge: u32,
    pub video_quality: f32,
    pub microphone_volume: f32,
    pub confirm_risky_actions: bool,
    pub physical_mouse_takeover: bool,
    pub double_esc_kill_switch: bool,
    pub show_ai_cursor: bool,
    pub show_screen_rim: bool,
    pub hide_hud_from_capture: bool,
    pub auto_scan_ui: bool,
    #[serde(default)]
    pub config_version: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            brain_mode: BrainMode::GeminiBrowser,
            control_mode: ControlMode::GuideOnly,
            speed_mode: SpeedMode::Balanced,
            gemini_api_key: String::new(),
            gemini_model: "models/gemini-live-1".to_string(),
            dual_model_mode: false,
            push_to_talk: false,
            capture_max_edge: CAPTURE_DEFAULT_MAX_EDGE,
            video_quality: VIDEO_QUALITY_DEFAULT,
            microphone_volume: MIC_VOLUME_DEFAULT,
            confirm_risky_actions: true,
            physical_mouse_takeover: false,
            double_esc_kill_switch: true,
            show_ai_cursor: true,
            show_screen_rim: true,
            hide_hud_from_capture: false,
            auto_scan_ui: false,
            config_version: 2,
        }
    }
}

impl AppConfig {
    fn config_path() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(appdata).join("Skydive").join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        if cfg.gemini_model.trim() == "models/gemini-2.5-flash-native-audio-preview-09-2025" {
            cfg.gemini_model = Self::default().gemini_model;
        }
        if cfg.config_version < 2 {
            // Double-Escape is now the default handoff trigger; migrate legacy configs once.
            cfg.physical_mouse_takeover = false;
            cfg.config_version = 2;
            cfg.save();
        }
        cfg
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

/// Maps normalized 0..=1000 coordinates to logical/physical screen pixel coordinates.
pub fn norm_to_screen(x: f32, y: f32, screen_w: i32, screen_h: i32) -> (i32, i32) {
    let w = screen_w.max(1) as f32;
    let h = screen_h.max(1) as f32;
    let nx = x.clamp(0.0, 1000.0) / 1000.0;
    let ny = y.clamp(0.0, 1000.0) / 1000.0;
    let px = (nx * (w - 1.0)).round() as i32;
    let py = (ny * (h - 1.0)).round() as i32;
    (px, py)
}

/// Parses raw JSON, `[SKYDIVE:{...}]` inline tags inside prose, or shorthand text commands.
pub fn parse_skydive_commands(text: &str) -> Vec<ActionCommand> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    // 1. Direct JSON object
    if trimmed.starts_with('{') {
        if let Ok(cmd) = serde_json::from_str::<ActionCommand>(trimmed) {
            return vec![cmd];
        }
    }

    // 2. Direct JSON array
    if trimmed.starts_with('[') && !trimmed.starts_with("[SKYDIVE:") {
        if let Ok(cmds) = serde_json::from_str::<Vec<ActionCommand>>(trimmed) {
            return cmds;
        }
    }

    // 3. Inline [SKYDIVE:{...}] tags inside Gemini prose
    let mut found = Vec::new();
    let mut rest = trimmed;
    while let Some(start) = rest.find("[SKYDIVE:") {
        let after_tag = &rest[start + "[SKYDIVE:".len()..];
        let after_ws = after_tag.trim_start();
        if after_ws.starts_with('{') {
            if let Some(end_brace) = find_matching_brace(after_ws) {
                let json_slice = &after_ws[..=end_brace];
                if let Ok(cmd) = serde_json::from_str::<ActionCommand>(json_slice) {
                    found.push(cmd);
                }
                rest = &after_ws[end_brace + 1..];
                continue;
            }
        }
        rest = after_tag;
    }
    if !found.is_empty() {
        return found;
    }

    // 4. Friendly shorthand typed commands
    if let Some(cmd) = parse_shorthand_command(trimmed) {
        return vec![cmd];
    }

    Vec::new()
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    for (i, ch) in s.char_indices() {
        if in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_shorthand_command(input: &str) -> Option<ActionCommand> {
    let lower = input.to_ascii_lowercase();
    let mut parts = input.split_whitespace();
    let verb = parts.next()?.to_ascii_lowercase();

    match verb.as_str() {
        "circle" | "guide_circle" => {
            let x = parts.next()?.parse::<f32>().ok()?;
            let y = parts.next()?.parse::<f32>().ok()?;
            let label = collect_rest(parts);
            Some(ActionCommand::GuideCircle {
                x,
                y,
                radius: Some(46.0),
                label: if label.is_empty() { None } else { Some(label) },
                color: None,
            })
        }
        "box" | "guide_box" => {
            let x = parts.next()?.parse::<f32>().ok()?;
            let y = parts.next()?.parse::<f32>().ok()?;
            let w = parts.next()?.parse::<f32>().ok()?;
            let h = parts.next()?.parse::<f32>().ok()?;
            let label = collect_rest(parts);
            Some(ActionCommand::GuideBox {
                x,
                y,
                w,
                h,
                label: if label.is_empty() { None } else { Some(label) },
                color: None,
            })
        }
        "arrow" | "guide_arrow" => {
            let from_x = parts.next()?.parse::<f32>().ok()?;
            let from_y = parts.next()?.parse::<f32>().ok()?;
            let to_x = parts.next()?.parse::<f32>().ok()?;
            let to_y = parts.next()?.parse::<f32>().ok()?;
            let label = collect_rest(parts);
            Some(ActionCommand::GuideArrow {
                from_x,
                from_y,
                to_x,
                to_y,
                label: if label.is_empty() { None } else { Some(label) },
            })
        }
        "click" => {
            let x = parts.next()?.parse::<f32>().ok()?;
            let y = parts.next()?.parse::<f32>().ok()?;
            let label = collect_rest(parts);
            Some(ActionCommand::Click {
                x,
                y,
                label: if label.is_empty() { None } else { Some(label) },
            })
        }
        "double_click" | "dblclick" => {
            let x = parts.next()?.parse::<f32>().ok()?;
            let y = parts.next()?.parse::<f32>().ok()?;
            let label = collect_rest(parts);
            Some(ActionCommand::DoubleClick {
                x,
                y,
                label: if label.is_empty() { None } else { Some(label) },
            })
        }
        "right_click" | "rclick" => {
            let x = parts.next()?.parse::<f32>().ok()?;
            let y = parts.next()?.parse::<f32>().ok()?;
            let label = collect_rest(parts);
            Some(ActionCommand::RightClick {
                x,
                y,
                label: if label.is_empty() { None } else { Some(label) },
            })
        }
        "move" => {
            let x = parts.next()?.parse::<f32>().ok()?;
            let y = parts.next()?.parse::<f32>().ok()?;
            Some(ActionCommand::MoveCursor { x, y })
        }
        "type" => {
            let text = input.split_once(' ')?.1.to_string();
            if text.is_empty() {
                None
            } else {
                Some(ActionCommand::TypeText {
                    text,
                    press_enter: Some(false),
                    window_id: None,
                })
            }
        }
        "hotkey" => {
            let combo = parts.next()?;
            let keys: Vec<String> = combo
                .split('+')
                .map(|k| k.trim().to_ascii_lowercase())
                .filter(|k| !k.is_empty())
                .collect();
            if keys.is_empty() {
                None
            } else {
                Some(ActionCommand::Hotkey {
                    keys,
                    window_id: None,
                })
            }
        }
        "windows" | "list_windows" => Some(ActionCommand::ListWindows),
        "open_folder" | "folder" => {
            let path = input.split_once(' ')?.1.trim().trim_matches('"').to_string();
            if path.is_empty() {
                None
            } else {
                Some(ActionCommand::OpenFolder { path })
            }
        }
        "new_tab" => Some(ActionCommand::NewTab),
        "close_tab" => Some(ActionCommand::CloseTab),
        "close_window" => {
            let rest = collect_rest(parts);
            Some(ActionCommand::CloseWindow {
                window_id: None,
                title: if rest.is_empty() { None } else { Some(rest) },
            })
        }
        "browser_search" => {
            let query = input.split_once(' ')?.1.trim().to_string();
            if query.is_empty() {
                None
            } else {
                Some(ActionCommand::BrowserSearch { query })
            }
        }
        "scroll" => {
            let x = parts.next()?.parse::<f32>().ok()?;
            let y = parts.next()?.parse::<f32>().ok()?;
            let delta_y = parts.next()?.parse::<i32>().ok()?;
            Some(ActionCommand::Scroll { x, y, delta_y })
        }
        "element" | "click_element" => {
            let id = parts
                .next()?
                .trim_start_matches('#')
                .parse::<usize>()
                .ok()?;
            Some(ActionCommand::ClickElement { element_id: id })
        }
        "clear" | "clear_overlay" => Some(ActionCommand::ClearOverlay),
        "inspect" | "scan" | "ui" => Some(ActionCommand::InspectUi),
        "stop" | "halt" | "abort" if lower.trim() == verb => Some(ActionCommand::Stop),
        _ => None,
    }
}

fn collect_rest<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    parts.collect::<Vec<_>>().join(" ")
}

pub fn now_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_norm_to_screen_clamps() {
        assert_eq!(norm_to_screen(0.0, 0.0, 1920, 1080), (0, 0));
        assert_eq!(norm_to_screen(1000.0, 1000.0, 1920, 1080), (1919, 1079));
        assert_eq!(norm_to_screen(500.0, 500.0, 1920, 1080), (960, 540));
        assert_eq!(norm_to_screen(-20.0, 1500.0, 1001, 1001), (0, 1000));
    }

    #[test]
    fn test_parse_inline_skydive_tags() {
        let msg = r#"Look at the top right [SKYDIVE:{"action":"guide_circle","x":850,"y":120,"label":"Settings"}] and then [SKYDIVE:{"action":"click","x":850,"y":120}] please."#;
        let cmds = parse_skydive_commands(msg);
        assert_eq!(cmds.len(), 2);
        match &cmds[0] {
            ActionCommand::GuideCircle { x, y, label, .. } => {
                assert_eq!(*x, 850.0);
                assert_eq!(*y, 120.0);
                assert_eq!(label.as_deref(), Some("Settings"));
            }
            other => panic!("unexpected {:?}", other),
        }
        match &cmds[1] {
            ActionCommand::Click { x, y, .. } => {
                assert_eq!(*x, 850.0);
                assert_eq!(*y, 120.0);
            }
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn test_parse_shorthand_commands() {
        assert_eq!(
            parse_skydive_commands("circle 500 300 Click here"),
            vec![ActionCommand::GuideCircle {
                x: 500.0,
                y: 300.0,
                radius: Some(46.0),
                label: Some("Click here".to_string()),
                color: None,
            }]
        );
        assert_eq!(
            parse_skydive_commands("hotkey Ctrl+Shift+Esc"),
            vec![ActionCommand::Hotkey {
                keys: vec!["ctrl".into(), "shift".into(), "esc".into()],
                window_id: None,
            }]
        );
        assert_eq!(
            parse_skydive_commands("type Hello world"),
            vec![ActionCommand::TypeText {
                text: "Hello world".into(),
                press_enter: Some(false),
                window_id: None,
            }]
        );
        assert_eq!(
            parse_skydive_commands("windows"),
            vec![ActionCommand::ListWindows]
        );
        assert_eq!(
            parse_skydive_commands(r#"folder "C:\Users""#),
            vec![ActionCommand::OpenFolder {
                path: r#"C:\Users"#.into(),
            }]
        );
        assert_eq!(
            parse_skydive_commands("clear"),
            vec![ActionCommand::ClearOverlay]
        );
        assert_eq!(parse_skydive_commands("stop"), vec![ActionCommand::Stop]);
    }

    #[test]
    fn test_cursor_flight_log_formula_at_600_pts() {
        let (bal_dur, bal_ease) = cursor_flight_plan(600.0, 1.0, SpeedMode::Balanced, None, false);
        assert_eq!(bal_ease, CursorEasing::Spring);
        assert!((bal_dur.as_secs_f64() - (600.0 / 5200.0)).abs() < 1e-6);

        let (del_dur, del_ease) =
            cursor_flight_plan(600.0, 1.0, SpeedMode::Deliberate, None, false);
        assert_eq!(del_ease, CursorEasing::Spring);
        assert!((del_dur.as_secs_f64() - (600.0 / 2600.0)).abs() < 1e-6);

        let (fast_dur, _) = cursor_flight_plan(600.0, 1.0, SpeedMode::Fast, None, false);
        assert_eq!(fast_dur, Duration::ZERO);
    }

    #[test]
    fn test_explicit_speed_cutoff_and_drag_rules() {
        let (dur_move, _) =
            cursor_flight_plan(600.0, 1.0, SpeedMode::Balanced, Some(6000.0), false);
        assert_eq!(dur_move, Duration::ZERO);

        let (dur_drag, ease_drag) =
            cursor_flight_plan(600.0, 1.0, SpeedMode::Balanced, Some(6000.0), true);
        assert_eq!(ease_drag, CursorEasing::Smoothstep);
        assert!((dur_drag.as_secs_f64() - (600.0 / 6000.0)).abs() < 1e-6);

        let (dur_min, _) = cursor_flight_plan(10.0, 1.0, SpeedMode::Balanced, Some(0.1), false);
        assert!((dur_min.as_secs_f64() - 10.0).abs() < 1e-6);
    }

    #[test]
    fn test_easing_curves() {
        assert!((ease_spring_critically_damped(0.0) - 0.0).abs() < 1e-6);
        assert!((ease_spring_critically_damped(1.0) - 1.0).abs() < 1e-6);
        let mut prev = 0.0;
        for i in 1..=20 {
            let v = ease_spring_critically_damped(i as f64 / 20.0);
            assert!(v >= prev);
            prev = v;
        }
        assert!((ease_smoothstep(0.0) - 0.0).abs() < 1e-6);
        assert!((ease_smoothstep(0.5) - 0.5).abs() < 1e-6);
        assert!((ease_smoothstep(1.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_capture_helpers() {
        assert_eq!(clamp_capture_fps(f32::NAN), 60.0);
        assert_eq!(clamp_capture_fps(f32::INFINITY), 60.0);
        assert_eq!(clamp_capture_fps(0.01), 0.2);
        assert_eq!(clamp_capture_fps(5000.0), 1000.0);

        let (w, h) = scale_to_even_max_edge(1920, 1080, 1024);
        assert_eq!(w, 1024);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(h <= 1024);

        let (w2, h2) = scale_to_even_max_edge(10001, 5003, 8192);
        assert!(w2 <= 8192 && h2 <= 8192);
        assert_eq!(w2 % 2, 0);
        assert_eq!(h2 % 2, 0);

        assert_eq!(video_quality_to_jpeg(1.0), 75);
    }
}
