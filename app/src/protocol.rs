use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// === QuickShot motion, capture, and audio tuning constants ===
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

pub const AUDIO_DEFAULT_SAMPLE_RATE: u32 = 16_000;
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

/// Computes cursor flight duration and easing curve using logarithmic distance scaling
/// for pointer moves and linear duration scaling for drags and explicit-speed moves.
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

/// Critically-damped spring ease-out (`omega = 7.0`).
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

/// Returns `(min_interval_secs, jitter_tolerance_secs)` for capture frame pacing.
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

/// Maps QuickShot `videoQuality` multiplier (`0.1..=4.0`, default `1.0`) to a JPEG quality (`30..=95`).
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
    VisualClick {
        x: f32,
        y: f32,
        label: String,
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
    // Only created by the local Brain and validated Live tools, never bridge JSON.
    #[serde(skip)]
    ExcelClearLast,
    #[serde(skip)]
    ClearLastText,
    #[serde(skip)]
    ExcelSelectBlank,
    #[serde(alias = "select_cell")]
    ExcelSelectRange {
        range: String,
        #[serde(default)]
        window_id: Option<String>,
    },
    #[serde(alias = "cut_range")]
    ExcelCutRange {
        range: String,
        #[serde(default)]
        window_id: Option<String>,
    },
    #[serde(alias = "clear_range")]
    ExcelClearRange {
        range: String,
        #[serde(default)]
        window_id: Option<String>,
    },
    #[serde(skip)]
    ExcelStatus,
    #[serde(skip)]
    SelectChromeProfile { name: String },
    FillTable {
        #[serde(default)]
        styled: bool,
        #[serde(default)]
        headers: Vec<String>,
        #[serde(default)]
        rows: Vec<Vec<String>>,
        #[serde(default)]
        start_x: Option<f32>,
        #[serde(default)]
        start_y: Option<f32>,
        #[serde(default)]
        window_id: Option<String>,
    },
    Hotkey {
        keys: Vec<String>,
        #[serde(default)]
        window_id: Option<String>,
    },
    Scroll {
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        delta_y: i32,
        #[serde(default)]
        window_id: Option<String>,
    },
    Zoom {
        direction: String,
        #[serde(default)]
        steps: Option<u8>,
        #[serde(default)]
        window_id: Option<String>,
    },
    Drag {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        #[serde(default)]
        from_label: Option<String>,
        #[serde(default)]
        to_label: Option<String>,
        #[serde(default)]
        window_id: Option<String>,
    },
    ClickElement {
        element_id: usize,
        #[serde(default)]
        snapshot_id: Option<String>,
    },
    RightClickElement {
        element_id: usize,
        #[serde(default)]
        snapshot_id: Option<String>,
    },
    DoubleClickElement {
        element_id: usize,
        #[serde(default)]
        snapshot_id: Option<String>,
    },
    DomInspect,
    DomClick {
        node_id: usize,
        #[serde(default)]
        snapshot_id: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
    DomType {
        node_id: usize,
        text: String,
        #[serde(default)]
        snapshot_id: Option<String>,
        #[serde(default)]
        submit: Option<bool>,
    },
    DomSelect {
        node_id: usize,
        value: String,
        #[serde(default)]
        snapshot_id: Option<String>,
    },
    ClickTarget {
        name: String,
    },
    RightClickTarget {
        name: String,
    },
    DoubleClickTarget {
        name: String,
    },
    ListWindows,
    OpenApp {
        app: String,
    },
    #[serde(skip)]
    SearchWindows { app: String, launch: bool },
    #[serde(skip)]
    DismissWindowsSearch,
    #[serde(skip)]
    BlenderGeneral,
    #[serde(skip)]
    BlenderTask {spec:String},
    #[serde(skip)]
    PriceFilter {
        min: u64, max: u64, currency: Option<String>, site: Option<String>, window_id: Option<String>,
    },
    #[serde(skip)]
    LearnedClick {name:String,role:String,kind:u8},
    DragBetween { from:String, to:String },
    #[serde(skip)]
    EditPicture { ids:Vec<usize>, replacement:String, window_id:Option<String> },
    DrawPicture { #[serde(default)] subject: String, #[serde(default)] strokes: String },
    LocalFile { name: String, #[serde(default)] select_only: bool },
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
    ManageWindow {
        op: String,
        #[serde(default)]
        dx: Option<i32>,
        #[serde(default)]
        dy: Option<i32>,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        width: Option<i32>,
        #[serde(default)]
        height: Option<i32>,
        #[serde(default)]
        window_id: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    // Only the local utterance parser can request this compound operation.
    #[serde(skip)]
    NewTabSearch { query: String },
    #[serde(alias="site_search")]
    BrowserSearch {
        query: String,
    },
    OpenSearchResult {
        #[serde(default)]
        query: String,
        #[serde(default)]
        rank: Option<usize>,
    },
    BatchActions {
        actions: Vec<ActionCommand>,
    },
    GuideNote {
        x: f32, y: f32,
        #[serde(default)] title: String,
        #[serde(default)] body: String,
        #[serde(default)] path: String,
        #[serde(default)] color: String,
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
    InspectPage { page: u16 },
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
            Self::VisualClick { x, y, label } => {
                format!("Visual click “{}” at ({:.0}, {:.0})", label, x, y)
            }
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
                let preview = format!("{} characters", text.chars().count());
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
            Self::ExcelClearRange { range, .. } | Self::ExcelCutRange { range, .. } => {
                let verb = if matches!(self, Self::ExcelCutRange { .. }) { "Cut" } else { "Clear" };
                let cells = if range == crate::brain::excel::SELECTED_NUMBERS { "selected numbers" } else { range };
                format!("{verb} Excel {cells}")
            }
            Self::ExcelClearLast => "Clear only the last verified QuickShot values in Excel".into(),
            Self::ClearLastText => "Remove only the last verified QuickShot text".into(),
            Self::ExcelSelectBlank => "Select a nearby blank Excel cell".into(),
            Self::ExcelSelectRange { range, .. } => format!("Select Excel range {range}"),
            Self::ExcelStatus => "Check Excel worksheet and last write".into(),
            Self::SelectChromeProfile { name } => format!("Select Chrome profile {name}"),
            Self::FillTable { headers, rows, .. } => {
                let total = rows.len() + usize::from(!headers.is_empty());
                format!("Fill table ({total} rows)")
            }
            Self::Hotkey { keys, window_id } => match window_id.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(id) => format!("Hotkey {} in {}", keys.join("+"), id),
                None => format!("Hotkey {}", keys.join("+")),
            },
            Self::Scroll { x, y, delta_y, .. } => match (x, y) {
                (Some(x), Some(y)) => format!("Scroll {} at ({:.0}, {:.0})", delta_y, x, y),
                _ => format!("Scroll {} in active window", delta_y),
            },
            Self::Zoom { direction, steps, .. } => {
                let n = steps.unwrap_or(1).clamp(1, 5);
                match direction.as_str() {
                    "in" => format!("Zoom in ({n} step{})", if n == 1 { "" } else { "s" }),
                    "out" => format!("Zoom out ({n} step{})", if n == 1 { "" } else { "s" }),
                    "reset" => "Reset zoom to 100%".into(),
                    other => format!("Zoom {other}"),
                }
            }
            Self::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                from_label,
                to_label,
                ..
            } => match (from_label.as_deref(), to_label.as_deref()) {
                (Some(f), Some(t)) if !f.is_empty() && !t.is_empty() => {
                    format!("Drag “{f}” to “{t}”")
                }
                (Some(f), _) if !f.is_empty() => {
                    format!("Drag “{f}” to ({:.0}, {:.0})", to_x, to_y)
                }
                _ => format!(
                    "Drag from ({:.0}, {:.0}) to ({:.0}, {:.0})",
                    from_x, from_y, to_x, to_y
                ),
            },
            Self::ListWindows => "List visible windows".to_string(),
            Self::OpenApp { app } => format!("Open {app}"),
            Self::SearchWindows { app, launch: true } => format!("Open {app} through Windows Search"),
            Self::SearchWindows { app, launch: false } => format!("Find {app} in Windows Search and close Search"),
            Self::DismissWindowsSearch => "Dismiss Windows Search".into(),
            Self::BlenderTask{spec}=>if spec.starts_with('['){"Add reviewed primitive collection in Blender".into()}else{format!("Blender · {spec}")},
            Self::BlenderGeneral => "Select General under New File in Blender".into(),
            Self::LearnedClick {name,..}=>format!("Replay control {name}"),
            Self::DragBetween {from,to} => format!("Drag {from} to {to}"),
            Self::PriceFilter { min, max, .. } => format!("Filter prices from {min} to {max} in the current tab"),
            Self::EditPicture { replacement, .. } => format!("Edit recorded Paint strokes ({replacement})"),
            Self::DrawPicture { subject, .. } => format!("Draw {} in Paint", subject.chars().take(64).collect::<String>()),
            Self::LocalFile { name, select_only } => format!("{} {name}", if *select_only {"Locate"} else {"Open"}),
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
            Self::ManageWindow {
                op,
                window_id,
                title,
                ..
            } => {
                let verb = match op.as_str() {
                    "fit" => "Fit window to screen",
                    "move" => "Move window",
                    "resize" => "Resize window",
                    "center" => "Center window",
                    "snap_left" => "Snap window left",
                    "snap_right" => "Snap window right",
                    "maximize" => "Maximize window",
                    "minimize" => "Minimize window",
                    "restore" => "Restore window",
                    other => other,
                };
                match (
                    window_id.as_deref().filter(|s| !s.trim().is_empty()),
                    title.as_deref().filter(|s| !s.trim().is_empty()),
                ) {
                    (Some(id), Some(t)) => format!("{verb}: “{t}” ({id})"),
                    (Some(id), None) => format!("{verb} ({id})"),
                    (None, Some(t)) => format!("{verb}: “{t}”"),
                    (None, None) => verb.to_string(),
                }
            }
            Self::OpenSearchResult { rank: Some(n), .. } => {
                format!("Open search result #{n} in the same browser")
            }
            Self::OpenSearchResult { .. } => "Open the matching result in the same browser".into(),
            Self::NewTabSearch { query } => format!("Search a new browser tab for {query}"),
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
            Self::RightClickTarget { name } => format!("Right-click control “{name}”"),
            Self::DoubleClickTarget { name } => format!("Double-click control “{name}”"),
            Self::BatchActions { actions } => format!("Run {} steps", actions.len()),
            Self::ClickElement { element_id, .. } => format!("Click UI element #{}", element_id),
            Self::RightClickElement { element_id, .. } => {
                format!("Right-click UI element #{}", element_id)
            }
            Self::DoubleClickElement { element_id, .. } => {
                format!("Double-click UI element #{}", element_id)
            }
            Self::DomInspect => "Inspect active browser DOM".to_string(),
            Self::DomClick { node_id, label, .. } => match label.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(l) => format!("Click DOM “{l}” (#{node_id})"),
                None => format!("Click DOM element #{node_id}"),
            },
            Self::DomType { node_id, .. } => format!("Type into DOM element #{node_id}"),
            Self::DomSelect { node_id, value, .. } => format!("Select “{value}” in DOM element #{node_id}"),
            Self::GuideNote { .. } => "Animated screen annotation".into(),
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
            Self::InspectPage { page } => format!("Inspect controls on page {page}"),
            Self::InspectUi => "Scan foreground UI tree".to_string(),
            Self::Stop => "Emergency Stop".to_string(),
        }
    }

    pub fn is_guide_only(&self) -> bool {
        matches!(
            self,
            Self::GuideNote { .. } | Self::GuideCircle { .. }
                | Self::GuideBox { .. }
                | Self::GuideArrow { .. }
                | Self::ClearOverlay
                | Self::InspectPage { .. }
                | Self::InspectUi
                | Self::DomInspect
                | Self::ListWindows
                | Self::ExcelStatus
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
            verified: ok && self.t5_verified.is_some(),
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
    pub verified: bool,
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
        let status = if !self.ok {
            "err"
        } else if self.verified {
            "verified"
        } else {
            "unverified"
        };
        let mut total = format!("done={:.1}ms", self.total_to_completed_ms);
        if let Some(v) = self.total_to_verified_ms {
            total.push_str(&format!(" verified={v:.1}ms"));
        } else {
            total.push_str(" verified=no");
        }
        if let Some(v) = self.total_to_reply_ms {
            total.push_str(&format!(" sent={v:.1}ms"));
        }
        if let Some(v) = self.total_with_confirm_ms {
            total.push_str(&format!(" output={v:.1}ms"));
        }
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
    #[serde(skip_serializing)]
    pub gemini_api_key: String,
    #[serde(skip)]
    save_blocked: bool,
    #[serde(skip)]
    pub load_warning: Option<String>,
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
    pub cdp_enabled: bool,
    pub cdp_port: u16,
    pub planner_enabled: bool,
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
            save_blocked: false,
            load_warning: None,
            gemini_model: "models/gemini-live-1".to_string(),
            dual_model_mode: false,
            push_to_talk: false,
            capture_max_edge: CAPTURE_DEFAULT_MAX_EDGE,
            video_quality: VIDEO_QUALITY_DEFAULT,
            microphone_volume: MIC_VOLUME_DEFAULT,
            confirm_risky_actions: true,
            physical_mouse_takeover: true,
            double_esc_kill_switch: true,
            show_ai_cursor: true,
            show_screen_rim: true,
            hide_hud_from_capture: false,
            auto_scan_ui: false,
            cdp_enabled: false,
            cdp_port: 9222,
            planner_enabled: false,
            config_version: 2,
        }
    }
}

