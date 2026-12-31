//! 映像の上に重ねる表示。再生の操作と、投稿者が設定した終了画面・カード・透かし。

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, Pos2, UiBuilder, Vec2, pos2, vec2,
};

use crate::model::{AppSettings, NavTarget, VideoSummary, format_duration};
use crate::mpv::PlayerStatus;
use crate::overlay::{Overlays, TEASER_MS, Target};
use crate::stream::ResolvedStream;
use crate::ui::theme::*;
use crate::ui::thumbnails::ThumbnailCache;
use crate::ui::views::{UiAction, render_seek_bar, render_volume_slider};

/// 最後にマウスを動かしてから、操作を出しておく秒数。
const SHOW_SECS: f64 = 3.0;
/// 下の操作部分の高さ。
const BAR_H: f32 = 64.0;

/// 左上の「一覧に戻る」マークの場所。
fn back_mark_rect(video: Rect) -> Rect {
    Rect::from_min_size(video.min + vec2(8.0, 8.0), vec2(96.0, 28.0))
}

/// 字幕の色（表示名, mpv の色）。
pub const CAPTION_COLORS: [(&str, &str); 4] = [
    ("白", "#FFFFFF"),
    ("黄", "#FFFF00"),
    ("水色", "#00FFFF"),
    ("緑", "#00FF00"),
];

/// 画面に出す設定。
#[derive(Debug, Clone)]
pub struct PlayerPrefs {
    pub autoplay: bool,
    pub creator_overlays: bool,
    pub caption_scale: f32,
    pub caption_color: String,
    pub caption_background: u8,
}

impl PlayerPrefs {
    pub fn from_settings(s: &AppSettings) -> Self {
        Self {
            autoplay: s.autoplay_next,
            creator_overlays: s.show_creator_overlays,
            caption_scale: s.caption_scale,
            caption_color: s.caption_color.clone(),
            caption_background: s.caption_background,
        }
    }
}

/// 映像の中で、実際に絵が出ている部分（上下や左右の黒い帯を除く）。
pub fn content_rect(rect: Rect, aspect: f32) -> Rect {
    let aspect = if aspect.is_finite() && aspect > 0.1 {
        aspect
    } else {
        16.0 / 9.0
    };
    let size = if rect.width() / rect.height() > aspect {
        vec2(rect.height() * aspect, rect.height())
    } else {
        vec2(rect.width(), rect.width() / aspect)
    };
    Rect::from_center_size(rect.center(), size)
}

/// 操作を出すか。映像の上でマウスを動かすか押すと、`SHOW_SECS` 秒のあいだ出す。
/// 一時停止中、メニューを開いている間、マウスが操作の上にある間は出したままにする。
pub fn controls_visible(ui: &Ui, video: Rect, paused: bool, menu_open: bool) -> bool {
    // 画面ごと（本体とミニプレイヤー）に、最後の位置と出し始めた時刻を覚える。
    let id = egui::Id::new(("player_controls", ui.layer_id().id));
    let (last, mut shown_at): (Option<Pos2>, Option<f64>) =
        ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let (pos, down, now) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_down(), i.time));
    let inside = pos.filter(|p| video.contains(*p));
    let bar = Rect::from_min_max(pos2(video.left(), video.bottom() - BAR_H), video.max);
    let on_controls = |p: Pos2| bar.contains(p) || back_mark_rect(video).contains(p);
    if inside.is_some_and(|p| Some(p) != last || down || on_controls(p)) {
        shown_at = Some(now);
    }
    ui.data_mut(|d| d.insert_temp(id, (inside, shown_at)));
    paused || menu_open || shown_at.is_some_and(|t| now - t < SHOW_SECS)
}

/// 操作を出していない間は、映像の上のマウスカーソルも消す。
/// 終了画面などが指の形にした後でも消せるように、重ねる表示の後で呼ぶ。
pub fn hide_idle_cursor(ui: &Ui, video: &egui::Response, controls: bool) {
    if !controls && video.contains_pointer() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::None);
    }
}

