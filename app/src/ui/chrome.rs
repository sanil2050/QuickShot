use super::*;
use egui::{pos2, vec2, Align2, FontId, Rect, Ui};

impl QuickShotApp {
    fn brand(&self, ui: &Ui, x: f32, y: f32, size: f32) -> f32 {
        let logo = Rect::from_center_size(pos2(x + size * 0.5, y), Vec2::splat(size));
        egui::Image::from_texture(&self.logo).paint_at(ui, logo);
        label(
            ui,
            pos2(logo.right() + size * 0.29, y),
            "QuickShot",
            semi(size * 0.72),
            TEXT_PRIMARY,
        )
        .right()
    }

    pub(super) fn status(&self) -> (Color32, &'static str) {
        let color = match self.session_state {
            SessionState::Idle => TEXT_MUTED,
            SessionState::Live => ACCENT_EMERALD,
            SessionState::PausedTakeover => ACCENT_RED,
            SessionState::AwaitingApproval => ACCENT_AMBER,
        };
        (color, self.session_state.label())
    }

    pub(super) fn render_header(&mut self, ctx: &egui::Context) {
        let s = scale(ctx);
        let narrow = ctx.screen_rect().width() < 830. * s;
        let top_h = if narrow { 85. } else { 46. } * s;
        let nav_h = 43. * s;
        egui::TopBottomPanel::top("workspace_header")
            .frame(egui::Frame::none().fill(CHROME)).show_separator_line(false)
            .exact_height(top_h + nav_h)
            .show(ctx, |ui| {
                let bounds = ui.max_rect();
                let y = bounds.top() + 23. * s;
                let end = self.brand(ui, bounds.left() + if narrow {14.} else {25.} * s, y, 32.*s);
                divider(ui, end+23.*s, y, 21.*s);
                let (tint, state) = self.status();
                ui.painter().circle_filled(pos2(end+49.*s,y),4.9*s,tint);
                let elapsed = self.opened_at.elapsed().as_secs();
                let text = if self.session_state == SessionState::Live {
                    format!("Live  ·  {:02}:{:02}:{:02}", elapsed / 3600, elapsed / 60 % 60, elapsed % 60)
                } else {
                    state.into()
                };
                let status = label(ui, pos2(end+62.*s,y), &text, FontId::proportional(15.5*s), TEXT_PRIMARY);
                if self.session_state == SessionState::Live {
                    ui.interact(status,ui.id().with("elapsed"),egui::Sense::hover()).on_hover_text("Time since QuickShot opened");
                }

                let right = bounds.right() - 12.*s;
                let btn_y = if narrow { bounds.top()+47.*s } else { y - 14.5*s };
                let stop = if self.config.double_esc_kill_switch { "Stop session (Esc ×2)" } else { "Stop session" };
                if Button::new(stop).with(Icon::Stop).tone(Tone::Danger)
                    .show(ui, rect(right-169.*s,btn_y,169.*s,29.*s),13.5*s).clicked() {
                    self.emergency_stop("Stopped via HUD STOP button");
                }
                if Button::new("Mini").show(ui,rect(right-241.*s,btn_y,58.*s,29.*s),14.5*s)
                    .on_hover_text("Collapse to the mini control bar. Click Q to restore or drag Q to reposition.").clicked() {
                    self.collapse(ctx);
                }

                let is_act = self.config.control_mode == ControlMode::ActWithGuardrails;
                let mode = if is_act { "Act + Guardrails" } else { "Guide only" };
                let mode_width = if is_act {154.} else {128.} * s;
                let mode_rect = rect(right-255.*s-mode_width, btn_y, mode_width, 29.*s);
                if Button::new(mode).end(Icon::ChevronDown).tint(if is_act {ACCENT_EMERALD} else {TEXT_PRIMARY})
                    .show(ui,mode_rect,14.5*s)
                    .on_hover_text("Click to switch modes. Guide only draws highlights. Act + Guardrails allows clicks and typing with the configured safety checks.")
                    .clicked() {
                    self.cancel_actions("Control mode changed");
                    self.config.control_mode = if is_act {ControlMode::GuideOnly} else {ControlMode::ActWithGuardrails};
                    self.sync_overlay_rim();
                    self.save_config();
                    self.log("Mode",format!("Switched to {}",self.config.control_mode.label()),ActivityKind::Info);
                }

                let nav = rect(bounds.left(),bounds.top()+top_h,bounds.width(),nav_h);
                rule(ui,nav.left_top(),nav.right_top());
                rule(ui,nav.left_bottom()-vec2(0.,0.5),nav.right_bottom()-vec2(0.,0.5));
                self.tabs(ui,nav,s);
            });
    }