impl AppConfig {
    fn config_path() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(appdata).join("QuickShot").join("config.json"))
    }

    pub fn parse_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        let clean = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        serde_json::from_str(clean)
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Self::default(),
            Err(_)=>return Self{save_blocked:true,..Default::default()},
        };
        let mut cfg: Self = match Self::parse_json_str(&raw) {
            Ok(c) => c,
            Err(err) => {
                eprintln!(
                    "[QuickShot] Warning: failed to parse {} ({err}); using safe defaults (GuideOnly)",
                    path.display()
                );
                return Self {
                    save_blocked: true,
                    ..Default::default()
                };
            }
        };
        let legacy = !cfg.gemini_api_key.is_empty();
        if let Ok(obj) = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')) {
            if let Some(blob) = obj.get("gemini_key_dpapi") {
                use base64::Engine;
                let decrypted = blob
                    .as_str()
                    .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                    .and_then(|b| crate::brain::vault::protect(b, false).ok())
                    .and_then(|b| String::from_utf8(b).ok());
                if let Some(key) = decrypted {
                    cfg.gemini_api_key = key;
                } else {
                    cfg.save_blocked = true;
                }
            }
        } else {
            cfg.save_blocked = true;
        }
        let migrate = legacy || cfg.config_version < 2;
        if cfg.gemini_model.trim() == "models/gemini-2.5-flash-native-audio-preview-09-2025" {
            cfg.gemini_model = Self::default().gemini_model;
        }
        if cfg.config_version < 2 {
            // Default legacy installations to physical handoff plus Double-Escape.
            cfg.physical_mouse_takeover = true;
            cfg.config_version = 2;
        }
        if migrate && !cfg.save_blocked {
            cfg.load_warning = cfg.save().err();
        }
        cfg
    }

    pub fn configuration_warning(&self) -> Option<String> {
        if self.save_blocked {
            Some("Settings are read-only. QuickShot could not read the configuration or decrypt the key. Restore config.json using the original Windows account.".into())
        } else {
            self.load_warning.clone()
        }
    }

    pub fn save(&self)->Result<(),String>{
        if self.save_blocked {return Err("Settings are read-only. Repair config.json before saving.".into())}
        let path=Self::config_path().ok_or("Cannot save settings. APPDATA is unavailable.")?;
        if let Some(parent)=path.parent(){fs::create_dir_all(parent).map_err(|_|"Cannot create the settings folder.")?;}
        let mut obj=serde_json::to_value(self).map_err(|_|"Cannot encode settings.")?;
        if !self.gemini_api_key.is_empty(){
            use base64::Engine;
            let data = crate::brain::vault::protect(self.gemini_api_key.as_bytes().to_vec(), true)
                .map_err(|_| "Windows could not encrypt the Gemini key. Settings were not saved.")?;
            obj["gemini_key_dpapi"] =
                serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(data));
        }
        let json=serde_json::to_vec_pretty(&obj).map_err(|_|"Cannot encode settings.")?;
        let tmp=path.with_extension(format!("{}.tmp",std::process::id()));
        fs::write(&tmp,json).and_then(|_|fs::rename(&tmp,&path))
            .map_err(|_|"Could not save config.json. Check folder permissions and disk space.".to_string())
    }
}

