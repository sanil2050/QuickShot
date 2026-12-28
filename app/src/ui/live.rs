use super::*;
use egui::{pos2, vec2, Align2, FontId, Rect, Ui};

impl QuickShotApp {
    pub(super) fn render_live_session_tab(&mut self, ui: &mut Ui, height: f32) {
        let s = scale(ui.ctx());
        let w = ui.available_width();
        let gap = 15. * s;
        let stacked = w < 905. * s;
        let split = !stacked && !self.feed_expanded;
        let feed_w = if split {
            ((w - gap) * 0.624).min(w - gap - 414. * s)
        } else {
            w
        };
        let controls_h = if self.feed_expanded { 89. } else { 201. } * s;
        let ideal = (feed_w - 22. * s) * 9. / 16. + controls_h;
        let feed_h = if stacked && !self.feed_expanded {
            ideal
        } else {
            height
                .max(if split { 518. * s } else { 404. * s })
                .min(ideal + 28. * s)
        };
        let side_h = if split { feed_h } else { 577. * s };
        let total_h = feed_h
            + if stacked && !self.feed_expanded {
                gap + side_h
            } else {
                0.
            };
        let (workspace, _) = ui.allocate_exact_size(vec2(w, total_h), egui::Sense::hover());
        let feed = rect(workspace.left(), workspace.top(), feed_w, feed_h);
        let expanded = self.feed_expanded;
        self.feed(ui, feed, s, controls_h);
        if !expanded {
            let x = if split {
                feed.right() + gap
            } else {
                feed.left()
            };
            let y = if split {
                feed.top()
            } else {
                feed.bottom() + gap
            };
            let side_w = workspace.right() - x;
            let setup_h = (side_h * 0.64).clamp(358. * s, 410. * s);
            self.browser_setup(ui, rect(x, y, side_w, setup_h), s);
            self.recent_events(
                ui,
                rect(x, y + setup_h + gap, side_w, side_h - setup_h - gap),
                s,
            );
        }
    }

