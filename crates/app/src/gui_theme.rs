//! Look of the app: dark slate palette, Inter + JetBrains Mono, Lucide icons
//! and the reusable pieces (cards, badges, buttons, status banners,
//! accordions). Only drawing here; no state.
//!
//! Fonts and icons are embedded (≈200 KB, see `assets/fonts/LICENSE-*`):
//! Inter and JetBrains Mono (SIL OFL), and a subset of the Lucide icon font
//! (ISC) with only the glyphs listed in [`icon`].

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Mesh, Pos2,
    Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, TextStyle, Vec2, epaint::RectShape,
};

// ------------------------------------------------------------- palette ---

/// Window background.
pub const BG: Color32 = Color32::from_rgb(0x0B, 0x0F, 0x17);
/// Card surface.
pub const CARD: Color32 = Color32::from_rgb(0x13, 0x1A, 0x26);
/// Card border.
pub const CARD_BORDER: Color32 = Color32::from_rgb(0x1E, 0x29, 0x3B);
/// Inputs and inner blocks.
pub const INNER: Color32 = Color32::from_rgb(0x0E, 0x13, 0x1D);
/// Inner block border.
pub const INNER_BORDER: Color32 = Color32::from_rgb(0x26, 0x33, 0x45);
/// Secondary button fill.
pub const BTN: Color32 = Color32::from_rgb(0x18, 0x22, 0x32);
/// Secondary button border.
pub const BTN_BORDER: Color32 = Color32::from_rgb(0x2D, 0x3B, 0x4E);
/// Main text.
pub const TEXT: Color32 = Color32::from_rgb(0xF1, 0xF5, 0xF9);
/// Button text.
pub const TEXT_BTN: Color32 = Color32::from_rgb(0xE2, 0xE8, 0xF0);
/// Descriptions.
pub const TEXT_2: Color32 = Color32::from_rgb(0x94, 0xA3, 0xB8);
/// Metadata.
pub const TEXT_3: Color32 = Color32::from_rgb(0x64, 0x74, 0x8B);
/// Primary action.
pub const BLUE: Color32 = Color32::from_rgb(0x25, 0x63, 0xEB);
/// Primary action, hover / focus.
pub const BLUE_2: Color32 = Color32::from_rgb(0x3B, 0x82, 0xF6);
/// Icons and network indicators.
pub const CYAN: Color32 = Color32::from_rgb(0x38, 0xBD, 0xF8);
/// Active / connected.
pub const GREEN: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
/// Paired check.
pub const GREEN_2: Color32 = Color32::from_rgb(0x10, 0xB9, 0x81);
/// Client badge text.
pub const INDIGO: Color32 = Color32::from_rgb(0x81, 0x8C, 0xF8);
/// Warnings.
pub const AMBER: Color32 = Color32::from_rgb(0xF5, 0xB0, 0x3C);
/// Errors and "being controlled".
pub const RED: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);

/// `c` at `a` (0–255) alpha, premultiplied as egui wants.
pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

// --------------------------------------------------------------- icons ---

/// Lucide glyphs (private-use code points of the embedded subset).
pub mod icon {
    #![allow(missing_docs)]
    pub const MONITOR: &str = "\u{e120}";
    pub const SERVER: &str = "\u{e156}";
    pub const LAPTOP: &str = "\u{e1cc}";
    pub const KEYBOARD: &str = "\u{e283}";
    pub const MOUSE: &str = "\u{e28d}";
    pub const REFRESH: &str = "\u{e148}";
    pub const COPY: &str = "\u{e0a2}";
    pub const CLIPBOARD: &str = "\u{e089}";
    pub const SETTINGS: &str = "\u{e157}";
    pub const INFO: &str = "\u{e0fe}";
    pub const NETWORK: &str = "\u{e128}";
    pub const KEY: &str = "\u{e4a7}";
    pub const LOCK: &str = "\u{e10e}";
    pub const LINK: &str = "\u{e107}";
    pub const PLUG: &str = "\u{e382}";
    pub const UNPLUG: &str = "\u{e461}";
    pub const ARROW_RIGHT: &str = "\u{e04d}";
    pub const CHECK: &str = "\u{e070}";
    pub const CIRCLE_CHECK: &str = "\u{e225}";
    pub const CHEVRON_RIGHT: &str = "\u{e073}";
    pub const LIGHTBULB: &str = "\u{e1c1}";
    pub const PLUS: &str = "\u{e140}";
    pub const SHIELD: &str = "\u{e1fe}";
    pub const ALERT: &str = "\u{e192}";
    pub const CIRCLE_ALERT: &str = "\u{e07b}";
    pub const CIRCLE_X: &str = "\u{e088}";
    pub const GAUGE: &str = "\u{e1be}";
    pub const WIFI: &str = "\u{e1ad}";
    pub const PAUSE: &str = "\u{e131}";
    pub const DEVICES: &str = "\u{e3a5}";
}