pub(crate) fn polite_request(raw: &str) -> String {
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut request = text.trim_end_matches(['.', '!', '?']);
    if request.to_ascii_lowercase().ends_with(" please") {
        request = request[..request.len() - 7].trim_end_matches(',');
    }
    for _ in 0..2 {
        let lower=request.to_ascii_lowercase();
        let Some(prefix)=["please, ","please ","can you ","could you ","would you "].iter().find(|p|lower.starts_with(**p)) else{break};
        request=&request[prefix.len()..];
    }
    request.to_owned()
}

pub(crate) fn paint_edit_requested(raw:&str)->bool {
    let text=polite_request(raw).to_ascii_lowercase();
    let words=text.split(|c:char|!c.is_alphabetic()).filter(|w|!w.is_empty()).collect::<Vec<_>>();
    !raw.trim().ends_with('?') && !words.iter().any(|w| matches!(*w,"no"|"not"|"never"|"dont"|"don"|"cancel"|"stop"|"why"|"how"))
        && matches!(words.into_iter().find(|w|*w!="now"),Some("erase"|"replace"|"remove"|"redraw"|"correct"|"change"|"fix"|"make"))
}

fn wheel_change(req:&str)->Option<ActionCommand>{
    let s=req.split(|c:char| !c.is_alphabetic()).filter(|w|!w.is_empty()).collect::<Vec<_>>().join(" ");
    let words=s.split_whitespace().collect::<Vec<_>>();
    let wheels=words.iter().any(|w|matches!(*w,"wheels"|"tires"|"tyres"));
    if !wheels || words.iter().any(|w|matches!(*w,"one"|"left"|"right"|"rear"|"front"|"except"|"without"|"only")) {return None;}
    let round=words.iter().any(|w|matches!(*w,"round"|"circular"|"circle"|"circles"));
    // A description of the mistake may precede an affirmative correction.
    let correction=words.first().is_some_and(|w|matches!(*w,"tires"|"tyres"|"wheels"))
        && words.get(1..3)==Some(&["are","not"][..])
        && words.iter().filter(|w|**w=="not").count()==1
        && words.iter().position(|w|matches!(*w,"make"|"change"|"redraw"|"replace"))
            .is_some_and(|i| words[i..].iter().any(|w|matches!(*w,"round"|"circle"|"circles"|"circular")));
    let erase=s.starts_with("erase ") || s.starts_with("remove ");
    if !(correction || paint_edit_requested(&s) && (round || erase)){return None;}
    if erase && !round && words.iter().any(|w|matches!(*w,"and"|"redraw"|"make"|"replace")) {return None;}
    if !words.iter().all(|w|matches!(*w,"the"|"a"|"an"|"for"|"me"|"it"|"my"|"car"|"tires"|"tyres"|"wheels"|"both"|"with"|"and"|"to"|"as"|"into"|"round"|"circular"|"circle"|"circles"|"make"|"them"|"erase"|"remove"|"replace"|"draw"|"redraw"|"change"|"fix"|"correct"|"now"|"rectangle"|"rectangular"|"are"|"not")){return None;}
    Some(ActionCommand::EditPicture{ids:Vec::new(),replacement:if round {"circle"}else{"erase"}.into(),window_id:None})
}