    fn feed(&mut self, ui: &mut Ui, area: Rect, s: f32, controls_h: f32) {
        let expanded = self.feed_expanded;
        panel(ui, area, s);
        let inner = area.shrink2(vec2(11. * s, 0.));
        let cy = area.top() + 24.5 * s;
        heading(
            ui,
            pos2(inner.left() + 11. * s, cy),
            Icon::Monitor,
            "Live screen feed",
            22. * s,
            TEXT_PRIMARY,
        );
        let live = self.session_state == SessionState::Live;
        let pause = if live {
            Button::icon("Pause", Icon::Pause)
        } else {
            Button::icon("Resume live", Icon::Play).tint(ACCENT_EMERALD)
        };
        if pause
            .show(
                ui,
                rect(inner.right() - 79. * s, cy - 14.5 * s, 30. * s, 29. * s),
                16. * s,
            )
            .clicked()
        {
            if live {
                self.cancel_actions("Session paused");
                self.stop_voice();
                self.session_state = SessionState::Idle;
                self.sync_overlay_rim();
            } else {
                self.resume_live();
            }
        }
        let expand = if self.feed_expanded {
            Button::icon("Restore layout", Icon::Collapse)
        } else {
            Button::icon("Expand screen feed", Icon::Expand)
        };
        if expand
            .show(
                ui,
                rect(inner.right() - 36. * s, cy - 14.5 * s, 30. * s, 29. * s),
                16. * s,
            )
            .clicked()
        {
            self.feed_expanded = !self.feed_expanded;
        }

        let tel = self.capture.telemetry();
        let error_h = if tel.last_error.is_some() {
            24. * s
        } else {
            0.
        };
        let screen = rect(
            inner.left(),
            area.top() + 48. * s,
            inner.width(),
            area.height() - controls_h - error_h,
        );
        let p = ui.painter();
        p.rect_filled(screen, 9. * s, Color32::from_rgb(10, 14, 21));
        if let Some(tex) = &self.preview_tex {
            let size = tex.size_vec2();
            let factor = (screen.width() / size.x).min(screen.height() / size.y);
            let image_rect = Rect::from_center_size(screen.center(), size * factor);
            egui::Image::from_texture(tex)
                .rounding(8. * s)
                .paint_at(ui, image_rect);
            let hover=ui.input(|i|i.pointer.hover_pos().filter(|p|i.modifiers.ctrl && image_rect.contains(*p)));
            // Shrink the crop, not its pixels. The Capture worker centers the
            // smaller source region on the hovered point, even near a screen edge.
            let ppp = ui.ctx().pixels_per_point();
            let limit = (image_rect.size() * (0.65 * ppp)).floor();
            self.capture.request_detail(hover.map(|p| (
                (p.x-image_rect.left())/image_rect.width(), (p.y-image_rect.top())/image_rect.height(),
                limit.x as usize, limit.y as usize,
            )));
            if let (Some(pos),Some(detail))=(hover,&self.detail_tex){
                let size = detail.size_vec2() / ppp;
                let x=if pos.x<image_rect.center().x{image_rect.right()-size.x}else{image_rect.left()};
                let origin = pos2((x*ppp).round()/ppp, (image_rect.top()*ppp).round()/ppp);
                let region=Rect::from_min_size(origin,size);
                let p = p.with_clip_rect(image_rect.intersect(p.clip_rect()));
                p.image(detail.id(),region,Rect::from_min_max(pos2(0.,0.),pos2(1.,1.)),Color32::WHITE);
                p.rect_stroke(region,0.,Stroke::new(1_f32,TEXT_PRIMARY));
            }
        } else {
            p.text(
                screen.center(),
                Align2::CENTER_CENTER,
                "Waiting for the first screen frame…",
                FontId::proportional(15. * s),
                TEXT_MUTED,
            );
        }
        p.rect_stroke(screen, 9. * s, Stroke::new(1_f32, BORDER_SUBTLE));

        let excluded = self.overlay.is_excluded_from_capture();
        let narrow = inner.width() < 565. * s;
        let visibility = match (excluded, narrow) {
            (true, false) => "Overlay hidden from capture",
            (true, true) => "Overlay hidden",
            (false, false) => "Overlay visible in capture",
            (false, true) => "Overlay visible",
        };
        let metrics = [
            (
                Icon::Monitor,
                format!("{} × {}", tel.screen_w, tel.screen_h),
                TEXT_MUTED,
            ),
            (
                Icon::Activity,
                format!("{:.1} FPS", tel.preview_fps),
                TEXT_MUTED,
            ),
            (Icon::Database, format!("{:.0} KB", tel.jpeg_kb), TEXT_MUTED),
            (
                if excluded {
                    Icon::ShieldCheck
                } else {
                    Icon::Warning
                },
                visibility.into(),
                if excluded { TEXT_MUTED } else { ACCENT_AMBER },
            ),
        ];
        let metric_h = 37. * s;
        let y = screen.bottom() + metric_h / 2.;
        let m = (inner.width() / if narrow { 458. } else { 613. }).min(s);
        // Fit changing digit counts without clipping the capture privacy status.
        let text_w: f32 = metrics
            .iter()
            .map(|(_, value, _)| width(ui, value, FontId::proportional(13.5 * m)))
            .sum();
        let gap = ((inner.width() - text_w - 109. * m) / 3.).clamp(18. * m, 46. * m);
        let mut x = inner.left() + 19. * m;
        for (i, (icon, value, color)) in metrics.iter().enumerate() {
            if i > 0 {
                divider(ui, x + (gap - 8. * m) * 0.5, y, 18. * m);
                x += gap;
            }
            draw(p, *icon, pos2(x, y), 16. * m, *color);
            x = label(
                ui,
                pos2(x + 19. * m, y),
                value,
                FontId::proportional(13.5 * m),
                *color,
            )
            .right();
        }
        let stats = rect(inner.left(), screen.bottom(), inner.width(), metric_h);
        ui.interact(stats, ui.id().with("screen_metrics"), egui::Sense::hover())
            .on_hover_text(format!(
                "Hold Ctrl over the feed for a native-resolution detail view.\nLocal preview {:.1} FPS   ·   Capture {:.1} FPS\nJPEG stream {:.1} FPS   ·   {} frames encoded   ·   Change {:.1}%",
                tel.preview_fps, tel.capture_fps, tel.stream_fps, tel.frames_sent, tel.diff_pct
            ));
        if let Some(err) = tel.last_error {
            let error = rect(
                inner.left() + 4. * s,
                stats.bottom(),
                inner.width() - 8. * s,
                error_h,
            );
            ui.put(
                error,
                egui::Label::new(RichText::new(err).color(ACCENT_RED).size(14. * s)).truncate(),
            );
        }

        if expanded {
            return;
        }
        let divider_y = stats.bottom() + error_h;
        rule(
            ui,
            pos2(inner.left() + 4. * s, divider_y),
            pos2(inner.right() - 4. * s, divider_y),
        );
        let row = rect(
            inner.left() + 3. * s,
            divider_y + 14. * s,
            inner.width() - 6. * s,
            38. * s,
        );
        self.command_bar(ui, row, s);
        self.overlay_tools(
            ui,
            rect(row.left(), row.bottom() + 12. * s, row.width(), 42. * s),
            s,
        );
    }

