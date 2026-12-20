//! Dark theme: background `#16181D`, cards `#1F2229`, accent `#E46C3A`.
//!
//! Fonts: egui's bundled fonts are disabled (their OFL/UFL licences are not
//! in our allow-list), so the Windows UI font (Segoe UI) is loaded from
//! `%WINDIR%\Fonts` at runtime, with fallbacks for symbols and emoji.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Margin, Stroke, Visuals,
};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x16, 0x18, 0x1D);
pub const CARD: Color32 = Color32::from_rgb(0x1F, 0x22, 0x29);
pub const CARD_HOVER: Color32 = Color32::from_rgb(0x27, 0x2B, 0x34);
pub const BORDER: Color32 = Color32::from_rgb(0x2C, 0x30, 0x3A);
pub const ACCENT: Color32 = Color32::from_rgb(0xE4, 0x6C, 0x3A);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(0x5A, 0x31, 0x22);
pub const TEXT: Color32 = Color32::from_rgb(0xE6, 0xE8, 0xEB);
pub const MUTED: Color32 = Color32::from_rgb(0x9A, 0xA0, 0xAA);
pub const OK: Color32 = Color32::from_rgb(0x3F, 0xB9, 0x50);
pub const WARN: Color32 = Color32::from_rgb(0xD2, 0x99, 0x22);
pub const INFO: Color32 = Color32::from_rgb(0x58, 0xA6, 0xFF);
pub const DANGER: Color32 = Color32::from_rgb(0xF0, 0x55, 0x4F);

pub const RADIUS: u8 = 8;

/// A rounded card frame.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::same(14))
}

fn load_system_fonts(fonts: &mut FontDefinitions) -> bool {
    let dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    let mut found_main = false;
    // (file, family, is main text font)
    let candidates = [
        ("segoeui.ttf", true),
        ("arial.ttf", true),
        ("tahoma.ttf", true),
        ("seguisym.ttf", false),
        ("seguiemj.ttf", false),
    ];
    for (file, main) in candidates {
        if main && found_main {
            continue;
        }
        if let Ok(bytes) = std::fs::read(dir.join(file)) {
            fonts
                .font_data
                .insert(file.into(), Arc::new(FontData::from_owned(bytes)));
            for fam in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().push(file.into());
            }
            found_main |= main;
        }
    }
    // Prefer a real monospace font for the monospace family.
    if let Ok(bytes) = std::fs::read(dir.join("consola.ttf")) {
        fonts
            .font_data
            .insert("consola.ttf".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consola.ttf".into());
    }
    found_main
}

pub fn apply(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    if load_system_fonts(&mut fonts) {
        ctx.set_fonts(fonts);
    }

    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.extreme_bg_color = Color32::from_rgb(0x12, 0x14, 0x18);
    v.faint_bg_color = CARD;
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = WARN;
    v.error_fg_color = DANGER;
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.window_corner_radius = CornerRadius::same(RADIUS);
    v.menu_corner_radius = CornerRadius::same(6);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = CARD;
    w.noninteractive.weak_bg_fill = CARD;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    for (state, fill) in [
        (&mut w.inactive, Color32::from_rgb(0x26, 0x2A, 0x32)),
        (&mut w.hovered, CARD_HOVER),
        (&mut w.active, ACCENT_DIM),
        (&mut w.open, CARD_HOVER),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = CornerRadius::same(6);
        state.fg_stroke = Stroke::new(1.0, TEXT);
    }
    w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    w.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);

    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.spacing.interact_size.y = 26.0;
    });
}

/// Primary (accent) button.
pub fn accent_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.to_string())
            .color(Color32::WHITE)
            .strong(),
    )
    .fill(ACCENT)
    .corner_radius(CornerRadius::same(6))
}

/// Window icon (same drawing as the tray icon).
pub fn window_icon() -> egui::IconData {
    egui::IconData {
        rgba: crate::tray::icon_rgba([ACCENT.r(), ACCENT.g(), ACCENT.b()]),
        width: 32,
        height: 32,
    }
}