fn paint_subject(request: &str) -> Option<String> {
    let request = request.strip_prefix("now ").unwrap_or(request);
    let shape = ["draw ", "add ", "put ", "insert "].iter().find_map(|p| request.strip_prefix(p))?;
    let shape = shape.strip_prefix("me ").unwrap_or(shape);
    let shape = shape.strip_suffix(" for me").unwrap_or(shape);
    let shape = ["a ", "an ", "the "].iter().find_map(|p| shape.strip_prefix(p)).unwrap_or(shape);
    if matches!(shape,"rectangle"|"circle"|"car") { return Some(shape.into()); }
    let inner = [" inside it", " inside this", " inside that", " inside the rectangle",
        " inside this rectangle", " in the rectangle", " within it", " inside", " within the rectangle"]
        .iter().find_map(|p| shape.strip_suffix(p));
    let direction = match inner.unwrap_or(shape) {
        "arrow" | "right arrow" | "arrow pointing right" => "right",
        "left arrow" | "arrow pointing left" => "left",
        "up arrow" | "arrow pointing up" => "up",
        "down arrow" | "arrow pointing down" => "down",
        _ => return None,
    };
    Some(format!("{direction} arrow{}", if inner.is_some() { " inside" } else { "" }))
}

pub(crate) fn price_request(text: &str) -> Option<Result<ActionCommand, String>> {
    let req = polite_request(text).to_ascii_lowercase();
    let range = crate::price_intent::parse(&req)?;
    if text.len() > 256 || text.chars().any(char::is_control) || text.trim().ends_with('?') {
        return Some(Err("Give a short price range for the current tab.".into()));
    }
    Some(range.map(|(min, max)| ActionCommand::PriceFilter {
        min, max, currency: crate::price_intent::currency(&req).map(str::to_string),
        site: ["flipkart", "amazon", "myntra", "meesho", "ajio", "ebay", "walmart"]
            .into_iter().find(|name| req.split(|c:char| !c.is_ascii_alphanumeric()).any(|w| w == *name))
            .map(str::to_string),
        window_id: None,
    }))
}

