use crate::a11y::{foreground_window_title, format_ui_tree_for_model};
use crate::audio::MicService;
use crate::bridge::{
    BridgeEvent, BridgeService, BridgeStatusSnapshot, GEMINI_SYSTEM_PROMPT, HTTP_PORT, WS_PORT,
};
use crate::capture::ScreenCaptureService;
use crate::executor::{execute_command, InputGuard};
use crate::gemini_live::{GeminiLiveClient, LiveUiEvent};
use crate::overlay::{set_window_capture_excluded, OverlayHandle, RimMode};
use crate::protocol::{
    norm_to_screen, now_hms, parse_skydive_commands, video_quality_to_jpeg, ActionCommand,
    ActivityEntry, ActivityKind, AppConfig, BrainMode, ControlMode, PendingApproval, RiskLevel,
    SessionState, SpeedMode, UiElement, CAPTURE_EDGE_TIERS, MIC_VOLUME_MAX, MIC_VOLUME_MIN,
    VIDEO_QUALITY_MAX, VIDEO_QUALITY_MIN,
};
use crate::safety::{
    arm_physical_mouse_monitor, assess_risk, clear_takeover, set_double_esc_enabled,
    set_physical_mouse_enabled, take_takeover_reason, trigger_takeover,
};
use eframe::egui::{self, Color32, RichText, Rounding, Stroke, Vec2};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    LiveSession,
    GeminiApi,
    UiTreeOverlay,
    SafetyLog,
}

mod chrome;
mod router;
mod decisions;
mod dispatch;
use dispatch::{Dispatch, Tool, WorkerEvent};
mod icons;
mod live;
mod mini;
use crate::events::UiSender;
mod widgets;
use icons::{draw, Icon};
use widgets::*;

pub const WORKSPACE_SIZE: Vec2 = Vec2::new(1200., 750.);

pub struct QuickShotApp {
    config: AppConfig,
    active_tab: Tab,
    session_state: SessionState,
    input_guard: InputGuard,
    mini_pill: bool,
    mini: mini::MiniWindow,
    feed_expanded: bool,
    opened_at: Instant,
    logo: egui::TextureHandle,
    mini_logo: egui::TextureHandle,
    command_input: String,
    toast: Option<(String, Instant)>,

    overlay: OverlayHandle,
    capture: Arc<ScreenCaptureService>,
    mic: MicService,
    bridge: BridgeService,
    decision: Option<Receiver<String>>,
    gemini: GeminiLiveClient,

    bridge_rx: Receiver<BridgeEvent>,
    live_rx: Receiver<LiveUiEvent>,
    live_tx: UiSender<LiveUiEvent>,
    exec_rx: Receiver<WorkerEvent>,
    exec_tx: UiSender<WorkerEvent>,
    dispatch: Dispatch,
    talking: bool,
    was_speaking: bool,
    manual_voice: bool,

    preview_tex: Option<egui::TextureHandle>,
    preview_seq: u64,

    ui_window_title: String,
    ui_elements: Vec<UiElement>,
    last_auto_scan: Instant,
    last_foreground: isize,

    pending_approval: Option<PendingApproval>,
    activity: VecDeque<ActivityEntry>,
    transcripts: VecDeque<(String, String, String)>,

    last_status_sync: Instant,
    applied_hud_exclude: bool,
    hud_hwnd: isize,

    screenshot_path: Option<std::path::PathBuf>,
    screenshot_frames: u32,
    screenshot_requested: bool,
}