    pub(super) fn toggle_voice_input(&mut self, _from_mini: bool) {
        if self.manual_voice && self.gemini.is_connected() {
            self.show_toast("Push to talk · hold F8 to speak, release to send");
        } else if self.mic.is_active() {
            self.stop_voice();
        } else if !self.gemini.is_connected() {
            self.show_toast("Connect Gemini Live API first, or use the microphone in your browser.");
        } else {
            if self.session_state != SessionState::Live {
                self.show_toast("Resume Live before starting the microphone.");
                return;
            }
            self.mic.set_pcm_sender(self.gemini.pcm_sender());
            self.mic.start();
        }
    }

    pub(super) fn submit_command_text(&mut self, from_mini: bool) {
        let text = self.command_input.trim().to_string();
        if text.is_empty() {
            return;
        }
        if crate::gemini_live::is_detail_request(&text)
            && (self.session_state != SessionState::Live || !self.gemini.is_connected())
        {
            self.show_toast("Connect Gemini Live and resume the session before reading cursor detail.");
            return;
        }
        if from_mini
            && crate::protocol::stop_intent(&text).is_none()
            && self.session_state == SessionState::PausedTakeover
            && self.pending_approval.is_none()
        {
            self.show_toast("Resume Live before sending a command.");
            return;
        }
        self.command_input.clear();
        if let Some(win)=self.last_external_window.as_ref(){
            self.brain.experience.note_goal(win,&text,Instant::now());
        }
        self.gemini.cancel_visual();
        let mut words=text.split_whitespace();
        if words.next().is_some_and(|v|v.eq_ignore_ascii_case("annotate"))
            && words.next().is_some_and(|v|v.parse::<f32>().is_ok()) {
            let notes = parse_quickshot_commands(&text);
            if matches!(notes.as_slice(), [ActionCommand::GuideNote {..}]) {
                self.enqueue_group("HUD Input".into(), notes);
            } else {
                self.show_toast("Try annotate 180 220 Title | Description");
            }
            return;
        }
        if crate::protocol::overlay_request(&text) && crate::protocol::stop_intent(&text).is_none() {
            if let Some(ink)=crate::protocol::local_ink(&text){
                self.enqueue_command("HUD Input".into(),ink);
                return;
            }
            if self.gemini.is_connected() {
                self.gemini.send_text(text.clone(), Instant::now());
                self.transcripts.push_back((now_hms(), "You".into(), text));
                while self.transcripts.len()>500 { self.transcripts.pop_front(); }
            } else {
                self.show_toast("Connect Gemini Live or try annotate 180 220 Title | Description");
            }
            return;
        }
        if crate::protocol::stop_intent(&text).is_none()
            && self.plan_goal(&text,self.last_external_window.clone(),InputGuard::default(),Instant::now()){return;}
        if self.config.planner_enabled
            && self.brain.is_planner_ready()
            && crate::protocol::stop_intent(&text).is_none()
            && crate::inference::prefers_vision_reasoner(
                &text,
                self.last_external_window.as_ref().map(|w| w.process.as_str()),
            )
            && self.plan_open_goal(
                &text,
                self.last_external_window.clone(),
                InputGuard::default(),
                Instant::now(),
            )
        {
            return;
        }
        if self.route_local(&text) {
            return;
        }
        let cmds = if self.gemini.is_connected()
            && text.to_lowercase().starts_with("type ")
            && !text.starts_with("type \"")
        {
            vec![]
        } else {
            parse_quickshot_commands(&text)
        };
        if !cmds.is_empty() {
            let cmd=if cmds.len()==1 {cmds.into_iter().next().unwrap()} else {ActionCommand::BatchActions{actions:cmds}};
            self.submit("HUD Input".into(),cmd,None,Instant::now(),Some(text));
        } else if self.last_external_window.as_ref().is_some_and(|w|
            crate::native::verify_window_alive(w).is_ok() && self.brain.flows.exact_saved(&text,&w.process)) {
            if self.mini_pill {self.expand(&self.ctx.clone());}
            self.active_tab=Tab::Brain;
            self.brain.workflow_review(&text);
        } else if self.gemini.is_connected() {
            let t0 = Instant::now();
            self.overlay.hint_pointer("thinking", 1200);
            self.gemini.send_text(text.clone(), t0);
            self.transcripts.push_back((now_hms(), "You".into(), text));
            while self.transcripts.len() > 500 { self.transcripts.pop_front(); }
        } else if self.config.planner_enabled
            && self.brain.is_planner_ready()
            && crate::protocol::stop_intent(&text).is_none()
            && self.plan_open_goal(
                &text,
                self.last_external_window.clone(),
                InputGuard::default(),
                Instant::now(),
            )
        {
            return;
        } else {
            if self.last_external_window.as_ref().is_some_and(|w|crate::brain::agentnet::hint(&text,Some(&w.process)).is_some())
                || crate::brain::agentnet::hint(&text,None).is_some(){
                if self.mini_pill{self.expand(&self.ctx.clone());}
                self.active_tab=Tab::Brain;
                self.brain.guide(&text);
            }else{self.show_toast("No local match. Try 'guide Excel pivot table' or 'workflows'.");}
        }
    }