#[cfg(test)]
#[test]
fn price_filters_are_local_and_do_not_use_model_limits() {
    let request = "Please apply the price filter between ₹1,000 and ₹2,000 on Flipkart.";
    let cmd = price_request(request).unwrap().unwrap();
    assert_eq!(Some(cmd.clone()), desktop_request(request, Some("chrome.exe")));
    assert!(matches!(cmd, ActionCommand::PriceFilter {min:1000, max:2000, currency:Some(ref c),
        site:Some(ref s), window_id:None} if c=="INR" && s=="flipkart"));
    assert!(price_request("Apply filter for price in between").unwrap().is_err());
    assert!(price_request("Search for shoes on Flipkart").is_none());
    assert!(serde_json::from_str::<ActionCommand>(r#"{"action":"price_filter","min":1,"max":5}"#).is_err());
}

#[cfg(test)]
#[test]
fn paint_followups_use_verified_geometry() {
    for request in ["Tires are not rectangle. Make a circle. Tires.", "Erase the tires. And make a circle.", "Make both wheels round"]{
        assert!(matches!(desktop_request(request,Some("mspaint.exe")),
            Some(ActionCommand::EditPicture{ids,replacement,..}) if ids.is_empty() && replacement=="circle"));
    }
    for request in ["Do not erase tires","Make only the left wheel round","Why can't you erase the tires?","Erase the tires and replace the car"]{
        assert!(desktop_request(request,Some("mspaint.exe")).is_none());
    }
    for (request, expected) in [("Now draw me a rectangle.", "rectangle"),
        ("Add a arrow inside it.", "right arrow inside"),
        ("Add an arrow pointing up inside the rectangle.", "up arrow inside")] {
        assert!(matches!(desktop_request(request, Some("mspaint.exe")),
            Some(ActionCommand::DrawPicture{subject, strokes}) if subject == expected && strokes.is_empty()));
    }
    assert!(desktop_request("Don't add an arrow inside it", Some("mspaint.exe")).is_none());
    assert!(desktop_request("Add an arrow inside it", Some("chrome.exe")).is_none());
}

// Exact desktop requests shared by the typed router and completed Live turns.
// Do not infer actions from a question, incomplete sentence or app mention.
pub(crate) fn local_ink(text:&str)->Option<ActionCommand>{
    if !overlay_request(text){return None}
    let low=text.to_lowercase();
    let words:Vec<_>=low.split(|c:char|!c.is_alphanumeric()).filter(|s|!s.is_empty()).collect();
    if words.iter().any(|s|matches!(*s,"not"|"never"|"don"|"stop"|"cancel"|"erase"|"remove"|"clear"|"delete"|"without"|"instead"|"autocad"|"paint"|"blender")){return None}
    let note=|title:String,path:String,x,y|ActionCommand::GuideNote{x,y,title,body:String::new(),path,color:if words.contains(&"yellow"){"yellow"}else if words.contains(&"white"){"white"}else{"cyan"}.into()};
    if words.iter().any(|s|matches!(*s,"draw"|"add"|"show"|"make"|"create"|"sketch"|"put")){
        let mut names=words.iter().filter_map(|s|match *s{
            "rectangle"|"box"=>Some("rect"),"tick"|"checkmark"=>Some("check"),
            "arrow" if words.contains(&"double")=>Some("double-arrow"),
            n @ ("circle"|"square"|"rect"|"star"|"cross"|"underline"|"swirl"|"triangle"|"heart"|"arrow"|"bubble"|"check")=>Some(n),_=>None});
        let shape=names.next()?;
        if names.next().is_some() || words.iter().any(|s|matches!(*s,"around"|"over"|"pointing"|"beside"|"button"|"icon"|"note"|"notes"|"text"|"about"|"radius"|"diameter"|"and")){return None}
        return Some(note(String::new(),format!("shape:{shape}"),if words.contains(&"left"){230.}else if words.contains(&"right"){770.}else{500.},if words.contains(&"top"){230.}else if words.contains(&"bottom"){770.}else{500.}))
    }
    let expr=low.replace(" plus "," + ").replace(" minus "," - ").replace(" times "," * ");
    let expr=expr.trim_matches(|c:char|matches!(c,'?'|'.'|' '));
    let expr=expr.strip_prefix("what is ").unwrap_or(expr);
    let expr=expr.strip_suffix(" on screen").or_else(||expr.strip_suffix(" on the screen"))?.trim();
    let i=expr.find(['+','-','*'])?;
    let a=expr[..i].trim().parse::<i32>().ok()?;
    let b=expr[i+1..].trim().parse::<i32>().ok()?;
    let op=expr.as_bytes()[i] as char;
    let result=match op{'+' =>a.checked_add(b),'-'=>a.checked_sub(b),_=>a.checked_mul(b)}?;
    Some(note(format!("{a} {op} {b} = {result}"),String::new(),380.,380.))
}
#[test]
fn explicit_ink_routes(){
    for q in ["Draw circle on the screen.","Draw square on the screen.","What is 2 + 2 on screen?","Create a circle on the screen."]{assert!(local_ink(q).is_some(),"{q}")}
    for q in ["Create circle in AutoCAD.","Draw a line on AutoCAD.","Don't draw a circle on the screen","Draw a circle around the button on screen"]{assert!(local_ink(q).is_none())}
}
pub(crate) fn overlay_request(text:&str)->bool {
    let lower=text.to_ascii_lowercase();
    let words:Vec<_>=lower.split(|c:char|!c.is_alphanumeric()).filter(|s|!s.is_empty()).collect();
    if words.iter().any(|s|matches!(*s,"screenshot"|"screenshots"|"photo"|"image"|"document"|"canvas")) && !words.contains(&"overlay") {return false;}
    if words.iter().any(|s|matches!(*s,"autocad"|"blender"|"paint"|"mspaint"|"krita"|"photoshop"|"figma"|"gimp"|"excel"|"word"|"notepad"|"chrome"|"edge"|"firefox"|"brave")) && !words.contains(&"overlay") {return false;}
    if lower.contains(" on screen") && (lower.starts_with("what is ")||lower.contains(" + ")){return true;}
    if words.first()==Some(&"annotate"){return true;}
    let has_verb = words.iter().any(|w|matches!(*w,"write"|"draw"|"sketch"|"annotate"|"mark"|"label"|"underline"|"circle"|"highlight"|"box"|"arrow"));
    let has_surface = words.iter().any(|w|matches!(*w,"screen"|"desktop"|"monitor"|"overlay"));
    if has_verb && has_surface {
        return true;
    }
    const EXPLICIT_PHRASES: [&str; 9] = [
        "on this screen",
        "on my screen",
        "on the screen",
        "on my desktop",
        "on the desktop",
        "on this desktop",
        "over this button",
        "over the button",
        "second screen",
    ];
    let spaced = words.join(" ");
    EXPLICIT_PHRASES.iter().any(|p| spaced.contains(p))
}

#[test]
fn preserves_only_the_new_tab_search_terms(){
    for s in ["Search for Reddit in new tab.","Please search Reddit in a new tab!", "Open a new tab and search for Reddit.", "Open Reddit in new tab."] {
        assert_eq!(new_tab_query(s).as_deref(),Some("Reddit"), "{s}");
    }
    assert_eq!(new_tab_query("Open Intel Gaming website in new tab.").as_deref(), Some("Intel Gaming"));
    for s in ["Search for Reddit","Are you listening?","Don't search for Reddit in new tab.","Search for Reddit then click login in new tab.","Open it in new tab.","Open a new tab in new tab.","Open tab in new tab."] {
        assert!(new_tab_query(s).is_none(), "{s}");
    }
    assert!(!overlay_request("You do whatever you want, just draw a line on the screen. Using in AutoCAD."));
}

pub(crate) fn new_tab_query(raw: &str) -> Option<String> {
    if raw.len()>512 || raw.chars().any(char::is_control) || raw.trim_end().ends_with('?') { return None; }
    let request = polite_request(raw);
    let lower = request.to_ascii_lowercase();
    let query = ["search for ", "search ", "find ", "look up ", "open ", "go to "].iter().find_map(|prefix|{
        let tail = lower.strip_prefix(prefix)?;
        [" in a new tab"," in new tab"," on a new tab"," on new tab"].iter().find_map(|suffix|{
            let term = tail.strip_suffix(suffix)?;
            Some(&request[prefix.len()..prefix.len()+term.len()])
        })
    }).or_else(|| ["open a new tab and search for ","open new tab and search for ",
        "in a new tab search for ","in a new tab, search for ","search in a new tab for "]
        .iter().find_map(|p|lower.starts_with(p).then(||&request[p.len()..])))?;
    let mut query = query.trim_end_matches(',').trim();
    for suffix in [" website", " site"] {
        if query.to_ascii_lowercase().ends_with(suffix) {
            query = query[..query.len() - suffix.len()].trim();
        }
    }
    let low=query.to_ascii_lowercase();
    if query.is_empty()
        || matches!(low.as_str(), "a" | "the" | "it" | "this" | "that" | "new tab" | "a new tab" | "tab")
        || query.contains("://")
        || [" and then "," then "," and open "," and click "," and delete "," and close ",";"].iter().any(|s|low.contains(s))
    {
        return None;
    }
    Some(query.to_owned())
}

pub(crate) fn desktop_request(text: &str, process: Option<&str>) -> Option<ActionCommand> {
    use ActionCommand as A;
    if overlay_request(text) { return None; }
    if let Some(query)=new_tab_query(text){return Some(A::NewTabSearch{query});}
    if text.len() > 180 || text.chars().any(char::is_control) || text.trim().ends_with('?') {return None;}
    let req = polite_request(text).to_ascii_lowercase();
    if process.is_some_and(|p| p.eq_ignore_ascii_case("mspaint.exe")) {
        if let Some(edit)=wheel_change(&req){return Some(edit);}
        if paint_edit_requested(&req){
            let t=req.trim_start_matches("now ");
            let pair=t.strip_prefix("make ").and_then(|s|s.strip_suffix(" bigger").map(|n|(n,"grow")).or_else(||s.strip_suffix(" smaller").map(|n|(n,"shrink"))))
                .or_else(||t.strip_prefix("erase ").map(|n|(n,"erase")));
            if let Some((name,op))=pair{
                let n=name.trim_start_matches("the ");
                if !n.is_empty()&&n.len()<=24&&n.bytes().all(|c|c.is_ascii_alphanumeric()||c==b' '||c==b'-'){
                    return Some(A::EditPicture{ids:vec![],replacement:format!("{op}:{n}"),window_id:None})
                }
            }
        }
        if let Some(subject) = paint_subject(&req) {
            return Some(A::DrawPicture { subject, strokes: String::new() });
        }
    }
    if let Some(price) = price_request(text) { return price.ok(); }
    if process.is_some_and(crate::native::is_browser_process) && !crate::inference::looks_multi_step(text) {
        if let Some(c)=crate::browser_nav::site::request(text){return Some(c)}
    }
    let blender = process.is_some_and(|p|p.eq_ignore_ascii_case("blender.exe"));
    if blender {if let Some(cmd)=crate::creative::blender_cmd(&req){return Some(cmd)}}
    match req.as_str() {
        "close the search bar" | "close search bar" | "dismiss windows search" |
        "close windows search" | "close the windows search bar" => return Some(A::DismissWindowsSearch),
        "focus blender" | "focus to blender" | "focus on blender" | "change the focus to blender" |
        "select the focus to blender" | "switch to blender" =>
            return Some(A::FocusWindow { window_id:None, title:Some("Blender".into()) }),
        "in blender, select general" | "in blender select general" | "select general in blender" |
        "in blender, select new file general" | "select general under new file in blender" =>
            return Some(A::BlenderGeneral),
        "select general" | "click general" | "now select general" | "now click general" |
        "in new file, select general" | "in new file select general" | "select general under new file"
            if blender => return Some(A::BlenderGeneral),
        _ => {}
    }
    let search_open = ["search and open ", "search for and open ", "go to search and open ",
        "go to windows search and open ", "use windows search to open ", "open from windows search "]
        .iter().find_map(|p|req.strip_prefix(p))
        .or_else(|| {
            ["search windows for ", "search for ", "search "].iter()
                .find_map(|p| req.strip_prefix(p)?.strip_suffix(" and open it"))
        })
        .or_else(|| {
            let target = req.strip_prefix("open ")?;
            [" through windows search", " via windows search", " using windows search", " from windows search",
             " from the search bar", " using the search bar", " through the search bar"]
                .iter().find_map(|s|target.strip_suffix(s))
        });
    if let Some(app) = search_open {
        let app = app.strip_prefix("the ").unwrap_or(app);
        // The spoken name must independently map to a known process. A tool
        // suggestion cannot add a launch to a search-only request.
        crate::native::known_app_process_hint(app)?;
        return Some(A::SearchWindows { app: app.to_string(), launch: true });
    }
    let open = ["open ","launch ","start "].iter().find_map(|p|req.strip_prefix(p));
    let search = ["go to search and search for ","go to search and search ","search windows for ",
        "search for ","search "].iter().find_map(|p|req.strip_prefix(p));
    let raw = open.or(search)?;
    let name = raw.strip_prefix("the ").unwrap_or(raw);
    let app = match name {
        "paint" | "ms paint" | "mspaint" | "microsoft paint" | "paint app" => "Paint",
        "edge" | "microsoft edge" | "ms edge" | "microsoft edge browser" | "edge browser" => "Microsoft Edge",
        "blender" => "Blender",
        _ => return None,
    };
    Some(if open.is_some() { A::OpenApp{app:app.into()} } else { A::SearchWindows{app:app.into(),launch:false} })
}

pub(crate) fn stop_intent(text:&str)->Option<&'static str>{
    match polite_request(text).to_ascii_lowercase().as_str(){
        "stop listening"|"mute microphone"|"mute the microphone"|"mute my microphone"|"mute the mic"|"mute mic"|"mute my mic"|"stop the microphone"=>Some("stop_listening"),
        "stop"|"stop control"|"end control"|"stop session"|"stop the session"|"end the session"|"end session"|"stop desktop control"|"end desktop control"|"stop controlling my computer"=>Some("end_control"),
        _=>None
    }
}

/// Maps normalized 0..=1000 coordinates to logical/physical screen pixel coordinates.
pub(crate) fn desktop_origin() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}
pub(crate) fn desktop_geometry() -> (i32, i32, i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let (x, y) = desktop_origin();
    unsafe {
        (
            x,
            y,
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}
pub fn norm_to_screen(x: f32, y: f32, w: i32, h: i32) -> (i32, i32) {
    let (ox, oy) = desktop_origin();
    let (x, y) = normalized_offset(x, y, w, h);
    (x + ox, y + oy)
}

fn normalized_offset(x: f32, y: f32, screen_w: i32, screen_h: i32) -> (i32, i32) {
    let w = screen_w.max(1) as f32;
    let h = screen_h.max(1) as f32;
    let nx = x.clamp(0.0, 1000.0) / 1000.0;
    let ny = y.clamp(0.0, 1000.0) / 1000.0;
    let px = (nx * (w - 1.0)).round() as i32;
    let py = (ny * (h - 1.0)).round() as i32;
    (px, py)
}

/// Parses raw JSON, `[QUICKSHOT:{...}]` inline tags inside prose, or shorthand text commands.
pub fn parse_quickshot_commands(text: &str) -> Vec<ActionCommand> {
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
    if trimmed.starts_with('[') && !trimmed.starts_with("[QUICKSHOT:") {
        if let Ok(cmds) = serde_json::from_str::<Vec<ActionCommand>>(trimmed) {
            return cmds;
        }
    }

    // 3. Inline [QUICKSHOT:{...}] tags inside Gemini prose
    let mut found = Vec::new();
    let mut rest = trimmed;
    while let Some(start) = rest.find("[QUICKSHOT:") {
        let after_tag = &rest[start + "[QUICKSHOT:".len()..];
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
        "annotate" => {
            let x = parts.next()?.parse().ok()?;
            let y = parts.next()?.parse().ok()?;
            let text = collect_rest(parts);
            let mut fields = text.splitn(3, '|').map(str::trim);
            Some(ActionCommand::GuideNote {x,y,title:fields.next()?.into(),
                body:fields.next().unwrap_or_default().into(),
                path:fields.next().unwrap_or_default().into(),color:String::new()})
        }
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
        "windows" | "list_windows" if lower.trim() == verb => Some(ActionCommand::ListWindows),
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
        "manage_window" => {
            let op = parts.next()?.to_ascii_lowercase();
            let rest = collect_rest(parts);
            Some(ActionCommand::ManageWindow {
                op,
                dx: None,
                dy: None,
                x: None,
                y: None,
                width: None,
                height: None,
                window_id: None,
                title: if rest.is_empty() { None } else { Some(rest) },
            })
        }
        "open_search_result" => Some(ActionCommand::OpenSearchResult {
            query: String::new(),
            rank: parts.next().and_then(|s| s.parse::<usize>().ok()),
        }),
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
            Some(ActionCommand::Scroll {
                x: Some(x),
                y: Some(y),
                delta_y,
                window_id: None,
            })
        }
        "element" | "click_element" => {
            let id = parts
                .next()?
                .trim_start_matches('#')
                .parse::<usize>()
                .ok()?;
            Some(ActionCommand::ClickElement { element_id: id, snapshot_id: None })
        }
        "right_click_element" => {
            let id = parts
                .next()?
                .trim_start_matches('#')
                .parse::<usize>()
                .ok()?;
            Some(ActionCommand::RightClickElement { element_id: id, snapshot_id: None })
        }
        "double_click_element" => {
            let id = parts
                .next()?
                .trim_start_matches('#')
                .parse::<usize>()
                .ok()?;
            Some(ActionCommand::DoubleClickElement { element_id: id, snapshot_id: None })
        }
        "right_click_target" => {
            let name = input.split_once(' ')?.1.trim().trim_matches('"').to_string();
            (!name.is_empty()).then_some(ActionCommand::RightClickTarget { name })
        }
        "double_click_target" => {
            let name = input.split_once(' ')?.1.trim().trim_matches('"').to_string();
            (!name.is_empty()).then_some(ActionCommand::DoubleClickTarget { name })
        }
        "clear" | "clear_overlay" if lower.trim() == verb => Some(ActionCommand::ClearOverlay),
        "inspect" | "scan" | "ui" if lower.trim() == verb => Some(ActionCommand::InspectUi),
        "stop" | "halt" | "abort" if lower.trim() == verb => Some(ActionCommand::Stop),
        _ => None,
    }
}

fn collect_rest<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    parts.collect::<Vec<_>>().join(" ")
}

