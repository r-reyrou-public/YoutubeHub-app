//! 左ペインで使う部品（サムネイルの格子と、一時保存タブ）。

use std::collections::HashSet;

use egui::{Color32, CornerRadius, Sense, TextFormat, text::LayoutJob, vec2};

use crate::model::VideoSummary;
use crate::ui::theme::{BG_CARD, TEXT_PRIMARY};
use crate::bookmarks::Library;
use crate::model::PlaylistSummary;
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
    marked: impl Fn(usize) -> bool,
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
                        if marked(i) {
                            let stroke = egui::Stroke::new(3.0, ui.visuals().selection.stroke.color);
                            ui.painter().rect_stroke(thumb, CornerRadius::same(4), stroke, egui::StrokeKind::Inside);
                        }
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
    RemoveSelected,
}

/// 一時保存で選んでいる動画。
#[derive(Default)]
pub struct TempSelection {
    pub ids: HashSet<String>,
    anchor: Option<String>,
}

impl TempSelection {
    /// Ctrl+クリックは1件の切り替え、Shift+クリックは直前に選んだところからの範囲。
    fn pick(&mut self, videos: &[VideoSummary], i: usize, shift: bool) {
        let id = videos[i].video_id.clone();
        let from = self.anchor.as_ref().and_then(|a| videos.iter().position(|v| v.video_id == *a));
        if let (true, Some(a)) = (shift, from) {
            self.ids.extend(videos[a.min(i)..=a.max(i)].iter().map(|v| v.video_id.clone()));
            return;
        }
        if !self.ids.remove(&id) {
            self.ids.insert(id.clone());
        }
        self.anchor = Some(id);
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.anchor = None;
    }
}