// ---------------------------------------------------------------- fonts ---

/// Bold family name (Inter Bold), for titles and buttons.
pub const BOLD: &str = "inter-bold";

/// Bold Inter at `size`.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}

/// JetBrains Mono at `size`.
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

fn install_fonts(ctx: &egui::Context) {
    let mut f = FontDefinitions::default();
    let data = [
        (
            "inter",
            &include_bytes!("../assets/fonts/Inter-Regular.ttf")[..],
        ),
        (BOLD, &include_bytes!("../assets/fonts/Inter-Bold.ttf")[..]),
        (
            "jetbrains-mono",
            &include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf")[..],
        ),
        (
            "lucide",
            &include_bytes!("../assets/fonts/lucide-subset.ttf")[..],
        ),
    ];
    for (name, bytes) in data {
        f.font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
    }
    // egui's own fonts stay as fallback for any glyph Inter's subset lacks.
    let defaults_prop = f
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let defaults_mono = f
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    let chain = |first: &str, rest: &[String]| {
        let mut v = vec![first.to_owned(), "lucide".to_owned()];
        v.extend(rest.iter().cloned());
        v
    };
    f.families
        .insert(FontFamily::Proportional, chain("inter", &defaults_prop));
    f.families.insert(
        FontFamily::Monospace,
        chain("jetbrains-mono", &defaults_mono),
    );
    f.families
        .insert(FontFamily::Name(BOLD.into()), chain(BOLD, &defaults_prop));
    ctx.set_fonts(f);
}

// ---------------------------------------------------------------- theme ---

/// Fonts, colors and spacing. Call once at startup.
pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(15.0)),
            (TextStyle::Button, FontId::proportional(15.0)),
            (TextStyle::Heading, bold(26.0)),
            (TextStyle::Monospace, mono(14.0)),
        ]
        .into();
        let sp = &mut s.spacing;
        sp.item_spacing = Vec2::new(8.0, 10.0);
        sp.button_padding = Vec2::new(14.0, 8.0);
        sp.interact_size.y = 34.0;
        sp.slider_rail_height = 6.0;
        sp.slider_width = 260.0;

        let v = &mut s.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, CARD_BORDER);
        v.extreme_bg_color = INNER;
        v.text_edit_bg_color = Some(INNER);
        v.faint_bg_color = CARD;
        v.override_text_color = None;
        v.hyperlink_color = CYAN;
        v.selection.bg_fill = alpha(BLUE, 140);
        v.selection.stroke = Stroke::new(1.5, BLUE_2);
        v.warn_fg_color = AMBER;
        v.error_fg_color = RED;
        let r = CornerRadius::same(8);
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.bg_stroke = Stroke::new(1.0, CARD_BORDER);
        w.noninteractive.corner_radius = r;
        w.inactive.bg_fill = BTN;
        w.inactive.weak_bg_fill = BTN;
        w.inactive.bg_stroke = Stroke::new(1.0, BTN_BORDER);
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT_BTN);
        w.inactive.corner_radius = r;
        w.hovered.bg_fill = Color32::from_rgb(0x1F, 0x2B, 0x3F);
        w.hovered.weak_bg_fill = Color32::from_rgb(0x1F, 0x2B, 0x3F);
        w.hovered.bg_stroke = Stroke::new(1.0, BLUE_2);
        w.hovered.fg_stroke = Stroke::new(1.5, TEXT);
        w.hovered.corner_radius = r;
        w.hovered.expansion = 0.0;
        w.active.bg_fill = Color32::from_rgb(0x24, 0x33, 0x4A);
        w.active.weak_bg_fill = Color32::from_rgb(0x24, 0x33, 0x4A);
        w.active.bg_stroke = Stroke::new(1.0, CYAN);
        w.active.fg_stroke = Stroke::new(1.5, TEXT);
        w.active.corner_radius = r;
        w.active.expansion = 0.0;
        w.open = w.active;
    });
}

