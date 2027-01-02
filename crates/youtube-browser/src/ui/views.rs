use egui::{Align, Color32, CornerRadius, Layout, RichText, Sense, Stroke, Ui, Vec2};

use crate::model::{
    ChannelSummary, CommentItem, HistoryEntry, LikeStatus, NavTarget, PlaylistSummary,
    VideoNote, VideoSummary, WatchDetails, format_duration,
};
use crate::mpv::{MpvPlayer, PlayerStatus};
use crate::stream::ResolvedStream;
use crate::ui::player_overlay::{
    PlayerPrefs, controls_visible, draw_back_mark, draw_controls, draw_creator_overlays,
    hide_idle_cursor,
};
use crate::ui::theme::{ACCENT_BLUE, BG_CARD, BG_HOVER, BG_SURFACE, BORDER_SUBTLE, TEXT_PRIMARY, TEXT_SECONDARY, YT_RED};
use crate::ui::thumbnails::ThumbnailCache;

#[derive(Debug, Clone)]
pub enum UiAction {
    NavigateCurrent(NavTarget),
    OpenInNewTab(NavTarget, bool),
    GoBack,
    GoForward,
    Reload,
    SubmitOmnibox(String),
    SelectCategoryChip(String, String),
    LoadMore,
    PlayVideoFromContext(VideoSummary, bool),
    ToggleWatchLater(VideoSummary),
    AddToTemp(VideoSummary),
    /// 再生リストの全動画を、マイリストへコピーする画面を開く（playlist_id, title）。
    CopyPlaylistToMyLists(String, String),
    LaunchMediaPlayer,
    SetLike(String, LikeStatus),
    /// 確認のあとの登録解除。
    ConfirmUnsubscribe {
        channel_id: String,
        params: Option<String>,
    },
    ToggleSubscribe {
        channel_id: String,
        subscribe: bool,
        params: Option<String>,
    },
    PostComment {
        video_id: String,
        create_params: String,
        text: String,
    },
    LoadMoreComments {
        video_id: String,
        continuation: String,
    },
    LoadMoreRelated {
        video_id: String,
        continuation: String,
    },
    AddVideoNote {
        video_id: String,
        timestamp_secs: u64,
        note: String,
    },
    DeleteVideoNote {
        video_id: String,
        note_id: i64,
    },
    DeleteHistoryItem(String),
    ClearHistory,
    ToggleChannelPin(String),
    SwitchChannelTab(crate::model::ChannelTab),
    PlayerTogglePause,
    PlayerSeekAbs(f64),
    PlayerSeekRel(f64),
    PlayerSetVolume(f64),
    PlayerToggleMute,
    PlayerSetSpeed(f64),
    PlayerSelectQuality(u32),
    PlayerToggleSubtitles,
    PlayerSetCaption {
        scale: f32,
        color: String,
        background: u8,
    },
    ToggleAutoplay,
    ToggleCreatorOverlays,
    PlayerSelectSubtitle(Option<String>),
    PlayerNextInQueue,
    PlayerToggleTheater,
    PlayerToggleFullscreen,
    PlayerToggleMiniMode,
    PlayerStop,
    BackToList,
    /// よく見るカテゴリを左の並びに追加、または外す。
    ToggleNavCategory(String),
    /// 再生中の動画のサムネイルを拡大して出す。
    ShowThumbnail(String),
    FocusWatchTab,
    OpenUrlExternal(String),
    StartGoogleLogin,
    LogoutGoogle,
    RefreshAccountData,
    ToggleSettingsModal,
    TestAi,
    ReloadAiProviders,
    LoadAiModels,
    CheckStaleChannels,
    SaveSettings,
    SelectMediaPlayerPlaylist(String),
    StartAiCategorize {
        only_uncategorized: bool,
    },
    ToggleBookmark(VideoSummary),
    SetPlaylistSaved {
        playlist: PlaylistSummary,
        save: bool,
    },
    EditChannelCategory {
        channel_id: String,
    },
    SetChannelCategory {
        channel_id: String,
        category: String,
    },
    ClearChannelCategories,
    HoverVideo(String),
}