pub fn temp_tab(
    ui: &mut egui::Ui,
    thumbs: &mut ThumbnailCache,
    videos: &[VideoSummary],
    selection: &mut TempSelection,
) -> Option<TempEvent> {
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
    // 一覧から消えた動画は、選択に残さない
    selection.ids.retain(|id| videos.iter().any(|v| v.video_id == *id));
    ui.horizontal_wrapped(|ui| {
        if selection.ids.is_empty() {
            ui.label(egui::RichText::new("Ctrl / Shift + クリックで選択").size(11.0).weak());
            if ui.small_button("すべて選択").clicked() {
                selection.ids = videos.iter().map(|v| v.video_id.clone()).collect();
            }
        } else {
            if ui.button(format!("選択した{}件を外す", selection.ids.len())).on_hover_text("Del キー").clicked() {
                event = Some(TempEvent::RemoveSelected);
            }
            if ui.button("選択解除").clicked() {
                selection.clear();
            }
        }
    });
    let mut picked = None;
    let clicked = video_grid(
        ui,
        "temp_grid",
        thumbs,
        videos.len(),
        |i| (videos[i].thumbnail_url.clone(), videos[i].title.clone()),
        |i| selection.ids.contains(&videos[i].video_id),
        |ui, i| {
            if selection.ids.contains(&videos[i].video_id)
                && ui.button(format!("選択した{}件を外す", selection.ids.len())).clicked()
            {
                picked = Some(TempEvent::RemoveSelected);
                ui.close();
            }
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
    let clicked = clicked.and_then(|i| {
        let (ctrl, shift) = ui.input(|input| (input.modifiers.command, input.modifiers.shift));
        if ctrl || shift {
            selection.pick(videos, i, shift);
            None
        } else {
            selection.clear();
            Some(TempEvent::Play(i))
        }
    });
    event.or(picked).or(clicked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_selection_toggles_and_extends() {
        let videos: Vec<VideoSummary> = ["a", "b", "c", "d"]
            .iter()
            .map(|id| VideoSummary { video_id: id.to_string(), ..Default::default() })
            .collect();
        let mut s = TempSelection::default();
        s.pick(&videos, 1, false);
        s.pick(&videos, 3, true);
        let mut got: Vec<&str> = s.ids.iter().map(String::as_str).collect();
        got.sort();
        assert_eq!(got, ["b", "c", "d"]);
        s.pick(&videos, 1, false);
        assert!(!s.ids.contains("b"));
        s.clear();
        assert!(s.ids.is_empty());
    }

    #[test]
    fn columns_follow_the_pane_width() {
        assert_eq!(columns(180.0, 8.0), (1, 180.0));
        assert_eq!(columns(268.0, 8.0), (2, 130.0));
        assert_eq!(columns(100.0, 8.0), (1, 100.0));
        assert_eq!(columns(500.0, 8.0).0, 3);
    }
}

/// ブックマークのタブで押されたもの。
pub enum LibraryEvent {
    Sync,
    Play(VideoSummary, bool),
    RemoveBookmark(VideoSummary),
    RemoveWatchLater(VideoSummary),
    OpenPlaylist(PlaylistSummary),
    Unsave(PlaylistSummary),
}

/// サムネイルと題名の1行。
fn library_row(
    ui: &mut egui::Ui,
    thumbs: &mut ThumbnailCache,
    thumbnail: &str,
    title: &str,
    sub: &str,
) -> egui::Response {
    ui.horizontal(|ui| {
        let (rect, thumb) = ui.allocate_exact_size(egui::vec2(96.0, 54.0), egui::Sense::click());
        let visible = ui.is_rect_visible(rect);
        if let Some(tex) = thumbs.get_or_request_visible(thumbnail, visible) {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(tex.id(), rect, uv, egui::Color32::WHITE);
        }
        let text = ui
            .vertical(|ui| {
                let name = ui.add(egui::Label::new(title).wrap().sense(egui::Sense::click()));
                if !sub.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(sub).size(11.0).weak()).truncate());
                }
                name
            })
            .inner;
        thumb | text
    })
    .inner
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// ブックマーク・後で見る・保存した再生リストの一覧。
pub fn library_tab(
    ui: &mut egui::Ui,
    thumbs: &mut ThumbnailCache,
    library: &Library,
    watch_later: &[VideoSummary],
    syncing: bool,
    logged_in: bool,
) -> Option<LibraryEvent> {
    let mut event = None;
    ui.horizontal(|ui| {
        if ui.add_enabled(logged_in && !syncing, egui::Button::new("⟳ 同期")).clicked() {
            event = Some(LibraryEvent::Sync);
        }
        if syncing {
            ui.spinner();
        }
        if !logged_in {
            ui.label("ログインすると同期します");
        }
    });
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let videos = |ui: &mut egui::Ui,
                          thumbs: &mut ThumbnailCache,
                          list: &[VideoSummary],
                          remove: fn(VideoSummary) -> LibraryEvent,
                          event: &mut Option<LibraryEvent>| {
            if list.is_empty() {
                ui.label(egui::RichText::new("ありません").weak());
            }
            for v in list {
                let resp = library_row(ui, thumbs, &v.thumbnail_url, &v.title, &v.channel);
                if resp.clicked() {
                    *event = Some(LibraryEvent::Play(v.clone(), false));
                } else if resp.middle_clicked() {
                    *event = Some(LibraryEvent::Play(v.clone(), true));
                }
                resp.context_menu(|ui| {
                    if ui.button("この一覧から外す").clicked() {
                        *event = Some(remove(v.clone()));
                        ui.close();
                    }
                });
            }
        };
        egui::CollapsingHeader::new(format!("★ ブックマーク ({})", library.bookmarks.len()))
            .id_salt("lib_bookmarks")
            .default_open(true)
            .show(ui, |ui| videos(ui, thumbs, &library.bookmarks, LibraryEvent::RemoveBookmark, &mut event));
        egui::CollapsingHeader::new(format!("後で見る ({})", watch_later.len()))
            .id_salt("lib_watch_later")
            .show(ui, |ui| videos(ui, thumbs, watch_later, LibraryEvent::RemoveWatchLater, &mut event));
        egui::CollapsingHeader::new(format!("保存した再生リスト ({})", library.saved.len()))
            .id_salt("lib_saved")
            .show(ui, |ui| {
                if library.saved.is_empty() {
                    ui.label(egui::RichText::new("ありません").weak());
                }
                for p in &library.saved {
                    let resp = library_row(ui, thumbs, &p.thumbnail_url, &p.title, &p.author);
                    if resp.clicked() {
                        event = Some(LibraryEvent::OpenPlaylist(p.clone()));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("保存を解除").clicked() {
                            event = Some(LibraryEvent::Unsave(p.clone()));
                            ui.close();
                        }
                    });
                }
            });
    });
    event
}