impl QuickShotApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        overlay: OverlayHandle,
        hud_hwnd: isize,
        screenshot_path: Option<std::path::PathBuf>,
    ) -> Self {
        apply_theme(&cc.egui_ctx);
        crate::a11y::warm_up();
        let mark = image::load_from_memory(include_bytes!("../browser-extension/quickshot.png"))
            .expect("embedded QuickShot logo")
            .to_rgba8();
        let logo = cc.egui_ctx.load_texture(
            "quickshot_logo",
            egui::ColorImage::from_rgba_unmultiplied(
                [mark.width() as usize, mark.height() as usize],
                mark.as_raw(),
            ),
            egui::TextureOptions::LINEAR,
        );
        let sapphire = image::load_from_memory(include_bytes!("../assets/sapphire_q_logo.png"))
            .expect("embedded Sapphire Q logo")
            .to_rgba8();
        let mini_logo = cc.egui_ctx.load_texture(
            "quickshot_mini_logo",
            egui::ColorImage::from_rgba_unmultiplied(
                [sapphire.width() as usize, sapphire.height() as usize],
                sapphire.as_raw(),
            ),
            egui::TextureOptions::LINEAR,
        );

        let config = AppConfig::load();
        set_double_esc_enabled(config.double_esc_kill_switch);
        set_physical_mouse_enabled(config.physical_mouse_takeover);
        overlay.set_options(config.show_ai_cursor, config.show_screen_rim);
        overlay.set_hud_hwnd(hud_hwnd);

        let capture = Arc::new(ScreenCaptureService::start(
            config.speed_mode,
            config.capture_max_edge,
            config.video_quality,
        ));
        capture.set_preview_repaint(cc.egui_ctx.clone());
        let mic = MicService::new();
        mic.set_volume(config.microphone_volume);
        let (bridge_tx, bridge_rx) = UiSender::channel(&cc.egui_ctx);
        let bridge = BridgeService::start(bridge_tx);
        let (live_tx, live_rx) = UiSender::channel(&cc.egui_ctx);
        let (exec_tx, exec_rx) = UiSender::channel(&cc.egui_ctx);

        let mut app = Self {
            config,
            active_tab: Tab::LiveSession,
            session_state: SessionState::Live,
            input_guard: InputGuard::default(),
            mini_pill: false,
            mini: mini::MiniWindow::install(hud_hwnd),
            feed_expanded: false,
            opened_at: Instant::now(),
            logo,
            mini_logo,
            command_input: String::new(),
            toast: None,
            overlay,
            capture,
            mic,
            bridge,
            decision: None,
            gemini: GeminiLiveClient::new(),
            bridge_rx,
            live_rx,
            live_tx,
            exec_rx,
            exec_tx,
            preview_tex: None,
            preview_seq: 0,
            ui_window_title: String::new(),
            ui_elements: Vec::new(),
            last_auto_scan: Instant::now(),
            last_foreground: 0,
            pending_approval: None,
            dispatch: Dispatch::default(),
            talking: false,
            was_speaking: false,
            manual_voice: false,
            activity: VecDeque::new(),
            transcripts: VecDeque::new(),
            last_status_sync: Instant::now() - Duration::from_secs(10),
            applied_hud_exclude: false,
            hud_hwnd,
            screenshot_path,
            screenshot_frames: 0,
            screenshot_requested: false,
        };

        // Keep main HUD window capturable by default (only overlay is excluded by default).
        if app.config.hide_hud_from_capture && hud_hwnd != 0 {
            app.applied_hud_exclude = set_window_capture_excluded(hud_hwnd, true);
        }

        app.sync_overlay_rim();
        app.log(
            "System",
            format!(
                "QuickShot ready · Bridge ws://127.0.0.1:{} & http://127.0.0.1:{}",
                WS_PORT, HTTP_PORT
            ),
            ActivityKind::Info,
        );
        if app.overlay.is_excluded_from_capture() {
            app.log(
                "Overlay",
                "Overlay hidden from capture (WDA_EXCLUDEFROMCAPTURE)",
                ActivityKind::Info,
            );
        }
        app
    }

    fn log(&mut self, source: impl Into<String>, message: impl Into<String>, kind: ActivityKind) {
        self.activity.push_front(ActivityEntry {
            time: now_hms(),
            source: source.into(),
            message: message.into(),
            kind,
        });
        while self.activity.len() > 200 {
            self.activity.pop_back();
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(3)));
    }

    fn sync_overlay_rim(&mut self) {
        let rim = match (self.session_state, self.config.control_mode) {
            (SessionState::Live, ControlMode::ActWithGuardrails) => RimMode::AiActiveBlue,
            (SessionState::Live, ControlMode::GuideOnly) => RimMode::GuideCyan,
            (SessionState::PausedTakeover, _)
            | (SessionState::AwaitingApproval, _)
            | (SessionState::Idle, _) => RimMode::Hidden,
        };
        self.overlay.set_rim_mode(rim);
        let armed = self.session_state == SessionState::Live
            && self.config.control_mode == ControlMode::ActWithGuardrails
            && self.config.physical_mouse_takeover;
        arm_physical_mouse_monitor(armed);
    }

    fn emergency_stop(&mut self, reason: &str) {
        self.cancel_actions(reason);
        self.set_talking(false);
        self.session_state = SessionState::PausedTakeover;
        self.pending_approval = None;
        arm_physical_mouse_monitor(false);
        self.overlay.release_ai_cursor();
        crate::cursor_cloak::restore_os_cursor_sync();
        self.overlay.clear_annotations();
        self.sync_overlay_rim();
        self.log("Safety", reason, ActivityKind::Safety);
        self.show_toast(reason);
    }

    fn resume_live(&mut self) {
        if self.pending_approval.is_some() {
            return;
        }
        clear_takeover();
        self.clear_failure_lock();
        self.session_state = SessionState::Live;
        self.sync_overlay_rim();
        self.log("Session", "Resumed Live mode", ActivityKind::Info);
    }

    fn set_talking(&mut self, active: bool) {
        if active == self.talking {
            return;
        }
        self.talking = active;
        if active {
            self.gemini.set_talking(true);
            self.mic.set_pcm_sender(self.gemini.pcm_sender());
            self.mic.start();
        } else {
            self.mic.set_pcm_sender(None);
            self.gemini.set_talking(false);
            self.mic.stop();
        }
    }

    fn copy_to_clipboard(&mut self, text: &str, ok_msg: &str) {
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text.to_string())) {
            Ok(()) => self.show_toast(ok_msg),
            Err(e) => self.show_toast(format!("Clipboard failed: {}", e)),
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        self.poll_decision();
        // 1. Hardware kill-switch / physical mouse takeover
        if self.session_state != SessionState::PausedTakeover
            && crate::safety::is_takeover_triggered()
        {
            let reason =
                take_takeover_reason().unwrap_or_else(|| "Emergency takeover triggered".into());
            self.emergency_stop(&reason);
        }

        // 2. Incoming browser bridge commands
        while let Ok(ev) = self.bridge_rx.try_recv() {
            match ev {
                BridgeEvent::Command { source, cmd } => {
                    self.enqueue_command(source, cmd);
                }
                BridgeEvent::Commands { source, cmds } => self.enqueue_group(source, cmds),
                BridgeEvent::ClientConnected(n) => {
                    self.log(
                        "Bridge",
                        format!("Gemini browser tab connected ({} active)", n),
                        ActivityKind::Info,
                    );
                }
                BridgeEvent::ClientDisconnected(n) => {
                    self.log(
                        "Bridge",
                        format!("Browser tab disconnected ({} remaining)", n),
                        ActivityKind::Info,
                    );
                }
                BridgeEvent::Log(msg) => self.log("Bridge", msg, ActivityKind::Warning),
            }
        }

        // 3. Incoming Direct Gemini Live API events
        while let Ok(ev) = self.live_rx.try_recv() {
            match ev {
                LiveUiEvent::Connected => {
                    self.log(
                        "Gemini API",
                        "Live WebSocket session connected",
                        ActivityKind::Info,
                    );
                    if !self.manual_voice {
                        self.mic.set_pcm_sender(self.gemini.pcm_sender());
                    }
                }
                LiveUiEvent::Disconnected(reason) => {
                    self.cancel_native(None);
                    self.set_talking(false);
                    self.log(
                        "Gemini API",
                        format!("Disconnected: {}", reason),
                        ActivityKind::Warning,
                    );
                    self.mic.set_pcm_sender(None);
                }
                LiveUiEvent::VoiceActivity => {
                    self.overlay.set_voice_listening(Duration::from_millis(650));
                }
                LiveUiEvent::Transcript { who, text } => {
                    if who == "You" {
                        self.overlay.set_voice_listening(Duration::from_millis(550));
                    }
                    self.transcripts.push_back((now_hms(), who, text));
                    while self.transcripts.len() > 100 {
                        self.transcripts.pop_front();
                    }
                }
                LiveUiEvent::ToolCommand {
                    id,
                    name,
                    cmd,
                    t0,
                    t1_ws_send,
                    t2_gemini_call,
                } => {
                    self.submit(
                        "Gemini Live API".into(),
                        cmd,
                        Some(Tool {
                            id,
                            name,
                            t0,
                            t1_ws_send,
                            t2_gemini_call: Some(t2_gemini_call),
                        }),
                        t0,
                    );
                }
                LiveUiEvent::LatencyReport(trace) => {
                    self.record_latency_trace(trace);
                }
                LiveUiEvent::Cancelled(ids) => self.cancel_native(Some(&ids)),
                LiveUiEvent::Error(err) => {
                    self.log("Gemini API", &err, ActivityKind::Error);
                    self.show_toast(err);
                }
            }
        }

        // 4. Finished executor tasks
        self.poll_dispatch();
        if self.manual_voice && self.gemini.is_connected() {
            self.set_talking(
                self.session_state == SessionState::Live && crate::safety::push_to_talk_held(),
            );
            ctx.request_repaint_after(Duration::from_millis(12));
        } else {
            self.set_talking(false);
        }
        let outside_quickshot =
            self.hud_hwnd == 0 || crate::a11y::foreground_hwnd() != self.hud_hwnd;
        let speaking_now = outside_quickshot
            && ((self.talking && self.session_state == SessionState::Live)
                || (self.mic.is_active() && self.mic.level() >= 0.042));
        if speaking_now {
            self.overlay.set_voice_listening(Duration::from_millis(520));
        } else if self.was_speaking && self.gemini.is_connected() && outside_quickshot {
            self.overlay.hint_pointer("thinking", 1200);
        }
        self.was_speaking = speaking_now;

        // 5. Update screen preview texture
        let show_preview = !self.mini_pill && self.active_tab == Tab::LiveSession;
        self.capture.set_preview_enabled(show_preview);
        if show_preview {
            if let Some(frame) = self.capture.take_preview_if_newer(self.preview_seq) {
                self.preview_seq = frame.seq;
                let color_img = frame.image;
                match &mut self.preview_tex {
                    Some(tex) => tex.set(color_img, egui::TextureOptions::LINEAR),
                    None => {
                        self.preview_tex = Some(ctx.load_texture(
                            "quickshot_preview",
                            color_img,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                }
            }
        }

        // 6. Auto-scan UI tree if toggled
        let current = crate::a11y::foreground_hwnd();
        if current != self.last_foreground {
            self.last_foreground = current;
            crate::a11y::invalidate_cache();
            if self.config.auto_scan_ui {
                self.last_auto_scan = Instant::now() - Duration::from_secs(3);
            }
        }
        if self.config.auto_scan_ui
            && current != 0
            && self.last_auto_scan.elapsed() >= Duration::from_secs(3)
        {
            self.last_auto_scan = Instant::now();
            self.scan_ui_tree(false);
        }

        // 7. Periodically sync status snapshot to bridge
        if self.last_status_sync.elapsed() >= Duration::from_millis(500) {
            self.last_status_sync = Instant::now();
            self.bridge.update_status(BridgeStatusSnapshot {
                session_state: self.session_state,
                control_mode: self.config.control_mode,
                speed_mode: self.config.speed_mode,
                overlay_excluded: self.overlay.is_excluded_from_capture(),
                connected_clients: self.bridge.connected_clients(),
            });
        }
    }

    fn render_approval_banner(&mut self, ui: &mut egui::Ui) {
        let Some(pending) = self.pending_approval.clone() else {
            return;
        };
        egui::Frame::none()
            .fill(Color32::from_rgb(51, 41, 29))
            .stroke(Stroke::new(1.5_f32, ACCENT_AMBER))
            .rounding(Rounding::same(10.0))
            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Confirmation required")
                                .font(bold(16.))
                                .color(ACCENT_AMBER),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{}  |  Window: {}",
                                pending.summary, pending.target_window
                            ))
                            .strong()
                            .size(14.0)
                            .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Reason: {} ({})",
                                pending.reason, pending.created_label
                            ))
                            .size(13.5)
                            .color(Color32::from_rgb(252, 224, 170)),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Deny").strong().color(TEXT_PRIMARY),
                                    )
                                    .fill(Color32::from_rgb(92, 32, 38))
                                    .stroke(Stroke::new(1.0_f32, ACCENT_RED))
                                    .rounding(Rounding::same(8.0))
                                    .min_size(Vec2::new(76.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.decide(false);
                                self.log(
                                    "Guardrail",
                                    format!("Denied: {}", pending.summary),
                                    ActivityKind::Safety,
                                );
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Approve Once")
                                            .strong()
                                            .color(Color32::from_rgb(6, 28, 22)),
                                    )
                                    .fill(ACCENT_EMERALD)
                                    .rounding(Rounding::same(8.0))
                                    .min_size(Vec2::new(112.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.decide(true);
                                self.log(
                                    "Guardrail",
                                    format!("Approved once: {}", pending.summary),
                                    ActivityKind::Action,
                                );
                            }
                        });
                    });
                });
            });
        ui.add_space(10.0);
    }

    fn render_gemini_api_tab(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_heading(ui, Icon::Spark, "Gemini Live API");
            ui.label(
                RichText::new(
                    "Stream screen frames and microphone audio directly to Gemini using an API key.",
                )
                .size(14.0)
                .color(TEXT_MUTED),
            );
            ui.add_space(12.0);

            egui::Grid::new("gemini_api_grid")
                .num_columns(2)
                .spacing([14.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Gemini API Key:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.gemini_api_key)
                            .password(true)
                            .desired_width(420.0)
                            .hint_text("AIza…"),
                    );
                    ui.end_row();

                    ui.label("Model:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.gemini_model)
                            .desired_width(420.0),
                    );
                    ui.end_row();

                    ui.label("Voice input");
                    if ui.add_enabled(!self.gemini.is_active(),egui::Checkbox::new(&mut self.config.push_to_talk,"Push to talk · hold F8 while connected"))
                        .on_hover_text("Optional for the native API. Applies on the next connection. F8 also reaches the foreground app.").changed(){
                        self.config.save();
                    }
                    ui.end_row();
                    ui.label("AI Brain Pattern:");
                    ui.horizontal(|ui| {
                        ui.radio_value(
                            &mut self.config.dual_model_mode,
                            false,
                            "Single-model (lowest latency)",
                        );
                        ui.radio_value(
                            &mut self.config.dual_model_mode,
                            true,
                            "Dual-model (front voice + actor)",
                        );
                    });
                    ui.end_row();

                    ui.label("Max Edge (px):");
                    ui.horizontal_wrapped(|ui| {
                        for &tier in &CAPTURE_EDGE_TIERS[..5] {
                            let selected = self.config.capture_max_edge == tier;
                            let btn = egui::Button::new(
                                RichText::new(format!("{}", tier))
                                    .size(13.5)
                                    .color(if selected {
                                        Color32::from_rgb(7, 22, 32)
                                    } else {
                                        TEXT_PRIMARY
                                    }),
                            )
                            .fill(if selected { ACCENT } else { BG_CARD_ALT })
                            .rounding(Rounding::same(6.0));
                            if ui.add(btn).clicked() {
                                self.config.capture_max_edge = tier;
                                self.capture.set_encoding(
                                    self.config.capture_max_edge,
                                    self.config.video_quality,
                                );
                                self.config.save();
                            }
                        }
                    });
                    ui.end_row();

                    let mapped_q = video_quality_to_jpeg(self.config.video_quality);
                    ui.label(format!("Video Quality (0.1–4.0, JPEG {}):", mapped_q));
                    if ui
                        .add(
                            egui::Slider::new(
                                &mut self.config.video_quality,
                                VIDEO_QUALITY_MIN..=VIDEO_QUALITY_MAX,
                            )
                            .step_by(0.1),
                        )
                        .changed()
                    {
                        self.capture
                            .set_encoding(self.config.capture_max_edge, self.config.video_quality);
                    }
                    ui.end_row();

                    ui.label("Mic Volume (0.0–2.0):");
                    if ui
                        .add(
                            egui::Slider::new(
                                &mut self.config.microphone_volume,
                                MIC_VOLUME_MIN..=MIC_VOLUME_MAX,
                            )
                            .step_by(0.05),
                        )
                        .changed()
                    {
                        self.mic.set_volume(self.config.microphone_volume);
                    }
                    ui.end_row();
                });

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if self.gemini.is_active() {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Disconnect").strong())
                                .fill(Color32::from_rgb(120, 32, 42))
                                .rounding(Rounding::same(8.0)),
                        )
                        .clicked()
                    {
                        self.cancel_native(None);
                        self.set_talking(false);
                        self.gemini.disconnect();
                        self.mic.set_pcm_sender(None);
                    }
                } else if primary_btn(ui, "Connect Gemini Live API").clicked() {
                    self.config.brain_mode = BrainMode::GeminiLiveApi;
                    self.config.save();
                    self.cancel_native(None);
                    self.manual_voice = self.config.push_to_talk;
                    if self.manual_voice {
                        self.mic.set_pcm_sender(None);
                        self.mic.stop();
                    }
                    (self.live_tx, self.live_rx) = UiSender::channel(ui.ctx());
                    self.gemini.set_push_to_talk(self.manual_voice);
                    self.gemini.connect(
                        self.config.gemini_api_key.clone(),
                        self.config.gemini_model.clone(),
                        self.config.dual_model_mode,
                        Arc::clone(&self.capture),
                        self.live_tx.clone(),
                    );
                }
                pill(
                    ui,
                    &self.gemini.status_text(),
                    if self.gemini.is_connected() {
                        ACCENT_EMERALD
                    } else {
                        TEXT_MUTED
                    },
                );
            });
        });

        ui.add_space(10.0);
        card(ui, |ui| {
            section_heading(ui, Icon::List, "Live transcript");
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .show(ui, |ui| {
                    if self.transcripts.is_empty() {
                        ui.label(
                            RichText::new("No API transcripts yet.")
                                .size(14.0)
                                .color(TEXT_MUTED),
                        );
                    }
                    for (ts, who, txt) in &self.transcripts {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(ts).size(10.5).color(TEXT_MUTED));
                            ui.label(
                                RichText::new(format!("{}:", who))
                                    .strong()
                                    .color(if who == "You" { ACCENT } else { ACCENT_EMERALD }),
                            );
                            ui.label(RichText::new(txt).color(TEXT_PRIMARY));
                        });
                    }
                });
        });
    }

    fn render_ui_tree_overlay_tab(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_heading(
                ui,
                if self.config.hide_hud_from_capture {
                    Icon::EyeOff
                } else {
                    Icon::Eye
                },
                "Overlay display",
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut self.config.show_ai_cursor, "Dedicated AI cursor flight")
                    .changed()
                {
                    self.overlay
                        .set_options(self.config.show_ai_cursor, self.config.show_screen_rim);
                    self.config.save();
                }
                if ui
                    .checkbox(
                        &mut self.config.show_screen_rim,
                        "Animated bluish side-screen glow when AI uses cursor",
                    )
                    .changed()
                {
                    self.overlay
                        .set_options(self.config.show_ai_cursor, self.config.show_screen_rim);
                    self.config.save();
                }
                if ui
                    .checkbox(
                        &mut self.config.hide_hud_from_capture,
                        "Hide main HUD from screen capture",
                    )
                    .on_hover_text(
                        "Off by default so screenshots include the HUD. The transparent overlay is always hidden from capture.",
                    )
                    .changed()
                {
                    self.applied_hud_exclude = set_window_capture_excluded(
                        self.hud_hwnd,
                        self.config.hide_hud_from_capture,
                    );
                    self.config.save();
                }
            });
        });

        ui.add_space(10.0);

        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_heading(ui, Icon::Tree, "Windows UI Automation tree");
                if primary_btn(ui, "Scan Active Window").clicked() {
                    self.scan_ui_tree(true);
                }
                ui.checkbox(&mut self.config.auto_scan_ui, "Auto-scan (3s)");
                if subtle_btn(ui, "Copy for Model").clicked() {
                    let s = format_ui_tree_for_model(&self.ui_window_title, &self.ui_elements);
                    self.copy_to_clipboard(&s, "Copied UI tree wrapped in untrusted boundary");
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(if self.ui_window_title.is_empty() {
                    "Click Scan Active Window to inspect real native buttons, roles, and 0-1000 bounding boxes."
                        .to_string()
                } else {
                    format!(
                        "Window: \"{}\"  ·  {} interactive controls",
                        self.ui_window_title,
                        self.ui_elements.len()
                    )
                })
                .size(14.0)
                .color(TEXT_MUTED),
            );
            ui.add_space(8.0);

            let (sw, sh) = self.capture.screen_size();
            let mut highlight_cmd: Option<ActionCommand> = None;

            egui::ScrollArea::vertical()
                .max_height(360.0)
                .show(ui, |ui| {
                    egui::Grid::new("uia_table")
                        .striped(true)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("#ID").strong().color(ACCENT));
                            ui.label(RichText::new("Role").strong().color(TEXT_MUTED));
                            ui.label(RichText::new("Name").strong().color(TEXT_MUTED));
                            ui.label(RichText::new("Center (0-1000)").strong().color(TEXT_MUTED));
                            ui.label(RichText::new("Action").strong().color(TEXT_MUTED));
                            ui.end_row();

                            for el in &self.ui_elements {
                                let (cx, cy) = el.center();
                                ui.label(format!("#{}", el.id));
                                ui.label(RichText::new(&el.role).color(ACCENT_VIOLET));
                                ui.label(&el.name);
                                ui.label(format!("({:.0}, {:.0})", cx, cy));
                                if subtle_btn(ui, "Highlight").clicked() {
                                    let _ = norm_to_screen(el.x, el.y, sw, sh);
                                    highlight_cmd = Some(ActionCommand::GuideBox {
                                        x: el.x,
                                        y: el.y,
                                        w: el.w,
                                        h: el.h,
                                        label: Some(format!("#{} {}", el.id, el.role)),
                                        color: Some("cyan".into()),
                                    });
                                }
                                ui.end_row();
                            }
                        });
                });

            if let Some(cmd) = highlight_cmd {
                self.enqueue_command("UI Tree".into(), cmd);
            }
        });
    }

    fn render_safety_log_tab(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_heading(ui, Icon::ShieldCheck, "Safety, takeover and privacy");
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(
                        &mut self.config.double_esc_kill_switch,
                        "Double-Escape global kill switch (1000 ms)",
                    )
                    .changed()
                {
                    set_double_esc_enabled(self.config.double_esc_kill_switch);
                    self.config.save();
                }
                if ui
                    .checkbox(
                        &mut self.config.physical_mouse_takeover,
                        "Physical mouse handoff (optional — off by default; Double-Esc hands over cursor)",
                    )
                    .changed()
                {
                    set_physical_mouse_enabled(self.config.physical_mouse_takeover);
                    self.sync_overlay_rim();
                    self.config.save();
                }
                if ui
                    .checkbox(
                        &mut self.config.confirm_risky_actions,
                        "Pause & confirm destructive / shell / email / payment actions",
                    )
                    .changed()
                {
                    self.config.save();
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                status_pill(ui, "Prompt-Injection Boundary Active", ACCENT_EMERALD);
                status_pill(ui, "In-Memory Only · No Video/Audio Saved", ACCENT_EMERALD);
                status_pill(ui, "Synthetic Tag: Random + 0xB4xxxxxx", ACCENT);
            });
        });

        ui.add_space(10.0);

        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_heading(ui, Icon::Activity, "Latency telemetry (T0–T7)");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if subtle_btn(ui, "Copy Latency JSON").clicked() {
                        let json = serde_json::to_string_pretty(self.traces())
                            .unwrap_or_else(|_| "[]".into());
                        self.copy_to_clipboard(&json, "Copied T0–T7 latency telemetry JSON");
                    }
                });
            });
            ui.add_space(6.0);
            if self.traces().is_empty() {
                ui.label(
                    RichText::new("No latency traces recorded yet. Run a command to capture T0–T7 timings.")
                        .size(13.5)
                        .color(TEXT_MUTED),
                );
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("latency_traces_scroll")
                    .max_height(180.0)
                    .show(ui, |ui| {
                        for tr in self.traces().iter().take(20) {
                            ui.label(
                                RichText::new(tr.format_summary())
                                    .size(13.0)
                                    .color(if tr.ok { TEXT_PRIMARY } else { ACCENT_AMBER }),
                            );
                        }
                    });
            }
        });

        ui.add_space(10.0);

        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_heading(ui, Icon::List, "Activity log");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if subtle_btn(ui, "Clear Log").clicked() {
                        self.activity.clear();
                    }
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(350.0)
                .show(ui, |ui| {
                    for entry in &self.activity {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&entry.time).size(13.0).color(TEXT_MUTED));
                            pill(ui, &entry.source, activity_color(entry.kind));
                            ui.label(RichText::new(&entry.message).size(14.0).color(TEXT_PRIMARY));
                        });
                    }
                });
        });
    }
}

