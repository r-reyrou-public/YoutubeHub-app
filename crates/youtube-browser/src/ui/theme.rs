use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Style, Visuals};

pub const BG_PRIMARY: Color32 = Color32::from_rgb(15, 15, 15);
pub const BG_SURFACE: Color32 = Color32::from_rgb(24, 24, 24);
pub const BG_CARD: Color32 = Color32::from_rgb(33, 33, 33);
pub const BG_HOVER: Color32 = Color32::from_rgb(48, 48, 48);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(56, 56, 56);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 241, 241);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(170, 170, 170);
pub const YT_RED: Color32 = Color32::from_rgb(255, 0, 51);
pub const ACCENT_BLUE: Color32 = Color32::from_rgb(62, 166, 255);

pub fn setup_fonts_and_style(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // Windows 日本語フォントを優先ロード
    let font_candidates = [
        ("meiryo", r"C:\Windows\Fonts\meiryo.ttc"),
        ("yugothic", r"C:\Windows\Fonts\YuGothM.ttc"),
        ("yugothic_reg", r"C:\Windows\Fonts\YuGothR.ttc"),
        ("msgothic", r"C:\Windows\Fonts\msgothic.ttc"),
    ];

    for (name, path) in font_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, name.to_string());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push(name.to_string());
            break;
        }
    }

    // 固定幅数字/時刻表示用に Windows Monospace フォントを先頭にロード
    for (name, path) in [
        ("consolas", r"C:\Windows\Fonts\consola.ttf"),
        ("cascadia_mono", r"C:\Windows\Fonts\CascadiaMono.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, name.to_string());
            break;
        }
    }

    // アイコン記号・絵文字用のフォールバックフォントを追加
    for (name, path) in [
        ("segoe_sym", r"C:\Windows\Fonts\seguisym.ttf"),
        ("segoe_emoji", r"C:\Windows\Fonts\seguiemj.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push(name.to_string());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push(name.to_string());
        }
    }
    ctx.set_fonts(fonts);

    let mut style = Style::default();
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_PRIMARY;
    visuals.window_fill = BG_SURFACE;
    visuals.extreme_bg_color = Color32::from_rgb(10, 10, 10);
    visuals.faint_bg_color = BG_CARD;
    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);

    visuals.widgets.inactive.bg_fill = BG_CARD;
    visuals.widgets.inactive.weak_bg_fill = BG_CARD;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(90, 90, 90));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = Color32::from_rgb(65, 65, 65);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(65, 65, 65);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(62, 166, 255, 60);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_BLUE);

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    ctx.set_global_style(style);
}
