//! Dark anodized hardware chassis color tokens, flavor accents, and faceplate typography setup.

use roughcut_core::config::FlavorEngine;

/// Primary dark brushed anodized chassis background (`#141618`).
pub const BG_CHASSIS: egui::Color32 = egui::Color32::from_rgb(0x14, 0x16, 0x18);

/// Elevated dark anodized panel / module faceplate fill (`#1B1D20`).
pub const BG_PANEL: egui::Color32 = egui::Color32::from_rgb(0x1B, 0x1D, 0x20);

/// Top dark anodized header bar fill (`#181A1D`).
pub const BG_HEADER: egui::Color32 = egui::Color32::from_rgb(0x18, 0x1A, 0x1D);

/// Recessed meter, oscilloscope, and housing well (`#0D0F11`).
pub const BG_RECESS: egui::Color32 = egui::Color32::from_rgb(0x0D, 0x0F, 0x11);

/// Deep charcoal oscilloscope glass well (`#0D0F11`).
pub const BG_SCOPE: egui::Color32 = egui::Color32::from_rgb(0x0D, 0x0F, 0x11);

/// Subtle metallic bevel highlight stroke (`#2C2F35`).
pub const BORDER_SUBTLE: egui::Color32 = egui::Color32::from_rgb(0x2C, 0x2F, 0x35);

/// Crisp dark hardware seam and outer bezel border (`#08090B`).
pub const BORDER_DARK: egui::Color32 = egui::Color32::from_rgb(0x08, 0x09, 0x0B);

/// Primary faceplate text (`#B2B6BC` matte light-medium silkscreen gray).
pub const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(0xB2, 0xB6, 0xBC);

/// Secondary / muted label text (`#828791`, >=4.5:1 AA on dark anodized panels).
pub const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(0x82, 0x87, 0x91);

/// Engraved faceplate caption text (`#989DA6`).
pub const TEXT_ENGRAVED: egui::Color32 = egui::Color32::from_rgb(0x98, 0x9D, 0xA6);

/// Unified warm amber hardware accent (`#E09F3E`).
pub const AMBER_LED: egui::Color32 = egui::Color32::from_rgb(0xE0, 0x9F, 0x3E);

/// Peak / clip LED red (`#EF4444`).
pub const CLIP_RED: egui::Color32 = egui::Color32::from_rgb(0xEF, 0x44, 0x44);

/// Machined dark metallic knob cap fill (`#2A2D33`).
pub const KNOB_CAP_FILL: egui::Color32 = egui::Color32::from_rgb(0x2A, 0x2D, 0x33);

/// Machined metallic knob inner lathe ring (`#3C4049`).
pub const KNOB_CAP_RING: egui::Color32 = egui::Color32::from_rgb(0x3C, 0x40, 0x49);

/// Master `DRIVE` knob cap color: matte charcoal (`#3A3C3E`).
pub const KNOB_DRIVE: egui::Color32 = egui::Color32::from_rgb(0x3A, 0x3C, 0x3E);

/// Master `GLUE` knob cap color: brushed brass/gold (`#B88A3B`).
pub const KNOB_GLUE: egui::Color32 = egui::Color32::from_rgb(0xB8, 0x8A, 0x3B);

/// Master `TONE` knob cap color: copper/terracotta (`#A45B43`).
pub const KNOB_TONE: egui::Color32 = egui::Color32::from_rgb(0xA4, 0x5B, 0x43);

/// Master `WIDTH` knob cap color: metallic slate blue (`#5E7A87`).
pub const KNOB_WIDTH: egui::Color32 = egui::Color32::from_rgb(0x5E, 0x7A, 0x87);

/// Brushed light-aluminum `RENDER` button plate base (`#B5B8BC`).
pub const BTN_RENDER_BG: egui::Color32 = egui::Color32::from_rgb(0xB5, 0xB8, 0xBC);

/// Engraved dark lettering on the `RENDER` button plate (`#1A1C1E`).
pub const BTN_RENDER_TEXT: egui::Color32 = egui::Color32::from_rgb(0x1A, 0x1C, 0x1E);