    fn command_bar(&mut self, ui: &mut Ui, row: Rect, s: f32) {
        let field = row.with_max_x(row.right() - 51. * s);
        let input = field
            .shrink2(vec2(14. * s, 0.))
            .with_max_x(field.right() - 40. * s);
        let id = ui.id().with("quickshot_command");
        let focused = ui.memory(|mem| mem.has_focus(id));
        let border = if focused {
            ACCENT
        } else {
            Color32::from_rgb(122, 133, 148)
        };
        ui.painter()
            .rect(field, 8. * s, BG_CARD_ALT, Stroke::new(1_f32, border));
        let response = ui.put(input,egui::TextEdit::singleline(&mut self.command_input)
            .id(id).hint_text(RichText::new("Type a command…").color(TEXT_MUTED))
            .font(FontId::proportional(16.5*s)).frame(false).margin(egui::Margin::ZERO)
            .min_size(input.size()).desired_width(input.width()).vertical_align(egui::Align::Center))
            .on_hover_text("Enter a command, JSON, or a [QUICKSHOT:{…}] tag.\nTry circle 500 350 Click here, arrow 260 550 500 350 Look, box 120 120 260 120 Panel, or clear.");

        ui.ctx().accesskit_node_builder(response.id, |node| node.set_name("Control computer command input"));
        let mic = if self.mic.is_active() {
            Button::icon("Mute microphone", Icon::Mic).tint(ACCENT_EMERALD)
        } else {
            Button::icon("Enable microphone", Icon::Mic)
        };
        if mic
            .tone(Tone::Plain)
            .show(
                ui,
                rect(
                    field.right() - 36. * s,
                    field.top() + 3. * s,
                    32. * s,
                    32. * s,
                ),
                20. * s,
            )
            .clicked()
        {
            self.toggle_voice_input(false);
        }
        let send = Button::icon("Send command", Icon::Send)
            .tone(Tone::Primary)
            .show(ui, row.with_min_x(row.right() - 41. * s), 19. * s);
        if response.has_focus() {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        if (send.clicked()
            || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))))
            && !self.command_input.trim().is_empty()
        {
            self.submit_command_text(false);
        }
    }

    fn overlay_tools(&mut self, ui: &Ui, area: Rect, s: f32) {
        ui.painter().rect(
            area,
            9. * s,
            CHROME,
            Stroke::new(1_f32, Color32::from_rgb(49, 56, 67)),
        );
        let full = area.width() > 671. * s;
        let offset = if full { 121. } else { 9. } * s;
        let cy = area.center().y;
        if full {
            label(
                ui,
                pos2(area.left() + 16. * s, cy),
                "Overlay tools",
                FontId::proportional(13.5 * s),
                TEXT_MUTED,
            );
            divider(ui, area.left() + 103. * s, cy, 21. * s);
        }
        let k = ((area.width() - offset - 9. * s) / 546.).min(s);
        let mut x = area.left() + offset;
        let mut tool = |title, icon, len: f32, hint: &str| {
            let btn = Button::new(title).with(icon).show(
                ui,
                rect(x, cy - 14. * s, len * k, 28. * s),
                13.5 * k,
            );
            x += (len + 10.) * k;
            btn.on_hover_text(hint).clicked()
        };
        if tool("Note", Icon::Spark, 69., "Animate a screen note. Try: annotate 180 220 Title | Description") {
            self.enqueue_command("Test".into(), ActionCommand::GuideNote {
                x: 180., y: 240., title: "1. Screen notes".into(),
                body: "Point to a detail without changing the app.".into(),
                path: "180,230 180,180 320,180 310,170;320,180 310,190".into(),
                color: "cyan".into(),
            });
        }
        if tool("Circle", Icon::Circle, 79., "Test guide circle") {
            self.enqueue_command(
                "Test".into(),
                ActionCommand::GuideCircle {
                    x: 500.,
                    y: 420.,
                    radius: Some(54.),
                    label: Some("Guide target".into()),
                    color: Some("cyan".into()),
                },
            );
        }
        if tool("Cursor", Icon::Cursor, 84., "Test AI cursor") {
            self.enqueue_command(
                "Test".into(),
                ActionCommand::MoveCursor { x: 640., y: 360. },
            );
        }
        if tool("Arrow", Icon::Arrow, 81., "Test guide arrow") {
            self.enqueue_command(
                "Test".into(),
                ActionCommand::GuideArrow {
                    from_x: 260.,
                    from_y: 620.,
                    to_x: 500.,
                    to_y: 420.,
                    label: Some("Click here".into()),
                },
            );
        }
        if tool(
            "Safety test",
            Icon::Shield,
            105.,
            "Test the confirmation gate",
        ) {
            self.safety_test();
        }
        if tool("Clear", Icon::Trash, 78., "Clear overlay") {
            self.overlay.clear_annotations();
            self.log("Overlay", "Cleared annotations", ActivityKind::Info);
        }
    }

    fn pairing_ready(&mut self) -> bool {
        if self.bridge.is_ws_online() && self.bridge.is_http_online() {
            true
        } else {
            self.show_toast(
                "Pairing unavailable · check for another QuickShot window or a port conflict",
            );
            false
        }
    }

    fn browser_setup(&mut self, ui: &Ui, area: Rect, s: f32) {
        panel(ui, area, s);
        let x = area.left() + 15. * s;
        let y = area.top() + 24. * s;
        heading(
            ui,
            pos2(x, y),
            Icon::Spark,
            "Browser setup",
            21. * s,
            ACCENT,
        );
        let clients = self.bridge.connected_clients();
        let (status, tint) = if clients > 0 {
            (
                format!(
                    "{} {} connected",
                    clients,
                    if clients == 1 { "tab" } else { "tabs" }
                ),
                ACCENT_EMERALD,
            )
        } else if self.bridge.is_ws_online() {
            (format!("Listening · {}", WS_PORT), ACCENT_EMERALD)
        } else {
            ("Bridge offline".into(), ACCENT_RED)
        };
        let badge = rect(area.right() - 153. * s, y - 13. * s, 141. * s, 26. * s);
        let p = ui.painter();
        p.rect(
            badge,
            13. * s,
            tint.gamma_multiply(0.085),
            Stroke::new(1_f32, tint.gamma_multiply(0.5)),
        );
        p.circle_filled(pos2(badge.left() + 16. * s, y), 4.3 * s, tint);
        label(
            ui,
            pos2(badge.left() + 29. * s, y),
            &status,
            fitted(
                ui,
                &status,
                FontId::proportional(15. * s),
                badge.width() - 37. * s,
            ),
            tint,
        );

        let intro = "Use Gemini Live in Chrome or Edge without an API key.";
        let space = area.width() - 30. * s;
        label(
            ui,
            pos2(x, area.top() + 54. * s),
            intro,
            fitted(ui, intro, FontId::proportional(13.5 * s), space),
            TEXT_MUTED,
        );
        let text_x = x + 38. * s;
        let available = space - 38. * s;
        let k = (available / 375.).min(s);
        let spacing = (area.height() - 86. * s) / 3.;
        for (i, (name, help)) in [
            (
                "Share your screen",
                "Open Gemini Live or AI Studio and share your screen.",
            ),
            (
                "Paste the prompt",
                "Copy the QuickShot prompt and paste it into Gemini.",
            ),
            (
                "Connect browser",
                "Paste the snippet in DevTools or the extension popup.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let cy = area.top() + 92. * s + spacing * i as f32;
            let number = pos2(x + 12. * s, cy);
            if i < 2 {
                p.line_segment(
                    [
                        number + vec2(0., 15. * s),
                        number + vec2(0., spacing - 15. * s),
                    ],
                    Stroke::new(1.2_f32, OUTLINE),
                );
            }
            p.circle(
                number,
                11.6 * s,
                Color32::from_rgb(62, 82, 135),
                Stroke::new(1_f32, ACCENT),
            );
            p.text(
                number,
                Align2::CENTER_CENTER,
                (i + 1).to_string(),
                semi(17. * s),
                TEXT_PRIMARY,
            );
            label(
                ui,
                pos2(text_x, cy - 3. * s),
                name,
                semi(16.5 * s),
                TEXT_PRIMARY,
            );
            label(
                ui,
                pos2(text_x, cy + 17. * s),
                help,
                fitted(ui, help, FontId::proportional(13.5 * s), available),
                TEXT_MUTED,
            );

            let mut x_btn = text_x;
            let mut action = |button: Button<'_>, w: f32| {
                let area = rect(x_btn, cy + 33. * s, w * k, 32. * s);
                x_btn += (w + 12.) * k;
                button.show(ui, area, 13.5 * k).clicked()
            };
            match i {
                0 => {
                    if action(
                        Button::new("Gemini").with(Icon::Google).end(Icon::External),
                        94.,
                    ) {
                        let _ = webbrowser::open("https://gemini.google.com");
                    }
                    if action(
                        Button::new("AI Studio")
                            .with(Icon::Flask)
                            .end(Icon::External),
                        106.,
                    ) {
                        let _ = webbrowser::open("https://aistudio.google.com/live");
                    }
                    if action(
                        Button::new("Companion page")
                            .with(Icon::Browser)
                            .end(Icon::External),
                        151.,
                    ) && self.pairing_ready()
                    {
                        if webbrowser::open(&self.bridge.companion_url()).is_err() {
                            self.show_toast("Could not open the companion page");
                        }
                    }
                }
                1 => {
                    if action(
                        Button::new("Copy Gemini prompt")
                            .with(Icon::Copy)
                            .tone(Tone::Primary),
                        169.,
                    ) {
                        self.copy_to_clipboard(GEMINI_SYSTEM_PROMPT, "Copied Gemini system prompt");
                    }
                    if action(Button::new("Copy UI tree").with(Icon::Tree), 122.) {
                        self.copy_fresh_tree();
                    }
                }
                _ => {
                    if action(Button::new("Copy snippet").with(Icon::Code), 126.)
                        && self.pairing_ready()
                    {
                        let snippet = self.bridge.browser_snippet();
                        self.copy_to_clipboard(
                            &snippet,
                            "Copied private pairing snippet · keep it secret",
                        );
                    }
                    if action(Button::new("Extension folder").with(Icon::Puzzle), 148.) {
                        if let Ok(mut exe) = std::env::current_exe() {
                            // From target/<profile>/QuickShot.exe to the bundled extension.
                            for _ in 0..3 {
                                exe.pop();
                            }
                            let ext_dir = exe.join("browser-extension");
                            let _ = std::process::Command::new("explorer").arg(ext_dir).spawn();
                        }
                    }
                }
            }
        }
    }

    fn recent_events(&mut self, ui: &mut Ui, area: Rect, s: f32) {
        panel(ui, area, s);
        let body = area.shrink2(vec2(15. * s, 0.));
        let cy = body.top() + 23. * s;
        heading(
            ui,
            pos2(body.left(), cy),
            Icon::List,
            "Recent events",
            19.5 * s,
            TEXT_PRIMARY,
        );
        let more = rect(body.right() - 75. * s, cy - 13. * s, 75. * s, 26. * s);
        if !self.transcripts.is_empty() {
            let copy = rect(more.left() - 32. * s, cy - 13. * s, 28. * s, 26. * s);
            let response = click(ui, copy, "Copy Transcript").on_hover_text("Copy Transcript");
            draw(ui.painter(), Icon::Copy, copy.center(), 15. * s, ACCENT);
            if response.clicked() {
                let text = super::format_live_transcript(&self.transcripts);
                self.copy_to_clipboard(&text, "Copied live transcript");
            }
        }
        let view = click(ui, more, "View all events");
        let link_color = if view.hovered() || view.has_focus() {
            ACCENT
        } else {
            TEXT_PRIMARY
        };
        let link = label(
            ui,
            pos2(more.left() + 8. * s, cy),
            "View all",
            FontId::proportional(13.5 * s),
            link_color,
        );
        ui.painter().line_segment(
            [link.left_bottom(), link.right_bottom()],
            Stroke::new(1_f32, ACCENT),
        );
        draw(
            ui.painter(),
            Icon::External,
            pos2(more.right() - 8. * s, cy),
            14. * s,
            ACCENT,
        );
        if view.clicked() {
            self.active_tab = Tab::SafetyLog;
        }

        let list = body
            .with_min_y(body.top() + 45. * s)
            .with_max_y(body.bottom() - 9. * s);
        rule(ui, list.left_top(), list.right_top());
        let mut rows = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("recent_events")
                .max_rect(list)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        rows.set_clip_rect(ui.clip_rect().intersect(list));
        rows.spacing_mut().item_spacing.y = 0.;
        egui::ScrollArea::vertical()
            .max_height(list.height())
            .auto_shrink([false, true])
            .show(&mut rows, |ui| {
                if self.activity.is_empty() {
                    ui.add_space(16. * s);
                    ui.label(RichText::new("No recent events").color(TEXT_MUTED));
                }
                for entry in self.activity.iter().take(4) {
                    let message = entry
                        .message
                        .strip_prefix("QuickShot ready · ")
                        .unwrap_or(&entry.message);
                    let message = message.trim_end_matches(" (WDA_EXCLUDEFROMCAPTURE)");
                    let max_width = ui.available_width() - 86. * s;
                    let font = FontId::proportional(13.4 * s);
                    let font = if width(ui, message, font.clone()) < max_width * 1.14 {
                        fitted(ui, message, font, max_width - 1.)
                    } else {
                        font
                    };
                    let galley = ui
                        .painter()
                        .layout(message.into(), font, TEXT_PRIMARY, max_width);
                    let h = (galley.size().y + 18. * s).max(43. * s);
                    let (row, response) =
                        ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
                    let tint = match entry.kind {
                        ActivityKind::Info => ACCENT_EMERALD,
                        _ => activity_color(entry.kind),
                    };
                    let center = pos2(row.left() + 12. * s, row.center().y);
                    if matches!(
                        entry.kind,
                        ActivityKind::Warning | ActivityKind::Error | ActivityKind::Safety
                    ) {
                        draw(ui.painter(), Icon::Warning, center, 16. * s, tint);
                    } else {
                        ui.painter().circle_filled(center, 7.6 * s, tint);
                        draw(ui.painter(), Icon::Check, center, 12. * s, BG_CARD);
                    }
                    label(
                        ui,
                        pos2(row.left() + 29. * s, row.center().y),
                        &entry.time,
                        FontId::proportional(13.5 * s),
                        TEXT_MUTED,
                    );
                    ui.painter().galley(
                        pos2(row.left() + 86. * s, row.center().y - galley.size().y * 0.5),
                        galley,
                        TEXT_PRIMARY,
                    );
                    rule(ui, row.left_bottom(), row.right_bottom());
                    response.on_hover_text(format!("{} · {}", entry.source, entry.message));
                }
            });
    }
}