fn open_target(ui: &Ui, target: &Target, actions: &mut Vec<UiAction>) {
    actions.push(match target {
        Target::Video(id) => UiAction::PlayVideoFromContext(
            VideoSummary {
                video_id: id.clone(),
                ..Default::default()
            },
            false,
        ),
        Target::Playlist(id) => UiAction::NavigateCurrent(NavTarget::Playlist {
            playlist_id: id.clone(),
            title: String::new(),
        }),
        Target::Channel(id) => UiAction::NavigateCurrent(NavTarget::Channel {
            channel_id: id.clone(),
            title: String::new(),
        }),
        Target::Url(url) => {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            return;
        }
    });
}

fn paint_image(ui: &Ui, thumbs: &mut ThumbnailCache, url: &str, rect: Rect, round: bool) {
    let painter = ui.painter();
    let radius = if round {
        CornerRadius::same((rect.width() / 2.0).min(255.0) as u8)
    } else {
        CornerRadius::same(4)
    };
    match thumbs.get_or_request_visible(url, true) {
        Some(tex) => {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.add(
                egui::epaint::RectShape::filled(rect, radius, Color32::WHITE)
                    .with_texture(tex.id(), uv),
            );
        }
        None => {
            painter.rect_filled(rect, radius, Color32::from_black_alpha(160));
        }
    }
}

/// 終了画面・カード・透かし。
#[allow(clippy::too_many_arguments)]
pub fn draw_creator_overlays(
    ui: &mut Ui,
    video: Rect,
    overlays: &Overlays,
    status: &PlayerStatus,
    subscribed: bool,
    controls: bool,
    thumbs: &mut ThumbnailCache,
    actions: &mut Vec<UiAction>,
) {
    let content = content_rect(video, status.aspect as f32);
    let now = (status.position_secs.max(0.0) * 1000.0) as u64;

    for (i, e) in overlays.end_screen.iter().enumerate() {
        if now < e.start_ms || now > e.end_ms {
            continue;
        }
        let w = e.width * content.width();
        let rect = Rect::from_min_size(
            content.min + vec2(e.left * content.width(), e.top * content.height()),
            vec2(w, w / e.aspect),
        );
        let resp = ui.interact(rect, ui.id().with(("end_screen", i)), Sense::click());
        paint_image(ui, thumbs, &e.image, rect, e.round);
        let edge = if resp.hovered() {
            Color32::WHITE
        } else {
            Color32::from_white_alpha(120)
        };
        if e.round {
            ui.painter()
                .circle_stroke(rect.center(), w / 2.0, Stroke::new(2.0, edge));
        } else {
            ui.painter()
                .rect_stroke(rect, 4.0, Stroke::new(2.0, edge), StrokeKind::Inside);
            let strip = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 20.0), rect.max);
            ui.painter()
                .rect_filled(strip, 0.0, Color32::from_black_alpha(190));
            ui.painter_at(strip).text(
                strip.left_center() + vec2(4.0, 0.0),
                Align2::LEFT_CENTER,
                &e.title,
                FontId::proportional(12.0),
                Color32::WHITE,
            );
        }
        if let Some(target) = &e.target {
            let hint = match target {
                Target::Url(url) => format!("{}\n{url}", e.title),
                _ => e.title.clone(),
            };
            if resp
                .on_hover_text(hint)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                open_target(ui, target, actions);
            }
        }
    }

    // カード: 予告は始まってから数秒。「i」は操作を出している間も。
    let started: Vec<_> = overlays
        .cards
        .iter()
        .filter(|c| now >= c.start_ms)
        .collect();
    let teaser = started
        .iter()
        .rev()
        .find(|c| now < c.start_ms + TEASER_MS && !c.teaser.is_empty());
    let menu_open = egui::Popup::is_any_open(ui.ctx());
    if !started.is_empty() && (controls || teaser.is_some() || menu_open) {
        let area = Rect::from_min_max(
            pos2(video.left() + 8.0, video.top() + 8.0),
            pos2(video.right() - 8.0, video.top() + 40.0),
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(area)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                ui.menu_button(RichText::new(" i ").strong().size(15.0), |ui| {
                    for card in &overlays.cards {
                        let label = if card.title.is_empty() {
                            &card.teaser
                        } else {
                            &card.title
                        };
                        match &card.target {
                            Some(target) => {
                                if ui.button(label).clicked() {
                                    open_target(ui, target, actions);
                                    ui.close();
                                }
                            }
                            None => {
                                ui.label(label);
                            }
                        }
                    }
                });
                if let Some(card) = teaser {
                    ui.label(
                        RichText::new(&card.teaser)
                            .color(Color32::WHITE)
                            .background_color(Color32::from_black_alpha(190)),
                    );
                }
            },
        );
    }

    if let Some(mark) = &overlays.watermark
        && now >= mark.start_ms
        && (mark.end_ms == 0 || now <= mark.end_ms)
        && !mark.channel_id.is_empty()
    {
        let bottom = video.bottom() - if controls { BAR_H + 8.0 } else { 12.0 };
        let rect =
            Rect::from_min_size(pos2(video.right() - 52.0, bottom - 40.0), Vec2::splat(40.0));
        let resp = ui.interact(rect, ui.id().with("watermark"), Sense::click());
        paint_image(ui, thumbs, &mark.image, rect, false);
        if !subscribed {
            let area = Rect::from_min_max(
                pos2(rect.left() - 130.0, rect.top()),
                pos2(rect.left() - 6.0, rect.bottom()),
            );
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(area)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    if ui.button("チャンネル登録").clicked() {
                        actions.push(UiAction::ToggleSubscribe {
                            channel_id: mark.channel_id.clone(),
                            subscribe: true,
                            params: None,
                        });
                    }
                },
            );
        }
        if resp
            .on_hover_text(&mark.name)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            open_target(ui, &Target::Channel(mark.channel_id.clone()), actions);
        }
    }
}