/// Warm incandescent VU meter cream center (`#F2C97D`).
pub const VU_CREAM_CENTER: egui::Color32 = egui::Color32::from_rgb(0xF2, 0xC9, 0x7D);

/// Warm incandescent VU meter mid glow (`#E1B059`).
pub const VU_CREAM_MID: egui::Color32 = egui::Color32::from_rgb(0xE1, 0xB0, 0x59);

/// Warm incandescent VU meter outer edge (`#C98A32`).
pub const VU_CREAM_EDGE: egui::Color32 = egui::Color32::from_rgb(0xC9, 0x8A, 0x32);

/// Crisp dark analog VU meter needle and low-GR scale ink (`#1D1B18`).
pub const VU_NEEDLE: egui::Color32 = egui::Color32::from_rgb(0x1D, 0x1B, 0x18);

/// Deep crimson-red upper-GR VU scale ink (`#58110B`, >=4.78:1 even at outer cream edge).
pub const VU_SCALE_RED: egui::Color32 = egui::Color32::from_rgb(0x58, 0x11, 0x0B);

/// Horizontal stem meter lower-band green (`#5B8C46`).
pub const METER_GREEN: egui::Color32 = egui::Color32::from_rgb(0x5B, 0x8C, 0x46);

/// Horizontal stem meter mid-band yellow-green (`#8FA13D`).
pub const METER_YELLOW_GREEN: egui::Color32 = egui::Color32::from_rgb(0x8F, 0xA1, 0x3D);

/// Horizontal stem meter upper-band warm amber (`#D49B35`).
pub const METER_AMBER: egui::Color32 = egui::Color32::from_rgb(0xD4, 0x9B, 0x35);

/// Recessed horizontal stem meter trough background (`#202227`).
pub const METER_TRACK: egui::Color32 = egui::Color32::from_rgb(0x20, 0x22, 0x27);

/// Active stem strip left edge bar (`#4E6D3B`).
pub const STEM_EDGE_ACTIVE: egui::Color32 = egui::Color32::from_rgb(0x4E, 0x6D, 0x3B);

/// Returns the hardware accent color for each mastering flavor (`docs/SPECS.md` §6).
#[must_use]
pub const fn flavor_accent(engine: FlavorEngine) -> egui::Color32 {
    match engine {
        FlavorEngine::Swiss71 => egui::Color32::from_rgb(0xE0, 0x2F, 0x6B),
        FlavorEngine::Tube60 => egui::Color32::from_rgb(0x94, 0xD8, 0x2D),
        FlavorEngine::Brit70 => egui::Color32::from_rgb(0x3B, 0x82, 0xF6),
        FlavorEngine::Us2520 => egui::Color32::from_rgb(0x06, 0xB6, 0xD4),
        FlavorEngine::VcaBus => egui::Color32::from_rgb(0xA8, 0x55, 0xF7),
    }
}

/// Returns a WCAG AA (>=4.5:1 on `BG_PANEL`) foreground-safe text accent for small labels.
#[must_use]
pub const fn flavor_text_accent(engine: FlavorEngine) -> egui::Color32 {
    match engine {
        FlavorEngine::Swiss71 => egui::Color32::from_rgb(0xF0, 0x52, 0x88),
        FlavorEngine::VcaBus => egui::Color32::from_rgb(0xBC, 0x7A, 0xF9),
        _ => flavor_accent(engine),
    }
}

/// Linearly blends two opaque RGB colors (`t = 0.0` returns `a`, `t = 1.0` returns `b`).
#[inline]
#[must_use]
pub fn blend_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let r = (f32::from(a.r()) * inv + f32::from(b.r()) * t).round() as u8;
    let g = (f32::from(a.g()) * inv + f32::from(b.g()) * t).round() as u8;
    let bl = (f32::from(a.b()) * inv + f32::from(b.b()) * t).round() as u8;
    let al = (f32::from(a.a()) * inv + f32::from(b.a()) * t).round() as u8;
    egui::Color32::from_rgba_unmultiplied(r, g, bl, al)
}