pub fn render_video_card(
    ui: &mut Ui,
    video: &VideoSummary,
    thumbs: &mut ThumbnailCache,
    in_watch_later: bool,
    width: f32,
    subscription: Option<Option<&str>>,
    avatar_url: &str,
    actions: &mut Vec<UiAction>,
) {
    let inner_w = (width - 16.0).max(220.0);
    let thumb_w = inner_w;
    let thumb_h = (thumb_w * 9.0 / 16.0).round();
    let card_frame = egui::Frame::new()
        .fill(BG_CARD)
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .inner_margin(8.0);

    card_frame.show(ui, |ui| {
        ui.set_width(inner_w);
        ui.set_min_height(thumb_h + 108.0);

        ui.vertical(|ui| {
            ui.set_width(inner_w);

            // サムネイル領域（上部いっぱいに大きく表示）
            let (thumb_rect, thumb_resp) =
                ui.allocate_exact_size(Vec2::new(thumb_w, thumb_h), Sense::click());
            let thumb_resp = thumb_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            if thumb_resp.hovered() && !video.video_id.is_empty() {
                actions.push(UiAction::HoverVideo(video.video_id.clone()));
            }

            let visible = ui.is_rect_visible(thumb_rect);
            if let Some(tex) = thumbs.get_or_request_visible(&video.thumbnail_url, visible) {
                ui.painter().image(
                    tex.id(),
                    thumb_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                ui.painter()
                    .rect_filled(thumb_rect, CornerRadius::same(6), Color32::from_rgb(20, 20, 20));
            }

            // 再生時間バッジ / LIVEバッジ
            if video.is_live {
                let badge_rect = egui::Rect::from_min_size(
                    egui::pos2(thumb_rect.right() - 48.0, thumb_rect.bottom() - 22.0),
                    Vec2::new(42.0, 18.0),
                );
                ui.painter()
                    .rect_filled(badge_rect, CornerRadius::same(3), YT_RED);
                ui.painter().text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "LIVE",
                    egui::FontId::proportional(11.0),
                    Color32::WHITE,
                );
            } else if !video.duration.is_empty() {
                let bw = (video.duration.len() as f32 * 7.2 + 10.0).max(36.0);
                let badge_rect = egui::Rect::from_min_size(
                    egui::pos2(thumb_rect.right() - bw - 6.0, thumb_rect.bottom() - 22.0),
                    Vec2::new(bw, 18.0),
                );
                ui.painter().rect_filled(
                    badge_rect,
                    CornerRadius::same(3),
                    Color32::from_rgba_unmultiplied(0, 0, 0, 210),
                );
                ui.painter().text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    &video.duration,
                    egui::FontId::proportional(11.0),
                    Color32::WHITE,
                );
            }

            // 視聴済みプログレスバー
            if video.progress_ratio > 0.01 {
                let bar_bg = egui::Rect::from_min_max(
                    egui::pos2(thumb_rect.left(), thumb_rect.bottom() - 3.0),
                    thumb_rect.right_bottom(),
                );
                ui.painter()
                    .rect_filled(bar_bg, 0.0, Color32::from_rgba_unmultiplied(255, 255, 255, 70));
                let bar_fg = egui::Rect::from_min_max(
                    bar_bg.min,
                    egui::pos2(
                        thumb_rect.left()
                            + thumb_rect.width() * video.progress_ratio.clamp(0.0, 1.0),
                        thumb_rect.bottom(),
                    ),
                );
                ui.painter().rect_filled(bar_fg, 0.0, YT_RED);
            }

            handle_video_click(&thumb_resp, video, actions);
            video_context_menu(&thumb_resp, video, in_watch_later, actions);

            ui.add_space(8.0);

            // サムネイル下の情報領域（タイトル・チャンネル名・メタ・操作）
            let title_resp = ui
                .add(
                    egui::Label::new(
                        RichText::new(&video.title)
                            .size(14.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    )
                    .wrap()
                    .sense(Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            handle_video_click(&title_resp, video, actions);
            video_context_menu(&title_resp, video, in_watch_later, actions);

            ui.add_space(3.0);

            // チャンネル名
            if !video.channel.is_empty() {
                let ch_resp = channel_line(ui, thumbs, avatar_url, &video.channel, 12.2);
                if !video.channel_id.is_empty() {
                    let ch_resp = ch_resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("チャンネルページを開く");
                    if ch_resp.middle_clicked()
                        || (ch_resp.clicked() && ui.input(|i| i.modifiers.ctrl))
                    {
                        actions.push(UiAction::OpenInNewTab(
                            NavTarget::Channel {
                                channel_id: video.channel_id.clone(),
                                title: video.channel.clone(),
                            },
                            false,
                        ));
                    } else if ch_resp.clicked() {
                        actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                            channel_id: video.channel_id.clone(),
                            title: video.channel.clone(),
                        }));
                    }
                }
            }

            // 再生回数・日時
            let meta = match (
                video.view_count_text.is_empty(),
                video.published_text.is_empty(),
            ) {
                (false, false) => format!("{} • {}", video.view_count_text, video.published_text),
                (false, true) => video.view_count_text.clone(),
                (true, false) => video.published_text.clone(),
                (true, true) => String::new(),
            };
            if !meta.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(meta).size(11.5).color(TEXT_SECONDARY))
                        .truncate(),
                );
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                // 投稿者の登録状態。未登録なら登録ボタン、登録済みなら保存先の区分。
                if let Some(state) = subscription {
                    ui.spacing_mut().button_padding.y = 0.0;
                    match state {
                        Some(category) => {
                            category_button(ui, &video.channel_id, category, None, actions);
                        }
                        None => {
                            if ui.small_button("チャンネル登録").clicked() {
                                actions.push(UiAction::ToggleSubscribe {
                                    channel_id: video.channel_id.clone(),
                                    subscribe: true,
                                    params: None,
                                });
                            }
                        }
                    }
                }
                let wl_label = if in_watch_later { "✓ 後で見る" } else { "+ 後で見る" };
                if ui
                    .small_button(wl_label)
                    .on_hover_text("後で見るリストへ追加/削除")
                    .clicked()
                {
                    actions.push(UiAction::ToggleWatchLater(video.clone()));
                }
                bookmark_button(ui, video, true, actions);
                if ui
                    .small_button("一時保存")
                    .on_hover_text("左ペインの一時保存へ追加")
                    .clicked()
                {
                    actions.push(UiAction::AddToTemp(video.clone()));
                }
                if ui
                    .small_button("新タブ")
                    .on_hover_text("新しいタブで開く (中クリックでも可)")
                    .clicked()
                {
                    actions.push(UiAction::OpenInNewTab(
                        NavTarget::Watch {
                            video_id: video.video_id.clone(),
                            start_secs: None,
                        },
                        false,
                    ));
                }
            });
        });
    });
}

/// タイルに出す登録状態。投稿者が分からない動画には何も出さない。
pub fn tile_subscription<'a>(
    channels: &'a [ChannelSummary],
    channel_id: &str,
) -> Option<Option<&'a str>> {
    if channel_id.is_empty() {
        return None;
    }
    Some(
        channels
            .iter()
            .find(|c| c.channel_id == channel_id)
            .map(|c| c.category.as_str()),
    )
}

/// ブックマーク済みの動画 ID。画面ごとに引数で回さず、egui の一時領域に置く。
pub fn bookmarked_ids_key() -> egui::Id {
    egui::Id::new("bookmarked_ids")
}

fn is_bookmarked(ui: &Ui, video_id: &str) -> bool {
    ui.data(|d| d.get_temp::<std::sync::Arc<std::collections::HashSet<String>>>(bookmarked_ids_key()))
        .is_some_and(|ids| ids.contains(video_id))
}

fn bookmark_button(ui: &mut Ui, video: &VideoSummary, small: bool, actions: &mut Vec<UiAction>) {
    let marked = is_bookmarked(ui, &video.video_id);
    let button = egui::Button::new(if marked { "★" } else { "☆" });
    let button = if small { button.small() } else { button };
    let hover = if marked { "ブックマークから外す" } else { "ブックマークに追加" };
    if ui.add(button).on_hover_text(hover).clicked() {
        actions.push(UiAction::ToggleBookmark(video.clone()));
    }
}

fn handle_video_click(resp: &egui::Response, video: &VideoSummary, actions: &mut Vec<UiAction>) {
    if resp.middle_clicked() || (resp.clicked() && resp.ctx.input(|i| i.modifiers.ctrl)) {
        actions.push(UiAction::PlayVideoFromContext(video.clone(), true));
    } else if resp.clicked() {
        actions.push(UiAction::PlayVideoFromContext(video.clone(), false));
    }
}

fn video_context_menu(
    resp: &egui::Response,
    video: &VideoSummary,
    in_watch_later: bool,
    actions: &mut Vec<UiAction>,
) {
    resp.context_menu(|ui| {
        if ui.button("このタブで再生").clicked() {
            actions.push(UiAction::PlayVideoFromContext(video.clone(), false));
            ui.close();
        }
        if ui.button("新しいタブで開く").clicked() {
            actions.push(UiAction::PlayVideoFromContext(video.clone(), true));
            ui.close();
        }
        let wl_text = if in_watch_later {
            "「後で見る」から削除"
        } else {
            "「後で見る」に追加"
        };
        if ui.button(wl_text).clicked() {
            actions.push(UiAction::ToggleWatchLater(video.clone()));
            ui.close();
        }
        let marked = is_bookmarked(ui, &video.video_id);
        let mark_text = if marked { "ブックマークから外す" } else { "ブックマークに追加" };
        if ui.button(mark_text).clicked() {
            actions.push(UiAction::ToggleBookmark(video.clone()));
            ui.close();
        }
        if !video.channel_id.is_empty() && ui.button("チャンネルを開く").clicked() {
            actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                channel_id: video.channel_id.clone(),
                title: video.channel.clone(),
            }));
            ui.close();
        }
        if ui.button("一時保存に追加").clicked() {
            actions.push(UiAction::AddToTemp(video.clone()));
            ui.close();
        }
        if ui.button("URLをコピー").clicked() {
            ui.ctx()
                .copy_text(format!("https://www.youtube.com/watch?v={}", video.video_id));
            ui.close();
        }
        if ui.button("既定のブラウザで開く").clicked() {
            actions.push(UiAction::OpenUrlExternal(format!(
                "https://www.youtube.com/watch?v={}",
                video.video_id
            )));
            ui.close();
        }
    });
}