// ------------------------------------------------------------ surfaces ---

/// Paint a rounded surface behind whatever `add` draws, with an optional
/// left-to-right gradient and outer glow. Returns `add`'s value and the
/// response for the whole surface (clickable when `sense` says so).
pub struct Surface {
    /// Fill (left side when `fill_to` is set).
    pub fill: Color32,
    /// Right side of a horizontal gradient.
    pub fill_to: Option<Color32>,
    /// Border.
    pub stroke: Stroke,
    /// Border on hover (clickable surfaces).
    pub hover_stroke: Option<Stroke>,
    /// Glow color (drawn on hover for clickable surfaces, always otherwise).
    pub glow: Option<Color32>,
    /// Corner radius.
    pub radius: u8,
    /// Inner padding.
    pub margin: Margin,
}

impl Surface {
    /// Card: `#131A26`, 1px `#1E293B`, 12px radius, 16px padding.
    pub fn card() -> Self {
        Self {
            fill: CARD,
            fill_to: None,
            stroke: Stroke::new(1.0, CARD_BORDER),
            hover_stroke: None,
            glow: None,
            radius: 12,
            margin: Margin::same(16),
        }
    }

    /// Inner block / input: `#0E131D`, 1px `#263345`, 8px radius.
    pub fn inner() -> Self {
        Self {
            fill: INNER,
            fill_to: None,
            stroke: Stroke::new(1.0, INNER_BORDER),
            hover_stroke: None,
            glow: None,
            radius: 8,
            margin: Margin::symmetric(12, 8),
        }
    }

    /// Status banner tinted with `c`: translucent border, gradient fill.
    pub fn status(c: Color32) -> Self {
        Self {
            fill: mix(CARD, c, 0.22),
            fill_to: Some(CARD),
            stroke: Stroke::new(1.0, alpha(c, 150)),
            hover_stroke: None,
            glow: Some(alpha(c, 28)),
            radius: 12,
            margin: Margin::symmetric(20, 22),
        }
    }

    /// Draw it.
    pub fn show<R>(
        self,
        ui: &mut egui::Ui,
        sense: Sense,
        add: impl FnOnce(&mut egui::Ui) -> R,
    ) -> (R, Response) {
        let bg = ui.painter().add(Shape::Noop);
        let full = ui.available_width();
        let outer = ui.available_rect_before_wrap();
        let inner_rect = Rect::from_min_max(
            outer.min + Vec2::new(self.margin.leftf(), self.margin.topf()),
            Pos2::new(outer.max.x - self.margin.rightf(), outer.max.y),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner_rect)
                .layout(*ui.layout()),
        );
        child.set_width(inner_rect.width());
        let r = add(&mut child);
        let content = child.min_rect();
        let rect = Rect::from_min_size(
            outer.min,
            Vec2::new(
                full,
                content.height() + self.margin.topf() + self.margin.bottomf(),
            ),
        );
        // Only clickable surfaces register as a widget: one on top of the
        // content (even hover-only) would steal the clicks of text fields.
        let resp = if sense.senses_click() {
            ui.allocate_rect(rect, sense)
        } else {
            ui.advance_cursor_after_rect(rect);
            child.response()
        };
        let hovered = sense.senses_click() && resp.hovered();
        let stroke = match (hovered, self.hover_stroke) {
            (true, Some(s)) => s,
            _ => self.stroke,
        };
        let radius = CornerRadius::same(self.radius);
        let mut shapes = Vec::new();
        let glow = match self.glow {
            Some(g) if !sense.senses_click() || hovered => Some(g),
            _ => None,
        };
        if let Some(g) = glow {
            for i in 1..=4u8 {
                let e = f32::from(i) * 2.0;
                shapes.push(Shape::Rect(RectShape::new(
                    rect.expand(e),
                    CornerRadius::same(self.radius.saturating_add(i * 2)),
                    Color32::TRANSPARENT,
                    Stroke::new(2.0, alpha(g, g.a() / (i + 1))),
                    StrokeKind::Outside,
                )));
            }
        }
        match self.fill_to {
            Some(to) => {
                // Base in the right color, a fully rounded cap in the left
                // color, and the gradient between the two corner radii.
                let r = f32::from(self.radius);
                shapes.push(Shape::Rect(RectShape::new(
                    rect,
                    radius,
                    to,
                    Stroke::NONE,
                    StrokeKind::Inside,
                )));
                shapes.push(Shape::Rect(RectShape::new(
                    Rect::from_min_max(rect.min, Pos2::new(rect.min.x + 2.0 * r, rect.max.y)),
                    radius,
                    self.fill,
                    Stroke::NONE,
                    StrokeKind::Inside,
                )));
                let g = Rect::from_min_max(
                    Pos2::new(rect.min.x + r, rect.min.y),
                    Pos2::new(rect.max.x - r, rect.max.y),
                );
                shapes.push(Shape::mesh(gradient(g, self.fill, to)));
            }
            None => shapes.push(Shape::Rect(RectShape::new(
                rect,
                radius,
                self.fill,
                Stroke::NONE,
                StrokeKind::Inside,
            ))),
        }
        shapes.push(Shape::Rect(RectShape::new(
            rect,
            radius,
            Color32::TRANSPARENT,
            stroke,
            StrokeKind::Inside,
        )));
        ui.painter().set(bg, Shape::Vec(shapes));
        (r, resp)
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn gradient(r: Rect, left: Color32, right: Color32) -> Mesh {
    let mut m = Mesh::default();
    m.colored_vertex(r.left_top(), left);
    m.colored_vertex(r.right_top(), right);
    m.colored_vertex(r.right_bottom(), right);
    m.colored_vertex(r.left_bottom(), left);
    m.add_triangle(0, 1, 2);
    m.add_triangle(0, 2, 3);
    m
}

/// A card ([`Surface::card`]) around `add`.
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    Surface::card().show(ui, Sense::hover(), add).0
}