/// Returns `color` with an explicit unmultiplied alpha channel (`0..=255`).
#[inline]
#[must_use]
pub fn with_alpha(color: egui::Color32, alpha: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Paints a consistent amber keyboard-focus ring around a custom hardware control.
pub fn paint_focus_ring(painter: &egui::Painter, rect: egui::Rect, rounding: f32) {
    painter.rect_stroke(
        rect.expand(1.0),
        egui::Rounding::same(rounding),
        egui::Stroke::new(1.5_f32, with_alpha(AMBER_LED, 220)),
    );
}

/// Paints a dark brushed-anodized metal surface with a smooth vertical gradient
/// and a crisp 1 px top machined catch-light.
pub fn paint_dark_anodized_panel(
    painter: &egui::Painter,
    rect: egui::Rect,
    base: egui::Color32,
    top_lift: f32,
    bottom_shade: f32,
) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }

    let clip = painter.clip_rect().intersect(rect);
    if !clip.is_positive() {
        return;
    }

    let top_col = blend_color(base, egui::Color32::WHITE, top_lift.clamp(0.0, 0.25));
    let bot_col = blend_color(base, BORDER_DARK, bottom_shade.clamp(0.0, 0.6));

    let mut mesh = egui::Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.left_top(),
        uv: egui::epaint::WHITE_UV,
        color: top_col,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.right_top(),
        uv: egui::epaint::WHITE_UV,
        color: top_col,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.left_bottom(),
        uv: egui::epaint::WHITE_UV,
        color: bot_col,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.right_bottom(),
        uv: egui::epaint::WHITE_UV,
        color: bot_col,
    });
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);

    let clipped = painter.with_clip_rect(clip);
    clipped.add(egui::Shape::mesh(mesh));

    // Crisp 1 px top machined catch-light.
    clipped.line_segment(
        [
            egui::pos2(rect.left(), rect.top() + 0.5),
            egui::pos2(rect.right(), rect.top() + 0.5),
        ],
        egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(12)),
    );
}

/// Paints a crisp 2-layer horizontal anodized rack groove (`BORDER_DARK` seam + subtle catch-light).
pub fn paint_recessed_groove_h(painter: &egui::Painter, x0: f32, x1: f32, y: f32) {
    painter.line_segment(
        [egui::pos2(x0, y), egui::pos2(x1, y)],
        egui::Stroke::new(1.5_f32, BORDER_DARK),
    );
    painter.line_segment(
        [egui::pos2(x0, y + 1.4), egui::pos2(x1, y + 1.4)],
        egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(14)),
    );
}

/// Paints a crisp 2-layer vertical anodized rack groove (`BORDER_DARK` seam + subtle catch-light).
pub fn paint_recessed_groove_v(painter: &egui::Painter, x: f32, y0: f32, y1: f32) {
    painter.line_segment(
        [egui::pos2(x, y0), egui::pos2(x, y1)],
        egui::Stroke::new(1.5_f32, BORDER_DARK),
    );
    painter.line_segment(
        [egui::pos2(x + 1.4, y0), egui::pos2(x + 1.4, y1)],
        egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(14)),
    );
}

/// Paints a restrained inset inner shadow along the top/left edges of a recessed instrument glass well.
pub fn paint_inset_glass_shadow(painter: &egui::Painter, rect: egui::Rect, depth: f32) {
    let steps = (depth.round() as usize).clamp(3, 6);
    for step in 0..steps {
        let s = step as f32;
        let t = s / steps as f32;
        let alpha = (75.0 * (1.0 - t * 0.84)).round() as u8;
        let col = egui::Color32::from_black_alpha(alpha);
        painter.line_segment(
            [
                egui::pos2(rect.left() + 1.0, rect.top() + 0.5 + s),
                egui::pos2(rect.right() - 1.0, rect.top() + 0.5 + s),
            ],
            egui::Stroke::new(1.0_f32, col),
        );
        painter.line_segment(
            [
                egui::pos2(rect.left() + 0.5 + s, rect.top() + 1.0),
                egui::pos2(rect.left() + 0.5 + s, rect.bottom() - 1.0),
            ],
            egui::Stroke::new(1.0_f32, col),
        );
    }
    painter.line_segment(
        [
            egui::pos2(rect.left() + 1.0, rect.bottom() - 0.6),
            egui::pos2(rect.right() - 1.0, rect.bottom() - 0.6),
        ],
        egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(10)),
    );
    painter.line_segment(
        [
            egui::pos2(rect.right() - 0.6, rect.top() + 1.0),
            egui::pos2(rect.right() - 0.6, rect.bottom() - 1.0),
        ],
        egui::Stroke::new(0.8_f32, egui::Color32::from_white_alpha(10)),
    );
}