    fn tabs(&mut self, ui: &Ui, area: Rect, s: f32) {
        let compact = area.width() < 810. * s;
        let tiny = area.width() < 590. * s;
        let mut x = area.left() + if compact { 6. } else { 14. } * s;
        for (idx, (tab, icon, title, short, span)) in [
            (
                Tab::LiveSession,
                Icon::Monitor,
                "Live session",
                "Live",
                155.,
            ),
            (
                Tab::GeminiApi,
                Icon::Spark,
                "Gemini Live API",
                "Gemini API",
                168.,
            ),
            (
                Tab::UiTreeOverlay,
                Icon::Layers,
                "UI tree & overlay",
                "UI & overlay",
                176.,
            ),
            (
                Tab::SafetyLog,
                Icon::ShieldCheck,
                "Safety & logs",
                "Safety",
                161.,
            ),
            (Tab::Brain, Icon::Database, "Brain", "Brain", 118.),
        ]
        .into_iter()
        .enumerate()
        {
            let selected = self.active_tab == tab;
            let name = if compact { short } else { title };
            let w = if compact {
                (area.width() - 12. * s) * [0.15, 0.24, 0.26, 0.19, 0.16][idx]
            } else {
                span * s
            };
            let target = rect(x, area.top(), w, area.height());
            let response = click(ui, target, title);
            let c = target.center();
            if idx > 0 {
                divider(ui, x, c.y, 20. * s);
            }
            if response.hovered() || response.has_focus() {
                ui.painter()
                    .rect_filled(target.shrink2(vec2(5., 4.)), 6., BG_CARD_ALT);
            }
            let gap = if tiny { 0. } else { 28. * s };
            let font = fitted(
                ui,
                name,
                if selected {
                    semi(15.5 * s)
                } else {
                    FontId::proportional(15. * s)
                },
                w - gap - 12. * s,
            );
            let left = c.x - (width(ui, name, font.clone()) + gap) * 0.5;
            let tint = if selected || response.hovered() {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            };
            if !tiny {
                draw(ui.painter(), icon, pos2(left + 9. * s, c.y), 18.5 * s, tint);
            }
            label(ui, pos2(left + gap, c.y), name, font, tint);
            if selected {
                ui.painter().rect_filled(
                    rect(x + 10. * s, area.bottom() - 4. * s, w - 20. * s, 4. * s),
                    2. * s,
                    ACCENT,
                );
            }
            if response.clicked() {
                self.active_tab = tab;
            }
            if tab == Tab::SafetyLog {
                response.on_hover_text(format!("{} events", self.activity.len()));
            }
            x += w;
        }
    }

