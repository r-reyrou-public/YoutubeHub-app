//! 左ペインで使う部品（サムネイルの格子と、一時保存タブ）。

use egui::{Color32, CornerRadius, Sense, TextFormat, text::LayoutJob, vec2};

use crate::model::VideoSummary;
use crate::ui::theme::{BG_CARD, TEXT_PRIMARY};
use crate::ui::thumbnails::ThumbnailCache;

const CARD_MIN: f32 = 130.0;
const CARD_MAX: f32 = 240.0;
const TITLE_HEIGHT: f32 = 34.0;

/// 幅に入る列数と、1枚の幅。
fn columns(available: f32, gap: f32) -> (usize, f32) {
    let cols = (((available + gap) / (CARD_MIN + gap)).floor() as usize).max(1);
    let width = (available - gap * (cols - 1) as f32) / cols as f32;
    (cols, width.min(CARD_MAX).floor())
}

/// サムネイルの下に動画名を置いた格子。クリックされた番号を返す。見えている行だけを描く。
pub fn video_grid(
    ui: &mut egui::Ui,
    salt: &str,
    thumbs: &mut ThumbnailCache,
    len: usize,
    get: impl Fn(usize) -> (String, String),
    mut menu: impl FnMut(&mut egui::Ui, usize),
) -> Option<usize> {
    let gap = ui.spacing().item_spacing.x;
    let scrollbar = ui.spacing().scroll.bar_width + ui.spacing().scroll.bar_inner_margin;
    let (cols, width) = columns(ui.available_width() - scrollbar, gap);
    let thumb_height = (width * 9.0 / 16.0).round();
    let size = vec2(width, thumb_height + TITLE_HEIGHT);
    let mut clicked = None;
    egui::ScrollArea::vertical()
        .id_salt(salt)
        .auto_shrink([false, false])
        .show_rows(ui, size.y, len.div_ceil(cols), |ui, rows| {
            for row in rows {
                ui.horizontal_top(|ui| {
                    for i in row * cols..len.min((row + 1) * cols) {
                        let (url, title) = get(i);
                        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                        let thumb = egui::Rect::from_min_size(rect.min, vec2(width, thumb_height));
                        ui.painter().rect_filled(thumb, CornerRadius::same(4), BG_CARD);
                        if let Some(tex) = thumbs.get_or_request_visible(&url, ui.is_rect_visible(rect)) {
                            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                            ui.painter().image(tex.id(), thumb, uv, Color32::WHITE);
                        }
                        let mut job = LayoutJob::single_section(
                            title.clone(),
                            TextFormat::simple(egui::FontId::proportional(11.5), TEXT_PRIMARY),
                        );
                        job.wrap.max_width = width;
                        job.wrap.max_rows = 2;
                        let galley = ui.painter().layout_job(job);
                        ui.painter()
                            .galley(thumb.left_bottom() + vec2(0.0, 2.0), galley, TEXT_PRIMARY);
                        if resp.clicked() {
                            clicked = Some(i);
                        }
                        resp.context_menu(|ui| menu(ui, i));
                        resp.on_hover_text(title);
                    }
                });
            }
        });
    clicked
}

pub enum TempEvent {
    Play(usize),
    Remove(usize),
    Copy(usize),
    CopyAll,
    Clear,
}

pub fn temp_tab(ui: &mut egui::Ui, thumbs: &mut ThumbnailCache, videos: &[VideoSummary]) -> Option<TempEvent> {
    if videos.is_empty() {
        ui.label("動画を右クリックして「一時保存に追加」すると、ここに並びます。");
        return None;
    }
    let mut event = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{}本", videos.len()));
        if ui.button("マイリストへコピー…").clicked() {
            event = Some(TempEvent::CopyAll);
        }
        ui.menu_button("空にする…", |ui| {
            if ui.button("一時保存をすべて外す").clicked() {
                event = Some(TempEvent::Clear);
                ui.close();
            }
        });
    });
    let mut picked = None;
    let clicked = video_grid(
        ui,
        "temp_grid",
        thumbs,
        videos.len(),
        |i| (videos[i].thumbnail_url.clone(), videos[i].title.clone()),
        |ui, i| {
            for (label, e) in [
                ("ここから連続再生", TempEvent::Play(i)),
                ("マイリストへコピー…", TempEvent::Copy(i)),
                ("一時保存から外す", TempEvent::Remove(i)),
            ] {
                if ui.button(label).clicked() {
                    picked = Some(e);
                    ui.close();
                }
            }
        },
    );
    event.or(picked).or(clicked.map(TempEvent::Play))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_follow_the_pane_width() {
        assert_eq!(columns(180.0, 8.0), (1, 180.0));
        assert_eq!(columns(268.0, 8.0), (2, 130.0));
        assert_eq!(columns(100.0, 8.0), (1, 100.0));
        assert_eq!(columns(500.0, 8.0).0, 3);
    }
}