/// Paints raised hardware-embossed faceplate text on dark anodized panels:
/// crisp drop shadow underneath (`+1.0 px`), subtle top catch-light (`-0.5 px`),
/// and the primary faceplate glyph on top.
pub fn paint_embossed_text(
    painter: &egui::Painter,
    pos: egui::Pos2,
    anchor: egui::Align2,
    text: impl ToString,
    font_id: egui::FontId,
    color: egui::Color32,
) -> egui::Rect {
    let text = text.to_string();
    painter.text(
        pos + egui::vec2(0.0, 1.0),
        anchor,
        &text,
        font_id.clone(),
        egui::Color32::from_black_alpha(170),
    );
    painter.text(
        pos + egui::vec2(0.0, -0.5),
        anchor,
        &text,
        font_id.clone(),
        egui::Color32::from_white_alpha(20),
    );
    painter.text(pos, anchor, text, font_id, color)
}

/// Paints an already-laid-out `Galley` with a raised hardware-emboss effect
/// (single glyph-shaping pass; shadow and specular passes reuse the same `Arc<Galley>`).
pub fn paint_embossed_galley(
    painter: &egui::Painter,
    pos: egui::Pos2,
    galley: std::sync::Arc<egui::Galley>,
    y_down: f32,
    y_up: f32,
    shadow_alpha: u8,
    light_alpha: u8,
) {
    painter.galley_with_override_text_color(
        pos + egui::vec2(0.0, y_down),
        galley.clone(),
        egui::Color32::from_black_alpha(shadow_alpha),
    );
    painter.galley_with_override_text_color(
        pos + egui::vec2(0.0, -y_up),
        galley.clone(),
        egui::Color32::from_white_alpha(light_alpha),
    );
    painter.galley(pos, galley, egui::Color32::TRANSPARENT);
}

/// Allocates and paints a single-line raised hardware-embossed faceplate label inside a standard `egui::Ui`.
pub fn embossed_label(
    ui: &mut egui::Ui,
    text: impl Into<String>,
    font_id: egui::FontId,
    color: egui::Color32,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.into(), font_id, color);
    let (rect, resp) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_embossed_galley(ui.painter(), rect.min, galley, 1.0, 0.5, 170, 20);
    }
    resp
}

/// Paints a pre-laid-out `LayoutJob` with a subtle raised hardware-emboss effect.
/// Intended for multi-styled non-button faceplate marks such as the `Rough/Cut` wordmark.
pub fn subtle_embossed_layout_job(ui: &mut egui::Ui, job: egui::text::LayoutJob) -> egui::Response {
    let galley = ui.painter().layout_job(job);
    let (rect, resp) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_embossed_galley(ui.painter(), rect.min, galley, 0.9, 0.45, 145, 16);
    }
    resp
}

const INTER_VARIABLE_TTF: &[u8] = include_bytes!("../../../assets/fonts/InterVariable.ttf");
const IBM_PLEX_MONO_OTF: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.otf");

fn build_industrial_fonts() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "inter".to_owned(),
        egui::FontData::from_static(INTER_VARIABLE_TTF),
    );
    fonts.font_data.insert(
        "ibm_plex_mono".to_owned(),
        egui::FontData::from_static(IBM_PLEX_MONO_OTF),
    );

    // Keep egui's built-in fallback fonts behind our primary faces so symbols like
    // `▶`, `⏸`, `⟳`, `▾`, `×`, `—`, `●`, and `○` always resolve cleanly.
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "inter".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .insert(0, "ibm_plex_mono".to_owned());

    fonts
}