impl eframe::App for QuickShotApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_window(ctx);
        self.poll_events(ctx);

        if self.mini_pill && self.pending_approval.is_some() {
            self.expand(ctx);
        }

        if self.mini_pill {
            self.render_mini_pill(ctx);
        } else {
            self.render_header(ctx);
            self.render_footer(ctx);
            let s = scale(ctx);
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::none()
                        .fill(BG_APP)
                        .inner_margin(egui::Margin::symmetric(12. * s, 14. * s)),
                )
                .show(ctx, |ui| {
                    self.render_approval_banner(ui);
                    let h = ui.available_height();
                    let scroll = if self.active_tab == Tab::LiveSession {
                        egui::ScrollArea::vertical()
                    } else {
                        egui::ScrollArea::both()
                    };
                    scroll
                        .id_salt(("workspace", self.active_tab as u8))
                        .auto_shrink([false, false])
                        .show(ui, |ui| match self.active_tab {
                            Tab::LiveSession => self.render_live_session_tab(ui, h),
                            Tab::GeminiApi => self.render_gemini_api_tab(ui),
                            Tab::UiTreeOverlay => self.render_ui_tree_overlay_tab(ui),
                            Tab::SafetyLog => self.render_safety_log_tab(ui),
                        });
                });
            self.render_toast(ctx);
        }

        // Handle optional --screenshot <file.png> verification mode
        if let Some(path) = self.screenshot_path.clone() {
            self.screenshot_frames = self.screenshot_frames.saturating_add(1);
            let mut captured = None;
            ctx.input(|i| {
                for ev in &i.raw.events {
                    if let egui::Event::Screenshot { image, .. } = ev {
                        captured = Some(Arc::clone(image));
                    }
                }
            });
            if let Some(img) = captured {
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
                let w = img.width() as u32;
                let h = img.height() as u32;
                let raw: Vec<u8> = img
                    .pixels
                    .iter()
                    .flat_map(|p| [p.r(), p.g(), p.b(), p.a()])
                    .collect();
                let _ = image::save_buffer(&path, &raw, w, h, image::ColorType::Rgba8);
                self.screenshot_path = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if !self.screenshot_requested && self.screenshot_frames >= 120 {
                self.screenshot_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
            }
            ctx.request_repaint();
        } else {
            // Commands and preview frames wake the UI immediately. Poll faster when mic is active.
            let wait_ms = if self.mic.is_active() || self.talking {
                25
            } else {
                80
            };
            ctx.request_repaint_after(Duration::from_millis(wait_ms));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.config.save();
        self.cancel_actions("QuickShot closed");
        self.set_talking(false);
        self.gemini.disconnect();
        self.mic.stop();
        self.overlay.release_ai_cursor();
        crate::cursor_cloak::restore_os_cursor_sync();
        self.overlay.shutdown();
    }
}