// ------------------------------------------------------------- widgets ---

/// Pill badge with an optional status dot.
pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, dot: bool) {
    badge_colors(ui, text, fg, alpha(fg, 30), alpha(fg, 90), dot);
}

/// Client-mode badge (indigo on deep indigo).
pub fn badge_indigo(ui: &mut egui::Ui, text: &str) {
    badge_colors(
        ui,
        text,
        INDIGO,
        Color32::from_rgb(0x1E, 0x1B, 0x4B),
        Color32::from_rgb(0x31, 0x2E, 0x81),
        true,
    );
}

fn badge_colors(
    ui: &mut egui::Ui,
    text: &str,
    fg: Color32,
    bg: Color32,
    border: Color32,
    dot: bool,
) {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.horizontal(|ui| {
                if dot {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.5, fg);
                }
                ui.label(RichText::new(text).size(13.5).color(fg));
            });
        });
}

/// Small uppercase tag (HOST / CLIENTE on the role cards).
pub fn tag(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(bold(12.5)).color(fg));
        });
}

fn icon_text(icon: &str, text: &str, size: f32, color: Color32, font: FontId) -> egui::WidgetText {
    let mut job = egui::text::LayoutJob::default();
    let icon_fmt = egui::TextFormat {
        font_id: FontId::proportional(size + 1.0),
        color,
        valign: egui::Align::Center,
        ..Default::default()
    };
    job.append(icon, 0.0, icon_fmt);
    job.append(
        text,
        8.0,
        egui::TextFormat {
            font_id: font,
            color,
            valign: egui::Align::Center,
            ..Default::default()
        },
    );
    job.into()
}

/// Blue primary button with a leading icon.
pub fn primary_button(ui: &mut egui::Ui, icon: &str, text: &str, enabled: bool) -> Response {
    let fill = if enabled { BLUE } else { alpha(BLUE, 90) };
    let b = egui::Button::new(icon_text(icon, text, 15.0, Color32::WHITE, bold(15.0)))
        .fill(fill)
        .stroke(Stroke::new(1.0, if enabled { BLUE_2 } else { fill }))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, 40.0));
    ui.add_enabled(enabled, b)
}

/// Secondary button: `#182232`, 1px `#2D3B4E`, leading line icon.
pub fn secondary_button(ui: &mut egui::Ui, icon: &str, text: &str) -> Response {
    let b = egui::Button::new(icon_text(
        icon,
        text,
        15.0,
        TEXT_BTN,
        FontId::proportional(15.0),
    ))
    .min_size(Vec2::new(0.0, 38.0));
    ui.add(b)
}