pub fn unsafe_excel_prefix(value: &str) -> bool {
    let t = value.trim_start();
    t.starts_with(['=', '@']) || (t.starts_with(['+', '-']) && !t.parse::<f64>().is_ok_and(f64::is_finite))
}

pub fn validate_table_matrix(
    headers: &[String],
    rows: &[Vec<String>],
) -> Result<Vec<Vec<String>>, String> {
    let mut matrix: Vec<Vec<String>> = Vec::with_capacity(rows.len() + usize::from(!headers.is_empty()));
    if !headers.is_empty() {
        matrix.push(headers.to_vec());
    }
    matrix.extend(rows.iter().cloned());
    if matrix.is_empty() {
        return Err("Table must include at least one row or header".into());
    }
    if matrix.len() > 500 {
        return Err("Table exceeds maximum of 500 rows".into());
    }
    let col_count = matrix.iter().map(|r| r.len()).max().unwrap_or(0);
    if col_count == 0 {
        return Err("Table must include at least one column".into());
    }
    if col_count > 16 {
        return Err("Table exceeds maximum of 16 columns".into());
    }
    for row in &mut matrix {
        for cell in row.iter() {
            if cell.len() > 256 {
                return Err("Table cell exceeds 256 bytes".into());
            }
            if cell.chars().any(char::is_control) {
                return Err("Embedded control characters are not permitted in table cells".into());
            }
            if unsafe_excel_prefix(cell) {
                return Err("Refused formula-prefixed table cell".into());
            }
        }
        row.resize(col_count, String::new());
    }
    Ok(matrix)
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
    fn parses_config_with_utf8_bom() {
        let bom_json = "\u{feff}{\"control_mode\":\"ActWithGuardrails\",\"confirm_risky_actions\":true}";
        let cfg = AppConfig::parse_json_str(bom_json).expect("BOM config should parse");
        assert_eq!(cfg.control_mode, ControlMode::ActWithGuardrails);
    }

    #[test]
    fn test_norm_to_screen_clamps() {
        assert_eq!(normalized_offset(0.0, 0.0, 1920, 1080), (0, 0));
        assert_eq!(normalized_offset(1000.0, 1000.0, 1920, 1080), (1919, 1079));
        assert_eq!(normalized_offset(500.0, 500.0, 1920, 1080), (960, 540));
        assert_eq!(normalized_offset(-20.0, 1500.0, 1001, 1001), (0, 1000));
    }

    #[test]
    fn test_parse_inline_quickshot_tags() {
        let msg = r#"Look at the top right [QUICKSHOT:{"action":"guide_circle","x":850,"y":120,"label":"Settings"}] and then [QUICKSHOT:{"action":"click","x":850,"y":120}] please."#;
        let cmds = parse_quickshot_commands(msg);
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
            parse_quickshot_commands("circle 500 300 Click here"),
            vec![ActionCommand::GuideCircle {
                x: 500.0,
                y: 300.0,
                radius: Some(46.0),
                label: Some("Click here".to_string()),
                color: None,
            }]
        );
        assert_eq!(
            parse_quickshot_commands("hotkey Ctrl+Shift+Esc"),
            vec![ActionCommand::Hotkey {
                keys: vec!["ctrl".into(), "shift".into(), "esc".into()],
                window_id: None,
            }]
        );
        assert_eq!(
            parse_quickshot_commands("type Hello world"),
            vec![ActionCommand::TypeText {
                text: "Hello world".into(),
                press_enter: Some(false),
                window_id: None,
            }]
        );
        assert_eq!(
            parse_quickshot_commands("windows"),
            vec![ActionCommand::ListWindows]
        );
        assert_eq!(
            parse_quickshot_commands(r#"folder "C:\Users""#),
            vec![ActionCommand::OpenFolder {
                path: r#"C:\Users"#.into(),
            }]
        );
        assert_eq!(
            parse_quickshot_commands("clear"),
            vec![ActionCommand::ClearOverlay]
        );
        assert!(!overlay_request("Draw an icon in Paint"));
        assert!(!overlay_request("Write button text in Notepad"));
        assert!(overlay_request("circle on this screen"));
        assert!(overlay_request("arrow over this button"));
        assert!(overlay_request("box directly on my desktop"));
        assert!(overlay_request("annotate this"));
        assert_eq!(parse_quickshot_commands("stop"), vec![ActionCommand::Stop]);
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

#[test]
fn plaintext_authentication_is_never_serialized() {
    let mut cfg = AppConfig::default();
    cfg.gemini_api_key = "test-sensitive".into();
    let output = serde_json::to_string(&cfg).unwrap();
    assert!(!output.contains("test-sensitive"));
}

#[test]
fn explicit_stops_accept_polite_requests() {
    assert_eq!(
        stop_intent("Could you please stop listening?"),
        Some("stop_listening")
    );
    assert_eq!(stop_intent("Please, end desktop control."), Some("end_control"));
    assert_eq!(stop_intent("Do not stop listening."), None);
    assert_eq!(stop_intent("Tell me how to stop listening"), None);
}