fn section_heading(ui: &mut egui::Ui, icon: Icon, title: &str) {
    let size = 19.;
    let w = width(ui, title, semi(size * 0.93)) + size * 1.62 + 2.;
    let (area, _) = ui.allocate_exact_size(egui::vec2(w, 29.), egui::Sense::hover());
    heading(ui, area.left_center(), icon, title, size, ACCENT);
}

fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(12.0))
        .inner_margin(egui::Margin::same(16.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::none()
        .fill(color.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.45)))
        .rounding(Rounding::same(99.0))
        .inner_margin(egui::Margin::symmetric(9.0, 3.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(13.0).color(color));
        });
}

fn status_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::none()
        .fill(color.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.45)))
        .rounding(Rounding::same(99.0))
        .inner_margin(egui::Margin::symmetric(9.0, 3.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (dot_rect, _) =
                    ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
                ui.painter().circle_filled(dot_rect.center(), 3.2, color);
                ui.label(RichText::new(text).size(13.0).color(color));
            });
        });
}

fn primary_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .strong()
                .size(14.0)
                .color(Color32::from_rgb(7, 22, 32)),
        )
        .fill(ACCENT)
        .rounding(Rounding::same(8.0))
        .min_size(Vec2::new(0.0, 28.0)),
    )
}

fn subtle_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(14.5).color(TEXT_PRIMARY))
            .fill(BG_CARD_ALT)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .rounding(Rounding::same(8.0))
            .min_size(Vec2::new(0.0, 28.0)),
    )
}

fn activity_color(kind: ActivityKind) -> Color32 {
    match kind {
        ActivityKind::Info => ACCENT,
        ActivityKind::Guide => ACCENT_VIOLET,
        ActivityKind::Action => ACCENT_EMERALD,
        ActivityKind::Warning => ACCENT_AMBER,
        ActivityKind::Safety => ACCENT_RED,
        ActivityKind::Error => ACCENT_RED,
    }
}