/// Line of muted text with a leading icon.
pub fn hint(ui: &mut egui::Ui, icon: &str, text: &str) {
    ui.label(icon_text(
        icon,
        text,
        13.5,
        TEXT_3,
        FontId::proportional(13.5),
    ));
}

/// Section label: icon + semi-bold text.
pub fn section(ui: &mut egui::Ui, icon: &str, text: &str) {
    ui.label(icon_text(icon, text, 17.0, TEXT, bold(17.0)));
}

/// Screen header: big title, badge, and a right-aligned secondary button.
/// Returns true when the button was clicked.
pub fn header(
    ui: &mut egui::Ui,
    title: &str,
    add_badge: impl FnOnce(&mut egui::Ui),
    button: Option<(&str, &str)>,
) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(bold(30.0)).color(TEXT));
        ui.add_space(6.0);
        add_badge(ui);
        if let Some((icon, text)) = button {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                clicked = secondary_button(ui, icon, text).clicked();
            });
        }
    });
    clicked
}

/// Kind of status banner.
#[derive(Clone, Copy)]
pub enum Status {
    /// Waiting / searching (blue, spinner).
    Waiting,
    /// All good (green).
    Ok,
    /// Being controlled / error (red).
    Danger,
    /// Warning (amber).
    Warn,
}

/// Status banner: tinted gradient card with spinner or icon, title and an
/// optional detail line.
pub fn status(ui: &mut egui::Ui, kind: Status, title: &str, detail: Option<&str>) {
    let (c, icon) = match kind {
        Status::Waiting => (BLUE_2, None),
        Status::Ok => (GREEN, Some(icon::CIRCLE_CHECK)),
        Status::Danger => (RED, Some(icon::ALERT)),
        Status::Warn => (AMBER, Some(icon::CIRCLE_ALERT)),
    };
    Surface::status(c).show(ui, Sense::hover(), |ui| {
        let row = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let (slot, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
            let col = ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add(egui::Label::new(RichText::new(title).font(bold(18.0)).color(TEXT)).wrap());
                if let Some(d) = detail {
                    ui.add(egui::Label::new(RichText::new(d).size(13.5).color(TEXT_2)).wrap());
                }
            });
            (slot, col.response.rect)
        });
        // Center the spinner/icon on the text block, whatever its height.
        let (slot, col) = row.inner;
        let at = Rect::from_center_size(Pos2::new(slot.center().x, col.center().y), slot.size());
        match icon {
            None => egui::Spinner::new().color(BLUE_2).paint_at(ui, at),
            Some(i) => {
                ui.painter().text(
                    at.center(),
                    egui::Align2::CENTER_CENTER,
                    i,
                    FontId::proportional(28.0),
                    c,
                );
            }
        }
    });
}

/// Note card: colored border and icon, text in the same tint.
pub fn note(ui: &mut egui::Ui, c: Color32, text: &str) {
    let icon = if c == RED {
        icon::CIRCLE_X
    } else if c == GREEN || c == GREEN_2 {
        icon::CIRCLE_CHECK
    } else if c == AMBER {
        icon::ALERT
    } else {
        icon::INFO
    };
    let mut s = Surface::card();
    s.stroke = Stroke::new(1.0, alpha(c, 140));
    s.fill = mix(CARD, c, 0.08);
    s.margin = Margin::symmetric(16, 12);
    s.show(ui, Sense::hover(), |ui| {
        ui.horizontal_top(|ui| {
            ui.label(RichText::new(icon).size(18.0).color(c));
            ui.add(egui::Label::new(RichText::new(text).color(mix(TEXT, c, 0.35))).wrap());
        });
    });
}

/// Full-width accordion card: arrow at the left, icon at the right.
pub fn accordion(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    right_icon: &str,
    body: impl FnOnce(&mut egui::Ui),
) {
    let mut s = Surface::card();
    s.margin = Margin::symmetric(16, 10);
    s.show(ui, Sense::hover(), |ui| {
        let state = egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            ui.make_persistent_id(id),
            false,
        );
        state
            .show_header(ui, |ui| {
                ui.label(RichText::new(title).size(15.5).color(TEXT_BTN));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(right_icon).size(18.0).color(TEXT_2));
                });
            })
            .body(|ui| {
                ui.add_space(4.0);
                body(ui);
            });
    });
}