/// タイルに出すアイコン。一覧の情報に無ければ、登録チャンネルのものを使う。
fn tile_avatar_url<'a>(video: &'a VideoSummary, subscriptions: Option<&'a [ChannelSummary]>) -> &'a str {
    if !video.channel_avatar_url.is_empty() || video.channel_id.is_empty() {
        return &video.channel_avatar_url;
    }
    subscriptions
        .and_then(|list| list.iter().find(|c| c.channel_id == video.channel_id))
        .map_or("", |c| c.avatar_url.as_str())
}

/// 丸いアイコンとチャンネル名の1行。どちらを押してもよい。
fn channel_line(ui: &mut Ui, thumbs: &mut ThumbnailCache, avatar_url: &str, name: &str, size: f32) -> egui::Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let icon = (!avatar_url.is_empty()).then(|| thumbs.avatar(ui, avatar_url, size + 6.0));
        let text = if icon.is_some() { name.to_string() } else { format!("📺 {name}") };
        let label = ui.add(
            egui::Label::new(RichText::new(text).size(size).color(Color32::from_rgb(200, 210, 225)))
                .truncate()
                .sense(Sense::click()),
        );
        match icon {
            Some(icon) => icon | label,
            None => label,
        }
    })
    .inner
}

pub fn render_video_grid(
    ui: &mut Ui,
    videos: &[VideoSummary],
    thumbs: &mut ThumbnailCache,
    watch_later_ids: &std::collections::HashSet<String>,
    hide_shorts: bool,
    // 登録状態をタイルに出すときは、登録一覧を渡す。
    subscriptions: Option<&[ChannelSummary]>,
    actions: &mut Vec<UiAction>,
) {
    let filtered: Vec<&VideoSummary> = videos
        .iter()
        .filter(|v| !hide_shorts || !v.is_short)
        .collect();

    if filtered.is_empty() {
        ui.label(RichText::new("表示できる動画がありません。").color(TEXT_SECONDARY));
        return;
    }

    let avail_w = ui.available_width().max(260.0);
    let cols = ((avail_w / 340.0).floor() as usize).clamp(1, 4);
    let spacing = 12.0;
    let card_w = ((avail_w - spacing * (cols as f32 - 1.0)) / cols as f32).max(240.0);

    for chunk in filtered.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = spacing;
            for v in chunk {
                let in_wl = watch_later_ids.contains(&v.video_id);
                let subscription = subscriptions.and_then(|list| tile_subscription(list, &v.channel_id));
                let avatar = tile_avatar_url(v, subscriptions);
                render_video_card(ui, v, thumbs, in_wl, card_w, subscription, avatar, actions);
            }
        });
        ui.add_space(10.0);
    }
}

pub fn render_history_list(
    ui: &mut Ui,
    items: &[HistoryEntry],
    thumbs: &mut ThumbnailCache,
    watch_later_ids: &std::collections::HashSet<String>,
    actions: &mut Vec<UiAction>,
) {
    if items.is_empty() {
        ui.label(RichText::new("視聴履歴はまだありません。").color(TEXT_SECONDARY));
        return;
    }

    for entry in items {
        let summary = VideoSummary::from(entry);
        let in_wl = watch_later_ids.contains(&entry.video_id);
        egui::Frame::new()
            .fill(BG_CARD)
            .corner_radius(CornerRadius::same(8))
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (t_rect, t_resp) =
                        ui.allocate_exact_size(Vec2::new(176.0, 99.0), Sense::click());
                    let t_visible = ui.is_rect_visible(t_rect);
                    if let Some(tex) = thumbs.get_or_request_visible(&entry.thumbnail_url, t_visible) {
                        ui.painter().image(
                            tex.id(),
                            t_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        ui.painter().rect_filled(
                            t_rect,
                            CornerRadius::same(4),
                            Color32::from_rgb(20, 20, 20),
                        );
                    }
                    if summary.progress_ratio > 0.01 {
                        let bar_bg = egui::Rect::from_min_max(
                            egui::pos2(t_rect.left(), t_rect.bottom() - 3.0),
                            t_rect.right_bottom(),
                        );
                        let bar_fg = egui::Rect::from_min_max(
                            bar_bg.min,
                            egui::pos2(
                                t_rect.left() + t_rect.width() * summary.progress_ratio,
                                t_rect.bottom(),
                            ),
                        );
                        ui.painter().rect_filled(bar_fg, 0.0, YT_RED);
                    }
                    handle_video_click(&t_resp, &summary, actions);

                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width().max(120.0));
                        let title_r = ui.add(
                            egui::Label::new(
                                RichText::new(&entry.title)
                                    .size(14.5)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            )
                            .wrap()
                            .sense(Sense::click()),
                        );
                        handle_video_click(&title_r, &summary, actions);

                        ui.horizontal_wrapped(|ui| {
                            if !entry.channel.is_empty() {
                                let ch_r = ui.add(
                                    egui::Label::new(
                                        RichText::new(&entry.channel).color(TEXT_SECONDARY),
                                    )
                                    .sense(Sense::click()),
                                );
                                if ch_r.clicked() && !entry.channel_id.is_empty() {
                                    actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                                        channel_id: entry.channel_id.clone(),
                                        title: entry.channel.clone(),
                                    }));
                                }
                            }
                            ui.label(
                                RichText::new(format!(
                                    "• 視聴 {}回 • {}",
                                    entry.watch_count.max(1),
                                    entry.watched_at.get(..16).unwrap_or(&entry.watched_at)
                                ))
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                            );
                        });

                        let resume_txt = if entry.completed {
                            "視聴完了".to_string()
                        } else if entry.last_position_secs > 3 {
                            format!(
                                "続きから再生可能 ({} / {})",
                                format_duration(entry.last_position_secs),
                                if entry.duration.is_empty() {
                                    format_duration(entry.duration_secs)
                                } else {
                                    entry.duration.clone()
                                }
                            )
                        } else {
                            entry.duration.clone()
                        };
                        if !resume_txt.is_empty() {
                            ui.label(RichText::new(resume_txt).size(12.0).color(ACCENT_BLUE));
                        }

                        ui.horizontal_wrapped(|ui| {
                            if ui.small_button("再生").clicked() {
                                actions.push(UiAction::PlayVideoFromContext(summary.clone(), false));
                            }
                            let wl_lbl = if in_wl { "✓ 後で見る" } else { "+ 後で見る" };
                            if ui.small_button(wl_lbl).clicked() {
                                actions.push(UiAction::ToggleWatchLater(summary.clone()));
                            }
                            bookmark_button(ui, &summary, true, actions);
                            if ui.small_button("一時保存").clicked() {
                                actions.push(UiAction::AddToTemp(summary.clone()));
                            }
                            if ui.small_button("履歴から削除").clicked() {
                                actions.push(UiAction::DeleteHistoryItem(entry.video_id.clone()));
                            }
                        });
                    });
                });
            });
        ui.add_space(6.0);
    }
}