/// Configures `ctx` with the Rough/Cut anodized dark hardware theme and proportional/monospace typography.
pub fn apply_industrial_theme(ctx: &egui::Context) {
    ctx.set_fonts(build_industrial_fonts());
    let mut style = (*ctx.style()).clone();

    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.panel_fill = BG_CHASSIS;
    visuals.window_fill = BG_PANEL;
    visuals.extreme_bg_color = BG_RECESS;
    visuals.faint_bg_color = BG_PANEL;
    visuals.code_bg_color = BG_RECESS;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.window_rounding = egui::Rounding::same(4.0);
    visuals.window_stroke = egui::Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.menu_rounding = egui::Rounding::same(4.0);
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 4.0),
        blur: 12.0,
        spread: 0.0,
        color: egui::Color32::from_black_alpha(165),
    };

    visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.weak_bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.rounding = egui::Rounding::same(4.0);

    visuals.widgets.inactive.bg_fill = BG_PANEL;
    visuals.widgets.inactive.weak_bg_fill = BG_RECESS;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.rounding = egui::Rounding::same(4.0);

    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(0x28, 0x2C, 0x33);
    visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0x24, 0x27, 0x2E);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, TEXT_MUTED);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.rounding = egui::Rounding::same(4.0);

    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(0x2E, 0x32, 0x3B);
    visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(0x2A, 0x2D, 0x36);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.5_f32, TEXT_PRIMARY);
    visuals.widgets.active.rounding = egui::Rounding::same(4.0);

    visuals.widgets.open.bg_fill = BG_RECESS;
    visuals.widgets.open.weak_bg_fill = BG_RECESS;
    visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, TEXT_MUTED);
    visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.open.rounding = egui::Rounding::same(4.0);

    visuals.selection.bg_fill = with_alpha(AMBER_LED, 70);
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, AMBER_LED);

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    style.spacing.window_margin = egui::Margin::same(10.0);

    // Clean Proportional sans-serif for faceplate engravings; Monospace for numeric telemetry.
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(15.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(12.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::new(11.5, egui::FontFamily::Monospace),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(11.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(10.0, egui::FontFamily::Proportional),
    );

    ctx.set_style(style);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn industrial_theme_registers_bundled_fonts_and_renders() {
        let fonts = build_industrial_fonts();
        assert_eq!(
            fonts
                .families
                .get(&egui::FontFamily::Proportional)
                .and_then(|f| f.first())
                .map(String::as_str),
            Some("inter")
        );
        assert_eq!(
            fonts
                .families
                .get(&egui::FontFamily::Monospace)
                .and_then(|f| f.first())
                .map(String::as_str),
            Some("ibm_plex_mono")
        );
        assert!(
            fonts
                .families
                .get(&egui::FontFamily::Proportional)
                .is_some_and(|f| f.len() > 1),
            "proportional fallback fonts should remain registered"
        );
        assert!(
            fonts
                .families
                .get(&egui::FontFamily::Monospace)
                .is_some_and(|f| f.len() > 1),
            "monospace fallback fonts should remain registered"
        );

        let ctx = egui::Context::default();
        apply_industrial_theme(&ctx);

        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 240.0),
            )),
            ..Default::default()
        };

        let output = ctx.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label(egui::RichText::new("Rough/Cut").font(egui::FontId::new(
                    15.0,
                    egui::FontFamily::Proportional,
                )));
                ui.label(egui::RichText::new("-1.2 dB").font(egui::FontId::new(
                    11.5,
                    egui::FontFamily::Monospace,
                )));
                ui.label(egui::RichText::new("▶ ⏸ ⟳ ▾ × — ● ○").font(egui::FontId::new(
                    12.0,
                    egui::FontFamily::Proportional,
                )));
            });
        });

        assert!(
            !output.shapes.is_empty(),
            "headless frame should emit painted shapes for bundled fonts"
        );
    }
}