/// Big role card: glowing icon box, tag + title + description, chevron.
pub fn role_card(
    ui: &mut egui::Ui,
    icon_glyph: &str,
    accent: Color32,
    tag_text: &str,
    title: &str,
    desc: &str,
) -> bool {
    let mut s = Surface::card();
    s.margin = Margin::symmetric(22, 20);
    s.hover_stroke = Some(Stroke::new(1.0, accent));
    s.glow = Some(alpha(accent, 60));
    let (_, resp) = s.show(ui, Sense::click(), |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            // Icon box 56x56 with a soft inner glow.
            let (r, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
            let p = ui.painter();
            p.rect(
                r,
                CornerRadius::same(14),
                mix(CARD, accent, 0.16),
                Stroke::new(1.0, alpha(accent, 110)),
                StrokeKind::Inside,
            );
            p.rect_stroke(
                r.shrink(3.0),
                CornerRadius::same(11),
                Stroke::new(3.0, alpha(accent, 25)),
                StrokeKind::Inside,
            );
            p.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                icon_glyph,
                FontId::proportional(28.0),
                accent,
            );
            let right = 24.0;
            let w = ui.available_width() - right;
            ui.vertical(|ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing.y = 6.0;
                tag(ui, tag_text, accent, alpha(accent, 32));
                ui.label(RichText::new(title).font(bold(19.0)).color(TEXT));
                ui.add(egui::Label::new(RichText::new(desc).size(14.5).color(TEXT_2)).wrap());
            });
            ui.label(RichText::new(icon::CHEVRON_RIGHT).size(22.0).color(TEXT_3));
        });
    });
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Chip: icon, text and an optional green check.
pub fn chip(ui: &mut egui::Ui, icon_glyph: &str, text: &str, ok: bool) {
    let (fill, border) = if ok {
        (mix(INNER, GREEN_2, 0.12), alpha(GREEN_2, 110))
    } else {
        (INNER, INNER_BORDER)
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon_glyph).size(16.0).color(TEXT_2));
                ui.label(RichText::new(text).size(15.0).color(TEXT));
                if ok {
                    ui.label(RichText::new(icon::CIRCLE_CHECK).size(16.0).color(GREEN_2));
                }
            });
        });
}

/// On/off switch with a label at its right. Returns the response of the
/// switch (`changed()` when toggled).
pub fn switch(ui: &mut egui::Ui, on: &mut bool, text: &str) -> Response {
    ui.horizontal(|ui| {
        let size = Vec2::new(40.0, 22.0);
        let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
        if resp.clicked() {
            *on = !*on;
            resp.mark_changed();
        }
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let fill = if *on {
            mix(INNER, GREEN_2, 0.25 + 0.6 * t)
        } else {
            INNER
        };
        let border = if *on {
            alpha(GREEN_2, 180)
        } else {
            INNER_BORDER
        };
        let p = ui.painter();
        let r = rect.height() / 2.0;
        p.rect(
            rect,
            CornerRadius::same(r as u8),
            fill,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let x = egui::lerp((rect.left() + r)..=(rect.right() - r), t);
        let knob = if *on { Color32::WHITE } else { TEXT_2 };
        p.circle_filled(egui::pos2(x, rect.center().y), r - 4.0, knob);
        let label = ui.add(
            egui::Label::new(RichText::new(text).size(15.0).color(TEXT_2)).sense(Sense::click()),
        );
        if label.clicked() {
            *on = !*on;
            resp.mark_changed();
        }
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    })
    .inner
}

/// Keycap-style label for hotkeys.
pub fn keycap(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(INNER)
        .stroke(Stroke::new(1.0, INNER_BORDER))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(mono(13.0)).color(CYAN));
        });
}

/// Text field inside an inner block, with a leading icon.
pub fn input(ui: &mut egui::Ui, icon_glyph: &str, edit: egui::TextEdit<'_>) -> Response {
    let mut s = Surface::inner();
    s.margin = Margin::symmetric(12, 6);
    let (r, _) = s.show(ui, Sense::hover(), |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(icon_glyph).size(17.0).color(TEXT_3));
            ui.add(
                edit.frame(egui::Frame::NONE)
                    .margin(Margin::symmetric(2, 6))
                    .align(egui::Align2::LEFT_CENTER)
                    .min_size(Vec2::new(0.0, 30.0))
                    .desired_width(f32::INFINITY),
            )
        })
        .inner
    });
    r
}