pub fn render_playlist_grid(
    ui: &mut Ui,
    lists: &[PlaylistSummary],
    thumbs: &mut ThumbnailCache,
    actions: &mut Vec<UiAction>,
) {
    if lists.is_empty() {
        ui.label(RichText::new("再生リストが見つかりませんでした。").color(TEXT_SECONDARY));
        return;
    }
    let avail_w = ui.available_width().max(260.0);
    let cols = ((avail_w / 340.0).floor() as usize).clamp(1, 4);
    let spacing = 12.0;
    let card_w = ((avail_w - spacing * (cols as f32 - 1.0)) / cols as f32).max(240.0);

    for chunk in lists.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = spacing;
            for pl in chunk {
                let inner_w = (card_w - 16.0).max(220.0);
                let thumb_w = inner_w;
                let thumb_h = (thumb_w * 9.0 / 16.0).round();
                egui::Frame::new()
                    .fill(BG_CARD)
                    .corner_radius(CornerRadius::same(8))
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.set_width(inner_w);
                        ui.set_min_height(thumb_h + 74.0);
                        ui.vertical(|ui| {
                            ui.set_width(inner_w);
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(thumb_w, thumb_h), Sense::click());
                            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                            let p_visible = ui.is_rect_visible(rect);
                            if let Some(tex) =
                                thumbs.get_or_request_visible(&pl.thumbnail_url, p_visible)
                            {
                                ui.painter().image(
                                    tex.id(),
                                    rect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    Color32::WHITE,
                                );
                            } else {
                                ui.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(6),
                                    Color32::from_rgb(20, 20, 20),
                                );
                            }
                            resp.context_menu(|ui| {
                                if ui.button("マイリストへコピー…").clicked() {
                                    actions.push(UiAction::CopyPlaylistToMyLists(
                                        pl.playlist_id.clone(),
                                        pl.title.clone(),
                                    ));
                                    ui.close();
                                }
                            });
                            if resp.clicked() {
                                actions.push(UiAction::NavigateCurrent(NavTarget::Playlist {
                                    playlist_id: pl.playlist_id.clone(),
                                    title: pl.title.clone(),
                                }));
                            } else if resp.middle_clicked() {
                                actions.push(UiAction::OpenInNewTab(
                                    NavTarget::Playlist {
                                        playlist_id: pl.playlist_id.clone(),
                                        title: pl.title.clone(),
                                    },
                                    false,
                                ));
                            }
                            ui.add_space(8.0);
                            let title_resp = ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(&pl.title)
                                            .size(14.0)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    )
                                    .wrap()
                                    .sense(Sense::click()),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            if title_resp.clicked() {
                                actions.push(UiAction::NavigateCurrent(NavTarget::Playlist {
                                    playlist_id: pl.playlist_id.clone(),
                                    title: pl.title.clone(),
                                }));
                            }
                            if !pl.author.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("📺 {}", pl.author))
                                            .size(12.2)
                                            .color(Color32::from_rgb(200, 210, 225)),
                                    )
                                    .truncate(),
                                );
                            }
                            if !pl.video_count_text.is_empty() {
                                ui.label(
                                    RichText::new(&pl.video_count_text)
                                        .size(11.5)
                                        .color(TEXT_SECONDARY),
                                );
                            }
                        });
                    });
            }
        });
        ui.add_space(10.0);
    }
}

pub struct WatchRenderCtx<'a> {
    pub details: Option<&'a WatchDetails>,
    pub video_id: &'a str,
    pub stream: Option<&'a ResolvedStream>,
    pub stream_error: Option<&'a str>,
    pub stream_loading: bool,
    pub current_quality: u32,
    pub subtitles_on: bool,
    pub player: &'a MpvPlayer,
    pub status: &'a PlayerStatus,
    pub theater_mode: bool,
    pub fullscreen_mode: bool,
    pub thumbs: &'a mut ThumbnailCache,
    pub watch_later_ids: &'a std::collections::HashSet<String>,
    pub notes: &'a [VideoNote],
    pub comment_draft: &'a mut String,
    pub note_draft: &'a mut String,
    pub description_expanded: &'a mut bool,
    pub related_loading: bool,
    pub related_open: &'a mut bool,
    pub is_logged_in: bool,
    pub prefs: PlayerPrefs,
    /// 投稿者のチャンネルを保存している区分。
    pub channel_category: &'a str,
    /// 投稿者のお気に入りの状態。登録一覧に無ければ None（星を出さない）。
    pub channel_pinned: Option<bool>,
}