    pub(super) fn render_footer(&mut self, ctx: &egui::Context) {
        let s = scale(ctx);
        egui::TopBottomPanel::bottom("workspace_status")
            .exact_height(35. * s)
            .show_separator_line(false)
            .frame(egui::Frame::none().fill(BG_CARD))
            .show(ctx, |ui| {
                let r = ui.max_rect();
                rule(ui, r.left_top(), r.right_top());
                let c = r.center().y;
                let tiny = r.width() < 660. * s;
                let active = self.mic.is_active();
                let status = self.mic.status();
                let x = r.left() + 28. * s;
                let mic_tint = if active {
                    ACCENT_EMERALD
                } else if status != "Mic off" {
                    ACCENT_AMBER
                } else {
                    TEXT_MUTED
                };
                draw(
                    ui.painter(),
                    if active { Icon::Mic } else { Icon::MicOff },
                    pos2(x, c),
                    17. * s,
                    mic_tint,
                );
                let mic_label = if self.manual_voice
                    && self.gemini.is_connected()
                    && !active
                    && status == "Mic off"
                {
                    "Hold F8"
                } else if active {
                    "Mic on"
                } else if status != "Mic off" {
                    "Mic error"
                } else {
                    "Mic off"
                };
                let mic = label(
                    ui,
                    pos2(x + 17. * s, c),
                    mic_label,
                    FontId::proportional(13.5 * s),
                    mic_tint,
                );
                ui.interact(mic, ui.id().with("mic_status"), egui::Sense::hover())
                    .on_hover_text(&status);
                let mut sep = mic.right() + 21. * s;
                if active && !tiny {
                    let meter = rect(sep - 8. * s, c - 3. * s, 63. * s, 6. * s);
                    ui.painter().rect_filled(meter, 3., BORDER_SUBTLE);
                    ui.painter().rect_filled(
                        meter.with_max_x(meter.left() + meter.width() * self.mic.level()),
                        3.,
                        ACCENT_EMERALD,
                    );
                    sep += 72. * s;
                }
                divider(ui, sep, c, 18. * s);
                draw(
                    ui.painter(),
                    Icon::Drive,
                    pos2(sep + 30. * s, c),
                    17. * s,
                    TEXT_MUTED,
                );
                let privacy = if tiny {
                    "No recordings"
                } else {
                    "No audio or video stored."
                };
                label(
                    ui,
                    pos2(sep + 48. * s, c),
                    privacy,
                    FontId::proportional(13.5 * s),
                    TEXT_MUTED,
                );

                let preset = match self.config.speed_mode {
                    SpeedMode::Deliberate => "Deliberate",
                    SpeedMode::Balanced => "Balanced",
                    SpeedMode::Fast => "Fast",
                };
                let full = format!("Cursor speed  ·  {}", preset);
                let w = if tiny { 107. } else { 192. } * s;
                if Button::new(if tiny { preset } else { &full })
                    .with(Icon::Cursor)
                    .tone(Tone::Plain)
                    .tint(TEXT_MUTED)
                    .show(
                        ui,
                        rect(r.right() - w - 8. * s, c - 13. * s, w, 26. * s),
                        14. * s,
                    )
                    .on_hover_text(format!(
                        "{}   ·   Click to cycle cursor speed",
                        self.config.speed_mode.label()
                    ))
                    .clicked()
                {
                    self.config.speed_mode = self.config.speed_mode.next();
                    self.capture.set_speed_mode(self.config.speed_mode);
                    self.save_config();
                }
            });
    }

    pub(super) fn render_toast(&self, ctx: &egui::Context) {
        if let Some((message, until)) = &self.toast {
            if Instant::now() < *until {
                egui::Area::new("quickshot_notice".into())
                    .order(egui::Order::Foreground)
                    .interactable(false)
                    .anchor(Align2::RIGHT_BOTTOM, vec2(-18., -52.))
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(BG_CARD_ALT)
                            .rounding(8.)
                            .stroke(Stroke::new(1_f32, ACCENT))
                            .inner_margin(egui::Margin::symmetric(14., 10.))
                            .show(ui, |ui| {
                                ui.set_max_width((ctx.screen_rect().width() - 78.).min(520.));
                                ui.label(
                                    RichText::new(message).font(semi(15.)).color(TEXT_PRIMARY),
                                );
                            });
                    });
            }
        }
    }
}