/// 映像の左上に重ねる、一つ前の一覧へ戻るマーク。
pub fn draw_back_mark(ui: &mut Ui, video: Rect, actions: &mut Vec<UiAction>) {
    let rect = back_mark_rect(video);
    let resp = ui
        .interact(rect, ui.id().with("back_to_list"), Sense::click())
        .on_hover_text("一覧に戻る")
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let alpha = if resp.hovered() { 230 } else { 160 };
    ui.painter()
        .rect_filled(rect, 6.0, Color32::from_black_alpha(alpha));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "▶ YouTube",
        FontId::proportional(15.0),
        YT_RED,
    );
    if resp.clicked() {
        actions.push(UiAction::BackToList);
    }
}

/// 映像の下端に重ねる操作。
#[allow(clippy::too_many_arguments)]
pub fn draw_controls(
    ui: &mut Ui,
    video: Rect,
    status: &PlayerStatus,
    stream: Option<&ResolvedStream>,
    current_quality: u32,
    subtitles_on: bool,
    theater_mode: bool,
    fullscreen_mode: bool,
    prefs: &PlayerPrefs,
    actions: &mut Vec<UiAction>,
) {
    let bar = Rect::from_min_max(pos2(video.left(), video.bottom() - BAR_H), video.max);
    // ボタンの間を押しても、一時停止にならないようにする。
    ui.interact(bar, ui.id().with("control_bar"), Sense::click());
    ui.painter()
        .rect_filled(bar, 0.0, Color32::from_black_alpha(170));
    ui.scope_builder(UiBuilder::new().max_rect(bar), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let dur = status.duration_secs.max(1.0);
        let mut pos = status.position_secs.clamp(0.0, dur);
        if render_seek_bar(ui, bar.width(), &mut pos, status.cached_secs, dur) {
            actions.push(UiAction::PlayerSeekAbs(pos));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.add_space(8.0);
            if ui
                .button(if status.paused { "▶" } else { "⏸" })
                .on_hover_text("再生 / 一時停止")
                .clicked()
            {
                actions.push(UiAction::PlayerTogglePause);
            }
            if ui.button("⏭").on_hover_text("次の動画").clicked() {
                actions.push(UiAction::PlayerNextInQueue);
            }
            if ui
                .button(if status.muted { "🔇" } else { "🔊" })
                .on_hover_text("ミュート (M)")
                .clicked()
            {
                actions.push(UiAction::PlayerToggleMute);
            }
            let mut vol = status.volume;
            let wide = video.width() >= 480.0;
            if wide && render_volume_slider(ui, 80.0, &mut vol, status.muted) {
                actions.push(UiAction::PlayerSetVolume(vol));
            }
            // 狭い画面（ミニプレイヤー）では、右の操作と重ならないように省く。
            if wide {
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        format_duration(status.position_secs.max(0.0) as u64),
                        format_duration(status.duration_secs.max(0.0) as u64)
                    ))
                    .monospace()
                    .size(12.0)
                    .color(Color32::WHITE),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                if ui
                    .button(if fullscreen_mode {
                        "縮小"
                    } else {
                        "全画面"
                    })
                    .on_hover_text("F")
                    .clicked()
                {
                    actions.push(UiAction::PlayerToggleFullscreen);
                }
                if wide
                    && ui
                        .button(if theater_mode { "標準" } else { "横長" })
                        .on_hover_text("シアター (T)")
                        .clicked()
                {
                    actions.push(UiAction::PlayerToggleTheater);
                }
                if wide && ui.button("ミニ").on_hover_text("I").clicked() {
                    actions.push(UiAction::PlayerToggleMiniMode);
                }
                ui.menu_button("⚙", |ui| {
                    settings_menu(
                        ui,
                        status,
                        stream,
                        current_quality,
                        subtitles_on,
                        prefs,
                        actions,
                    )
                })
                .response
                .on_hover_text("画質・速度・字幕");
                if stream.is_some_and(|s| !s.subtitles.is_empty()) {
                    let cc = RichText::new("字幕").color(if subtitles_on {
                        YT_RED
                    } else {
                        TEXT_PRIMARY
                    });
                    if ui.button(cc).on_hover_text("字幕の表示 (C)").clicked() {
                        actions.push(UiAction::PlayerToggleSubtitles);
                    }
                }
            });
        });
    });
}