pub fn render_watch_page(
    ui: &mut Ui,
    ctx: WatchRenderCtx<'_>,
    actions: &mut Vec<UiAction>,
) {
    let WatchRenderCtx {
        details,
        video_id,
        stream,
        stream_error,
        stream_loading,
        current_quality,
        subtitles_on,
        player,
        status,
        theater_mode,
        fullscreen_mode,
        thumbs,
        watch_later_ids,
        notes,
        comment_draft,
        note_draft,
        description_expanded,
        related_loading,
        related_open,
        is_logged_in,
        prefs,
        channel_category,
        channel_pinned,
    } = ctx;

    let avail_w = ui.available_width();
    let right_col_w = related_pane_width(avail_w, *related_open);
    let left_col_w = player_column_width(avail_w, right_col_w, ui.spacing().item_spacing.x);

    // 表示中の動画の設定だけを重ねる（別の動画を再生中なら出さない）。
    let overlays = details
        .filter(|d| stream.is_some_and(|st| st.video_id == d.video_id))
        .map(|d| (&d.overlays, d.is_subscribed));

    if fullscreen_mode {
        let h = ui.available_height().max(320.0);
        render_player_box(
            ui,
            Vec2::new(avail_w, h),
            player,
            status,
            stream,
            stream_error,
            stream_loading,
            current_quality,
            subtitles_on,
            theater_mode,
            fullscreen_mode,
            true,
            overlays,
            &prefs,
            thumbs,
            actions,
        );
        return;
    }

    if theater_mode {
        let player_h = (avail_w * 9.0 / 16.0).min(ui.available_height() * 0.84).max(280.0);
        render_player_box(
            ui,
            Vec2::new(avail_w, player_h),
            player,
            status,
            stream,
            stream_error,
            stream_loading,
            current_quality,
            subtitles_on,
            theater_mode,
            fullscreen_mode,
            true,
            overlays,
            &prefs,
            thumbs,
            actions,
        );
    }

    let content_margin = if theater_mode {
        egui::Margin::symmetric(12, 10)
    } else {
        egui::Margin::ZERO
    };
    let inner_left_w = if theater_mode {
        (left_col_w - 24.0).max(320.0)
    } else {
        left_col_w
    };

    egui::Frame::new()
        .inner_margin(content_margin)
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(inner_left_w);
                    if !theater_mode {
                        let player_h = (inner_left_w * 9.0 / 16.0).max(240.0);
                        render_player_box(
                            ui,
                            Vec2::new(inner_left_w, player_h),
                            player,
                            status,
                            stream,
                            stream_error,
                            stream_loading,
                            current_quality,
                            subtitles_on,
                            theater_mode,
                            fullscreen_mode,
                            true,
                            overlays,
                            &prefs,
                            thumbs,
                            actions,
                        );
                        ui.add_space(10.0);
                    }

                    if let Some(d) = details {
                        render_watch_metadata(
                            ui,
                            thumbs,
                            d,
                            watch_later_ids.contains(&d.video_id),
                            description_expanded,
                            notes,
                            note_draft,
                            status.position_secs as u64,
                            is_logged_in,
                            channel_category,
                            channel_pinned,
                            actions,
                        );
                        ui.add_space(12.0);
                        render_comments_section(ui, d, comment_draft, is_logged_in, actions);
                    } else {
                        ui.label(
                            RichText::new(format!("動画情報を読み込み中 ({video_id})..."))
                                .color(TEXT_SECONDARY),
                        );
                    }
                });

                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(right_col_w);
                    if !*related_open {
                        if ui
                            .button("◀\n関\n連\n動\n画")
                            .on_hover_text("関連動画を開く")
                            .clicked()
                        {
                            *related_open = true;
                        }
                        return;
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("関連動画").strong().size(15.0));
                        if ui.button("▶").on_hover_text("折りたたむ").clicked() {
                            *related_open = false;
                        }
                    });
                    ui.add_space(6.0);
                    if let Some(d) = details {
                        render_related_column(
                            ui,
                            &d.video_id,
                            &d.related,
                            d.related_continuation.as_deref(),
                            related_loading,
                            thumbs,
                            watch_later_ids,
                            actions,
                        );
                    }
                });
            });
        });
}

/// 右の関連動画ペインの幅。閉じているときは開くボタンの分だけ。
fn related_pane_width(avail_w: f32, open: bool) -> f32 {
    if open { (avail_w * 0.4).min(370.0) } else { 36.0 }
}

/// 左の列の幅。右のペインとの間は、12px の空きと、前後の部品間隔。
fn player_column_width(avail_w: f32, right_col_w: f32, spacing: f32) -> f32 {
    (avail_w - right_col_w - 12.0 - 2.0 * spacing).max(320.0)
}

#[allow(clippy::too_many_arguments)]
pub fn render_player_box(
    ui: &mut Ui,
    size: Vec2,
    player: &MpvPlayer,
    status: &PlayerStatus,
    stream: Option<&ResolvedStream>,
    stream_error: Option<&str>,
    stream_loading: bool,
    current_quality: u32,
    subtitles_on: bool,
    theater_mode: bool,
    fullscreen_mode: bool,
    back_mark: bool,
    overlays: Option<(&crate::overlay::Overlays, bool)>,
    prefs: &PlayerPrefs,
    thumbs: &mut ThumbnailCache,
    actions: &mut Vec<UiAction>,
) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;

        let (video_rect, resp) = ui.allocate_exact_size(size, Sense::click());
        player.paint_into_rect(ui, video_rect);

        if resp.double_clicked() {
            actions.push(UiAction::PlayerToggleFullscreen);
        } else if resp.clicked() {
            actions.push(UiAction::PlayerTogglePause);
        }

        if let Some(err) = player.init_error.as_deref().or(stream_error) {
            ui.painter().rect_filled(
                video_rect,
                0.0,
                Color32::from_rgba_unmultiplied(10, 10, 10, 210),
            );
            ui.painter().text(
                video_rect.center(),
                egui::Align2::CENTER_CENTER,
                err,
                egui::FontId::proportional(14.0),
                Color32::from_rgb(255, 130, 130),
            );
        } else if stream_loading {
            ui.painter().text(
                video_rect.center(),
                egui::Align2::CENTER_CENTER,
                "ストリームを準備中...",
                egui::FontId::proportional(14.0),
                Color32::WHITE,
            );
        }

        let ready = stream.is_some() && !stream_loading && stream_error.is_none();
        let menu_open = egui::Popup::is_any_open(ui.ctx());
        let controls = controls_visible(ui, video_rect, status.paused, menu_open);
        if ready && prefs.creator_overlays && let Some((overlays, subscribed)) = overlays {
            draw_creator_overlays(ui, video_rect, overlays, status, subscribed, controls, thumbs, actions);
        }
        hide_idle_cursor(ui, &resp, controls);
        if controls && back_mark {
            draw_back_mark(ui, video_rect, actions);
        }
        if controls {
            draw_controls(
                ui, video_rect, status, stream, current_quality, subtitles_on, theater_mode,
                fullscreen_mode, prefs, actions,
            );
            // 止まったマウスを数えて隠すために、少し後で描き直す。
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
    });
}

const BUFFERED_GRAY: Color32 = Color32::from_rgb(145, 145, 145);

