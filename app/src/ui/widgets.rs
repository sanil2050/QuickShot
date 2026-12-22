use super::icons::{draw, Icon};
use egui::{pos2, vec2, Align2, Color32, FontFamily, FontId, Pos2, Rect, Response, Stroke, Ui};

pub(super) const BG_APP: Color32 = Color32::from_rgb(15, 19, 24);
pub(super) const CHROME: Color32 = Color32::from_rgb(21, 25, 32);
pub(super) const BG_CARD: Color32 = Color32::from_rgb(27, 32, 40);
pub(super) const BG_CARD_ALT: Color32 = Color32::from_rgb(33, 39, 48);
pub(super) const BORDER_SUBTLE: Color32 = Color32::from_rgb(62, 71, 84);
pub(super) const OUTLINE: Color32 = Color32::from_rgb(83, 94, 108);
pub(super) const TEXT_PRIMARY: Color32 = Color32::from_rgb(248, 250, 255);
pub(super) const TEXT_MUTED: Color32 = Color32::from_rgb(202, 209, 221);
pub(super) const ACCENT: Color32 = Color32::from_rgb(129, 156, 255);
pub(super) const ACCENT_EMERALD: Color32 = Color32::from_rgb(71, 211, 133);
pub(super) const ACCENT_AMBER: Color32 = Color32::from_rgb(251, 191, 90);
pub(super) const ACCENT_RED: Color32 = Color32::from_rgb(255, 114, 119);
pub(super) const ACCENT_VIOLET: Color32 = Color32::from_rgb(185, 169, 255);
const INK: Color32 = Color32::from_rgb(10, 21, 47);

pub(super) fn apply_theme(ctx: &egui::Context) {
    // Use the installed Windows typefaces, retaining egui's fallback fonts.
    let mut fonts = egui::FontDefinitions::default();
    let root = std::path::PathBuf::from(
        std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into()),
    )
    .join("Fonts");
    for (file, family) in [
        ("segoeui.ttf", FontFamily::Proportional),
        ("seguisb.ttf", FontFamily::Name("semibold".into())),
        ("segoeuib.ttf", FontFamily::Name("bold".into())),
    ] {
        let mut chain = fonts.families[&FontFamily::Proportional].clone();
        if let Ok(bytes) = std::fs::read(root.join(file)) {
            fonts
                .font_data
                .insert(file.into(), egui::FontData::from_owned(bytes));
            chain.insert(0, file.into());
        }
        fonts.families.insert(family, chain);
    }
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_CARD;
    visuals.panel_fill = BG_APP;
    visuals.extreme_bg_color = BG_APP;
    visuals.faint_bg_color = BG_CARD_ALT;
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1_f32, TEXT_PRIMARY);
    for (state, bg, edge) in [
        (&mut visuals.widgets.inactive, BG_CARD_ALT, OUTLINE),
        (
            &mut visuals.widgets.hovered,
            Color32::from_rgb(45, 53, 67),
            ACCENT,
        ),
        (
            &mut visuals.widgets.active,
            Color32::from_rgb(48, 65, 99),
            ACCENT,
        ),
        (&mut visuals.widgets.open, BG_CARD_ALT, ACCENT),
    ] {
        state.bg_fill = bg;
        state.weak_bg_fill = bg;
        state.bg_stroke = Stroke::new(1_f32, edge);
        state.fg_stroke = Stroke::new(1.4_f32, TEXT_PRIMARY);
        state.rounding = egui::Rounding::same(6.);
        state.expansion = 0.;
    }
    visuals.selection.bg_fill = Color32::from_rgb(56, 81, 142);
    visuals.selection.stroke = Stroke::new(1.5_f32, TEXT_PRIMARY);
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style
            .text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(15.));
        style
            .text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(15.));
        style.spacing.button_padding = vec2(10., 5.);
        style.spacing.item_spacing = vec2(9., 6.);
        style.spacing.interact_size.y = 24.;
    });
}

pub(super) fn semi(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub(super) fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub(super) fn scale(ctx: &egui::Context) -> f32 {
    let size = ctx.screen_rect().size();
    (size.x / 1200.).min(size.y / 750.).clamp(0.92, 1.28)
}

pub(super) fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

pub(super) fn panel(ui: &Ui, area: Rect, s: f32) {
    ui.painter()
        .rect(area, 12. * s, BG_CARD, Stroke::new(1_f32, BORDER_SUBTLE));
}

pub(super) fn rule(ui: &Ui, start: Pos2, end: Pos2) {
    ui.painter()
        .line_segment([start, end], Stroke::new(1_f32, BORDER_SUBTLE));
}

pub(super) fn divider(ui: &Ui, x: f32, y: f32, height: f32) {
    rule(ui, pos2(x, y - height * 0.5), pos2(x, y + height * 0.5));
}

pub(super) fn label(ui: &Ui, pos: Pos2, text: &str, font: FontId, color: Color32) -> Rect {
    ui.painter()
        .text(pos, Align2::LEFT_CENTER, text, font, color)
}

pub(super) fn width(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.into(), font, TEXT_PRIMARY)
        .size()
        .x
}