fn settings_menu(
    ui: &mut Ui,
    status: &PlayerStatus,
    stream: Option<&ResolvedStream>,
    current_quality: u32,
    subtitles_on: bool,
    prefs: &PlayerPrefs,
    actions: &mut Vec<UiAction>,
) {
    if let Some(stream) = stream {
        ui.menu_button("画質", |ui| {
            for q in &stream.qualities {
                if ui
                    .selectable_label(q.height == current_quality, &q.label)
                    .clicked()
                {
                    actions.push(UiAction::PlayerSelectQuality(q.height));
                    ui.close();
                }
            }
        });
    }
    ui.menu_button(
        format!("再生速度 {:.2}x", status.speed.max(0.25)),
        |ui| {
            for sp in [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0] {
                if ui
                    .selectable_label((status.speed - sp).abs() < 0.05, format!("{sp}x"))
                    .clicked()
                {
                    actions.push(UiAction::PlayerSetSpeed(sp));
                    ui.close();
                }
            }
        },
    );
    if let Some(stream) = stream.filter(|s| !s.subtitles.is_empty()) {
        ui.menu_button("字幕の言語", |ui| {
            if ui.selectable_label(!subtitles_on, "なし").clicked() {
                actions.push(UiAction::PlayerSelectSubtitle(None));
                ui.close();
            }
            for sub in &stream.subtitles {
                if ui.button(format!("{} ({})", sub.label, sub.lang)).clicked() {
                    actions.push(UiAction::PlayerSelectSubtitle(Some(sub.url.clone())));
                    ui.close();
                }
            }
        });
    }
    ui.menu_button("字幕の見た目", |ui| {
        let caption = |scale: f32, color: &str, background: u8| UiAction::PlayerSetCaption {
            scale,
            color: color.to_string(),
            background,
        };
        ui.label("大きさ");
        ui.horizontal(|ui| {
            for scale in [0.5_f32, 0.75, 1.0, 1.5, 2.0] {
                let on = (prefs.caption_scale - scale).abs() < 0.01;
                if ui
                    .selectable_label(on, format!("{:.0}%", scale * 100.0))
                    .clicked()
                {
                    actions.push(caption(
                        scale,
                        &prefs.caption_color,
                        prefs.caption_background,
                    ));
                }
            }
        });
        ui.label("文字の色");
        ui.horizontal(|ui| {
            for (name, code) in CAPTION_COLORS {
                if ui
                    .selectable_label(prefs.caption_color == code, name)
                    .clicked()
                {
                    actions.push(caption(prefs.caption_scale, code, prefs.caption_background));
                }
            }
        });
        ui.label("背景の濃さ");
        ui.horizontal(|ui| {
            for background in [0_u8, 25, 50, 75, 100] {
                let on = prefs.caption_background == background;
                if ui.selectable_label(on, format!("{background}%")).clicked() {
                    actions.push(caption(
                        prefs.caption_scale,
                        &prefs.caption_color,
                        background,
                    ));
                }
            }
        });
    });
    ui.separator();
    let mut autoplay = prefs.autoplay;
    if ui.checkbox(&mut autoplay, "次の動画を自動再生").changed() {
        actions.push(UiAction::ToggleAutoplay);
    }
    let mut creator = prefs.creator_overlays;
    if ui
        .checkbox(&mut creator, "終了画面・カードを表示")
        .changed()
    {
        actions.push(UiAction::ToggleCreatorOverlays);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_keeps_the_video_shape_inside_the_box() {
        let wide = content_rect(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(2000.0, 900.0)),
            16.0 / 9.0,
        );
        assert_eq!((wide.left().round(), wide.width().round()), (200.0, 1600.0));
        let tall = content_rect(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 1000.0)),
            0.0,
        );
        assert_eq!((tall.top().round(), tall.height().round()), (50.0, 900.0));
    }

    /// 1コマ描いて、操作が出るかを返す。
    fn frame(ctx: &egui::Context, time: f64, pointer: Option<Pos2>, paused: bool) -> bool {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
            time: Some(time),
            ..Default::default()
        };
        input.events.extend(pointer.map(egui::Event::PointerMoved));
        let video = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let mut shown = false;
        let mut out = ctx.run_ui(input, |ui| shown = controls_visible(ui, video, paused, false));
        out.textures_delta.clear();
        shown
    }

    /// マークを描いた画面で、左上を押して離し、出た操作を返す。
    fn click_at(at: Pos2) -> Vec<UiAction> {
        let ctx = egui::Context::default();
        let video = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let mut actions = Vec::new();
        for events in [vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ui.interact(video, ui.id().with("video"), Sense::click());
                draw_back_mark(ui, video, &mut actions);
            });
            out.textures_delta.clear();
        }
        actions
    }

    #[test]
    fn mark_at_the_top_left_goes_back_to_the_list() {
        assert!(matches!(click_at(pos2(30.0, 20.0))[..], [UiAction::BackToList]));
        assert!(click_at(pos2(300.0, 200.0)).is_empty());
    }

    #[test]
    fn cursor_disappears_together_with_the_controls() {
        let ctx = egui::Context::default();
        let video = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let cursor = |time: f64, pointer: Option<Pos2>| {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
                time: Some(time),
                ..Default::default()
            };
            input.events.extend(pointer.map(egui::Event::PointerMoved));
            let mut out = ctx.run_ui(input, |ui| {
                let resp = ui.interact(video, ui.id().with("video"), Sense::click());
                let controls = controls_visible(ui, video, false, false);
                hide_idle_cursor(ui, &resp, controls);
            });
            out.textures_delta.clear();
            out.platform_output.cursor_icon
        };
        cursor(0.0, None);
        assert_ne!(cursor(1.0, Some(pos2(100.0, 100.0))), egui::CursorIcon::None);
        assert_eq!(cursor(5.0, None), egui::CursorIcon::None);
        assert_ne!(cursor(6.0, Some(pos2(101.0, 100.0))), egui::CursorIcon::None);
        // 映像の外では消さない。
        assert_ne!(cursor(20.0, Some(pos2(700.0, 500.0))), egui::CursorIcon::None);
    }

    #[test]
    fn controls_come_back_every_time_the_pointer_moves_over_the_video() {
        let ctx = egui::Context::default();
        assert!(!frame(&ctx, 0.0, None, false));
        assert!(frame(&ctx, 1.0, Some(pos2(100.0, 100.0)), false));
        assert!(frame(&ctx, 3.9, None, false));
        assert!(!frame(&ctx, 5.0, None, false));
        assert!(frame(&ctx, 6.0, Some(pos2(101.0, 100.0)), false));
        assert!(!frame(&ctx, 20.0, None, false));
        assert!(frame(&ctx, 21.0, None, true));
        // 映像の外で動かしても出ない。
        assert!(!frame(&ctx, 40.0, Some(pos2(700.0, 500.0)), false));
        // 操作の上に置いたままなら消えない。
        assert!(frame(&ctx, 41.0, Some(pos2(100.0, 340.0)), false));
        assert!(frame(&ctx, 60.0, None, false));
        // 左上のマークの上に置いたままでも消えない。
        assert!(frame(&ctx, 80.0, Some(pos2(30.0, 20.0)), false));
        assert!(frame(&ctx, 90.0, None, false));
    }
}