pub fn render_seek_bar(ui: &mut Ui, width: f32, pos: &mut f64, buffered: f64, dur: f64) -> bool {
    let width = width.max(40.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click_and_drag());
    let active = resp.hovered() || resp.dragged();
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut changed = false;
    if (resp.clicked() || resp.dragged()) && rect.width() > 0.0 {
        if let Some(pointer_pos) = resp.interact_pointer_pos() {
            let frac = ((pointer_pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
            *pos = frac * dur;
            changed = true;
        }
    }

    let painter = ui.painter_at(rect);

    let bar_h = if active { 6.0 } else { 4.0 };
    let cy = rect.center().y;
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left(), cy - bar_h * 0.5),
        egui::pos2(rect.right(), cy + bar_h * 0.5),
    );
    painter.rect_filled(track_rect, 0.0, Color32::from_rgb(70, 70, 70));
    // 先読みが届いているところまで
    if dur > 0.0 && buffered > 0.0 {
        let frac = (buffered / dur).clamp(0.0, 1.0) as f32;
        let end = egui::pos2(rect.left() + rect.width() * frac, track_rect.max.y);
        painter.rect_filled(egui::Rect::from_min_max(track_rect.min, end), 0.0, BUFFERED_GRAY);
    }

    if resp.hovered() {
        if let Some(hover_pos) = resp.hover_pos() {
            let hover_x = hover_pos.x.clamp(rect.left(), rect.right());
            let hover_rect = egui::Rect::from_min_max(
                track_rect.min,
                egui::pos2(hover_x, track_rect.max.y),
            );
            painter.rect_filled(hover_rect, 0.0, Color32::from_rgb(195, 195, 195));
            let hover_frac = ((hover_x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
            let hover_secs = (hover_frac * dur).max(0.0) as u64;
            resp.clone().on_hover_text(format_duration(hover_secs));
        }
    }

    let frac = if dur > 0.0 {
        (*pos / dur).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let fill_x = rect.left() + rect.width() * frac;
    if fill_x > rect.left() {
        let fill_rect = egui::Rect::from_min_max(
            track_rect.min,
            egui::pos2(fill_x, track_rect.max.y),
        );
        painter.rect_filled(fill_rect, 0.0, YT_RED);
    }

    let knob_r = if active { 8.0 } else { 6.5 };
    let knob_x = fill_x.clamp(rect.left() + knob_r, rect.right() - knob_r);
    if active {
        painter.circle_filled(
            egui::pos2(knob_x, cy),
            knob_r + 1.5,
            Color32::from_rgba_unmultiplied(255, 255, 255, 200),
        );
    }
    painter.circle_filled(egui::pos2(knob_x, cy), knob_r, YT_RED);

    changed
}

pub fn render_volume_slider(ui: &mut Ui, width: f32, volume: &mut f64, muted: bool) -> bool {
    let width = width.max(48.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click_and_drag());
    let active = resp.hovered() || resp.dragged();
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut changed = false;
    let pad = 7.0;
    let track_w = (rect.width() - pad * 2.0).max(1.0);
    let track_left = rect.left() + pad;
    let track_right = rect.right() - pad;

    if (resp.clicked() || resp.dragged()) && track_w > 0.0 {
        if let Some(pointer_pos) = resp.interact_pointer_pos() {
            let frac = ((pointer_pos.x - track_left) / track_w).clamp(0.0, 1.0) as f64;
            *volume = (frac * 100.0).round();
            changed = true;
        }
    }

    let frac = (*volume / 100.0).clamp(0.0, 1.0) as f32;
    let cy = rect.center().y;
    let bar_h = if active { 9.0 } else { 7.0 };
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(track_left, cy - bar_h * 0.5),
        egui::pos2(track_right, cy + bar_h * 0.5),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(track_rect, bar_h * 0.5, Color32::from_rgb(65, 65, 65));

    let fill_color = if muted || *volume <= 0.0 {
        Color32::from_rgb(130, 130, 140)
    } else if *volume <= 65.0 {
        ACCENT_BLUE
    } else if *volume <= 85.0 {
        Color32::from_rgb(72, 200, 150)
    } else {
        Color32::from_rgb(255, 168, 52)
    };

    let fill_x = track_left + track_w * frac;
    if fill_x > track_left {
        let fill_rect = egui::Rect::from_min_max(
            track_rect.min,
            egui::pos2(fill_x, track_rect.max.y),
        );
        painter.rect_filled(fill_rect, bar_h * 0.5, fill_color);
    }

    let knob_r = if active { 7.5 } else { 6.5 };
    painter.circle_filled(
        egui::pos2(fill_x, cy),
        knob_r,
        Color32::WHITE,
    );
    painter.circle_stroke(
        egui::pos2(fill_x, cy),
        knob_r,
        Stroke::new(1.5, fill_color),
    );

    let tip = if muted {
        format!("ミュート中 ({:.0}%)", volume.clamp(0.0, 100.0))
    } else {
        format!("音量: {:.0}%", volume.clamp(0.0, 100.0))
    };
    resp.on_hover_text(tip);

    changed
}

#[allow(clippy::too_many_arguments)]
/// 保存している区分の表示名。
pub fn category_label(category: &str) -> &str {
    match category.trim() {
        "" => "未分類",
        c => c,
    }
}

/// 登録済みのチャンネルで、登録ボタンの代わりに区分を出す。
/// 押すと区分の変更、右クリックで登録解除。
pub fn category_button(
    ui: &mut Ui,
    channel_id: &str,
    category: &str,
    unsubscribe_params: Option<&str>,
    actions: &mut Vec<UiAction>,
) {
    let button = egui::Button::new(
        RichText::new(format!("📁 {}", category_label(category))).color(TEXT_PRIMARY),
    )
    .fill(BG_HOVER);
    let resp = ui
        .add(button)
        .on_hover_text("登録済み。クリックで区分を変更、右クリックで登録解除");
    if resp.clicked() {
        actions.push(UiAction::EditChannelCategory { channel_id: channel_id.to_string() });
    }
    resp.context_menu(|ui| {
        if ui.button("チャンネル登録を解除...").clicked() {
            actions.push(UiAction::ToggleSubscribe {
                channel_id: channel_id.to_string(),
                subscribe: false,
                params: unsubscribe_params.map(str::to_string),
            });
            ui.close();
        }
    });
}

/// 余白なしの 16:9 のサムネイル。
pub fn thumbnail_url_16x9(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg")
}

/// タイトルの左に置く小さいサムネイル。押すと拡大する。
fn title_thumbnail(ui: &mut Ui, thumbs: &mut ThumbnailCache, video_id: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(96.0, 54.0), Sense::click());
    let visible = ui.is_rect_visible(rect);
    if let Some(tex) = thumbs.get_or_request_visible(&thumbnail_url_16x9(video_id), visible) {
        egui::Image::from_texture((tex.id(), rect.size()))
            .corner_radius(CornerRadius::same(6))
            .paint_at(ui, rect);
    } else {
        ui.painter().rect_filled(rect, 6.0, BG_CARD);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("クリックで拡大")
}

fn render_watch_metadata(
    ui: &mut Ui,
    thumbs: &mut ThumbnailCache,
    d: &WatchDetails,
    in_watch_later: bool,
    description_expanded: &mut bool,
    notes: &[VideoNote],
    note_draft: &mut String,
    current_pos_secs: u64,
    is_logged_in: bool,
    channel_category: &str,
    channel_pinned: Option<bool>,
    actions: &mut Vec<UiAction>,
) {
    ui.horizontal_top(|ui| {
        if title_thumbnail(ui, thumbs, &d.video_id).clicked() {
            actions.push(UiAction::ShowThumbnail(d.video_id.clone()));
        }
        // 公開日はタイトルに続けて小さく出す。長いタイトルは折り返し、その後ろに付く
        ui.vertical(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(&d.title)
                        .size(19.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                if !d.published_text.is_empty() {
                    ui.label(RichText::new(&d.published_text).size(11.5).color(TEXT_SECONDARY));
                }
            });
        });
    });
    ui.add_space(6.0);

    ui.horizontal_wrapped(|ui| {
        if let Some(pinned) = channel_pinned {
            let (star, hint) = if pinned { ("★", "お気に入りから外す") } else { ("☆", "お気に入りに追加") };
            if ui.button(star).on_hover_text(hint).clicked() {
                actions.push(UiAction::ToggleChannelPin(d.channel_id.clone()));
            }
        }
        let icon = thumbs.avatar(ui, &d.channel_avatar_url, 36.0);
        let name = ui.button(RichText::new(&d.channel).strong());
        if (icon | name).on_hover_text("チャンネルを開く").clicked()
            && !d.channel_id.is_empty()
        {
            actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                channel_id: d.channel_id.clone(),
                title: d.channel.clone(),
            }));
        }
        if !d.subscriber_count_text.is_empty() {
            ui.label(RichText::new(&d.subscriber_count_text).size(12.0).color(TEXT_SECONDARY));
        }
        if !d.channel_id.is_empty() {
            if d.is_subscribed {
                category_button(
                    ui,
                    &d.channel_id,
                    channel_category,
                    d.unsubscribe_params.as_deref(),
                    actions,
                );
            } else {
                let sub_btn = egui::Button::new(
                    RichText::new("チャンネル登録").color(Color32::BLACK),
                )
                .fill(Color32::WHITE);
                if ui.add(sub_btn).clicked() {
                    actions.push(UiAction::ToggleSubscribe {
                        channel_id: d.channel_id.clone(),
                        subscribe: true,
                        params: d.subscribe_params.clone(),
                    });
                }
            }
        }

        ui.separator();

        // 高評価 / 低評価
        let like_active = d.like_status == LikeStatus::Like;
        let like_lbl = if d.like_count_text.is_empty() {
            "👍 高評価".to_string()
        } else {
            format!("👍 {}", d.like_count_text)
        };
        if ui
            .selectable_label(like_active, like_lbl)
            .on_hover_text(if is_logged_in { "高評価" } else { "要ログイン" })
            .clicked()
        {
            let next = if like_active {
                LikeStatus::None
            } else {
                LikeStatus::Like
            };
            actions.push(UiAction::SetLike(d.video_id.clone(), next));
        }

        let dislike_active = d.like_status == LikeStatus::Dislike;
        if ui.selectable_label(dislike_active, "👎").clicked() {
            let next = if dislike_active {
                LikeStatus::None
            } else {
                LikeStatus::Dislike
            };
            actions.push(UiAction::SetLike(d.video_id.clone(), next));
        }

        let marked = VideoSummary {
            video_id: d.video_id.clone(),
            title: d.title.clone(),
            channel: d.channel.clone(),
            channel_id: d.channel_id.clone(),
            channel_url: d.channel_url.clone(),
            duration_secs: d.duration_secs,
            duration: d.duration.clone(),
            thumbnail_url: d.thumbnail_url.clone(),
            ..Default::default()
        };
        bookmark_button(ui, &marked, false, actions);

        let wl_lbl = if in_watch_later { "✓ 後で見る" } else { "+ 後で見る" };
        if ui.button(wl_lbl).clicked() {
            actions.push(UiAction::ToggleWatchLater(VideoSummary {
                video_id: d.video_id.clone(),
                title: d.title.clone(),
                channel: d.channel.clone(),
                channel_id: d.channel_id.clone(),
                channel_url: d.channel_url.clone(),
                duration_secs: d.duration_secs,
                duration: d.duration.clone(),
                thumbnail_url: d.thumbnail_url.clone(),
                ..Default::default()
            }));
        }

        if ui.button("一時保存に追加").clicked() {
            actions.push(UiAction::AddToTemp(VideoSummary {
                    video_id: d.video_id.clone(),
                    title: d.title.clone(),
                    channel: d.channel.clone(),
                    channel_id: d.channel_id.clone(),
                    channel_url: d.channel_url.clone(),
                    duration_secs: d.duration_secs,
                    duration: d.duration.clone(),
                    thumbnail_url: d.thumbnail_url.clone(),
                    ..Default::default()
                }));
        }
    });

    ui.add_space(6.0);

    // 概要欄 & チャプター
    egui::Frame::new()
        .fill(BG_CARD)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{}  •  {}", d.view_count_text, d.published_text))
                        .strong()
                        .size(12.5),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let toggle = if *description_expanded { "折りたたむ" } else { "もっと見る" };
                    if ui.small_button(toggle).clicked() {
                        *description_expanded = !*description_expanded;
                    }
                });
            });

            if !d.chapters.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("チャプター:").size(12.0).color(TEXT_SECONDARY));
                    for ch in &d.chapters {
                        if ui
                            .small_button(format!("{} {}", ch.start_text, ch.title))
                            .clicked()
                        {
                            actions.push(UiAction::PlayerSeekAbs(ch.start_secs as f64));
                        }
                    }
                });
            }

            if !d.description.is_empty() {
                ui.add_space(4.0);
                let text = if *description_expanded || d.description.chars().count() <= 180 {
                    d.description.clone()
                } else {
                    let prefix: String = d.description.chars().take(180).collect();
                    format!("{prefix}...")
                };
                ui.label(RichText::new(text).size(12.5).color(TEXT_PRIMARY));
            }
        });

    ui.add_space(8.0);
    // ローカルタイムスタンプメモ (SQLite保存)
    egui::CollapsingHeader::new(format!("ローカルメモ ({})", notes.len()))
        .default_open(!notes.is_empty())
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(note_draft)
                        .hint_text(format!(
                            "現在位置 {} のメモを入力...",
                            format_duration(current_pos_secs)
                        ))
                        .desired_width(ui.available_width() - 90.0),
                );
                if ui.button("メモ追加").clicked() && !note_draft.trim().is_empty() {
                    actions.push(UiAction::AddVideoNote {
                        video_id: d.video_id.clone(),
                        timestamp_secs: current_pos_secs,
                        note: note_draft.trim().to_string(),
                    });
                    note_draft.clear();
                }
            });
            for n in notes {
                ui.horizontal(|ui| {
                    if ui
                        .small_button(format_duration(n.timestamp_secs))
                        .clicked()
                    {
                        actions.push(UiAction::PlayerSeekAbs(n.timestamp_secs as f64));
                    }
                    ui.label(&n.note);
                    if ui.small_button("削除").clicked() {
                        actions.push(UiAction::DeleteVideoNote {
                            video_id: d.video_id.clone(),
                            note_id: n.id,
                        });
                    }
                });
            }
        });
}