pub(super) fn fitted(ui: &Ui, text: &str, mut font: FontId, space: f32) -> FontId {
    let w = width(ui, text, font.clone());
    if w > space && w > 0. {
        font.size *= (space / w).clamp(0.65, 1.);
    }
    font
}

pub(super) fn heading(ui: &Ui, pos: Pos2, icon: Icon, title: &str, size: f32, tint: Color32) {
    draw(ui.painter(), icon, pos + vec2(size * 0.5, 0.), size, tint);
    label(
        ui,
        pos + vec2(size * 1.62, 0.),
        title,
        semi(size * 0.93),
        TEXT_PRIMARY,
    );
}

pub(super) fn click(ui: &Ui, area: Rect, name: &str) -> Response {
    let response = ui.interact(area, ui.id().with(name), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Normal,
    Primary,
    Danger,
    Plain,
}

// Common hit targets for the toolbar, setup actions, and icon-only controls.
pub(super) struct Button<'a> {
    name: &'a str,
    text: &'a str,
    leading: Option<Icon>,
    trailing: Option<Icon>,
    tone: Tone,
    tint: Color32,
}

impl<'a> Button<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self {
            name: text,
            text,
            leading: None,
            trailing: None,
            tone: Tone::Normal,
            tint: TEXT_PRIMARY,
        }
    }

    pub(super) fn icon(name: &'a str, icon: Icon) -> Self {
        Self {
            text: "",
            leading: Some(icon),
            ..Self::new(name)
        }
    }

    pub(super) fn with(self, icon: Icon) -> Self {
        Self {
            leading: Some(icon),
            ..self
        }
    }

    pub(super) fn end(self, icon: Icon) -> Self {
        Self {
            trailing: Some(icon),
            ..self
        }
    }

    pub(super) fn tone(self, tone: Tone) -> Self {
        Self { tone, ..self }
    }

    pub(super) fn tint(self, tint: Color32) -> Self {
        Self { tint, ..self }
    }

    pub(super) fn show(self, ui: &Ui, area: Rect, size: f32) -> Response {
        let response = click(ui, area, self.name);
        let hover = response.hovered() || response.has_focus();
        let (mut bg, edge, fg) = match self.tone {
            Tone::Normal => (BG_CARD_ALT, OUTLINE, self.tint),
            Tone::Primary => (
                ACCENT,
                Color32::from_rgb(151, 176, 255),
                if self.text.is_empty() {
                    Color32::WHITE
                } else {
                    INK
                },
            ),
            Tone::Danger => (
                Color32::from_rgb(163, 42, 44),
                Color32::from_rgb(208, 73, 75),
                Color32::WHITE,
            ),
            Tone::Plain => (Color32::TRANSPARENT, Color32::TRANSPARENT, self.tint),
        };
        let mut stroke = edge;
        if hover {
            bg = bg.lerp_to_gamma(Color32::WHITE, 0.08);
            stroke = if matches!(self.tone, Tone::Danger) {
                ACCENT_RED
            } else {
                ACCENT
            };
        }
        if response.is_pointer_button_down_on() {
            bg = bg.gamma_multiply(0.77);
        }
        let p = ui.painter();
        p.rect(
            area,
            (area.height() * 0.24).min(9.),
            bg,
            Stroke::new(1_f32, stroke),
        );
        if self.text.is_empty() {
            if let Some(icon) = self.leading {
                draw(p, icon, area.center(), size, fg);
            }
            return response.on_hover_text(self.name);
        }
        let left = self.leading.map_or(0., |_| size * 1.47);
        let right = self.trailing.map_or(0., |_| size * 1.30);
        let font = if matches!(self.tone, Tone::Normal | Tone::Plain) {
            FontId::proportional(size)
        } else {
            semi(size)
        };
        let font = fitted(
            ui,
            self.text,
            font,
            area.width() - left - right - size * 1.22,
        );
        let w = width(ui, self.text, font.clone());
        let c = area.center();
        let x = c.x - (left + w + right) * 0.5;
        if let Some(icon) = self.leading {
            draw(p, icon, pos2(x + size * 0.53, c.y), size * 1.06, fg);
        }
        label(ui, pos2(x + left, c.y), self.text, font, fg);
        if let Some(icon) = self.trailing {
            draw(
                p,
                icon,
                pos2(x + left + w + right - size * 0.42, c.y),
                size * 0.86,
                fg,
            );
        }
        response
    }
}