fn render_comments_section(
    ui: &mut Ui,
    d: &WatchDetails,
    comment_draft: &mut String,
    is_logged_in: bool,
    actions: &mut Vec<UiAction>,
) {
    ui.label(
        RichText::new(format!("コメント ({})", d.comments.len()))
            .size(16.0)
            .strong(),
    );
    ui.add_space(4.0);

    // コメント投稿欄
    ui.horizontal(|ui| {
        let hint = if !is_logged_in {
            "コメントを投稿するにはGoogleログインが必要です"
        } else if d.comment_create_params.is_some() {
            "コメントを追加..."
        } else {
            "コメント読み込み後に投稿可能になります"
        };
        ui.add_enabled(
            is_logged_in && d.comment_create_params.is_some(),
            egui::TextEdit::singleline(comment_draft)
                .hint_text(hint)
                .desired_width(ui.available_width() - 90.0),
        );
        if ui
            .add_enabled(
                is_logged_in && d.comment_create_params.is_some() && !comment_draft.trim().is_empty(),
                egui::Button::new("投稿"),
            )
            .clicked()
        {
            if let Some(params) = &d.comment_create_params {
                actions.push(UiAction::PostComment {
                    video_id: d.video_id.clone(),
                    create_params: params.clone(),
                    text: comment_draft.trim().to_string(),
                });
                comment_draft.clear();
            }
        }
    });
    ui.add_space(8.0);

    for c in &d.comments {
        render_single_comment(ui, c);
        ui.add_space(6.0);
    }

    if let Some(cont) = &d.comments_continuation {
        if ui.button("コメントをさらに読み込む").clicked() {
            actions.push(UiAction::LoadMoreComments {
                video_id: d.video_id.clone(),
                continuation: cont.clone(),
            });
        }
    }
}

fn render_single_comment(ui: &mut Ui, c: &CommentItem) {
    egui::Frame::new()
        .fill(BG_SURFACE)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&c.author).strong().size(12.5));
                ui.label(RichText::new(&c.published_text).size(11.5).color(TEXT_SECONDARY));
            });
            ui.label(RichText::new(&c.text).size(13.0).color(TEXT_PRIMARY));
            if !c.like_count_text.is_empty() || c.reply_count > 0 {
                ui.horizontal(|ui| {
                    if !c.like_count_text.is_empty() {
                        ui.label(
                            RichText::new(format!("👍 {}", c.like_count_text))
                                .size(11.5)
                                .color(TEXT_SECONDARY),
                        );
                    }
                    if c.reply_count > 0 {
                        ui.label(
                            RichText::new(format!("返信 {}件", c.reply_count))
                                .size(11.5)
                                .color(ACCENT_BLUE),
                        );
                    }
                });
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn render_related_column(
    ui: &mut Ui,
    video_id: &str,
    related: &[VideoSummary],
    related_continuation: Option<&str>,
    related_loading: bool,
    thumbs: &mut ThumbnailCache,
    watch_later_ids: &std::collections::HashSet<String>,
    actions: &mut Vec<UiAction>,
) {
    // 見出し「関連動画」は、開閉ボタンと一緒に呼び出し側で描く。
    if related_loading {
        ui.spinner();
    }
    for v in related {
        let in_wl = watch_later_ids.contains(&v.video_id);
        egui::Frame::new()
            .fill(BG_CARD)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(144.0, 81.0), Sense::click());
                    let visible = ui.is_rect_visible(rect);
                    if let Some(tex) = thumbs.get_or_request_visible(&v.thumbnail_url, visible) {
                        ui.painter().image(
                            tex.id(),
                            rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::same(4),
                            Color32::from_rgb(20, 20, 20),
                        );
                    }
                    if !v.duration.is_empty() {
                        let bw = (v.duration.len() as f32 * 6.8 + 8.0).max(32.0);
                        let br = egui::Rect::from_min_size(
                            egui::pos2(rect.right() - bw - 4.0, rect.bottom() - 18.0),
                            Vec2::new(bw, 16.0),
                        );
                        ui.painter().rect_filled(
                            br,
                            CornerRadius::same(2),
                            Color32::from_rgba_unmultiplied(0, 0, 0, 210),
                        );
                        ui.painter().text(
                            br.center(),
                            egui::Align2::CENTER_CENTER,
                            &v.duration,
                            egui::FontId::proportional(10.5),
                            Color32::WHITE,
                        );
                    }
                    handle_video_click(&resp, v, actions);
                    video_context_menu(&resp, v, in_wl, actions);

                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width().max(110.0));
                        let tr = ui.add(
                            egui::Label::new(
                                RichText::new(&v.title).size(12.5).strong().color(TEXT_PRIMARY),
                            )
                            .wrap()
                            .sense(Sense::click()),
                        );
                        handle_video_click(&tr, v, actions);
                        video_context_menu(&tr, v, in_wl, actions);
                        if !v.channel.is_empty() {
                            let ch_r = channel_line(ui, thumbs, &v.channel_avatar_url, &v.channel, 11.5);
                            if !v.channel_id.is_empty() && ch_r.clicked() {
                                actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                                    channel_id: v.channel_id.clone(),
                                    title: v.channel.clone(),
                                }));
                            }
                        }
                        if !v.view_count_text.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&v.view_count_text)
                                        .size(11.0)
                                        .color(TEXT_SECONDARY),
                                )
                                .truncate(),
                            );
                        }
                    });
                });
            });
        ui.add_space(4.0);
    }
    if let Some(cont) = related_continuation {
        ui.add_space(6.0);
        if related_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("関連動画を読み込み中...")
                        .size(12.0)
                        .color(TEXT_SECONDARY),
                );
            });
        } else if ui.button("関連動画をさらに読み込む").clicked() {
            actions.push(UiAction::LoadMoreRelated {
                video_id: video_id.to_string(),
                continuation: cont.to_string(),
            });
        }
    }
}

pub fn render_channel_row(
    ui: &mut Ui,
    ch: &ChannelSummary,
    thumbs: &mut ThumbnailCache,
    actions: &mut Vec<UiAction>,
) {
    egui::Frame::new()
        .fill(BG_CARD)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(42.0, 42.0), Sense::click());
                if let Some(tex) = thumbs.get_or_request(&ch.avatar_url) {
                    ui.painter().image(
                        tex.id(),
                        r,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    ui.painter().rect_filled(r, CornerRadius::same(21), BG_HOVER);
                }
                if resp.clicked() {
                    actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                        channel_id: ch.channel_id.clone(),
                        title: ch.title.clone(),
                    }));
                }
                ui.vertical(|ui| {
                    if ui
                        .add(
                            egui::Label::new(RichText::new(&ch.title).strong().color(TEXT_PRIMARY))
                                .sense(Sense::click()),
                        )
                        .clicked()
                    {
                        actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                            channel_id: ch.channel_id.clone(),
                            title: ch.title.clone(),
                        }));
                    }
                    if !ch.subscriber_count_text.is_empty() {
                        ui.label(
                            RichText::new(&ch.subscriber_count_text)
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                        );
                    }
                });
            });
        });
}

#[cfg(test)]
mod related_pane_tests {
    #[test]
    fn closed_pane_leaves_room_for_the_player() {
        assert_eq!(super::related_pane_width(1400.0, false), 36.0);
        assert_eq!(super::related_pane_width(1400.0, true), 370.0);
        assert_eq!(super::related_pane_width(700.0, true), 280.0);
        assert_eq!(super::player_column_width(1400.0, 370.0, 8.0) + 12.0 + 16.0 + 370.0, 1400.0);
    }
}
