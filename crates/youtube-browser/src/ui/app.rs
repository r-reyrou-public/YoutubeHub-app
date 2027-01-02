use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use egui::{Align, Color32, CornerRadius, Key, Layout, RichText, Sense, Stroke, Vec2};

use crate::ai::{AiClientConfig, categorize_channels, list_models, test_provider};
use crate::gesture::{self, GestureAction, GestureSettings, GestureStroke};
use crate::category_feed;
use crate::channel_sort::{self, STALE};
use crate::auth::{
    AuthSession, KeepAlive, clear_session, load_session, login_profile_dir, refresh_login,
    run_login, save_session,
};
use crate::bridge::{launch_mediaplayer, load_mediaplayer_playlists, resolve_media_player_dir};
use crate::db::BrowserDb;
use crate::page_cache::PageCache;
use crate::playback_log;
use crate::innertube::{ChannelPageData, FeedPage, InnerTubeClient};
use crate::model::{
    LeftTab, WriteMethod,
    AccountProfile, AiProvider, AppSettings, BrowserTab, ChannelSummary, ChannelTab, CommentItem,
    LikeStatus, MediaPlayerPlaylistView, NavTarget, PlayerTransferItem, PlaylistSummary, TabPage,
    VideoNote, VideoSummary, WatchDetails, parse_youtube_input,
};
use crate::mpv::{MpvPlayer, PlayerStatus};
use crate::stream::{FastStreamResolver, ResolvedStream};
use crate::ui::player_overlay::PlayerPrefs;
use crate::ui::playback::{
    choose_slot, drops_queue, plays_on_show, position_is_current, starts_now, Slot, SlotUse,
};
use crate::ui::category_editor::CategoryEditor;
use crate::ui::connect::{
    ConnectEvent, ConnectState, ConnectStatus, SettingsTab, api_guide_tab, connect_tab, login_tab,
};
use crate::webplaylist::WebPlaylists;
use crate::bookmarks::{self, Library, Target};
use crate::ui::sidepane::{LibraryEvent, TempEvent, TempSelection, library_tab, temp_tab};
use crate::ui::views::{bookmarked_ids_key, thumbnail_url_16x9};
use crate::ui::theme::{
    ACCENT_BLUE, BG_CARD, BG_HOVER, BG_PRIMARY, BG_SURFACE, BORDER_SUBTLE, TEXT_PRIMARY,
    TEXT_SECONDARY, YT_RED, setup_fonts_and_style,
};
use crate::ui::thumbnails::ThumbnailCache;
use crate::ui::views::{
    UiAction, WatchRenderCtx, render_history_list, render_player_box, render_playlist_grid,
    category_button, render_video_grid, render_watch_page,
};
use crate::win::{
    ChildJobObject, IpcCommand, SleepInhibitor, WindowBounds, bring_current_process_to_front,
    load_window_bounds, save_window_bounds,
};

enum PagePayload {
    Home(FeedPage),
    Subscriptions(FeedPage),
    /// `partial` は、長さを足す前の先出し。
    CategoryFeed { path: String, videos: Vec<VideoSummary>, channels: usize, failed: usize, partial: bool },
    LocalHistory(Vec<crate::model::HistoryEntry>),
    RemoteHistory(FeedPage),
    WatchLater {
        items: Vec<VideoSummary>,
        continuation: Option<String>,
    },
    Liked(FeedPage),
    Playlists(Vec<crate::model::PlaylistSummary>),
    PlaylistDetail {
        playlist_id: String,
        title: String,
        feed: FeedPage,
    },
    Search {
        query: String,
        feed: FeedPage,
    },
    Channel {
        tab: ChannelTab,
        data: ChannelPageData,
    },
    Watch(WatchDetails),
}

enum BgEvent {
    LibrarySynced {
        epoch: u64,
        generation: u64,
        result: Result<(Library, Vec<VideoSummary>), String>,
    },
    LibraryWritten(Result<&'static str, String>),
    PageLoaded {
        tab_id: u64,
        seq: u64,
        result: Result<PagePayload, String>,
    },
    ContinuationLoaded {
        tab_id: u64,
        seq: u64,
        sent_token: String,
        result: Result<FeedPage, String>,
    },
    RelatedLoaded {
        tab_id: u64,
        video_id: String,
        result: Result<FeedPage, String>,
    },
    CommentsLoaded {
        tab_id: u64,
        video_id: String,
        result: Result<(Vec<CommentItem>, Option<String>, Option<String>), String>,
    },
    StreamResolved {
        video_id: String,
        seq: u64,
        result: Result<ResolvedStream, String>,
    },
    SuggestionsLoaded {
        query: String,
        items: Vec<String>,
    },
    GuideLoaded(Result<Vec<ChannelSummary>, String>),
    AccountLoaded(Result<AccountProfile, String>),
    LoginCompleted(Result<AuthSession, String>),
    /// (開始したときの世代, 結果)。`Ok(None)` はログイン切れ。
    LoginRefreshed(u64, Result<Option<AuthSession>, String>),
    ActionFeedback {
        message: Result<String, String>,
        reload_active: bool,
    },
    AiCategorizeProgress {
        done: usize,
        total: usize,
    },
    AiCategorizeBatchSaved(Vec<ChannelSummary>),
    /// 「この AI を試す」の結果。
    AiTested(Result<(), String>),
    SubscriptionChanged { channel_id: String, subscribe: bool, result: Result<(), String> },
    AiModelsLoaded(AiProvider, Result<Vec<String>, String>),
    /// 区分の確認・分類の終わり。最後に出す文。
    AiCategorizeFinished(Result<String, String>),
    /// コピー元の再生リストを最後まで読み込んだ結果（title, 動画）。
    PlaylistCollected(Result<(String, Vec<VideoSummary>), String>),
    MediaPlayerPlaylistsLoaded(Result<(PathBuf, Vec<MediaPlayerPlaylistView>), String>),
}

/// 再生の指示から映像が動き出すまでの計測。
/// 同時に再生する2本目の枠。表示中のタブの側は本体の同じ名前の項目にあり、
/// `swap_slots` で入れ替える。
struct PlaySlot {
    player: MpvPlayer,
    player_status: PlayerStatus,
    active_video_id: Option<String>,
    active_watch_tab_id: Option<u64>,
    stream_loading: bool,
    stream_error: Option<String>,
    last_player_error_seen: Option<String>,
    resolved_stream: Option<ResolvedStream>,
    current_quality: u32,
    playback_queue: Vec<VideoSummary>,
    playback_started_sent: bool,
    play_timing: Option<PlayTiming>,
    last_progress_saved_at: Instant,
    last_watchtime_ping_at: Instant,
    mini_player_pinned: bool,
}

impl PlaySlot {
    fn new(player: MpvPlayer, quality: u32) -> Self {
        Self {
            player,
            player_status: PlayerStatus::default(),
            active_video_id: None,
            active_watch_tab_id: None,
            stream_loading: false,
            stream_error: None,
            last_player_error_seen: None,
            resolved_stream: None,
            current_quality: quality,
            playback_queue: Vec::new(),
            playback_started_sent: false,
            play_timing: None,
            last_progress_saved_at: Instant::now(),
            last_watchtime_ping_at: Instant::now(),
            mini_player_pinned: false,
        }
    }
}

fn slot_use<'a>(tab: Option<u64>, video: &'a Option<String>, status: &PlayerStatus, loading: bool) -> SlotUse<'a> {
    SlotUse { tab, video: video.as_deref(), finished: status.ended_eof && !loading }
}

struct PlayTiming {
    clicked: Instant,
    /// 再生先が用意できるまで。None はまだ（先読み済みは 0 になる）。
    ready_ms: Option<u128>,
    from: f64,
}

/// 裏の処理の結果を送る。送ったら描き直しを頼む。
/// 頼まないと、マウスが止まっている間は結果が取り込まれず、再生や表示の開始が遅れる。
#[derive(Clone)]
struct BgSender {
    tx: Sender<BgEvent>,
    ctx: egui::Context,
}

impl BgSender {
    fn send(&self, event: BgEvent) -> Result<(), std::sync::mpsc::SendError<BgEvent>> {
        let sent = self.tx.send(event);
        self.ctx.request_repaint();
        sent
    }
}

/// お気に入りの見出しを覚えるときのキー（区分名と重ならないもの）。
const FAVORITES_KEY: &str = "\u{2605}";

/// ツリーの見出しの開閉。切り替えた分だけ覚える。
struct TreeState {
    open: BTreeMap<String, bool>,
    changed: bool,
}

impl TreeState {
    /// 前回の状態で描く。`forced`（絞り込み中）は開いたままにして、覚えない。
    fn header(
        &mut self,
        ui: &mut egui::Ui,
        header: egui::CollapsingHeader,
        key: &str,
        default_open: bool,
        forced: bool,
        body: impl FnOnce(&mut egui::Ui, &mut Self),
    ) {
        let was_open = self.open.get(key).copied().unwrap_or(default_open);
        let mut header = header.default_open(was_open);
        if forced {
            header = header.open(Some(true));
        }
        let response = header.show(ui, |ui| body(ui, self));
        if !forced && response.header_response.clicked() {
            self.open.insert(key.to_string(), !was_open);
            self.changed = true;
        }
    }
}

/// 区分の木を、折りたためる見出しで描く。
/// 並びに出すカテゴリ名（区分のいちばん下の名前）。
fn category_name(path: &str) -> &str {
    match path.rsplit('/').next() {
        Some(name) if !name.is_empty() => name,
        _ => "未分類",
    }
}

/// 左ペインの並び。よく見るカテゴリは、登録チャンネルの下に入る。
fn nav_items(categories: &[String]) -> Vec<(String, NavTarget)> {
    let mut items = vec![
        ("🏠 ホーム (おすすめ)".to_string(), NavTarget::Home { category_params: None, category_title: None }),
        ("📺 登録チャンネル".to_string(), NavTarget::Subscriptions),
    ];
    items.extend(categories.iter().map(|path| {
        (format!("📁 {}", category_name(path)), NavTarget::CategoryFeed { path: path.clone() })
    }));
    items.extend(
        [
            ("🕒 視聴履歴", NavTarget::History),
            ("⏰ 後で見る", NavTarget::WatchLater),
            ("👍 高く評価した動画", NavTarget::Liked),
            ("📂 再生リスト", NavTarget::Playlists),
        ]
        .map(|(label, target)| (label.to_string(), target)),
    );
    items
}

/// 「動画を一覧」の横に置く、並びへの追加/削除ボタン。
fn nav_toggle_button(ui: &mut egui::Ui, path: &str, registered: &[String]) -> bool {
    let name = category_name(path);
    let (label, hint) = if registered.iter().any(|c| c == path) {
        ("－ 削除", format!("「{name}」を左の並びから外します"))
    } else {
        ("＋ 追加", format!("「{name}」を左の並びに追加します"))
    };
    ui.small_button(label).on_hover_text(hint).clicked()
}

fn render_category_nodes<'a>(
    ui: &mut egui::Ui,
    nodes: &[channel_sort::Node<Option<&'a ChannelSummary>>],
    force_open: bool,
    show_videos: &mut Option<String>,
    registered: &[String],
    toggle_nav: &mut Option<String>,
    tree: &mut TreeState,
    row: &mut dyn FnMut(&mut egui::Ui, &'a ChannelSummary),
) {
    for node in nodes {
        let header = egui::CollapsingHeader::new(
            RichText::new(format!("📁 {} ({})", node.name, node.count))
                .strong()
                .size(12.0),
        )
        .id_salt(("sb_group", &node.path, force_open));
        // 大分類は開いておく。未更新ch は閉じる。
        let default_open = !node.path.contains('/') && node.path != STALE;
        tree.header(ui, header, &node.path, default_open, force_open, |ui, tree| {
            ui.horizontal(|ui| {
                if ui.small_button("▶ 動画を一覧").clicked() {
                    *show_videos = Some(node.path.clone());
                }
                if nav_toggle_button(ui, &node.path, registered) {
                    *toggle_nav = Some(node.path.clone());
                }
            });
            render_category_nodes(ui, &node.children, force_open, show_videos, registered, toggle_nav, tree, row);
            for ch in node.items.iter().flatten() {
                row(ui, ch);
            }
        });
    }
}

/// 最終投稿を調べて未更新chを分け、AI に分類させるチャンネルを返す。
fn sort_stale_channels(
    db: &Arc<Mutex<BrowserDb>>,
    tx: &BgSender,
    ctx: &egui::Context,
    channels: &[ChannelSummary],
    only_uncategorized: bool,
) -> (Vec<ChannelSummary>, Result<String, String>) {
    let found = channel_sort::check_all(channels, |done, total| {
        let _ = tx.send(BgEvent::AiCategorizeProgress { done, total });
        ctx.request_repaint();
    });
    let plan = channel_sort::plan(channels, &found, only_uncategorized);
    let mut message = Ok(format!(
        "{STALE}: {} 件{}",
        plan.stale,
        if plan.unknown > 0 { format!("（確認できず {} 件は変更なし）", plan.unknown) } else { String::new() }
    ));
    {
        let mut guard = lock_db(db);
        if let Err(e) = guard.update_channel_categories(&plan.changes) {
            message = Err(e.to_string());
        } else if let Ok(merged) = guard.list_subscriptions() {
            let _ = tx.send(BgEvent::AiCategorizeBatchSaved(merged));
        }
    }
    ctx.request_repaint();
    (plan.targets, message)
}

pub struct YoutubeBrowserApp {
    data_dir: PathBuf,
    db: Arc<Mutex<BrowserDb>>,
    innertube: Arc<InnerTubeClient>,
    job: Option<Arc<ChildJobObject>>,
    player: MpvPlayer,
    player_status: PlayerStatus,
    thumbs: ThumbnailCache,

    session: AuthSession,
    account_profile: AccountProfile,
    settings: AppSettings,
    show_settings_modal: bool,
    settings_tab: SettingsTab,
    /// 右ボタンを押している間のマウスジェスチャー。
    stroke: Option<GestureStroke>,
    settings_draft: AppSettings,
    ai_show_api_key: bool,
    /// この PC で見つかった AI の CLI。
    ai_clis: Vec<AiProvider>,
    ai_test_running: bool,
    /// 読み込んだモデル名と、そのプロバイダ。
    ai_models: Option<(AiProvider, Vec<String>)>,
    ai_models_loading: bool,
    incognito_session: bool,

    tabs: Vec<BrowserTab>,
    active_tab_idx: usize,
    closed_tabs: Vec<BrowserTab>,
    next_tab_id: u64,
    next_load_seq: u64,

    // Omnibox
    omnibox_text: String,
    omnibox_focused: bool,
    request_omnibox_focus: bool,
    last_suggest_query: String,
    last_suggest_at: Instant,
    suggestions: Vec<String>,

    // Sidebar & AI channel categories
    sidebar_open: bool,
    temp_videos: Vec<VideoSummary>,
    temp_selection: TempSelection,
    connect: ConnectState,
    sidebar_channel_filter: String,
    sidebar_selected_category: Option<String>,
    sub_feed_category_filter: Option<String>,
    subscribed_channels: Vec<ChannelSummary>,
    watch_later_ids: HashSet<String>,
    /// YouTube と同期するブックマークと保存した再生リスト。
    library: Library,
    watch_later: Vec<VideoSummary>,
    bookmark_target: Target,
    library_syncing: bool,
    /// 手元で変更するたびに増やす。古い同期結果で上書きしないために使う。
    library_gen: u64,
    ai_categorize_in_progress: bool,
    ai_categorize_progress: (usize, usize),
    editing_channel_category: Option<(String, String, String)>,
    /// この起動中に解除したチャンネル。先に始まった一覧の取得で戻さない。
    unsubscribed: HashSet<String>,
    /// 登録解除の確認中（チャンネル ID, 名前, params）。
    confirm_unsubscribe: Option<(String, String, Option<String>)>,
    /// サムネイルを拡大している動画の ID。
    enlarged_thumbnail: Option<String>,
    category_editor: CategoryEditor,

    // Playback state (single mpv engine shared across tabs)
    stream_resolver: Arc<FastStreamResolver>,
    stream_cache: HashMap<String, (ResolvedStream, Instant)>,
    stream_inflight: HashSet<String>,
    pending_start_secs: HashMap<String, f64>,
    hover_candidate: Option<(String, Instant)>,
    active_video_id: Option<String>,
    active_watch_tab_id: Option<u64>,
    stream_seq: u64,
    stream_loading: bool,
    stream_error: Option<String>,
    last_player_error_seen: Option<String>,
    resolved_stream: Option<ResolvedStream>,
    current_quality: u32,
    subtitles_on: bool,
    playback_queue: Vec<VideoSummary>,
    /// 次の再生がリストや「次へ」からで、キューを引き継ぐ。
    play_from_queue: bool,
    /// 裏で開いて、まだ再生していない動画のタブ。
    pending_tabs: HashSet<u64>,
    /// 前のフレームで表示していたタブ。切り替えを見つける。
    shown_tab_id: Option<u64>,
    /// もう1本の再生枠。
    back: PlaySlot,
    /// 裏の枠の小窓で押した操作。枠を入れ替えて処理する。
    back_actions: Vec<UiAction>,
    theater_mode: bool,
    /// 右の「関連動画」ペイン。起動時は閉じている。
    related_open: bool,
    fullscreen_mode: bool,
    mini_player_pinned: bool,
    /// 左ペインを開いている間に星を外したチャンネル。行が急に消えないように残す。
    unstarred_kept: std::collections::HashSet<String>,
    page_cache: PageCache,
    last_progress_saved_at: Instant,
    last_watchtime_ping_at: Instant,
    playback_started_sent: bool,
    play_timing: Option<PlayTiming>,

    // Per-video local notes & drafts
    note_drafts: HashMap<String, String>,
    notes_cache: HashMap<String, Vec<VideoNote>>,

    mylists: crate::ui::mylists::MyLists,

    // MediaPlayer bridge view cache
    mp_dir_display: String,
    mp_playlists: Vec<MediaPlayerPlaylistView>,
    mp_selected_playlist_id: Option<String>,
    mp_error: Option<String>,
    transfer_queue: Vec<PlayerTransferItem>,

    // Background / IPC
    bg_tx: BgSender,
    bg_rx: Receiver<BgEvent>,
    ipc_rx: Receiver<IpcCommand>,

    // Toast & timing
    toast_msg: Option<(String, bool, Instant)>,
    window_bounds: WindowBounds,
    window_bounds_dirty: bool,
    last_window_save_at: Instant,
    progress_saving: Arc<AtomicBool>,
    sleep_inhibitor: SleepInhibitor,
    login_in_progress: bool,
    keep_alive: KeepAlive,
    refresh_in_progress: bool,
    /// ログイン・ログアウトのたびに増やし、古い更新の結果を捨てる。
    auth_epoch: u64,
    /// 操作が終わったら保存する設定がある。
    settings_dirty: bool,
}

impl YoutubeBrowserApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        data_dir: PathBuf,
        db: Arc<Mutex<BrowserDb>>,
        initial_nav: Option<NavTarget>,
        ipc_rx: Receiver<IpcCommand>,
    ) -> Self {
        setup_fonts_and_style(&cc.egui_ctx);

        let (settings, subscribed_channels, watch_later_ids, transfer_queue, db_path) = {
            let guard = db.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.load_settings(),
                guard.list_subscriptions().unwrap_or_default(),
                guard.watch_later_ids(),
                guard.list_pending_transfers().unwrap_or_default(),
                guard.path().to_path_buf(),
            )
        };
        std::thread::spawn(move || {
            BrowserDb::run_daily_backup(&db_path);
        });

        let session = load_session(&data_dir);
        let innertube = Arc::new(InnerTubeClient::new(session.clone()));
        let job = ChildJobObject::new().map(Arc::new);
        let stream_resolver = Arc::new(FastStreamResolver::new(
            innertube.clone(),
            data_dir.clone(),
            job.clone(),
        ));
        {
            let warmup_resolver = stream_resolver.clone();
            std::thread::spawn(move || {
                warmup_resolver.warmup();
            });
        }
        let player = MpvPlayer::new(cc);
        let back_player = MpvPlayer::new(cc);
        player.set_volume((settings.default_volume * 100.0) as f64);
        player.set_speed(settings.default_speed);
        player.set_readahead(settings.readahead_secs, settings.readahead_batch);
        player.set_muted(settings.muted);
        player.set_caption_style(settings.caption_scale, &settings.caption_color, settings.caption_background);

        let thumbs = ThumbnailCache::new(cc.egui_ctx.clone());
        let (bg_tx, bg_rx) = channel();
        let bg_tx = BgSender { tx: bg_tx, ctx: cc.egui_ctx.clone() };

        let mut settings = settings;
        let resume_video = std::mem::take(&mut settings.resume_video);
        let start_target = start_target(initial_nav, resume_video);
        let initial_tab = BrowserTab::new(1, start_target.clone());

        let window_bounds = load_window_bounds(&data_dir);
        let theater_mode = settings.theater_mode;
        let subtitles_on = settings.subtitles_on;

        let quality = settings.preferred_quality_height;
        let mut app = Self {
            data_dir: data_dir.clone(),
            db,
            innertube,
            job,
            player,
            player_status: PlayerStatus::default(),
            thumbs,
            session,
            account_profile: AccountProfile::default(),
            sidebar_open: settings.sidebar_open,
            temp_videos: Vec::new(),
            temp_selection: TempSelection::default(),
            connect: ConnectState::default(),
            current_quality: settings.preferred_quality_height,
            settings_draft: settings.clone(),
            settings,
            show_settings_modal: false,
            settings_tab: SettingsTab::default(),
            stroke: None,
            ai_show_api_key: false,
            ai_clis: crate::ai_cli::installed(),
            ai_test_running: false,
            ai_models: None,
            ai_models_loading: false,
            incognito_session: false,
            tabs: vec![initial_tab],
            active_tab_idx: 0,
            closed_tabs: Vec::new(),
            next_tab_id: 2,
            next_load_seq: 1,
            omnibox_text: start_target.display_url(),
            omnibox_focused: false,
            request_omnibox_focus: false,
            last_suggest_query: String::new(),
            last_suggest_at: Instant::now(),
            suggestions: Vec::new(),
            sidebar_channel_filter: String::new(),
            sidebar_selected_category: None,
            sub_feed_category_filter: None,
            subscribed_channels,
            watch_later_ids,
            library: Library::default(),
            watch_later: Vec::new(),
            bookmark_target: Target::default(),
            library_syncing: false,
            library_gen: 0,
            ai_categorize_in_progress: false,
            ai_categorize_progress: (0, 0),
            editing_channel_category: None,
            confirm_unsubscribe: None,
            enlarged_thumbnail: None,
            unsubscribed: HashSet::new(),
            category_editor: CategoryEditor::default(),
            stream_resolver,
            stream_cache: HashMap::new(),
            stream_inflight: HashSet::new(),
            pending_start_secs: HashMap::new(),
            hover_candidate: None,
            active_video_id: None,
            active_watch_tab_id: None,
            stream_seq: 0,
            stream_loading: false,
            stream_error: None,
            last_player_error_seen: None,
            resolved_stream: None,
            subtitles_on,
            playback_queue: Vec::new(),
            play_from_queue: false,
            pending_tabs: HashSet::new(),
            shown_tab_id: None,
            back: PlaySlot::new(back_player, quality),
            back_actions: Vec::new(),
            mylists: crate::ui::mylists::MyLists::new(data_dir.join("playlists"), cc.egui_ctx.clone()),
            theater_mode,
            related_open: false,
            fullscreen_mode: false,
            mini_player_pinned: false,
            unstarred_kept: Default::default(),
            page_cache: Default::default(),
            last_progress_saved_at: Instant::now(),
            last_watchtime_ping_at: Instant::now(),
            playback_started_sent: false,
            play_timing: None,
            note_drafts: HashMap::new(),
            notes_cache: HashMap::new(),
            mp_dir_display: String::new(),
            mp_playlists: Vec::new(),
            mp_selected_playlist_id: None,
            mp_error: None,
            transfer_queue,
            bg_tx,
            bg_rx,
            ipc_rx,
            toast_msg: None,
            window_bounds,
            window_bounds_dirty: false,
            last_window_save_at: Instant::now(),
            progress_saving: Arc::new(AtomicBool::new(false)),
            sleep_inhibitor: SleepInhibitor::new(),
            login_in_progress: false,
            keep_alive: KeepAlive::after_startup(Instant::now()),
            refresh_in_progress: false,
            auth_epoch: 0,
            settings_dirty: false,
        };

        app.load_tab_target(0, start_target, false);
        if app.session.is_logged_in() {
            app.library = lock_db(&app.db).load_library();
        }
        app.refresh_watch_later_ids();
        if app.session.is_logged_in() {
            app.refresh_account_and_guide();
        }
        app.refresh_mediaplayer_view();
        app.refresh_temp();
        let web = app.web_backend(app.settings.write_method);
        app.mylists.use_backend(web);
        app
    }

    fn show_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.toast_msg = Some((msg.into(), is_err, Instant::now()));
    }

    fn refresh_watch_later_ids(&mut self) {
        let guard = lock_db(&self.db);
        self.watch_later_ids = guard.watch_later_ids();
        self.watch_later = guard.list_watch_later("").unwrap_or_default();
    }

    /// ブックマーク・後で見る・保存した再生リストを、YouTube から読み直す。
    fn sync_library(&mut self) {
        if self.library_syncing || !self.session.is_logged_in() {
            return;
        }
        self.library_syncing = true;
        let (client, target, tx) =
            (self.innertube.clone(), self.bookmark_target.clone(), self.bg_tx.clone());
        let (epoch, generation) = (self.auth_epoch, self.library_gen);
        std::thread::spawn(move || {
            let result = bookmarks::sync(&client, &target);
            let _ = tx.send(BgEvent::LibrarySynced { epoch, generation, result });
        });
    }

    /// YouTube への書き込みを裏で行う。失敗したら読み直して、表示を実際の状態に戻す。
    fn write_library(
        &mut self,
        done: &'static str,
        job: impl FnOnce(Arc<InnerTubeClient>, Target) -> Result<(), String> + Send + 'static,
    ) {
        self.library_gen += 1;
        let _ = lock_db(&self.db).save_library(&self.library);
        let (client, target, tx) =
            (self.innertube.clone(), self.bookmark_target.clone(), self.bg_tx.clone());
        std::thread::spawn(move || {
            let result = job(client, target).map(|()| done);
            let _ = tx.send(BgEvent::LibraryWritten(result));
        });
    }

    fn refresh_temp(&mut self) {
        let res = lock_db(&self.db).list_temp();
        match res {
            Ok(list) => self.temp_videos = list,
            Err(e) => self.show_toast(e.to_string(), true),
        }
    }

    /// 左ペインの開閉とタブを切り替えて、次回起動用に保存する。
    fn render_library(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let event = library_tab(
            ui,
            &mut self.thumbs,
            &self.library,
            &self.watch_later,
            self.library_syncing,
            self.session.is_logged_in(),
        );
        match event {
            None => {}
            Some(LibraryEvent::Sync) => self.sync_library(),
            Some(LibraryEvent::Play(v, new_tab)) => {
                actions.push(UiAction::PlayVideoFromContext(v, new_tab));
            }
            Some(LibraryEvent::RemoveBookmark(v)) => actions.push(UiAction::ToggleBookmark(v)),
            Some(LibraryEvent::RemoveWatchLater(v)) => actions.push(UiAction::ToggleWatchLater(v)),
            Some(LibraryEvent::OpenPlaylist(p)) => {
                actions.push(UiAction::NavigateCurrent(NavTarget::Playlist {
                    playlist_id: p.playlist_id,
                    title: p.title,
                }));
            }
            Some(LibraryEvent::Unsave(playlist)) => {
                actions.push(UiAction::SetPlaylistSaved { playlist, save: false });
            }
        }
    }

    fn set_left_pane(&mut self, open: bool, tab: LeftTab) {
        if !open || tab != self.settings.left_tab {
            self.unstarred_kept.clear();
        }
        self.sidebar_open = open;
        self.settings.sidebar_open = open;
        self.settings.left_tab = tab;
        let _ = lock_db(&self.db).save_settings(&self.settings);
        if open && tab == LeftTab::Bookmarks {
            self.sync_library();
        }
    }

    fn refresh_mediaplayer_view(&mut self) {
        {
            let guard = lock_db(&self.db);
            if let Ok(q) = guard.list_pending_transfers() {
                self.transfer_queue = q;
            }
        }
        let dir_setting = self.settings.media_player_dir.clone();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let res = load_mediaplayer_playlists(&dir_setting);
            let _ = tx.send(BgEvent::MediaPlayerPlaylistsLoaded(res));
        });
    }

    fn refresh_account_and_guide(&mut self) {
        self.sync_library();
        let client = self.innertube.clone();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let prof = client.fetch_account_profile().map_err(|e| e.to_string());
            let _ = tx.send(BgEvent::AccountLoaded(prof));
            let guide = client.fetch_guide_channels().map_err(|e| e.to_string());
            let _ = tx.send(BgEvent::GuideLoaded(guide));
        });
    }

    fn load_tab_target(&mut self, tab_idx: usize, target: NavTarget, push_history: bool) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        self.next_load_seq += 1;
        let seq = self.next_load_seq;

        let tab = &mut self.tabs[tab_idx];
        if push_history {
            tab.push_target(target.clone());
        } else {
            tab.current = target.clone();
        }
        tab.title = target.default_title();
        tab.load_seq = seq;
        tab.empty_continuation_streak = 0;
        tab.auto_load_blocked_token = None;
        let cached = self.page_cache.get(&target, &member_ids(&self.subscribed_channels, &target), Instant::now());
        let restored = cached.is_some();
        tab.page = cached.unwrap_or_else(|| TabPage::placeholder_for(&target));
        if restored {
            // 覚えていた分をそのまま出す。視聴の進み具合だけ今のものにする
            if let TabPage::Home { videos, .. }
            | TabPage::Subscriptions { videos, .. }
            | TabPage::Search { videos, .. }
            | TabPage::Channel { videos, .. }
            | TabPage::CategoryFeed { videos, .. } = &mut tab.page
            {
                lock_db(&self.db).annotate_progress(videos);
            }
            if let TabPage::Channel { title, .. } = &tab.page {
                tab.title = title.clone();
            }
        }
        let tab_id = tab.id;

        if tab_idx == self.active_tab_idx {
            self.omnibox_text = target.display_url();
        }

        // Watch画面ならプレイヤー起動・ノート読み込み
        if let NavTarget::Watch {
            ref video_id,
            start_secs,
        } = target
        {
            let active_id = self.tabs.get(self.active_tab_idx).map_or(tab_id, |t| t.id);
            if starts_now(tab_id, active_id, self.active_watch_tab_id) {
                self.pending_tabs.remove(&tab_id);
                self.start_video_playback(video_id.clone(), tab_id, start_secs);
            } else {
                self.pending_tabs.insert(tab_id);
            }
            let guard = lock_db(&self.db);
            if let Ok(notes) = guard.list_video_notes(video_id) {
                self.notes_cache.insert(video_id.clone(), notes);
            }
        }

        if restored {
            return;
        }

        // 即座に返せるローカルページ (MediaPlayerPlaylists)
        if matches!(target, NavTarget::MediaPlayerPlaylists) {
            self.refresh_mediaplayer_view();
            let tab = &mut self.tabs[tab_idx];
            tab.page = TabPage::MediaPlayerPlaylists {
                lists: self.mp_playlists.clone(),
                selected_id: self.mp_selected_playlist_id.clone(),
                error: self.mp_error.clone(),
            };
            return;
        }

        let client = self.innertube.clone();
        let db = self.db.clone();
        let tx = self.bg_tx.clone();
        let logged_in = self.session.is_logged_in();
        let members = match &target {
            NavTarget::CategoryFeed { path } => category_feed::members(&self.subscribed_channels, path),
            _ => Vec::new(),
        };

        std::thread::spawn(move || {
            let res: Result<PagePayload, String> = match target {
                NavTarget::Home {
                    category_params,
                    category_title: _,
                } => client
                    .fetch_home(category_params.as_deref(), None)
                    .map(|mut f| {
                        lock_db(&db).annotate_progress(&mut f.videos);
                        PagePayload::Home(f)
                    })
                    .map_err(|e| e.to_string()),

                NavTarget::Subscriptions => client
                    .fetch_subscriptions_feed(None)
                    .map(|mut f| {
                        lock_db(&db).annotate_progress(&mut f.videos);
                        PagePayload::Subscriptions(f)
                    })
                    .map_err(|e| e.to_string()),

                NavTarget::CategoryFeed { path } => {
                    category_feed::fetch(&members).map(|(mut videos, failed)| {
                        lock_db(&db).annotate_progress(&mut videos);
                        let channels = members.len();
                        // 長さの取得は後回しにして、先に一覧を出す
                        let early = PagePayload::CategoryFeed {
                            path: path.clone(),
                            videos: videos.clone(),
                            channels,
                            failed,
                            partial: true,
                        };
                        let _ = tx.send(BgEvent::PageLoaded { tab_id, seq, result: Ok(early) });
                        category_feed::fill_durations(&client, &mut videos);
                        PagePayload::CategoryFeed { path, videos, channels, failed, partial: false }
                    })
                }

                NavTarget::History => {
                    let local = lock_db(&db)
                        .query_history("", false, 200)
                        .map_err(|e| e.to_string());
                    local.map(PagePayload::LocalHistory)
                }

                NavTarget::WatchLater => {
                    if logged_in {
                        match bookmarks::all_videos(&client, "WL") {
                            Ok(videos) => {
                                let mut feed = FeedPage { videos, ..Default::default() };
                                {
                                    let mut guard = lock_db(&db);
                                    let _ = guard.replace_watch_later_from_remote(&feed.videos);
                                    if let Ok(local) = guard.list_watch_later("") {
                                        let existing: HashSet<String> =
                                            feed.videos.iter().map(|v| v.video_id.clone()).collect();
                                        for lv in local {
                                            if !existing.contains(&lv.video_id) {
                                                feed.videos.push(lv);
                                            }
                                        }
                                    }
                                    guard.annotate_progress(&mut feed.videos);
                                }
                                Ok(PagePayload::WatchLater {
                                    items: feed.videos,
                                    continuation: feed.continuation,
                                })
                            }
                            Err(_) => {
                                let guard = lock_db(&db);
                                guard
                                    .list_watch_later("")
                                    .map(|mut items| {
                                        guard.annotate_progress(&mut items);
                                        PagePayload::WatchLater {
                                            items,
                                            continuation: None,
                                        }
                                    })
                                    .map_err(|e| e.to_string())
                            }
                        }
                    } else {
                        let guard = lock_db(&db);
                        guard
                            .list_watch_later("")
                            .map(|mut items| {
                                guard.annotate_progress(&mut items);
                                PagePayload::WatchLater {
                                    items,
                                    continuation: None,
                                }
                            })
                            .map_err(|e| e.to_string())
                    }
                }

                NavTarget::Liked => client
                    .fetch_playlist("LL", None)
                    .map(|mut f| {
                        lock_db(&db).annotate_progress(&mut f.videos);
                        PagePayload::Liked(f)
                    })
                    .map_err(|e| e.to_string()),

                NavTarget::Playlists => client
                    .fetch_playlists()
                    .map(PagePayload::Playlists)
                    .map_err(|e| e.to_string()),

                NavTarget::Playlist { playlist_id, title } => client
                    .fetch_playlist(&playlist_id, None)
                    .map(|mut f| {
                        lock_db(&db).annotate_progress(&mut f.videos);
                        PagePayload::PlaylistDetail {
                            playlist_id,
                            title,
                            feed: f,
                        }
                    })
                    .map_err(|e| e.to_string()),

                NavTarget::Search { query } => {
                    let _ = lock_db(&db).record_search_query(&query);
                    client
                        .search(&query, None)
                        .map(|mut f| {
                            lock_db(&db).annotate_progress(&mut f.videos);
                            PagePayload::Search { query, feed: f }
                        })
                        .map_err(|e| e.to_string())
                }

                NavTarget::Channel { channel_id, .. } => client
                    .fetch_channel(&channel_id, ChannelTab::Videos, None)
                    .map(|mut d| {
                        lock_db(&db).annotate_progress(&mut d.videos);
                        PagePayload::Channel {
                            tab: ChannelTab::Videos,
                            data: d,
                        }
                    })
                    .map_err(|e| e.to_string()),

                NavTarget::Watch { video_id, .. } => client
                    .fetch_watch(&video_id)
                    .map(|mut d| {
                        // 初期コメントと投稿用パラメータも同時に取得
                        if d.comments.is_empty() {
                            if let Some(tok) = d.comments_continuation.clone() {
                                if let Ok((comments, next_cont, create_params)) =
                                    client.fetch_comments(&tok)
                                {
                                    d.comments = comments;
                                    d.comments_continuation = next_cont;
                                    if create_params.is_some() {
                                        d.comment_create_params = create_params;
                                    }
                                }
                            }
                        }
                        lock_db(&db).annotate_progress(&mut d.related);
                        PagePayload::Watch(d)
                    })
                    .map_err(|e| e.to_string()),

                NavTarget::MediaPlayerPlaylists => unreachable!(),
            };

            let _ = tx.send(BgEvent::PageLoaded {
                tab_id,
                seq,
                result: res,
            });
        });
    }

    fn spawn_load_more_for_tab(&mut self, tab_idx: usize) {
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return;
        };
        if tab.page.is_loading() {
            return;
        }
        let tab_id = tab.id;
        let seq = tab.load_seq;
        let req = match &tab.page {
            TabPage::Home {
                continuation: Some(c),
                ..
            } => Some(("home", String::new(), ChannelTab::Videos, c.clone())),
            TabPage::Subscriptions {
                continuation: Some(c),
                ..
            } => Some(("subs", String::new(), ChannelTab::Videos, c.clone())),
            TabPage::WatchLater {
                continuation: Some(c),
                ..
            } => Some(("playlist", "WL".to_string(), ChannelTab::Videos, c.clone())),
            TabPage::Liked {
                continuation: Some(c),
                ..
            } => Some(("playlist", "LL".to_string(), ChannelTab::Videos, c.clone())),
            TabPage::PlaylistDetail {
                playlist_id,
                continuation: Some(c),
                ..
            } => Some((
                "playlist",
                playlist_id.clone(),
                ChannelTab::Videos,
                c.clone(),
            )),
            TabPage::Search {
                query,
                continuation: Some(c),
                ..
            } => Some(("search", query.clone(), ChannelTab::Videos, c.clone())),
            TabPage::Channel {
                channel_id,
                active_tab,
                continuation: Some(c),
                ..
            } => Some(("channel", channel_id.clone(), *active_tab, c.clone())),
            TabPage::History {
                show_remote: true,
                continuation: Some(c),
                ..
            } => Some(("history", String::new(), ChannelTab::Videos, c.clone())),
            _ => None,
        };
        if let Some((kind, arg, ch_tab, cont)) = req {
            tab.page.set_loading(true);
            let client = self.innertube.clone();
            let tx = self.bg_tx.clone();
            std::thread::spawn(move || {
                let res = match kind {
                    "home" => client.fetch_home(None, Some(&cont)),
                    "subs" => client.fetch_subscriptions_feed(Some(&cont)),
                    "playlist" => client.fetch_playlist(&arg, Some(&cont)),
                    "search" => client.search(&arg, Some(&cont)),
                    "history" => client.fetch_history(Some(&cont)),
                    "channel" => client
                        .fetch_channel(&arg, ch_tab, Some(&cont))
                        .map(|d| FeedPage {
                            videos: d.videos,
                            channels: Vec::new(),
                            playlists: d.playlists,
                            posts: d.posts,
                            chips: Vec::new(),
                            continuation: d.continuation,
                        }),
                    _ => unreachable!(),
                }
                .map_err(|e| e.to_string());
                let _ = tx.send(BgEvent::ContinuationLoaded {
                    tab_id,
                    seq,
                    sent_token: cont,
                    result: res,
                });
            });
        }
    }

    fn apply_resolved_stream(
        &mut self,
        video_id: &str,
        stream: ResolvedStream,
        explicit_start: Option<f64>,
    ) {
        // 低画質しかない動画の後も、選んだ画質に戻るよう、設定の値から選ぶ。
        let picked = stream.pick_quality(self.settings.preferred_quality_height).cloned();
        let sub_url = if self.subtitles_on {
            preferred_subtitle(&stream.subtitles, &self.settings.subtitle_lang)
        } else {
            None
        };
        let start = explicit_start.or_else(|| {
            lock_db(&self.db)
                .get_resume_position(video_id)
                .map(|s| s as f64)
        });
        if let Some(timing) = &mut self.play_timing {
            timing.ready_ms = Some(timing.clicked.elapsed().as_millis());
            timing.from = start.unwrap_or(0.0).max(0.0);
        }
        if let Some(q) = picked {
            self.current_quality = q.height;
            self.player.load_stream(
                &q.video_url,
                q.audio_url.as_deref(),
                sub_url.as_deref(),
                start,
            );
            self.player.set_sub_visibility(self.subtitles_on);
        }
        self.resolved_stream = Some(stream);
        self.stream_loading = false;
        self.stream_error = None;
        self.last_player_error_seen = None;
    }

    fn cache_resolved_stream(&mut self, video_id: &str, stream: ResolvedStream) {
        const MAX_CACHE: usize = 64;
        if self.stream_cache.len() >= MAX_CACHE && !self.stream_cache.contains_key(video_id) {
            if let Some(oldest_key) = self
                .stream_cache
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.stream_cache.remove(&oldest_key);
            }
        }
        self.stream_cache
            .insert(video_id.to_string(), (stream, Instant::now()));
    }

    fn get_cached_stream(&mut self, video_id: &str) -> Option<ResolvedStream> {
        const TTL: Duration = Duration::from_secs(2 * 60 * 60);
        if let Some((stream, ts)) = self.stream_cache.get(video_id) {
            if ts.elapsed() < TTL {
                return Some(stream.clone());
            }
        }
        self.stream_cache.remove(video_id);
        None
    }

    fn prefetch_video_stream(&mut self, video_id: &str) {
        if video_id.is_empty()
            || self.active_video_id.as_deref() == Some(video_id)
            || self.stream_inflight.contains(video_id)
            || self.stream_inflight.len() >= 2
            || self.get_cached_stream(video_id).is_some()
        {
            return;
        }
        let vid = video_id.to_string();
        self.stream_inflight.insert(vid.clone());
        let resolver = self.stream_resolver.clone();
        let tx = self.bg_tx.clone();
        let height = self.settings.preferred_quality_height;
        std::thread::spawn(move || {
            let result = resolver.resolve(&vid);
            let stream = result.as_ref().ok().cloned();
            let _ = tx.send(BgEvent::StreamResolved {
                video_id: vid,
                seq: 0,
                result,
            });
            // 結果を渡してから温める（待たせない）
            if let Some(stream) = stream {
                resolver.warm(&stream, height);
            }
        });
    }

    fn start_video_playback(
        &mut self,
        video_id: String,
        watch_tab_id: u64,
        start_secs: Option<f64>,
    ) {
        let from_queue = std::mem::take(&mut self.play_from_queue);
        // 選んだリストは、枠を替えても一緒に移す。
        let queued = from_queue.then(|| std::mem::take(&mut self.playback_queue));
        let slot = choose_slot(
            watch_tab_id,
            &video_id,
            slot_use(self.active_watch_tab_id, &self.active_video_id, &self.player_status, self.stream_loading),
            slot_use(self.back.active_watch_tab_id, &self.back.active_video_id, &self.back.player_status, self.back.stream_loading),
        );
        match slot {
            Slot::Front => {}
            Slot::Back => self.swap_slots(),
            Slot::Full => {
                self.stop_all_playback();
                self.show_toast("同時に再生できる動画は2つまでです。上限を超えたため、すべての再生を停止しました", true);
                return;
            }
        }
        if let Some(queue) = queued {
            self.playback_queue = queue;
        }
        self.save_current_position();
        let changed = self.active_video_id.as_deref() != Some(video_id.as_str());
        if drops_queue(changed, from_queue) {
            // 前のリストや、前の動画の関連から作ったキューは使わない。
            self.playback_queue = self
                .find_watch_details(&video_id)
                .map(|d| d.related.iter().take(15).cloned().collect())
                .unwrap_or_default();
        }
        if self.active_video_id.as_deref() == Some(video_id.as_str())
            && (self.stream_loading || self.resolved_stream.is_some())
        {
            self.active_watch_tab_id = Some(watch_tab_id);
            if let Some(s) = start_secs {
                if self.resolved_stream.is_some() {
                    self.player.seek_absolute(s);
                } else {
                    self.pending_start_secs.insert(video_id, s);
                }
            }
            return;
        }

        self.active_video_id = Some(video_id.clone());
        self.active_watch_tab_id = Some(watch_tab_id);
        self.stream_seq += 1;
        let seq = self.stream_seq;
        self.stream_error = None;
        self.last_player_error_seen = None;
        self.resolved_stream = None;
        // 取得を待つあいだ、前の動画が鳴り続けないようにする。
        self.player.stop();
        self.playback_started_sent = false;
        self.play_timing = Some(PlayTiming { clicked: Instant::now(), ready_ms: None, from: 0.0 });
        playback_log::write(
            &self.data_dir,
            &format!("{video_id} 再生の指示 / 先読み {}", if self.stream_cache.contains_key(&video_id) { "済み" } else { "なし" }),
        );
        self.last_progress_saved_at = Instant::now();
        self.last_watchtime_ping_at = Instant::now();

        let resume = start_secs.or_else(|| {
            lock_db(&self.db)
                .get_resume_position(&video_id)
                .map(|s| s as f64)
        });
        if let Some(r) = resume {
            self.player_status.position_secs = r;
        }

        // キャッシュ命中時は 0ms で即座に再生開始
        if let Some(cached) = self.get_cached_stream(&video_id) {
            self.pending_start_secs.remove(&video_id);
            self.apply_resolved_stream(&video_id, cached, start_secs);
            return;
        }

        if let Some(s) = start_secs {
            self.pending_start_secs.insert(video_id.clone(), s);
        } else {
            self.pending_start_secs.remove(&video_id);
        }

        self.stream_loading = true;
        // 先読み実行中またはA->B->A復帰時は重複起動せず結果を待つ
        if self.stream_inflight.contains(&video_id) {
            return;
        }
        self.stream_inflight.insert(video_id.clone());

        let resolver = self.stream_resolver.clone();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let result = resolver.resolve(&video_id);
            let _ = tx.send(BgEvent::StreamResolved {
                video_id,
                seq,
                result,
            });
        });
    }

    /// いま再生している位置を残す。閉じる・止める・別の動画へ移る直前に呼ぶ。
    fn save_current_position(&self) {
        if let Some(vid) = &self.active_video_id
            && !self.incognito_session
            && position_is_current(self.resolved_stream.is_some(), self.stream_loading)
        {
            let _ = lock_db(&self.db).update_watch_progress(
                vid,
                self.player_status.position_secs.max(0.0) as u64,
                self.player_status.duration_secs.max(0.0) as u64,
            );
        }
    }

    fn stop_playback(&mut self) {
        self.save_current_position();
        self.player.stop();
        self.active_video_id = None;
        self.active_watch_tab_id = None;
        self.resolved_stream = None;
        self.stream_loading = false;
        self.stream_error = None;
        self.mini_player_pinned = false;
    }

    fn swap_slots(&mut self) {
        use std::mem::swap;
        swap(&mut self.player, &mut self.back.player);
        swap(&mut self.player_status, &mut self.back.player_status);
        swap(&mut self.active_video_id, &mut self.back.active_video_id);
        swap(&mut self.active_watch_tab_id, &mut self.back.active_watch_tab_id);
        swap(&mut self.stream_loading, &mut self.back.stream_loading);
        swap(&mut self.stream_error, &mut self.back.stream_error);
        swap(&mut self.last_player_error_seen, &mut self.back.last_player_error_seen);
        swap(&mut self.resolved_stream, &mut self.back.resolved_stream);
        swap(&mut self.current_quality, &mut self.back.current_quality);
        swap(&mut self.playback_queue, &mut self.back.playback_queue);
        swap(&mut self.playback_started_sent, &mut self.back.playback_started_sent);
        swap(&mut self.play_timing, &mut self.back.play_timing);
        swap(&mut self.last_progress_saved_at, &mut self.back.last_progress_saved_at);
        swap(&mut self.last_watchtime_ping_at, &mut self.back.last_watchtime_ping_at);
        swap(&mut self.mini_player_pinned, &mut self.back.mini_player_pinned);
    }

    fn stop_all_playback(&mut self) {
        self.stop_playback();
        self.swap_slots();
        self.stop_playback();
        self.swap_slots();
    }

    /// そのタブが使っている枠だけを止める。
    fn stop_tab_playback(&mut self, tab_id: u64) {
        if self.active_watch_tab_id == Some(tab_id) {
            self.stop_playback();
        } else if self.back.active_watch_tab_id == Some(tab_id) {
            self.swap_slots();
            self.stop_playback();
            self.swap_slots();
        }
    }

    /// ホームや区分の新着一覧へ移ったら、ミニプレイヤーで流し続けずに止める。
    fn stop_playback_if_home(&mut self) {
        if matches!(
            self.tabs[self.active_tab_idx].current,
            NavTarget::Home { .. } | NavTarget::CategoryFeed { .. }
        ) {
            self.stop_tab_playback(self.tabs[self.active_tab_idx].id);
        }
    }

    fn open_new_tab(&mut self, target: NavTarget, switch_to_it: bool) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(BrowserTab::new(id, target.clone()));
        let idx = self.tabs.len() - 1;
        if switch_to_it {
            self.active_tab_idx = idx;
        }
        self.load_tab_target(idx, target, false);
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() <= 1 {
            if let Some(id) = self.tabs.first().map(|t| t.id) {
                self.stop_tab_playback(id);
            }
            self.load_tab_target(
                0,
                NavTarget::Home {
                    category_params: None,
                    category_title: None,
                },
                false,
            );
            return;
        }
        let removed = self.tabs.remove(idx);
        self.stop_tab_playback(removed.id);
        self.closed_tabs.push(removed);
        if self.closed_tabs.len() > 20 {
            self.closed_tabs.remove(0);
        }
        if self.active_tab_idx >= self.tabs.len() {
            self.active_tab_idx = self.tabs.len() - 1;
        } else if idx < self.active_tab_idx {
            self.active_tab_idx -= 1;
        }
        self.omnibox_text = self.tabs[self.active_tab_idx].current.display_url();
    }

    fn handle_ipc(&mut self, ctx: &egui::Context) {
        while let Ok(cmd) = self.ipc_rx.try_recv() {
            bring_current_process_to_front();
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            match cmd {
                IpcCommand::Focus => {}
                IpcCommand::OpenInput(input) => {
                    let target = parse_youtube_input(&input);
                    self.open_new_tab(target, true);
                }
            }
        }
    }

    fn poll_bg_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.bg_rx.try_recv() {
            match ev {
                BgEvent::PageLoaded {
                    tab_id,
                    seq,
                    result,
                } => {
                    let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else {
                        continue;
                    };
                    if tab.load_seq != seq {
                        continue;
                    }
                    let mut cacheable_now = true;
                    match result {
                        Ok(payload) => match payload {
                            PagePayload::Home(f) => {
                                tab.title = if let NavTarget::Home {
                                    category_title: Some(ct),
                                    ..
                                } = &tab.current
                                {
                                    ct.clone()
                                } else {
                                    "ホーム".to_string()
                                };
                                tab.page = TabPage::Home {
                                    videos: f.videos,
                                    chips: f.chips,
                                    continuation: f.continuation,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::Subscriptions(f) => {
                                tab.title = "登録チャンネル".to_string();
                                tab.page = TabPage::Subscriptions {
                                    videos: f.videos,
                                    continuation: f.continuation,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::CategoryFeed { path, videos, channels, failed, partial } => {
                                cacheable_now = !partial;
                                tab.title = NavTarget::CategoryFeed { path: path.clone() }.default_title();
                                tab.page = TabPage::CategoryFeed {
                                    path,
                                    videos,
                                    channels,
                                    failed,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::LocalHistory(items) => {
                                tab.title = "視聴履歴".to_string();
                                let (search, only_incomplete, remote_items, cont, show_remote) =
                                    if let TabPage::History {
                                        search,
                                        only_incomplete,
                                        remote_items,
                                        continuation,
                                        show_remote,
                                        ..
                                    } = &tab.page
                                    {
                                        (
                                            search.clone(),
                                            *only_incomplete,
                                            remote_items.clone(),
                                            continuation.clone(),
                                            *show_remote,
                                        )
                                    } else {
                                        (String::new(), false, Vec::new(), None, false)
                                    };
                                tab.page = TabPage::History {
                                    search,
                                    only_incomplete,
                                    local_items: items,
                                    remote_items,
                                    continuation: cont,
                                    show_remote,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::RemoteHistory(f) => {
                                tab.title = "視聴履歴".to_string();
                                if let TabPage::History {
                                    remote_items,
                                    continuation,
                                    loading,
                                    error,
                                    ..
                                } = &mut tab.page
                                {
                                    *remote_items = f.videos;
                                    *continuation = f.continuation;
                                    *loading = false;
                                    *error = None;
                                }
                            }
                            PagePayload::WatchLater {
                                items,
                                continuation,
                            } => {
                                tab.title = "後で見る".to_string();
                                let search = if let TabPage::WatchLater { search, .. } = &tab.page {
                                    search.clone()
                                } else {
                                    String::new()
                                };
                                tab.page = TabPage::WatchLater {
                                    search,
                                    items,
                                    continuation,
                                    loading: false,
                                    error: None,
                                };
                                self.refresh_watch_later_ids();
                            }
                            PagePayload::Liked(f) => {
                                tab.title = "高く評価した動画".to_string();
                                tab.page = TabPage::Liked {
                                    items: f.videos,
                                    continuation: f.continuation,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::Playlists(lists) => {
                                tab.title = "再生リスト".to_string();
                                tab.page = TabPage::Playlists {
                                    lists,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::PlaylistDetail {
                                playlist_id,
                                title,
                                feed,
                            } => {
                                let display_title = if title.is_empty() {
                                    playlist_id.clone()
                                } else {
                                    title
                                };
                                tab.title = display_title.clone();
                                tab.page = TabPage::PlaylistDetail {
                                    playlist_id,
                                    title: display_title,
                                    items: feed.videos,
                                    continuation: feed.continuation,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::Search { query, feed } => {
                                tab.title = format!("検索: {query}");
                                tab.page = TabPage::Search {
                                    query,
                                    videos: feed.videos,
                                    channels: feed.channels,
                                    continuation: feed.continuation,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::Channel { tab: ch_tab, data } => {
                                if !data.title.is_empty() {
                                    tab.title = data.title.clone();
                                }
                                tab.page = TabPage::Channel {
                                    channel_id: data.channel_id,
                                    title: data.title,
                                    handle: data.handle,
                                    avatar_url: data.avatar_url,
                                    subscriber_text: data.subscriber_text,
                                    is_subscribed: data.is_subscribed,
                                    subscribe_params: data.subscribe_params,
                                    unsubscribe_params: data.unsubscribe_params,
                                    active_tab: ch_tab,
                                    videos: data.videos,
                                    tabs: data.tabs,
                                    posts: data.posts,
                                    playlists: data.playlists,
                                    continuation: data.continuation,
                                    loading: false,
                                    error: None,
                                };
                            }
                            PagePayload::Watch(d) => {
                                if !d.title.is_empty() {
                                    tab.title = d.title.clone();
                                }
                                if !self.incognito_session && self.settings.sync_google_history {
                                    let summary = VideoSummary {
                                        video_id: d.video_id.clone(),
                                        title: d.title.clone(),
                                        channel: d.channel.clone(),
                                        channel_id: d.channel_id.clone(),
                                        channel_url: d.channel_url.clone(),
                                        duration_secs: d.duration_secs,
                                        duration: d.duration.clone(),
                                        thumbnail_url: d.thumbnail_url.clone(),
                                        source_context: "watch".to_string(),
                                        ..Default::default()
                                    };
                                    let _ = lock_db(&self.db).record_watch_start(&summary, "watch");
                                }
                                if self.playback_queue.is_empty()
                                    && self.active_video_id.as_deref() == Some(d.video_id.as_str())
                                {
                                    self.playback_queue =
                                        d.related.iter().take(15).cloned().collect();
                                }
                                let next_vid = self
                                    .playback_queue
                                    .first()
                                    .map(|v| v.video_id.clone());
                                let vid = d.video_id.clone();
                                tab.page = TabPage::Watch {
                                    video_id: vid,
                                    details: Some(d),
                                    comment_draft: String::new(),
                                    comment_sort_new: false,
                                    description_expanded: false,
                                    related_loading: false,
                                    loading: false,
                                    error: None,
                                };
                                if let Some(nv) = next_vid {
                                    self.prefetch_video_stream(&nv);
                                }
                            }
                        },
                        Err(e) => {
                            tab.page.set_loading(false);
                            tab.page.set_error(Some(e));
                        }
                    }
                    // 途中の処理で self を使うので、タブは引き直す
                    if cacheable_now
                        && let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id)
                    {
                        let members = member_ids(&self.subscribed_channels, &tab.current);
                        self.page_cache.put(&tab.current, members, &tab.page, Instant::now());
                    }
                }

                BgEvent::ContinuationLoaded {
                    tab_id,
                    seq,
                    sent_token,
                    result,
                } => {
                    let Some(tab_idx) = self.tabs.iter().position(|t| t.id == tab_id) else {
                        continue;
                    };
                    if self.tabs[tab_idx].load_seq != seq {
                        continue;
                    }
                    self.tabs[tab_idx].page.set_loading(false);
                    match result {
                        Ok(mut feed) => {
                            lock_db(&self.db).annotate_progress(&mut feed.videos);
                            self.tabs[tab_idx].auto_load_blocked_token = None;
                            let next_cont = feed.continuation.clone();
                            let added_count = match &mut self.tabs[tab_idx].page {
                                TabPage::Home {
                                    videos,
                                    continuation,
                                    ..
                                }
                                | TabPage::Subscriptions {
                                    videos,
                                    continuation,
                                    ..
                                } => {
                                    let added = extend_unique_videos(videos, feed.videos);
                                    *continuation = feed.continuation;
                                    added
                                }
                                TabPage::Search {
                                    videos,
                                    continuation,
                                    ..
                                } => {
                                    let added = extend_unique_videos(videos, feed.videos);
                                    *continuation = feed.continuation;
                                    added
                                }
                                TabPage::Channel {
                                    channel_id,
                                    title,
                                    active_tab,
                                    videos,
                                    posts,
                                    playlists,
                                    continuation,
                                    ..
                                } => {
                                    for v in &mut feed.videos {
                                        if v.channel.is_empty() && !title.is_empty() {
                                            v.channel = title.clone();
                                        }
                                        if v.channel_id.is_empty() && !channel_id.is_empty() {
                                            v.channel_id = channel_id.clone();
                                        }
                                    }
                                    let before = posts.len();
                                    for p in feed.posts {
                                        if !posts.iter().any(|x| x.post_id == p.post_id) {
                                            posts.push(p);
                                        }
                                    }
                                    let added = posts.len() - before
                                        + extend_unique_playlists(playlists, feed.playlists)
                                        + extend_unique_videos(videos, feed.videos);
                                    *continuation = feed.continuation;
                                    added
                                }
                                TabPage::WatchLater {
                                    items,
                                    continuation,
                                    ..
                                }
                                | TabPage::Liked {
                                    items,
                                    continuation,
                                    ..
                                }
                                | TabPage::PlaylistDetail {
                                    items,
                                    continuation,
                                    ..
                                } => {
                                    let added = extend_unique_videos(items, feed.videos);
                                    *continuation = feed.continuation;
                                    added
                                }
                                TabPage::History {
                                    remote_items,
                                    continuation,
                                    ..
                                } => {
                                    let added = extend_unique_videos(remote_items, feed.videos);
                                    *continuation = feed.continuation;
                                    added
                                }
                                _ => 0,
                            };

                            if added_count == 0 {
                                if let Some(ref next_tok) = next_cont {
                                    if next_tok != &sent_token
                                        && self.tabs[tab_idx].empty_continuation_streak < 3
                                    {
                                        self.tabs[tab_idx].empty_continuation_streak += 1;
                                        self.spawn_load_more_for_tab(tab_idx);
                                    }
                                }
                            } else {
                                self.tabs[tab_idx].empty_continuation_streak = 0;
                            }
                            let tab = &self.tabs[tab_idx];
                            self.page_cache.update(&tab.current, &tab.page);
                        }
                        Err(e) => {
                            let failed_tok = self.tabs[tab_idx]
                                .page
                                .continuation_token()
                                .map(|s| s.to_string());
                            self.tabs[tab_idx].auto_load_blocked_token = failed_tok;
                            self.show_toast(e, true);
                        }
                    }
                }

                BgEvent::RelatedLoaded {
                    tab_id,
                    video_id,
                    result,
                } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        if let TabPage::Watch {
                            details: Some(d),
                            related_loading,
                            ..
                        } = &mut tab.page
                        {
                            if d.video_id == video_id {
                                *related_loading = false;
                                match result {
                                    Ok(mut feed) => {
                                        lock_db(&self.db).annotate_progress(&mut feed.videos);
                                        let mut existing: HashSet<String> = d
                                            .related
                                            .iter()
                                            .map(|v| v.video_id.clone())
                                            .collect();
                                        existing.insert(d.video_id.clone());
                                        for v in feed.videos {
                                            if existing.insert(v.video_id.clone()) {
                                                d.related.push(v);
                                            }
                                        }
                                        d.related_continuation = feed.continuation;
                                    }
                                    Err(e) => self.show_toast(e, true),
                                }
                            }
                        }
                    }
                }

                BgEvent::CommentsLoaded {
                    tab_id,
                    video_id,
                    result,
                } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        if let TabPage::Watch {
                            details: Some(d), ..
                        } = &mut tab.page
                        {
                            if d.video_id == video_id {
                                match result {
                                    Ok((more, next_cont, create_params)) => {
                                        d.comments.extend(more);
                                        d.comments_continuation = next_cont;
                                        if create_params.is_some() {
                                            d.comment_create_params = create_params;
                                        }
                                    }
                                    Err(e) => self.show_toast(e, true),
                                }
                            }
                        }
                    }
                }

                BgEvent::StreamResolved {
                    video_id,
                    seq,
                    result,
                } => {
                    self.stream_inflight.remove(&video_id);
                    let pending_start = self.pending_start_secs.remove(&video_id);
                    if let Ok(stream) = &result {
                        self.cache_resolved_stream(&video_id, stream.clone());
                    }
                    let back = self.back.active_video_id.as_deref() == Some(&video_id)
                        && self.active_video_id.as_deref() != Some(&video_id);
                    if back {
                        self.swap_slots();
                    }
                    let is_active = self.active_video_id.as_deref() == Some(&video_id)
                        && (self.stream_seq == seq || self.stream_loading);
                    if is_active {
                        match result {
                            Ok(stream) => self.apply_resolved_stream(&video_id, stream, pending_start),
                            Err(e) => {
                                self.stream_loading = false;
                                self.stream_error = Some(e.clone());
                                self.show_toast(e, true);
                            }
                        }
                    }
                    if back {
                        self.swap_slots();
                    }
                }

                BgEvent::SuggestionsLoaded { query, items } => {
                    if self.omnibox_text.trim() == query {
                        self.suggestions = items;
                    }
                }

                BgEvent::GuideLoaded(res) => match res {
                    Ok(mut channels) => {
                        channels.retain(|c| !self.unsubscribed.contains(&c.channel_id));
                        let mut guard = lock_db(&self.db);
                        let _ = guard.replace_subscriptions(&channels);
                        if let Ok(merged) = guard.list_subscriptions() {
                            self.subscribed_channels = merged;
                        }
                    }
                    Err(e) => self.show_toast(e, true),
                },

                BgEvent::AccountLoaded(res) => {
                    if let Ok(prof) = res {
                        self.account_profile = prof;
                    }
                }

                BgEvent::LibrarySynced { epoch, generation, result } => {
                    self.library_syncing = false;
                    // ログアウト・ログインし直し・手元の変更より前に始めた結果は、捨てて読み直す
                    if epoch != self.auth_epoch || generation != self.library_gen {
                        self.sync_library();
                    } else {
                        match result {
                            Ok((library, watch_later)) => {
                                {
                                    let mut guard = lock_db(&self.db);
                                    let _ = guard.replace_watch_later_from_remote(&watch_later);
                                    let _ = guard.save_library(&library);
                                }
                                self.library = library;
                                self.refresh_watch_later_ids();
                            }
                            Err(e) => self.show_toast(format!("同期できません: {e}"), true),
                        }
                    }
                }
                BgEvent::LibraryWritten(res) => match res {
                    Ok(message) => self.show_toast(message, false),
                    Err(e) => {
                        self.show_toast(e, true);
                        self.sync_library();
                    }
                },

                BgEvent::LoginCompleted(res) => {
                    self.login_in_progress = false;
                    match res {
                        Ok(sess) => {
                            if let Err(e) = save_session(&self.data_dir, &sess) {
                                self.show_toast(e, true);
                            } else {
                                self.auth_epoch += 1;
                                self.keep_alive = KeepAlive::just_logged_in(Instant::now());
                                self.session = sess.clone();
                                self.page_cache.clear();
                                self.innertube.update_session(sess);
                                self.stream_cache.clear();
                                // 別のアカウントに切り替えた場合に備え、前の一覧と保存先は忘れる
                                self.library = Library::default();
                                self.bookmark_target = Target::default();
                                self.show_toast("Googleアカウントでログインしました", false);
                                self.refresh_account_and_guide();
                                let cur = self.tabs[self.active_tab_idx].current.clone();
                                self.load_tab_target(self.active_tab_idx, cur, false);
                            }
                        }
                        Err(e) => self.show_toast(e, true),
                    }
                }

                BgEvent::AiModelsLoaded(provider, res) => {
                    self.ai_models_loading = false;
                    match res {
                        Ok(models) => {
                            self.show_toast(format!("モデルを {} 件読み込みました", models.len()), false);
                            self.ai_models = Some((provider, models));
                        }
                        Err(e) => self.show_toast(format!("モデルを読み込めません: {e}"), true),
                    }
                }
                BgEvent::SubscriptionChanged { channel_id, subscribe, result } => {
                    self.page_cache.clear();
                    match result {
                    Ok(()) => {
                        if subscribe {
                            self.unsubscribed.remove(&channel_id);
                            self.show_toast("チャンネル登録しました", false);
                            self.ask_category(&channel_id);
                            let (client, tx) = (self.innertube.clone(), self.bg_tx.clone());
                            std::thread::spawn(move || {
                                if let Ok(ch) = client.fetch_guide_channels() {
                                    let _ = tx.send(BgEvent::GuideLoaded(Ok(ch)));
                                }
                            });
                        } else {
                            let guard = lock_db(&self.db);
                            let _ = guard.remove_subscription(&channel_id);
                            self.subscribed_channels.retain(|c| c.channel_id != channel_id);
                            drop(guard);
                            self.unsubscribed.insert(channel_id);
                            self.show_toast("チャンネル登録を解除しました", false);
                        }
                    }
                    Err(e) => {
                        self.mark_subscribed(&channel_id, !subscribe);
                        self.show_toast(e, true);
                    }
                }
                }
                BgEvent::AiTested(res) => {
                    self.ai_test_running = false;
                    match res {
                        Ok(()) => self.show_toast("AI が応答しました。分類に使えます", false),
                        Err(e) => self.show_toast(e, true),
                    }
                }

                BgEvent::LoginRefreshed(epoch, res) => {
                    self.refresh_in_progress = false;
                    if epoch != self.auth_epoch {
                        // 更新中にログアウトしていた場合は、残ったものを消す。
                        if !self.session.is_logged_in() {
                            clear_session(&self.data_dir);
                        }
                        continue;
                    }
                    match res {
                        Ok(Some(sess)) => {
                            let was_rejected = self.innertube.session_rejected();
                            if let Err(e) = save_session(&self.data_dir, &sess) {
                                self.show_toast(e, true);
                                continue;
                            }
                            self.session = sess.clone();
                            self.page_cache.clear();
                            self.innertube.update_session(sess);
                            if was_rejected {
                                self.stream_cache.clear();
                                self.show_toast("ログインを更新しました", false);
                                self.refresh_account_and_guide();
                                let cur = self.tabs[self.active_tab_idx].current.clone();
                                self.load_tab_target(self.active_tab_idx, cur, false);
                            }
                        }
                        Ok(None) => {
                            self.keep_alive.stop();
                            self.innertube.mark_session_rejected();
                        }
                        // 通信できないときなど。次の予定でやり直す。
                        Err(e) => eprintln!("login refresh failed: {e}"),
                    }
                }

                BgEvent::ActionFeedback {
                    message,
                    reload_active,
                } => match message {
                    Ok(msg) => {
                        self.show_toast(msg, false);
                        if reload_active {
                            let cur = self.tabs[self.active_tab_idx].current.clone();
                            self.load_tab_target(self.active_tab_idx, cur, false);
                        }
                    }
                    Err(e) => self.show_toast(e, true),
                },

                BgEvent::AiCategorizeProgress { done, total } => {
                    self.ai_categorize_progress = (done, total);
                }

                BgEvent::AiCategorizeBatchSaved(merged) => {
                    self.subscribed_channels = merged;
                }

                BgEvent::AiCategorizeFinished(res) => {
                    self.ai_categorize_in_progress = false;
                    match res {
                        Ok(message) => {
                            if let Ok(merged) = lock_db(&self.db).list_subscriptions() {
                                self.subscribed_channels = merged;
                            }
                            // 結果を木で見せる。
                            self.sidebar_selected_category = None;
                            self.set_left_pane(true, LeftTab::YouTube);
                            self.show_toast(message, false);
                        }
                        Err(e) => self.show_toast(e, true),
                    }
                }

                BgEvent::PlaylistCollected(res) => match res {
                    Ok((title, videos)) => self.mylists.open_import(title, &videos),
                    Err(e) => self.show_toast(e, true),
                },
                BgEvent::MediaPlayerPlaylistsLoaded(res) => {
                    match res {
                        Ok((dir, pls)) => {
                            self.mp_dir_display = dir.display().to_string();
                            if self.mp_selected_playlist_id.is_none()
                                || !pls.iter().any(|p| {
                                    Some(&p.playlist_id) == self.mp_selected_playlist_id.as_ref()
                                })
                            {
                                self.mp_selected_playlist_id =
                                    pls.first().map(|p| p.playlist_id.clone());
                            }
                            self.mp_playlists = pls;
                            self.mp_error = None;
                        }
                        Err(e) => {
                            self.mp_error = Some(e);
                        }
                    }
                    for tab in &mut self.tabs {
                        if let TabPage::MediaPlayerPlaylists {
                            lists,
                            selected_id,
                            error,
                        } = &mut tab.page
                        {
                            *lists = self.mp_playlists.clone();
                            *selected_id = self.mp_selected_playlist_id.clone();
                            *error = self.mp_error.clone();
                        }
                    }
                }
            }
            ctx.request_repaint();
        }
    }

    fn is_playing(&self) -> bool {
        self.active_video_id.is_some()
            && self.player_status.loaded
            && !self.player_status.paused
            && !self.player_status.ended_eof
    }

    fn tick_players(&mut self, ctx: &egui::Context) {
        self.tick_player_sync();
        let mut playing = self.is_playing();
        self.swap_slots();
        self.tick_player_sync();
        playing |= self.is_playing();
        self.swap_slots();
        self.sleep_inhibitor.set_active(playing);
        if playing {
            // 画面の描き直しが無くても、抑止を定期的にかけ直せるようにする
            ctx.request_repaint_after(Duration::from_secs(30));
        }
    }

    fn tick_player_sync(&mut self) {
        self.player_status = self.player.poll_status();
        if let Some(err) = self.player_status.last_error.clone() {
            if self.last_player_error_seen.as_deref() != Some(err.as_str()) {
                self.last_player_error_seen = Some(err.clone());
                if self.stream_error.is_none() {
                    self.stream_error = Some(err.clone());
                }
                self.show_toast(err, true);
                // 失効した URL を持ち続けると、開き直しても同じ URL で失敗する。
                if let Some(vid) = &self.active_video_id {
                    self.stream_cache.remove(vid);
                    self.resolved_stream = None;
                }
            }
        }
        let Some(vid) = self.active_video_id.clone() else {
            return;
        };
        if !position_is_current(self.resolved_stream.is_some(), self.stream_loading) {
            return;
        }

        let tracking = self
            .find_watch_details(&vid)
            .map(|d| {
                (
                    d.playback_tracking_url.clone(),
                    d.watchtime_tracking_url.clone(),
                    d.cpn.clone(),
                )
            });

        if let Some((open_ms, show_ms)) = self.player.take_startup()
            && let Some(timing) = self.play_timing.take()
        {
            let line = format!(
                "{vid} 合計 {}ms / 取得 {}ms / mpv が開くまで {open_ms}ms / 映像が動くまで {show_ms}ms / {}p / 開始位置 {:.0}秒 / デコード {} / 字幕 {}",
                timing.clicked.elapsed().as_millis(),
                timing.ready_ms.unwrap_or(0),
                self.current_quality,
                timing.from,
                self.player.decoder(),
                if self.subtitles_on { "あり" } else { "なし" },
            );
            playback_log::write(&self.data_dir, &line);
        }

        // 再生開始報告 (Google視聴履歴・途中再生の同期)
        if !self.playback_started_sent
            && self.player_status.loaded
            && !self.incognito_session
            && self.settings.sync_google_history
            && self.session.is_logged_in()
        {
            if let Some((Some(pb_url), _, cpn)) = &tracking {
                self.playback_started_sent = true;
                let client = self.innertube.clone();
                let u = pb_url.clone();
                let v = vid.clone();
                let c = cpn.clone();
                std::thread::spawn(move || {
                    client.report_playback(&u, &v, &c, 0.0, false);
                });
            }
        }

        // 5秒ごとにローカルSQLiteへ再生位置保存（UIスレッドでの同期I/Oによるコマ落ちを防ぐため非同期実行）
        if !self.incognito_session && self.last_progress_saved_at.elapsed() >= Duration::from_secs(5)
        {
            self.last_progress_saved_at = Instant::now();
            if self.player_status.position_secs > 1.0
                && !self.progress_saving.swap(true, Ordering::AcqRel)
            {
                let dur = self.player_status.duration_secs.max(0.0) as u64;
                let pos = self.player_status.position_secs.max(0.0) as u64;
                let db = self.db.clone();
                let vid_clone = vid.clone();
                let flag = self.progress_saving.clone();
                std::thread::spawn(move || {
                    if let Ok(guard) = db.lock() {
                        let _ = guard.update_watch_progress(&vid_clone, pos, dur);
                    }
                    flag.store(false, Ordering::Release);
                });
            }
        }

        // 15秒ごとにYouTube Watchtimeレポート
        if !self.incognito_session
            && self.settings.sync_google_history
            && !self.player_status.paused
            && self.player_status.loaded
            && self.session.is_logged_in()
            && self.last_watchtime_ping_at.elapsed() >= Duration::from_secs(15)
        {
            self.last_watchtime_ping_at = Instant::now();
            if let Some((_, Some(wt_url), cpn)) = &tracking {
                let client = self.innertube.clone();
                let u = wt_url.clone();
                let v = vid.clone();
                let c = cpn.clone();
                let pos = self.player_status.position_secs;
                std::thread::spawn(move || {
                    client.report_playback(&u, &v, &c, pos, true);
                });
            }
        }

        // 再生終了時の次動画自動再生
        if self.player_status.ended_eof {
            let dur = self.player_status.duration_secs.max(0.0) as u64;
            if !self.incognito_session && dur > 0 {
                let _ = lock_db(&self.db).update_watch_progress(&vid, dur, dur);
            }
            if self.settings.autoplay_next {
                self.play_next_in_queue();
            }
        }
    }

    fn find_watch_details(&self, video_id: &str) -> Option<&WatchDetails> {
        for tab in &self.tabs {
            if let TabPage::Watch {
                details: Some(d), ..
            } = &tab.page
            {
                if d.video_id == video_id {
                    return Some(d);
                }
            }
        }
        None
    }

    /// 動画のタブを表示したら、そのタブの動画を再生する（裏で開いたタブは最初の再生、
    /// 別の動画を再生したあとに戻ったタブは続きから）。
    fn start_shown_tab(&mut self) {
        let Some(tab) = self.tabs.get(self.active_tab_idx) else {
            return;
        };
        let tab_id = tab.id;
        let changed = self.shown_tab_id.replace(tab_id) != Some(tab_id);
        let pending = self.pending_tabs.remove(&tab_id);
        if !plays_on_show(changed, pending, tab_id, self.active_watch_tab_id) {
            return;
        }
        if let NavTarget::Watch { video_id, start_secs } = tab.current.clone() {
            // 戻ったタブは、URL の開始位置ではなく、見ていた位置から。
            self.start_video_playback(video_id, tab_id, start_secs.filter(|_| pending));
        }
    }

    fn play_next_in_queue(&mut self) {
        let Some(next) = (!self.playback_queue.is_empty()).then(|| self.playback_queue.remove(0))
        else {
            return;
        };
        if let Some(after) = self.playback_queue.first().map(|v| v.video_id.clone()) {
            self.prefetch_video_stream(&after);
        }
        let target = NavTarget::Watch {
            video_id: next.video_id.clone(),
            start_secs: None,
        };
        self.play_from_queue = true;
        let playing = self
            .active_watch_tab_id
            .and_then(|wid| self.tabs.iter().position(|t| t.id == wid));
        if let Some(idx) = playing
            && matches!(self.tabs[idx].current, NavTarget::Watch { .. })
        {
            self.load_tab_target(idx, target, true);
            return;
        }
        // 再生していたタブが検索などへ移っていたら、そのページは残して裏のタブで続ける。
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(BrowserTab::new(id, target.clone()));
        self.active_watch_tab_id = Some(id);
        self.load_tab_target(self.tabs.len() - 1, target, false);
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let want_focus_omnibox = ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::L));
        if want_focus_omnibox {
            self.request_omnibox_focus = true;
        }

        let new_tab = ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::T));
        if new_tab {
            self.open_new_tab(
                NavTarget::Home {
                    category_params: None,
                    category_title: None,
                },
                true,
            );
        }

        let reopen_tab =
            ctx.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(Key::T));
        if reopen_tab {
            self.reopen_tab();
        }

        let close_tab = ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::W));
        if close_tab {
            self.close_tab(self.active_tab_idx);
        }

        let next_tab = ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Tab));
        if next_tab && self.tabs.len() > 1 {
            self.select_tab((self.active_tab_idx + 1) % self.tabs.len());
        }

        let reload =
            ctx.input(|i| i.key_pressed(Key::F5) || (i.modifiers.ctrl && i.key_pressed(Key::R)));
        if reload {
            self.page_cache.clear();
            let cur = self.tabs[self.active_tab_idx].current.clone();
            self.load_tab_target(self.active_tab_idx, cur, false);
        }

        let alt_back = ctx.input(|i| {
            (i.modifiers.alt && i.key_pressed(Key::ArrowLeft))
                || i.pointer.button_pressed(egui::PointerButton::Extra1)
        });
        if alt_back {
            self.apply_action(UiAction::GoBack, ctx);
        }

        let alt_fwd = ctx.input(|i| {
            (i.modifiers.alt && i.key_pressed(Key::ArrowRight))
                || i.pointer.button_pressed(egui::PointerButton::Extra2)
        });
        if alt_fwd {
            self.apply_action(UiAction::GoForward, ctx);
        }

        if ctx.input(|i| i.key_pressed(Key::Escape)) && self.fullscreen_mode {
            self.fullscreen_mode = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }

        // テキスト入力欄にフォーカスがないときのみ動画再生ショートカットを有効化
        let typing = ctx.egui_wants_keyboard_input();

        // チャンネルを開いている（左の一覧で選んでいる）ときの Delete は登録解除。確認を挟む。
        let dialog_open = self.show_settings_modal
            || self.confirm_unsubscribe.is_some()
            || self.enlarged_thumbnail.is_some()
            || self.editing_channel_category.is_some();
        if !typing && !dialog_open && ctx.input(|i| i.key_pressed(Key::Delete)) {
            // 一時保存で選んでいる間は、そちらを外す
            let temp_shown = self.sidebar_open && !self.fullscreen_mode && self.settings.left_tab == LeftTab::Temp;
            if temp_shown && !self.temp_selection.ids.is_empty() {
                self.remove_selected_temp();
            } else {
                self.confirm_unsubscribe = unsubscribe_target(
                    &self.tabs[self.active_tab_idx].page,
                    &self.subscribed_channels,
                );
            }
        }

        if !typing && self.active_video_id.is_some() {
            if ctx.input(|i| i.key_pressed(Key::Space) || i.key_pressed(Key::K)) {
                self.apply_action(UiAction::PlayerTogglePause, ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::J)) {
                self.apply_action(UiAction::PlayerSeekRel(-10.0), ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::L)) {
                self.apply_action(UiAction::PlayerSeekRel(10.0), ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
                self.apply_action(UiAction::PlayerSeekRel(-5.0), ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
                self.apply_action(UiAction::PlayerSeekRel(5.0), ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::M)) {
                self.apply_action(UiAction::PlayerToggleMute, ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::F)) {
                self.apply_action(UiAction::PlayerToggleFullscreen, ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::T)) {
                self.apply_action(UiAction::PlayerToggleTheater, ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::I)) {
                self.apply_action(UiAction::PlayerToggleMiniMode, ctx);
            }
        }
    }

    /// 右ドラッグを追い、離したときに割り当てた操作を呼ぶ。
    /// 動かさずに離した場合は、いつもの右クリックメニューになる。
    fn handle_gestures(&mut self, ctx: &egui::Context) {
        if !self.settings.gestures.enabled || self.show_settings_modal {
            self.stroke = None;
            return;
        }
        let finished = ctx.input(|i| gesture::track(&mut self.stroke, &i.events));
        if let Some(pattern) = finished {
            self.run_gesture(self.settings.gestures.action(&pattern), ctx);
        }
        let Some(stroke) = &self.stroke else {
            return;
        };
        let pattern = stroke.pattern().to_string();
        let action = self.settings.gestures.action(&pattern);
        if !pattern.is_empty() {
            let text = match action {
                GestureAction::None => gesture::arrows(&pattern),
                _ => format!("{}  {}", gesture::arrows(&pattern), action.label()),
            };
            egui::Area::new(egui::Id::new("gesture_hint"))
                .order(egui::Order::Tooltip)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).inner_margin(16.0).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(text).size(22.0)).extend());
                    });
                });
        }
    }

    fn run_gesture(&mut self, action: GestureAction, ctx: &egui::Context) {
        use GestureAction as G;
        // 左ペインの操作やページの移動は、全画面を抜けてから行う
        if self.fullscreen_mode && !matches!(action, G::None | G::ToggleFullscreen) {
            self.apply_action(UiAction::PlayerToggleFullscreen, ctx);
        }
        let tabs = self.tabs.len();
        match action {
            G::None => {}
            G::Back => self.apply_action(UiAction::GoBack, ctx),
            G::Forward => self.apply_action(UiAction::GoForward, ctx),
            G::Home => self.apply_action(
                UiAction::NavigateCurrent(NavTarget::Home { category_params: None, category_title: None }),
                ctx,
            ),
            G::ToggleSidebar => self.set_left_pane(!self.sidebar_open, self.settings.left_tab),
            G::ShowYouTubeTab => self.set_left_pane(true, LeftTab::YouTube),
            G::ShowMyListsTab => self.set_left_pane(true, LeftTab::MyLists),
            G::ShowTempTab => self.set_left_pane(true, LeftTab::Temp),
            G::ToggleRelated => self.related_open = !self.related_open,
            G::NewTab => self.open_new_tab(
                NavTarget::Home { category_params: None, category_title: None },
                true,
            ),
            G::CloseTab => self.close_tab(self.active_tab_idx),
            G::ReopenTab => self.reopen_tab(),
            G::PrevTab => self.select_tab((self.active_tab_idx + tabs - 1) % tabs),
            G::NextTab => self.select_tab((self.active_tab_idx + 1) % tabs),
            G::Reload => self.apply_action(UiAction::Reload, ctx),
            G::ToggleTheater => self.apply_action(UiAction::PlayerToggleTheater, ctx),
            G::ToggleFullscreen => self.apply_action(UiAction::PlayerToggleFullscreen, ctx),
        }
    }

    fn reopen_tab(&mut self) {
        if let Some(tab) = self.closed_tabs.pop() {
            self.tabs.push(tab);
            self.select_tab(self.tabs.len() - 1);
        }
    }

    fn select_tab(&mut self, idx: usize) {
        self.active_tab_idx = idx;
        self.omnibox_text = self.tabs[idx].current.display_url();
    }

    fn apply_action(&mut self, action: UiAction, ctx: &egui::Context) {
        match action {
            UiAction::NavigateCurrent(target) => {
                self.load_tab_target(self.active_tab_idx, target, true);
                self.stop_playback_if_home();
            }
            UiAction::OpenInNewTab(target, switch) => {
                self.open_new_tab(target, switch);
            }
            UiAction::GoBack => {
                if let Some(prev) = self.tabs[self.active_tab_idx].go_back() {
                    self.load_tab_target(self.active_tab_idx, prev, false);
                    self.stop_playback_if_home();
                }
            }
            UiAction::ShowThumbnail(video_id) => self.enlarged_thumbnail = Some(video_id),
            UiAction::ToggleNavCategory(path) => {
                let added = self.settings.toggle_nav_category(&path);
                let name = category_name(&path);
                let saved = lock_db(&self.db).save_settings(&self.settings);
                match saved {
                    Ok(()) if added => self.show_toast(format!("「{name}」を並びに追加しました"), false),
                    Ok(()) => self.show_toast(format!("「{name}」を並びから外しました"), false),
                    Err(e) => self.show_toast(e.to_string(), true),
                }
            }
            UiAction::BackToList => {
                if self.fullscreen_mode {
                    self.fullscreen_mode = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                let list = self.tabs[self.active_tab_idx].back_to_list();
                self.load_tab_target(self.active_tab_idx, list, false);
                self.stop_tab_playback(self.tabs[self.active_tab_idx].id);
            }
            UiAction::GoForward => {
                if let Some(next) = self.tabs[self.active_tab_idx].go_forward() {
                    self.load_tab_target(self.active_tab_idx, next, false);
                    self.stop_playback_if_home();
                }
            }
            UiAction::Reload => {
                self.page_cache.clear();
                let cur = self.tabs[self.active_tab_idx].current.clone();
                self.load_tab_target(self.active_tab_idx, cur, false);
            }
            UiAction::SubmitOmnibox(raw) => {
                self.suggestions.clear();
                let target = parse_youtube_input(&raw);
                self.load_tab_target(self.active_tab_idx, target, true);
                self.stop_playback_if_home();
            }
            UiAction::SelectCategoryChip(title, params) => {
                self.load_tab_target(
                    self.active_tab_idx,
                    NavTarget::Home {
                        category_params: Some(params),
                        category_title: Some(title),
                    },
                    true,
                );
            }
            UiAction::LoadMore => {
                let idx = self.active_tab_idx;
                self.tabs[idx].auto_load_blocked_token = None;
                self.spawn_load_more_for_tab(idx);
            }
            UiAction::PlayVideoFromContext(video, in_new_tab) => {
                if !self.incognito_session && self.settings.sync_google_history {
                    let _ = lock_db(&self.db).record_watch_start(&video, "card");
                }
                let target = NavTarget::Watch {
                    video_id: video.video_id.clone(),
                    start_secs: None,
                };
                if in_new_tab {
                    self.open_new_tab(target, true);
                } else {
                    self.load_tab_target(self.active_tab_idx, target, true);
                }
            }
            UiAction::ToggleWatchLater(video) => {
                let in_wl = self.watch_later_ids.contains(&video.video_id);
                {
                    let mut guard = lock_db(&self.db);
                    if in_wl {
                        let _ = guard.remove_watch_later(&video.video_id);
                    } else {
                        let _ = guard.upsert_watch_later(&video, self.session.is_logged_in());
                    }
                }
                self.refresh_watch_later_ids();
                if self.session.is_logged_in() {
                    let vid = video.video_id.clone();
                    let done = if in_wl {
                        "「後で見る」から削除しました"
                    } else {
                        "「後で見る」に追加しました"
                    };
                    // 同期中の古い一覧で上書きされないように、ブックマークと同じ順番待ちにする
                    self.write_library(done, move |client, target| {
                        let _lock = target.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        client.edit_watch_later(&vid, !in_wl).map(|_| ()).map_err(|e| e.to_string())
                    });
                } else {
                    self.show_toast(
                        if in_wl {
                            "ローカル「後で見る」から削除しました"
                        } else {
                            "ローカル「後で見る」に追加しました"
                        },
                        false,
                    );
                }
            }
            UiAction::AddToTemp(video) => {
                let res = lock_db(&self.db).enqueue_for_mediaplayer(&video, "");
                match res {
                    Ok(_) => {
                        self.refresh_temp();
                        self.show_toast(format!("一時保存に追加しました: {}", video.title), false);
                    }
                    Err(e) => self.show_toast(e.to_string(), true),
                }
            }
            UiAction::CopyPlaylistToMyLists(playlist_id, title) => {
                self.show_toast("再生リストを読み込んでいます…", false);
                let client = self.innertube.clone();
                let tx = self.bg_tx.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let res = collect_playlist_videos(&client, &playlist_id)
                        .map(|videos| (title, videos));
                    let _ = tx.send(BgEvent::PlaylistCollected(res));
                    ctx.request_repaint();
                });
            }
            UiAction::LaunchMediaPlayer => {
                if let Some(dir) = resolve_media_player_dir(&self.settings.media_player_dir) {
                    let db_path = lock_db(&self.db).path().to_path_buf();
                    match launch_mediaplayer(&dir, Some(&db_path)) {
                        Ok(()) => self.show_toast("Youtube_MediaPlayer を起動しました", false),
                        Err(e) => self.show_toast(e, true),
                    }
                } else {
                    self.show_toast(
                        "Youtube_MediaPlayer のフォルダが見つかりません（設定で指定できます）",
                        true,
                    );
                }
            }
            UiAction::SetLike(video_id, status) => {
                // UI即座反映
                for tab in &mut self.tabs {
                    if let TabPage::Watch {
                        details: Some(d), ..
                    } = &mut tab.page
                    {
                        if d.video_id == video_id {
                            d.like_status = status;
                        }
                    }
                }
                let client = self.innertube.clone();
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let res = client
                        .set_like(&video_id, status)
                        .map(|_| match status {
                            LikeStatus::Like => "高く評価しました".to_string(),
                            LikeStatus::Dislike => "低評価しました".to_string(),
                            LikeStatus::None => "評価を解除しました".to_string(),
                        })
                        .map_err(|e| e.to_string());
                    let _ = tx.send(BgEvent::ActionFeedback {
                        message: res,
                        reload_active: false,
                    });
                });
            }
            UiAction::ToggleSubscribe {
                channel_id,
                subscribe,
                params,
            } => {
                // 解除は取り消しにくいので、先に確かめる。
                if subscribe {
                    self.change_subscription(channel_id, true, params);
                } else {
                    let title = self
                        .subscribed_channels
                        .iter()
                        .find(|c| c.channel_id == channel_id)
                        .map_or_else(|| "このチャンネル".to_string(), |c| c.title.clone());
                    self.confirm_unsubscribe = Some((channel_id, title, params));
                }
            }
            UiAction::ConfirmUnsubscribe { channel_id, params } => {
                self.change_subscription(channel_id, false, params);
            }
            UiAction::PostComment {
                video_id,
                create_params,
                text,
            } => {
                let client = self.innertube.clone();
                let tx = self.bg_tx.clone();
                let tab_id = self.tabs[self.active_tab_idx].id;
                std::thread::spawn(move || {
                    let res = client
                        .post_comment(&create_params, &text)
                        .map(|_| "コメントを投稿しました".to_string())
                        .map_err(|e| e.to_string());
                    let _ = tx.send(BgEvent::ActionFeedback {
                        message: res,
                        reload_active: false,
                    });
                    if let Ok(d) = client.fetch_watch(&video_id) {
                        if let Some(tok) = d.comments_continuation {
                            let loaded = client.fetch_comments(&tok).map_err(|e| e.to_string());
                            let _ = tx.send(BgEvent::CommentsLoaded {
                                tab_id,
                                video_id,
                                result: loaded,
                            });
                        }
                    }
                });
            }
            UiAction::LoadMoreComments {
                video_id,
                continuation,
            } => {
                let tab_id = self.tabs[self.active_tab_idx].id;
                let client = self.innertube.clone();
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let loaded = client
                        .fetch_comments(&continuation)
                        .map_err(|e| e.to_string());
                    let _ = tx.send(BgEvent::CommentsLoaded {
                        tab_id,
                        video_id,
                        result: loaded,
                    });
                });
            }
            UiAction::LoadMoreRelated {
                video_id,
                continuation,
            } => {
                let tab = &mut self.tabs[self.active_tab_idx];
                let tab_id = tab.id;
                let mut should_fetch = false;
                if let TabPage::Watch {
                    details: Some(d),
                    related_loading,
                    ..
                } = &mut tab.page
                {
                    if d.video_id == video_id && !*related_loading {
                        *related_loading = true;
                        should_fetch = true;
                    }
                }
                if should_fetch {
                    let client = self.innertube.clone();
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || {
                        let loaded = client
                            .fetch_related_continuation(&continuation)
                            .map_err(|e| e.to_string());
                        let _ = tx.send(BgEvent::RelatedLoaded {
                            tab_id,
                            video_id,
                            result: loaded,
                        });
                    });
                }
            }
            UiAction::AddVideoNote {
                video_id,
                timestamp_secs,
                note,
            } => {
                let res = {
                    let guard = lock_db(&self.db);
                    guard
                        .add_video_note(&video_id, timestamp_secs, &note)
                        .and_then(|_| guard.list_video_notes(&video_id))
                };
                match res {
                    Ok(notes) => {
                        self.notes_cache.insert(video_id, notes);
                    }
                    Err(e) => self.show_toast(e.to_string(), true),
                }
            }
            UiAction::DeleteVideoNote { video_id, note_id } => {
                let guard = lock_db(&self.db);
                if let Ok(()) = guard.delete_video_note(note_id) {
                    if let Ok(notes) = guard.list_video_notes(&video_id) {
                        self.notes_cache.insert(video_id, notes);
                    }
                }
            }
            UiAction::DeleteHistoryItem(vid) => {
                let _ = lock_db(&self.db).delete_history_item(&vid);
                let cur = self.tabs[self.active_tab_idx].current.clone();
                self.load_tab_target(self.active_tab_idx, cur, false);
            }
            UiAction::ClearHistory => {
                let _ = lock_db(&self.db).clear_history();
                let cur = self.tabs[self.active_tab_idx].current.clone();
                self.load_tab_target(self.active_tab_idx, cur, false);
                self.show_toast("ローカル視聴履歴を消去しました", false);
            }
            UiAction::ToggleChannelPin(cid) => {
                // 読み直すと星付きが先頭へ並び替わるので、その場で印だけ変える
                if lock_db(&self.db).toggle_subscription_pin(&cid).is_ok() {
                    toggle_star(&mut self.subscribed_channels, &mut self.unstarred_kept, &cid);
                }
            }
            UiAction::SwitchChannelTab(new_tab) => {
                let tab = &mut self.tabs[self.active_tab_idx];
                let tab_id = tab.id;
                self.next_load_seq += 1;
                let seq = self.next_load_seq;
                tab.load_seq = seq;

                if let TabPage::Channel {
                    channel_id,
                    active_tab,
                    loading,
                    error,
                    ..
                } = &mut tab.page
                {
                    *active_tab = new_tab;
                    *loading = true;
                    *error = None;
                    let cid = channel_id.clone();
                    let client = self.innertube.clone();
                    let db = self.db.clone();
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || {
                        let res = client
                            .fetch_channel(&cid, new_tab, None)
                            .map(|mut d| {
                                lock_db(&db).annotate_progress(&mut d.videos);
                                PagePayload::Channel {
                                    tab: new_tab,
                                    data: d,
                                }
                            })
                            .map_err(|e| e.to_string());
                        let _ = tx.send(BgEvent::PageLoaded {
                            tab_id,
                            seq,
                            result: res,
                        });
                    });
                }
            }
            UiAction::PlayerTogglePause => {
                self.player.set_paused(!self.player_status.paused);
            }
            UiAction::PlayerSeekAbs(pos) => {
                self.player.seek_absolute(pos);
            }
            UiAction::PlayerSeekRel(delta) => {
                self.player.seek_relative(delta);
            }
            UiAction::PlayerSetVolume(v) => {
                self.player.set_volume(v);
                self.settings.default_volume = (v / 100.0) as f32;
                // つまみを動かしている間は書かず、離してから保存する。
                self.settings_dirty = true;
            }
            UiAction::PlayerToggleMute => {
                self.settings.muted = !self.player_status.muted;
                self.player.set_muted(self.settings.muted);
                self.persist_settings();
            }
            UiAction::PlayerSetSpeed(sp) => {
                self.player.set_speed(sp);
                self.settings.default_speed = sp;
                self.persist_settings();
            }
            UiAction::PlayerSelectQuality(h) => {
                self.current_quality = h;
                self.settings.preferred_quality_height = h;
                self.persist_settings();
                if let Some(stream) = &self.resolved_stream {
                    if let Some(q) = stream.pick_quality(h) {
                        let cur_pos = self.player_status.position_secs;
                        let sub_url = if self.subtitles_on {
                            preferred_subtitle(&stream.subtitles, &self.settings.subtitle_lang)
                        } else {
                            None
                        };
                        self.player.load_stream(
                            &q.video_url,
                            q.audio_url.as_deref(),
                            sub_url.as_deref(),
                            Some(cur_pos),
                        );
                        self.player.set_sub_visibility(self.subtitles_on);
                    }
                }
            }
            UiAction::PlayerToggleSubtitles => {
                self.subtitles_on = !self.subtitles_on;
                self.settings.subtitles_on = self.subtitles_on;
                self.persist_settings();
                if self.subtitles_on
                    && let Some(url) = self
                        .resolved_stream
                        .as_ref()
                        .and_then(|s| preferred_subtitle(&s.subtitles, &self.settings.subtitle_lang))
                {
                    self.player.add_subtitle(&url);
                }
                self.player.set_sub_visibility(self.subtitles_on);
            }
            UiAction::PlayerSelectSubtitle(opt_url) => {
                self.subtitles_on = opt_url.is_some();
                self.settings.subtitles_on = self.subtitles_on;
                if let Some(url) = &opt_url
                    && let Some(sub) = self
                        .resolved_stream
                        .as_ref()
                        .and_then(|s| s.subtitles.iter().find(|t| &t.url == url))
                {
                    self.settings.subtitle_lang = sub.lang.clone();
                }
                self.persist_settings();
                if let Some(url) = opt_url {
                    self.player.add_subtitle(&url);
                }
                self.player.set_sub_visibility(self.subtitles_on);
            }
            UiAction::PlayerSetCaption { scale, color, background } => {
                self.player.set_caption_style(scale, &color, background);
                self.settings.caption_scale = scale;
                self.settings.caption_color = color;
                self.settings.caption_background = background;
                self.persist_settings();
            }
            UiAction::ToggleAutoplay => {
                self.settings.autoplay_next = !self.settings.autoplay_next;
                self.persist_settings();
            }
            UiAction::ToggleCreatorOverlays => {
                self.settings.show_creator_overlays = !self.settings.show_creator_overlays;
                self.persist_settings();
            }
            UiAction::PlayerNextInQueue => {
                self.play_next_in_queue();
            }
            UiAction::PlayerToggleTheater => {
                self.theater_mode = !self.theater_mode;
                self.settings.theater_mode = self.theater_mode;
                let _ = lock_db(&self.db).save_settings(&self.settings);
            }
            UiAction::PlayerToggleFullscreen => {
                self.fullscreen_mode = !self.fullscreen_mode;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen_mode));
            }
            UiAction::PlayerToggleMiniMode => {
                self.mini_player_pinned = !self.mini_player_pinned;
            }
            UiAction::PlayerStop => self.stop_playback(),
            UiAction::FocusWatchTab => {
                self.mini_player_pinned = false;
                if let Some(wid) = self.active_watch_tab_id {
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == wid) {
                        self.active_tab_idx = idx;
                        self.omnibox_text = self.tabs[idx].current.display_url();
                        return;
                    }
                }
                if let Some(vid) = self.active_video_id.clone() {
                    self.open_new_tab(
                        NavTarget::Watch {
                            video_id: vid,
                            start_secs: None,
                        },
                        true,
                    );
                }
            }
            UiAction::OpenUrlExternal(url) => {
                if let Ok(parsed) = url::Url::parse(&url) {
                    if matches!(parsed.scheme(), "http" | "https") {
                        let _ = open::that(parsed.as_str());
                    }
                }
            }
            UiAction::StartGoogleLogin => {
                if self.login_in_progress {
                    return;
                }
                self.login_in_progress = true;
                self.show_toast("ログインウィンドウを開いています...", false);
                let job = self.job.clone();
                let tx = self.bg_tx.clone();
                let profile = login_profile_dir(&self.data_dir);
                std::thread::spawn(move || {
                    let res = run_login(job.as_deref(), &profile);
                    let _ = tx.send(BgEvent::LoginCompleted(res));
                });
            }
            UiAction::LogoutGoogle => {
                self.auth_epoch += 1;
                let removed = clear_session(&self.data_dir);
                self.session = AuthSession::default();
                self.account_profile = AccountProfile::default();
                self.page_cache.clear();
                self.innertube.update_session(self.session.clone());
                self.stream_cache.clear();
                // 別のアカウントに前の一覧を見せない
                self.library = Library::default();
                self.bookmark_target = Target::default();
                let _ = lock_db(&self.db).save_library(&self.library);
                if removed {
                    self.show_toast("ログアウトしました（ローカル履歴は保持されます）", false);
                } else {
                    self.show_toast("ログイン情報のフォルダを消せませんでした。もう一度ログアウトしてください", true);
                }
            }
            UiAction::RefreshAccountData => {
                self.refresh_account_and_guide();
                self.apply_action(UiAction::Reload, ctx);
            }
            UiAction::ToggleSettingsModal => {
                self.show_settings_modal = !self.show_settings_modal;
                if self.show_settings_modal {
                    self.settings_draft = self.settings.clone();
                    self.ai_clis = crate::ai_cli::installed();
                }
            }
            UiAction::SaveSettings => {
                // 設定画面を開いている間に切り替えたツリーの状態は残す
                self.settings_draft.tree_open = self.settings.tree_open.clone();
                self.settings = self.settings_draft.clone();
                self.settings.scroll_speed = self.settings.clamped_scroll_speed();
                self.settings_draft.scroll_speed = self.settings.scroll_speed;
                self.current_quality = self.settings.preferred_quality_height;
                self.player
                    .set_volume((self.settings.default_volume * 100.0) as f64);
                self.player.set_speed(self.settings.default_speed);
                self.player
                    .set_readahead(self.settings.readahead_secs, self.settings.readahead_batch);
                let back = &self.back.player;
                back.set_volume((self.settings.default_volume * 100.0) as f64);
                back.set_speed(self.settings.default_speed);
                back.set_readahead(self.settings.readahead_secs, self.settings.readahead_batch);
                self.back.current_quality = self.settings.preferred_quality_height;
                let save_res = lock_db(&self.db).save_settings(&self.settings);
                match save_res {
                    Ok(()) => {
                        self.show_settings_modal = false;
                        self.refresh_mediaplayer_view();
                        self.show_toast("設定を保存しました", false);
                    }
                    Err(e) => {
                        self.show_toast(format!("設定の保存に失敗しました: {e}"), true);
                    }
                }
            }
            UiAction::SelectMediaPlayerPlaylist(pid) => {
                self.mp_selected_playlist_id = Some(pid.clone());
                for tab in &mut self.tabs {
                    if let TabPage::MediaPlayerPlaylists { selected_id, .. } = &mut tab.page {
                        *selected_id = Some(pid.clone());
                    }
                }
            }
            UiAction::ReloadAiProviders => {
                self.ai_clis = crate::ai_cli::installed();
                let names: Vec<&str> =
                    self.ai_clis.iter().filter_map(|p| crate::ai_cli::command_name(*p)).collect();
                let found = if names.is_empty() { "なし".to_string() } else { names.join(" / ") };
                self.show_toast(format!("この PC の AI CLI: {found}"), false);
            }
            UiAction::LoadAiModels => {
                if self.ai_models_loading {
                    return;
                }
                let cfg = match AiClientConfig::from_settings(&self.settings_draft) {
                    Ok(c) => c,
                    Err(e) => return self.show_toast(e.to_string(), true),
                };
                self.ai_models_loading = true;
                let tx = self.bg_tx.clone();
                let egui_ctx = ctx.clone();
                std::thread::spawn(move || {
                    let res = list_models(&cfg).map_err(|e| e.to_string());
                    let _ = tx.send(BgEvent::AiModelsLoaded(cfg.provider, res));
                    egui_ctx.request_repaint();
                });
            }
            UiAction::TestAi => {
                if self.ai_test_running {
                    return;
                }
                // 保存前の内容で試せるようにする。
                let cfg = match AiClientConfig::from_settings(&self.settings_draft) {
                    Ok(c) => c,
                    Err(e) => {
                        self.show_toast(e.to_string(), true);
                        return;
                    }
                };
                self.ai_test_running = true;
                self.show_toast("AI に問い合わせています...", false);
                let (tx, egui_ctx) = (self.bg_tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let res = test_provider(&cfg).map_err(|e| e.to_string());
                    let _ = tx.send(BgEvent::AiTested(res));
                    egui_ctx.request_repaint();
                });
            }
            UiAction::StartAiCategorize { only_uncategorized } => {
                if self.ai_categorize_in_progress {
                    self.show_toast("AI分類を実行中です...", false);
                    return;
                }
                let cfg = match AiClientConfig::from_settings(&self.settings) {
                    Ok(c) => c,
                    Err(e) => {
                        self.show_toast(e.to_string(), true);
                        self.settings_draft = self.settings.clone();
                        self.settings_tab = SettingsTab::Ai;
                        self.ai_clis = crate::ai_cli::installed();
                        self.show_settings_modal = true;
                        return;
                    }
                };
                let channels = self.subscribed_channels.clone();
                if channels.is_empty() {
                    self.show_toast("分類対象のチャンネルがありません", false);
                    return;
                }
                let known_categories: Vec<String> = channels
                    .iter()
                    .map(|c| c.category.trim().to_string())
                    .filter(|c| !c.is_empty() && c != STALE)
                    .collect();

                self.ai_categorize_in_progress = true;
                self.category_editor.forget_undo();
                self.ai_categorize_progress = (0, channels.len());
                self.show_toast("最終投稿日を確認してから、AIで分類します...", false);

                let db = self.db.clone();
                let tx = self.bg_tx.clone();
                let egui_ctx = ctx.clone();
                std::thread::spawn(move || {
                    let (targets, summary) =
                        sort_stale_channels(&db, &tx, &egui_ctx, &channels, only_uncategorized);
                    let summary = match summary {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = tx.send(BgEvent::AiCategorizeFinished(Err(e)));
                            egui_ctx.request_repaint();
                            return;
                        }
                    };
                    let res = categorize_channels(
                        &cfg,
                        &targets,
                        &known_categories,
                        |done, total| {
                            let _ = tx.send(BgEvent::AiCategorizeProgress { done, total });
                            egui_ctx.request_repaint();
                        },
                        |batch| {
                            let mut guard = lock_db(&db);
                            guard
                                .update_channel_categories(batch)
                                .map_err(|e| e.to_string())?;
                            if let Ok(merged) = guard.list_subscriptions() {
                                let _ = tx.send(BgEvent::AiCategorizeBatchSaved(merged));
                                egui_ctx.request_repaint();
                            }
                            Ok(())
                        },
                    )
                    .map(|count| format!("AI分類が完了しました（{count} チャンネルを更新）。{summary}"))
                    .map_err(|e| e.to_string());
                    let _ = tx.send(BgEvent::AiCategorizeFinished(res));
                    egui_ctx.request_repaint();
                });
            }
            UiAction::CheckStaleChannels => {
                if self.ai_categorize_in_progress || self.subscribed_channels.is_empty() {
                    return;
                }
                self.ai_categorize_in_progress = true;
                self.category_editor.forget_undo();
                let channels = self.subscribed_channels.clone();
                self.ai_categorize_progress = (0, channels.len());
                let (db, tx, egui_ctx) = (self.db.clone(), self.bg_tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let (_, summary) = sort_stale_channels(&db, &tx, &egui_ctx, &channels, true);
                    let _ = tx.send(BgEvent::AiCategorizeFinished(summary));
                    egui_ctx.request_repaint();
                });
            }
            UiAction::ToggleBookmark(video) => {
                if !self.session.is_logged_in() {
                    self.show_toast("ブックマークの同期にはログインが必要です", true);
                    return;
                }
                let id = video.video_id.clone();
                let add = !self.library.bookmarks.iter().any(|v| v.video_id == id);
                if add {
                    self.library.bookmarks.push(video);
                } else {
                    self.library.bookmarks.retain(|v| v.video_id != id);
                }
                let done = if add { "ブックマークに追加しました" } else { "ブックマークから外しました" };
                self.write_library(done, move |client, target| {
                    bookmarks::set_bookmark(&client, &target, &id, add)
                });
            }
            UiAction::SetPlaylistSaved { playlist, save } => {
                let id = playlist.playlist_id.clone();
                self.library.saved.retain(|p| p.playlist_id != id);
                if save {
                    self.library.saved.insert(0, playlist);
                }
                let done = if save { "ライブラリに保存しました" } else { "保存を解除しました" };
                self.write_library(done, move |client, target| {
                    bookmarks::set_playlist_saved(&client, &target, &id, save)
                });
            }
            UiAction::EditChannelCategory { channel_id } => {
                if self.ai_categorize_in_progress {
                    self.show_toast("分類の実行中は、区分を変更できません", true);
                    return;
                }
                self.ask_category(&channel_id);
            }
            UiAction::SetChannelCategory {
                channel_id,
                category,
            } => {
                if self.ai_categorize_in_progress {
                    self.show_toast("分類の実行中は、区分を変更できません", true);
                    return;
                }
                self.category_editor.forget_undo();
                let category = channel_sort::normalize(&category);
                let res = {
                    let mut guard = lock_db(&self.db);
                    guard
                        .set_channel_category(&channel_id, &category)
                        .map(|()| guard.list_subscriptions().ok())
                };
                match res {
                    Ok(merged) => {
                        if let Some(m) = merged {
                            self.subscribed_channels = m;
                        }
                        let label = if category.trim().is_empty() {
                            "未分類".to_string()
                        } else {
                            category.trim().to_string()
                        };
                        self.show_toast(format!("カテゴリを「{label}」に更新しました"), false);
                    }
                    Err(e) => self.show_toast(e.to_string(), true),
                }
            }
            UiAction::ClearChannelCategories => {
                if self.ai_categorize_in_progress {
                    self.show_toast("分類の実行中は、区分を変更できません", true);
                    return;
                }
                self.category_editor.forget_undo();
                let res = {
                    let mut guard = lock_db(&self.db);
                    guard
                        .clear_channel_categories()
                        .map(|()| guard.list_subscriptions().ok())
                };
                match res {
                    Ok(merged) => {
                        if let Some(m) = merged {
                            self.subscribed_channels = m;
                        }
                        self.sidebar_selected_category = None;
                        self.sub_feed_category_filter = None;
                        self.show_toast("すべてのチャンネルカテゴリをクリアしました", false);
                    }
                    Err(e) => self.show_toast(e.to_string(), true),
                }
            }
            UiAction::HoverVideo(video_id) => {
                let trigger = match &self.hover_candidate {
                    Some((prev, since)) if prev == &video_id => {
                        since.elapsed() >= Duration::from_millis(180)
                    }
                    _ => {
                        self.hover_candidate = Some((video_id.clone(), Instant::now()));
                        false
                    }
                };
                if trigger {
                    self.prefetch_video_stream(&video_id);
                }
            }
        }
    }

    fn update_suggestions_if_needed(&mut self) {
        if !self.omnibox_focused {
            return;
        }
        let q = self.omnibox_text.trim().to_string();
        if q.is_empty()
            || q.starts_with("http://")
            || q.starts_with("https://")
            || q.starts_with("yt://")
        {
            self.suggestions.clear();
            return;
        }
        if q != self.last_suggest_query && self.last_suggest_at.elapsed() >= Duration::from_millis(220)
        {
            self.last_suggest_query = q.clone();
            self.last_suggest_at = Instant::now();
            let client = self.innertube.clone();
            let tx = self.bg_tx.clone();
            let db = self.db.clone();
            std::thread::spawn(move || {
                let mut merged = lock_db(&db).list_recent_searches(&q, 4);
                for s in client.search_suggestions(&q) {
                    if !merged.contains(&s) {
                        merged.push(s);
                    }
                    if merged.len() >= 10 {
                        break;
                    }
                }
                let _ = tx.send(BgEvent::SuggestionsLoaded {
                    query: q,
                    items: merged,
                });
            });
        }
    }

    fn render_top_chrome(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        // 1. タブバー (ブラウザ風の複数タブ)
        egui::Panel::top("tab_bar")
            .frame(egui::Frame::new().fill(BG_PRIMARY).inner_margin(egui::Margin::symmetric(8, 4)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let logo = ui
                        .add(
                            egui::Label::new(RichText::new("▶ YouTube").strong().size(15.0).color(YT_RED))
                                .sense(Sense::click()),
                        )
                        .on_hover_text("ホームに戻る")
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if logo.clicked() {
                        actions.push(UiAction::NavigateCurrent(NavTarget::Home {
                            category_params: None,
                            category_title: None,
                        }));
                    }
                    ui.add_space(6.0);

                    let mut switch_to: Option<usize> = None;
                    let mut close_idx: Option<usize> = None;

                    for (idx, tab) in self.tabs.iter().enumerate() {
                        let active = idx == self.active_tab_idx;
                        let bg = if active { BG_CARD } else { BG_PRIMARY };
                        let stroke = if active {
                            Stroke::new(1.0, BORDER_SUBTLE)
                        } else {
                            Stroke::NONE
                        };
                        egui::Frame::new()
                            .fill(bg)
                            .corner_radius(CornerRadius::same(6))
                            .stroke(stroke)
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.set_max_width(190.0);
                                    if tab.page.is_loading() {
                                        ui.spinner();
                                    }
                                    let label = if tab.title.is_empty() {
                                        "新しいタブ"
                                    } else {
                                        &tab.title
                                    };
                                    let resp = ui.add(
                                        egui::Label::new(
                                            RichText::new(label)
                                                .size(12.5)
                                                .color(if active { TEXT_PRIMARY } else { TEXT_SECONDARY }),
                                        )
                                        .truncate()
                                        .sense(Sense::click()),
                                    );
                                    if resp.clicked() {
                                        switch_to = Some(idx);
                                    } else if resp.middle_clicked() {
                                        close_idx = Some(idx);
                                    }
                                    if ui.small_button("×").clicked() {
                                        close_idx = Some(idx);
                                    }
                                });
                            });
                    }

                    if ui.button("+").on_hover_text("新しいタブ (Ctrl+T)").clicked() {
                        self.open_new_tab(
                            NavTarget::Home {
                                category_params: None,
                                category_title: None,
                            },
                            true,
                        );
                    }

                    if let Some(i) = switch_to {
                        self.active_tab_idx = i;
                        self.omnibox_text = self.tabs[i].current.display_url();
                    }
                    if let Some(i) = close_idx {
                        self.close_tab(i);
                    }
                });
            });

        // 2. ナビゲーション & Omnibox バー
        egui::Panel::top("nav_bar")
            .frame(
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .button("☰")
                        .on_hover_text("左ペインの開閉")
                        .clicked()
                    {
                        self.set_left_pane(!self.sidebar_open, self.settings.left_tab);
                    }
                    let can_back = self.tabs[self.active_tab_idx].can_go_back();
                    if ui
                        .add_enabled(can_back, egui::Button::new("←"))
                        .on_hover_text("戻る (Alt+← / マウス戻る)")
                        .clicked()
                    {
                        actions.push(UiAction::GoBack);
                    }
                    let can_fwd = self.tabs[self.active_tab_idx].can_go_forward();
                    if ui
                        .add_enabled(can_fwd, egui::Button::new("→"))
                        .on_hover_text("進む (Alt+→ / マウス進む)")
                        .clicked()
                    {
                        actions.push(UiAction::GoForward);
                    }
                    if ui.button("↻").on_hover_text("再読み込み (F5 / Ctrl+R)").clicked() {
                        actions.push(UiAction::Reload);
                    }

                    let omni_id = egui::Id::new("omnibox_input");
                    let edit = ui
                        .with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("⚙").on_hover_text("設定").clicked() {
                                actions.push(UiAction::ToggleSettingsModal);
                            }

                            if self.session.is_logged_in() {
                                let full_name = if self.account_profile.name.is_empty() {
                                    "ログイン済み"
                                } else {
                                    &self.account_profile.name
                                };
                                let display_name: String = if full_name.chars().count() > 14 {
                                    let short: String = full_name.chars().take(13).collect();
                                    format!("{short}…")
                                } else {
                                    full_name.to_string()
                                };
                                if ui
                                    .button(format!("👤 {display_name}"))
                                    .on_hover_text(format!("{full_name}\nクリックでアカウント情報を更新"))
                                    .clicked()
                                {
                                    actions.push(UiAction::RefreshAccountData);
                                }
                                if ui.small_button("ログアウト").clicked() {
                                    actions.push(UiAction::LogoutGoogle);
                                }
                                if self.innertube.session_rejected()
                                    && ui
                                        .add_enabled(
                                            !self.login_in_progress,
                                            egui::Button::new(
                                                RichText::new("⚠ 再ログイン").color(YT_RED),
                                            ),
                                        )
                                        .on_hover_text("ログインの期限が切れています。おすすめ・登録チャンネル・履歴は、再ログインすると表示されます")
                                        .clicked()
                                {
                                    actions.push(UiAction::StartGoogleLogin);
                                }
                            } else {
                                let lbl = if self.login_in_progress {
                                    "ログイン中..."
                                } else {
                                    "Googleログイン"
                                };
                                if ui
                                    .add_enabled(
                                        !self.login_in_progress,
                                        egui::Button::new(RichText::new(lbl).color(ACCENT_BLUE)),
                                    )
                                    .on_hover_text("使い捨てWebViewでログインしてCookieを保存")
                                    .clicked()
                                {
                                    actions.push(UiAction::StartGoogleLogin);
                                }
                            }

                            let incog_lbl = if self.incognito_session {
                                "🕶 履歴停止中"
                            } else {
                                "🕒 履歴記録中"
                            };
                            if ui
                                .selectable_label(self.incognito_session, incog_lbl)
                                .on_hover_text("ローカル視聴履歴とYouTube再生報告の一時停止")
                                .clicked()
                            {
                                self.incognito_session = !self.incognito_session;
                            }

                            if ui.button("検索").clicked() {
                                actions.push(UiAction::SubmitOmnibox(self.omnibox_text.clone()));
                            }

                            let omni_w = (ui.available_width() - 4.0).max(120.0);
                            let edit = ui
                                .allocate_ui_with_layout(
                                    Vec2::new(omni_w, 28.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.add_sized(
                                            Vec2::new(omni_w, 28.0),
                                            egui::TextEdit::singleline(&mut self.omnibox_text)
                                                .id(omni_id)
                                                .hint_text(
                                                    "YouTube を検索、または動画/チャンネルURLを入力 (Ctrl+L)",
                                                ),
                                        )
                                    },
                                )
                                .inner;

                            if self.request_omnibox_focus {
                                edit.request_focus();
                                self.request_omnibox_focus = false;
                            }
                            self.omnibox_focused = edit.has_focus();
                            if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                actions.push(UiAction::SubmitOmnibox(self.omnibox_text.clone()));
                            }
                            edit
                        })
                        .inner;

                    // Omnibox サジェストポップアップ
                    if self.omnibox_focused && !self.suggestions.is_empty() {
                        let popup_pos = edit.rect.left_bottom() + egui::vec2(0.0, 2.0);
                        let popup_w = edit.rect.width().max(220.0);
                        let list = self.suggestions.clone();
                        egui::Area::new(egui::Id::new("omnibox_suggestions"))
                            .order(egui::Order::Foreground)
                            .fixed_pos(popup_pos)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new()
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(6.0)
                                    .show(ui, |ui| {
                                        ui.set_width(popup_w);
                                        for s in list {
                                            if ui.selectable_label(false, &s).clicked() {
                                                self.omnibox_text = s.clone();
                                                actions.push(UiAction::SubmitOmnibox(s));
                                            }
                                        }
                                    });
                            });
                    }
                });
            });
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        const TABS: [(LeftTab, &str, &str); 5] = [
            (LeftTab::YouTube, "YouTube", "▶"),
            (LeftTab::MyLists, "マイリスト", "🎵"),
            (LeftTab::Temp, "一時保存", "📥"),
            (LeftTab::Bookmarks, "ブックマーク", "★"),
            (LeftTab::Favorites, "お気に入り", "♥"),
        ];
        if self.fullscreen_mode {
            return;
        }
        let frame = egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE));
        if !self.sidebar_open {
            egui::Panel::left("left_pane_closed")
                .resizable(false)
                .exact_size(36.0)
                .frame(frame.inner_margin(4.0))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        if ui.button("»").on_hover_text("左ペインを開く").clicked() {
                            self.set_left_pane(true, self.settings.left_tab);
                        }
                        ui.separator();
                        for (tab, name, icon) in TABS {
                            if ui.button(icon).on_hover_text(name).clicked() {
                                self.set_left_pane(true, tab);
                            }
                        }
                    });
                });
            return;
        }
        egui::Panel::left("left_pane")
            .resizable(true)
            .default_size(300.0)
            .min_size(220.0)
            .max_size(560.0)
            .frame(frame.inner_margin(8.0))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (tab, name, _) in TABS {
                        let selected = self.settings.left_tab == tab;
                        if ui.selectable_label(selected, RichText::new(name).size(13.0)).clicked() {
                            self.set_left_pane(true, tab);
                        }
                    }
                    if ui.button("«").on_hover_text("左ペインを折り畳む").clicked() {
                        self.set_left_pane(false, self.settings.left_tab);
                    }
                });
                ui.separator();
                match self.settings.left_tab {
                    LeftTab::YouTube => self.render_youtube_menu(ui, actions),
                    LeftTab::MyLists => {
                        let mut requests = Vec::new();
                        self.mylists.show_pane(ui, &mut self.thumbs, &mut requests);
                        self.handle_mylist_requests(requests, actions);
                    }
                    LeftTab::Temp => self.render_temp(ui, actions),
                    LeftTab::Bookmarks => self.render_library(ui, actions),
                    LeftTab::Favorites => self.render_favorites(ui, actions),
                }
            });
    }

    fn render_favorites(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let list = favorites(&self.subscribed_channels, &self.unstarred_kept);
        if list.is_empty() {
            ui.label("「YouTube」タブの登録チャンネルで、名前の左の☆を押すと、ここに並びます。");
            return;
        }
        let mut edit = None;
        let thumbs = &mut self.thumbs;
        egui::ScrollArea::vertical().id_salt("favorites").auto_shrink([false, false]).show(ui, |ui| {
            for ch in list {
                channel_row(ui, thumbs, ch, actions, &mut edit);
            }
        });
        if let Some((channel_id, ..)) = edit {
            actions.push(UiAction::EditChannelCategory { channel_id });
        }
    }

    fn render_temp(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let Some(event) = temp_tab(ui, &mut self.thumbs, &self.temp_videos, &mut self.temp_selection) else {
            return;
        };
        match event {
            TempEvent::Play(i) => {
                self.playback_queue = self.temp_videos[i + 1..].to_vec();
                self.play_from_queue = true;
                actions.push(UiAction::PlayVideoFromContext(self.temp_videos[i].clone(), false));
            }
            TempEvent::Copy(i) => self.mylists.open_import("一時保存".into(), &self.temp_videos[i..=i]),
            TempEvent::CopyAll => self.mylists.open_import("一時保存".into(), &self.temp_videos),
            TempEvent::RemoveSelected => self.remove_selected_temp(),
            TempEvent::Remove(_) | TempEvent::Clear => {
                let id = match event {
                    TempEvent::Remove(i) => Some(self.temp_videos[i].video_id.clone()),
                    _ => None,
                };
                let res = lock_db(&self.db).remove_temp(id.as_deref());
                if let Err(e) = res {
                    self.show_toast(e.to_string(), true);
                }
                self.refresh_temp();
            }
        }
    }

    fn remove_selected_temp(&mut self) {
        let res = {
            let mut guard = lock_db(&self.db);
            self.temp_selection.ids.iter().try_for_each(|id| guard.remove_temp(Some(id)))
        };
        if let Err(e) = res {
            self.show_toast(e.to_string(), true);
        }
        self.temp_selection.clear();
        self.refresh_temp();
    }

    fn render_youtube_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let cur = &self.tabs[self.active_tab_idx].current;

                    let mut remove_nav: Option<String> = None;
                    for (label, target) in nav_items(&self.settings.nav_categories) {
                        let selected = cur == &target;
                        let mut resp = ui.selectable_label(selected, RichText::new(label).size(13.5));
                        if let NavTarget::CategoryFeed { path } = &target {
                            if !path.is_empty() {
                                resp = resp.on_hover_text(path);
                            }
                            resp.context_menu(|ui| {
                                if ui.button("並びから削除").clicked() {
                                    remove_nav = Some(path.clone());
                                    ui.close();
                                }
                            });
                        }
                        if resp.middle_clicked() {
                            actions.push(UiAction::OpenInNewTab(target, false));
                        } else if resp.clicked() {
                            actions.push(UiAction::NavigateCurrent(target));
                        }
                    }
                    if let Some(path) = remove_nav {
                        actions.push(UiAction::ToggleNavCategory(path));
                    }

                    ui.separator();
                    let total_subs = self.subscribed_channels.len();
                    let uncategorized_count = self
                        .subscribed_channels
                        .iter()
                        .filter(|c| c.category.trim().is_empty())
                        .count();

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("登録チャンネル ({total_subs})"))
                                .strong()
                                .size(12.5),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.ai_categorize_in_progress {
                                ui.spinner();
                            } else {
                                ui.menu_button("🤖 AI分類", |ui| {
                                    let uncat_lbl = if uncategorized_count > 0 {
                                        format!("未分類のみ AI 分類 ({uncategorized_count} 件)")
                                    } else {
                                        "未分類のみ AI 分類 (0 件)".to_string()
                                    };
                                    if ui
                                        .add_enabled(
                                            uncategorized_count > 0,
                                            egui::Button::new(uncat_lbl),
                                        )
                                        .clicked()
                                    {
                                        actions.push(UiAction::StartAiCategorize {
                                            only_uncategorized: true,
                                        });
                                        ui.close();
                                    }
                                    if ui
                                        .add_enabled(
                                            total_subs > 0,
                                            egui::Button::new(format!(
                                                "全チャンネルを再分類 ({total_subs} 件)"
                                            )),
                                        )
                                        .clicked()
                                    {
                                        actions.push(UiAction::StartAiCategorize {
                                            only_uncategorized: false,
                                        });
                                        ui.close();
                                    }
                                    if ui
                                        .add_enabled(total_subs > 0, egui::Button::new("未更新chを調べる（AIなし）"))
                                        .on_hover_text("1年以上投稿がないチャンネルを「未更新ch」に分けます")
                                        .clicked()
                                    {
                                        actions.push(UiAction::CheckStaleChannels);
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui.button("カテゴリをすべてクリア").clicked() {
                                        actions.push(UiAction::ClearChannelCategories);
                                        ui.close();
                                    }
                                    if ui.button("⚙ AI設定を開く...").clicked() {
                                        self.settings_tab = SettingsTab::Ai;
                                        self.ai_clis = crate::ai_cli::installed();
                                        actions.push(UiAction::ToggleSettingsModal);
                                        ui.close();
                                    }
                                });
                            }
                        });
                    });

                    if self.ai_categorize_in_progress {
                        let (done, total) = self.ai_categorize_progress;
                        let frac = if total > 0 {
                            (done as f32 / total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!("分類中: {done} / {total}"))
                                .desired_width(ui.available_width()),
                        );
                        ui.add_space(4.0);
                    }

                    ui.add(
                        egui::TextEdit::singleline(&mut self.sidebar_channel_filter)
                            .hint_text("チャンネル絞込...")
                            .desired_width(ui.available_width()),
                    );

                    // 区分の集計（大 → 中 → 小）
                    let category_rows = channel_sort::flatten(&channel_sort::tree(
                        self.subscribed_channels.iter().map(|ch| (ch.category.as_str(), ())),
                    ));
                    let has_categories = !category_rows.is_empty();

                    if has_categories {
                        ui.add_space(4.0);
                        let selected_lbl = match self.sidebar_selected_category.as_deref() {
                            None => format!("すべて ({total_subs})"),
                            Some("") => format!("未分類 ({uncategorized_count})"),
                            Some(cat) => {
                                let n = category_rows.iter().find(|r| r.2 == cat).map_or(0, |r| r.3);
                                format!("{cat} ({n})")
                            }
                        };
                        egui::ComboBox::from_id_salt("sidebar_cat_filter")
                            .width(ui.available_width())
                            .selected_text(selected_lbl)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        self.sidebar_selected_category.is_none(),
                                        format!("すべて ({total_subs})"),
                                    )
                                    .clicked()
                                {
                                    self.sidebar_selected_category = None;
                                }
                                for (depth, name, path, cnt) in &category_rows {
                                    let is_sel =
                                        self.sidebar_selected_category.as_deref() == Some(path);
                                    let indent = "　".repeat(*depth);
                                    if ui
                                        .selectable_label(is_sel, format!("{indent}{name} ({cnt})"))
                                        .clicked()
                                    {
                                        self.sidebar_selected_category = Some(path.clone());
                                    }
                                }
                                if uncategorized_count > 0 {
                                    let is_sel =
                                        self.sidebar_selected_category.as_deref() == Some("");
                                    if ui
                                        .selectable_label(
                                            is_sel,
                                            format!("未分類 ({uncategorized_count})"),
                                        )
                                        .clicked()
                                    {
                                        self.sidebar_selected_category = Some(String::new());
                                    }
                                }
                            });
                    }
                    if total_subs > 0 && ui.button("✎ 分類エディタを開く").clicked() {
                        self.category_editor.open = true;
                    }
                    let mut show_videos: Option<String> = None;
                    let mut toggle_nav: Option<String> = None;
                    if let Some(sel) = &self.sidebar_selected_category {
                        ui.horizontal(|ui| {
                            if ui.button("▶ この区分の動画を一覧").clicked() {
                                show_videos = Some(sel.clone());
                            }
                            if nav_toggle_button(ui, sel, &self.settings.nav_categories) {
                                toggle_nav = Some(sel.clone());
                            }
                        });
                    }
                    ui.add_space(4.0);

                    let mut tree = TreeState {
                        open: std::mem::take(&mut self.settings.tree_open),
                        changed: false,
                    };

                    let needle = self.sidebar_channel_filter.trim().to_lowercase();
                    let mut open_cat_editor: Option<(String, String, String)> = None;

                    let thumbs = &mut self.thumbs;
                    let mut render_ch_row =
                        |ui: &mut egui::Ui,
                         ch: &ChannelSummary,
                         actions: &mut Vec<UiAction>,
                         open_cat_editor: &mut Option<(String, String, String)>| {
                            channel_row(ui, thumbs, ch, actions, open_cat_editor);
                        };

                    let matches_filter = |ch: &ChannelSummary| -> bool {
                        if !needle.is_empty() && !ch.title.to_lowercase().contains(&needle) {
                            return false;
                        }
                        if let Some(sel) = self.sidebar_selected_category.as_deref() {
                            return channel_sort::matches(&ch.category, sel);
                        }
                        true
                    };

                    if has_categories && self.sidebar_selected_category.as_deref() != Some("") {
                        // お気に入りグループ
                        let pinned_list: Vec<&ChannelSummary> = self
                            .subscribed_channels
                            .iter()
                            .filter(|ch| {
                                (ch.pinned || self.unstarred_kept.contains(&ch.channel_id))
                                    && matches_filter(ch)
                            })
                            .collect();
                        if !pinned_list.is_empty() {
                            let header = egui::CollapsingHeader::new(
                                RichText::new(format!("★ お気に入り ({})", pinned_list.len()))
                                    .strong()
                                    .size(12.0),
                            )
                            .id_salt("sb_group_pinned");
                            tree.header(ui, header, FAVORITES_KEY, true, false, |ui, _| {
                                for ch in pinned_list {
                                    render_ch_row(ui, ch, actions, &mut open_cat_editor);
                                }
                            });
                        }

                        // 区分ごとのグループ（大 → 中 → 小）
                        let mut entries: Vec<(&str, Option<&ChannelSummary>)> = Vec::new();
                        let mut uncategorized: Vec<&ChannelSummary> = Vec::new();
                        for ch in &self.subscribed_channels {
                            if !matches_filter(ch) {
                                continue;
                            }
                            if ch.category.trim().is_empty() {
                                uncategorized.push(ch);
                            } else {
                                entries.push((ch.category.as_str(), Some(ch)));
                            }
                        }
                        render_category_nodes(
                            ui,
                            &channel_sort::tree(entries),
                            !needle.is_empty() || self.sidebar_selected_category.is_some(),
                            &mut show_videos,
                            &self.settings.nav_categories,
                            &mut toggle_nav,
                            &mut tree,
                            &mut |ui, ch| render_ch_row(ui, ch, actions, &mut open_cat_editor),
                        );

                        if !uncategorized.is_empty() {
                            let header = egui::CollapsingHeader::new(
                                RichText::new(format!("未分類 ({})", uncategorized.len()))
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            )
                            .id_salt(("sb_group_uncat", !needle.is_empty()));
                            tree.header(ui, header, "", false, !needle.is_empty(), |ui, _| {
                                ui.horizontal(|ui| {
                                    if ui.small_button("▶ 動画を一覧").clicked() {
                                        show_videos = Some(String::new());
                                    }
                                    if nav_toggle_button(ui, "", &self.settings.nav_categories) {
                                        toggle_nav = Some(String::new());
                                    }
                                });
                                for ch in uncategorized {
                                    render_ch_row(ui, ch, actions, &mut open_cat_editor);
                                }
                            });
                        }
                    } else {
                        for ch in &self.subscribed_channels {
                            if !matches_filter(ch) {
                                continue;
                            }
                            render_ch_row(ui, ch, actions, &mut open_cat_editor);
                        }
                    }

                    self.settings.tree_open = tree.open;
                    if tree.changed {
                        let _ = lock_db(&self.db).save_settings(&self.settings);
                    }
                    if let Some(path) = show_videos {
                        actions.push(UiAction::NavigateCurrent(NavTarget::CategoryFeed { path }));
                    }
                    if let Some(path) = toggle_nav {
                        actions.push(UiAction::ToggleNavCategory(path));
                    }
                    if let Some(edit) = open_cat_editor {
                        self.editing_channel_category = Some(edit);
                    }
                });
    }

    fn render_central_page(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let active_id = self.tabs[self.active_tab_idx].id;
        let is_loading = self.tabs[self.active_tab_idx].page.is_loading();
        let page_error = self.tabs[self.active_tab_idx]
            .page
            .error_msg()
            .map(|s| s.to_string());
        let active_vid_opt = self.active_video_id.clone();

        let is_edge_to_edge = self.fullscreen_mode
            || (self.theater_mode
                && matches!(self.tabs[self.active_tab_idx].page, TabPage::Watch { .. }));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_PRIMARY)
                    .inner_margin(if is_edge_to_edge { 0.0 } else { 12.0 }),
            )
            .show(ui, |ui| {
                if let Some(err) = page_error {
                    egui::Frame::new()
                        .inner_margin(if is_edge_to_edge { 12.0 } else { 0.0 })
                        .show(ui, |ui| {
                            ui.colored_label(
                                Color32::from_rgb(255, 130, 130),
                                format!("エラー: {err}"),
                            );
                            if ui.button("再試行").clicked() {
                                actions.push(UiAction::Reload);
                            }
                            ui.separator();
                        });
                }

                // 全画面モード時はスクロールなし
                if self.fullscreen_mode {
                    if let TabPage::Watch {
                        video_id,
                        details,
                        comment_draft,
                        description_expanded,
                        related_loading,
                        ..
                    } = &mut self.tabs[self.active_tab_idx].page
                    {
                        let vid = video_id.clone();
                        let notes = self.notes_cache.get(&vid).cloned().unwrap_or_default();
                        let n_draft = self.note_drafts.entry(vid.clone()).or_default();
                        render_watch_page(
                            ui,
                            WatchRenderCtx {
                                details: details.as_ref(),
                                video_id: &vid,
                                stream: self.resolved_stream.as_ref(),
                                stream_error: self.stream_error.as_deref(),
                                stream_loading: self.stream_loading,
                                current_quality: self.current_quality,
                                subtitles_on: self.subtitles_on,
                                player: &self.player,
                                status: &self.player_status,
                                theater_mode: self.theater_mode,
                                fullscreen_mode: self.fullscreen_mode,
                                thumbs: &mut self.thumbs,
                                watch_later_ids: &self.watch_later_ids,
                                notes: &notes,
                                comment_draft,
                                note_draft: n_draft,
                                description_expanded,
                                related_loading: *related_loading,
                                related_open: &mut self.related_open,
                                is_logged_in: self.session.is_logged_in(),
                                prefs: PlayerPrefs::from_settings(&self.settings),
                                channel_category: category_of(
                                    &self.subscribed_channels,
                                    details.as_ref().map_or("", |d| d.channel_id.as_str()),
                                ),
                                channel_pinned: pinned_of(
                                    &self.subscribed_channels,
                                    details.as_ref().map_or("", |d| d.channel_id.as_str()),
                                ),
                            },
                            actions,
                        );
                        return;
                    }
                }

                let scroll_out = egui::ScrollArea::vertical()
                    .id_salt(("tab_scroll", active_id))
                    .show(ui, |ui| {
                        let hide_shorts = self.settings.hide_shorts;
                        let logged_in = self.session.is_logged_in();
                        let active_load_seq = self.tabs[self.active_tab_idx].load_seq;
                        let mut reload_local_history = false;
                        let mut next_sub_filter = self.sub_feed_category_filter.clone();
                        let mut sub_cat_by_id: HashMap<String, String> = HashMap::new();
                        let mut sub_cat_by_name: HashMap<String, String> = HashMap::new();
                        let mut sub_cat_counts: BTreeMap<String, usize> = BTreeMap::new();
                        let mut sub_uncat_count = 0usize;
                        for ch in &self.subscribed_channels {
                            let cat = ch.category.trim().to_string();
                            if !ch.channel_id.is_empty() {
                                sub_cat_by_id.insert(ch.channel_id.clone(), cat.clone());
                            }
                            if !ch.title.is_empty() {
                                sub_cat_by_name.insert(ch.title.to_lowercase(), cat.clone());
                            }
                            if cat.is_empty() {
                                sub_uncat_count += 1;
                            } else {
                                *sub_cat_counts.entry(channel_sort::top(&cat).to_string()).or_insert(0) += 1;
                            }
                        }

                        match &mut self.tabs[self.active_tab_idx].page {
                            TabPage::Home {
                                videos,
                                chips,
                                continuation,
                                ..
                            } => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("ホーム").size(19.0).strong());
                                    if is_loading {
                                        ui.spinner();
                                    }
                                });
                                if !chips.is_empty() {
                                    ui.add_space(6.0);
                                    ui.horizontal_wrapped(|ui| {
                                        for ch in chips.iter() {
                                            if ui
                                                .selectable_label(ch.selected, &ch.title)
                                                .clicked()
                                            {
                                                actions.push(UiAction::SelectCategoryChip(
                                                    ch.title.clone(),
                                                    ch.params.clone(),
                                                ));
                                            }
                                        }
                                    });
                                }
                                ui.add_space(10.0);
                                if !is_loading || !videos.is_empty() {
                                    render_video_grid(
                                        ui,
                                        videos,
                                        &mut self.thumbs,
                                        &self.watch_later_ids,
                                        hide_shorts,
                                        self.session.is_logged_in().then_some(self.subscribed_channels.as_slice()),
                                        actions,
                                    );
                                }
                                render_load_more_footer(
                                    ui,
                                    continuation.is_some(),
                                    is_loading,
                                    actions,
                                );
                            }

                            TabPage::CategoryFeed { path, videos, channels, failed, .. } => {
                                ui.horizontal(|ui| {
                                    let title = NavTarget::CategoryFeed { path: path.clone() }.default_title();
                                    ui.label(RichText::new(title).size(19.0).strong());
                                    if is_loading {
                                        ui.spinner();
                                        ui.label("チャンネルの新着を集めています…");
                                    } else {
                                        let mut note = format!("{channels} チャンネル・新しい順 {} 本", videos.len());
                                        if *failed > 0 {
                                            note.push_str(&format!("（{failed} チャンネルは読み込めませんでした）"));
                                        }
                                        ui.label(RichText::new(note).color(TEXT_SECONDARY));
                                    }
                                    if nav_toggle_button(ui, path, &self.settings.nav_categories) {
                                        actions.push(UiAction::ToggleNavCategory(path.clone()));
                                    }
                                });
                                ui.add_space(10.0);
                                render_video_grid(
                                    ui,
                                    videos,
                                    &mut self.thumbs,
                                    &self.watch_later_ids,
                                    hide_shorts,
                                    self.session.is_logged_in().then_some(self.subscribed_channels.as_slice()),
                                    actions,
                                );
                            }

                            TabPage::Subscriptions {
                                videos,
                                continuation,
                                ..
                            } => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("登録チャンネル").size(19.0).strong());
                                    if is_loading {
                                        ui.spinner();
                                    }
                                    if sub_cat_counts.is_empty()
                                        && !self.subscribed_channels.is_empty()
                                        && ui
                                            .small_button("🤖 AIでチャンネルをカテゴリ分け")
                                            .clicked()
                                    {
                                        actions.push(UiAction::StartAiCategorize {
                                            only_uncategorized: true,
                                        });
                                    }
                                });
                                if !sub_cat_counts.is_empty() {
                                    ui.add_space(6.0);
                                    ui.horizontal_wrapped(|ui| {
                                        if ui
                                            .selectable_label(next_sub_filter.is_none(), "すべて")
                                            .clicked()
                                        {
                                            next_sub_filter = None;
                                        }
                                        for (cat, cnt) in &sub_cat_counts {
                                            let is_sel = next_sub_filter.as_deref() == Some(cat);
                                            if ui
                                                .selectable_label(
                                                    is_sel,
                                                    format!("📁 {cat} ({cnt})"),
                                                )
                                                .clicked()
                                            {
                                                next_sub_filter = Some(cat.clone());
                                            }
                                        }
                                        if sub_uncat_count > 0 {
                                            let is_sel = next_sub_filter.as_deref() == Some("");
                                            if ui
                                                .selectable_label(
                                                    is_sel,
                                                    format!("未分類 ({sub_uncat_count})"),
                                                )
                                                .clicked()
                                            {
                                                next_sub_filter = Some(String::new());
                                            }
                                        }
                                    });
                                }
                                ui.add_space(10.0);
                                if !is_loading || !videos.is_empty() {
                                    if let Some(sel_cat) = next_sub_filter.as_deref() {
                                        let filtered_videos: Vec<VideoSummary> = videos
                                            .iter()
                                            .filter(|v| {
                                                let cat = if !v.channel_id.is_empty() {
                                                    sub_cat_by_id
                                                        .get(&v.channel_id)
                                                        .map(String::as_str)
                                                } else {
                                                    None
                                                }
                                                .or_else(|| {
                                                    if !v.channel.is_empty() {
                                                        sub_cat_by_name
                                                            .get(&v.channel.to_lowercase())
                                                            .map(String::as_str)
                                                    } else {
                                                        None
                                                    }
                                                })
                                                .unwrap_or("");
                                                channel_sort::matches(cat, sel_cat)
                                            })
                                            .cloned()
                                            .collect();
                                        let cat_disp = if sel_cat.is_empty() {
                                            "未分類"
                                        } else {
                                            sel_cat
                                        };
                                        ui.label(
                                            RichText::new(format!(
                                                "カテゴリ「{cat_disp}」: {} / {} 本の動画",
                                                filtered_videos.len(),
                                                videos.len()
                                            ))
                                            .size(12.0)
                                            .color(TEXT_SECONDARY),
                                        );
                                        ui.add_space(6.0);
                                        render_video_grid(
                                            ui,
                                            &filtered_videos,
                                            &mut self.thumbs,
                                            &self.watch_later_ids,
                                            hide_shorts,
                                            None,
                                            actions,
                                        );
                                    } else {
                                        render_video_grid(
                                            ui,
                                            videos,
                                            &mut self.thumbs,
                                            &self.watch_later_ids,
                                            hide_shorts,
                                            None,
                                            actions,
                                        );
                                    }
                                }
                                render_load_more_footer(
                                    ui,
                                    continuation.is_some(),
                                    is_loading,
                                    actions,
                                );
                            }

                            TabPage::History {
                                search,
                                only_incomplete,
                                local_items,
                                remote_items,
                                continuation,
                                show_remote,
                                loading,
                                ..
                            } => {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("視聴履歴").size(19.0).strong());
                                    if *loading {
                                        ui.spinner();
                                    }
                                    ui.add_space(12.0);
                                    if ui
                                        .selectable_label(!*show_remote, "ローカルSQLite")
                                        .clicked()
                                    {
                                        *show_remote = false;
                                        reload_local_history = true;
                                    }
                                    if ui
                                        .add_enabled(
                                            logged_in,
                                            egui::Button::selectable(
                                                *show_remote,
                                                "YouTubeアカウント履歴",
                                            ),
                                        )
                                        .clicked()
                                    {
                                        *show_remote = true;
                                        *loading = true;
                                        let client = self.innertube.clone();
                                        let db = self.db.clone();
                                        let tx = self.bg_tx.clone();
                                        let seq = active_load_seq;
                                        std::thread::spawn(move || {
                                            let res = client
                                                .fetch_history(None)
                                                .map(|mut f| {
                                                    lock_db(&db)
                                                        .annotate_progress(&mut f.videos);
                                                    PagePayload::RemoteHistory(f)
                                                })
                                                .map_err(|e| e.to_string());
                                            let _ = tx.send(BgEvent::PageLoaded {
                                                tab_id: active_id,
                                                seq,
                                                result: res,
                                            });
                                        });
                                    }
                                    if !*show_remote {
                                        ui.add_space(12.0);
                                        if ui.button("ローカル履歴を全消去").clicked() {
                                            actions.push(UiAction::ClearHistory);
                                        }
                                    }
                                });

                                if !*show_remote {
                                    ui.horizontal_wrapped(|ui| {
                                        let w = ui.available_width().min(300.0).max(160.0);
                                        let r = ui.add(
                                            egui::TextEdit::singleline(search)
                                                .hint_text("タイトル・チャンネル名で絞り込み...")
                                                .desired_width(w),
                                        );
                                        if r.changed() {
                                            reload_local_history = true;
                                        }
                                        if ui.checkbox(only_incomplete, "未視聴・途中のみ").changed()
                                        {
                                            reload_local_history = true;
                                        }
                                    });
                                    if reload_local_history {
                                        if let Ok(rows) = lock_db(&self.db).query_history(
                                            search,
                                            *only_incomplete,
                                            200,
                                        ) {
                                            *local_items = rows;
                                        }
                                    }
                                    ui.add_space(8.0);
                                    render_history_list(
                                        ui,
                                        local_items,
                                        &mut self.thumbs,
                                        &self.watch_later_ids,
                                        actions,
                                    );
                                } else {
                                    ui.add_space(8.0);
                                    render_video_grid(
                                        ui,
                                        remote_items,
                                        &mut self.thumbs,
                                        &self.watch_later_ids,
                                        hide_shorts,
                                        None,
                                        actions,
                                    );
                                    render_load_more_footer(
                                        ui,
                                        continuation.is_some(),
                                        is_loading,
                                        actions,
                                    );
                                }
                            }

                            TabPage::WatchLater {
                                search,
                                items,
                                continuation,
                                ..
                            } => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("後で見る").size(19.0).strong());
                                    if is_loading {
                                        ui.spinner();
                                    }
                                });
                                let _r = ui.add(
                                    egui::TextEdit::singleline(search)
                                        .hint_text("ローカルキャッシュ絞り込み...")
                                        .desired_width(280.0),
                                );
                                ui.add_space(8.0);
                                let q = search.trim().to_lowercase();
                                let filtered: Vec<VideoSummary> = if q.is_empty() {
                                    items.clone()
                                } else {
                                    items
                                        .iter()
                                        .filter(|v| {
                                            v.title.to_lowercase().contains(&q)
                                                || v.channel.to_lowercase().contains(&q)
                                        })
                                        .cloned()
                                        .collect()
                                };
                                render_video_grid(
                                    ui,
                                    &filtered,
                                    &mut self.thumbs,
                                    &self.watch_later_ids,
                                    hide_shorts,
                                    None,
                                    actions,
                                );
                                render_load_more_footer(
                                    ui,
                                    continuation.is_some(),
                                    is_loading,
                                    actions,
                                );
                            }

                            TabPage::Liked {
                                items,
                                continuation,
                                ..
                            } => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("高く評価した動画").size(19.0).strong());
                                    if is_loading {
                                        ui.spinner();
                                    }
                                });
                                ui.add_space(10.0);
                                render_video_grid(
                                    ui,
                                    items,
                                    &mut self.thumbs,
                                    &self.watch_later_ids,
                                    hide_shorts,
                                    None,
                                    actions,
                                );
                                render_load_more_footer(
                                    ui,
                                    continuation.is_some(),
                                    is_loading,
                                    actions,
                                );
                            }

                            TabPage::Playlists { lists, .. } => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("再生リスト").size(19.0).strong());
                                    if is_loading {
                                        ui.spinner();
                                    }
                                });
                                ui.add_space(8.0);
                                render_playlist_grid(ui, lists, &mut self.thumbs, actions);
                            }

                            TabPage::PlaylistDetail {
                                playlist_id,
                                title,
                                items,
                                continuation,
                                ..
                            } => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(title.as_str()).size(19.0).strong());
                                    if ui.button("マイリストへコピー…").clicked() {
                                        actions.push(UiAction::CopyPlaylistToMyLists(
                                            playlist_id.clone(),
                                            title.clone(),
                                        ));
                                    }
                                    // ほかの人のリストは、ライブラリに保存できる
                                    if !self.library.own_ids.is_empty()
                                        && !self.library.own_ids.contains(playlist_id)
                                        && (playlist_id.starts_with("PL") || playlist_id.starts_with("OL"))
                                    {
                                        let saved = self
                                            .library
                                            .saved
                                            .iter()
                                            .any(|p| p.playlist_id == *playlist_id);
                                        let label = if saved {
                                            "✓ 保存済み（解除）"
                                        } else {
                                            "＋ ライブラリに保存"
                                        };
                                        if ui.button(label).clicked() {
                                            actions.push(UiAction::SetPlaylistSaved {
                                                playlist: PlaylistSummary {
                                                    playlist_id: playlist_id.clone(),
                                                    title: title.clone(),
                                                    thumbnail_url: items
                                                        .first()
                                                        .map(|v| v.thumbnail_url.clone())
                                                        .unwrap_or_default(),
                                                    ..Default::default()
                                                },
                                                save: !saved,
                                            });
                                        }
                                    }
                                    if is_loading {
                                        ui.spinner();
                                    }
                                });
                                ui.add_space(10.0);
                                render_video_grid(
                                    ui,
                                    items,
                                    &mut self.thumbs,
                                    &self.watch_later_ids,
                                    hide_shorts,
                                    None,
                                    actions,
                                );
                                render_load_more_footer(
                                    ui,
                                    continuation.is_some(),
                                    is_loading,
                                    actions,
                                );
                            }

                            TabPage::Search {
                                query,
                                videos,
                                channels,
                                continuation,
                                ..
                            } => {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("検索結果: {query}"))
                                            .size(19.0)
                                            .strong(),
                                    );
                                    if is_loading {
                                        ui.spinner();
                                    }
                                });
                                if !channels.is_empty() {
                                    ui.add_space(8.0);
                                    for ch in channels.iter().take(4) {
                                        render_search_channel_card(
                                            ui,
                                            ch,
                                            &mut self.thumbs,
                                            actions,
                                        );
                                        ui.add_space(4.0);
                                    }
                                }
                                ui.add_space(8.0);
                                render_video_grid(
                                    ui,
                                    videos,
                                    &mut self.thumbs,
                                    &self.watch_later_ids,
                                    hide_shorts,
                                    None,
                                    actions,
                                );
                                render_load_more_footer(
                                    ui,
                                    continuation.is_some(),
                                    is_loading,
                                    actions,
                                );
                            }

                            TabPage::Channel {
                                channel_id,
                                title,
                                avatar_url,
                                subscriber_text,
                                is_subscribed,
                                subscribe_params,
                                unsubscribe_params,
                                active_tab,
                                videos,
                                tabs,
                                posts,
                                playlists,
                                continuation,
                                ..
                            } => {
                                // ページから取れなかったときは、登録一覧の画像を使う
                                let icon_url = if avatar_url.is_empty() {
                                    self.subscribed_channels
                                        .iter()
                                        .find(|c| c.channel_id == *channel_id)
                                        .map_or("", |c| c.avatar_url.as_str())
                                } else {
                                    avatar_url.as_str()
                                };
                                render_channel_header(
                                    ui,
                                    &mut self.thumbs,
                                    icon_url,
                                    channel_id,
                                    title,
                                    subscriber_text,
                                    *is_subscribed,
                                    category_of(&self.subscribed_channels, channel_id),
                                    subscribe_params.as_deref(),
                                    unsubscribe_params.as_deref(),
                                    tabs,
                                    *active_tab,
                                    is_loading,
                                    actions,
                                );
                                ui.add_space(10.0);
                                match *active_tab {
                                    ChannelTab::Playlists
                                    | ChannelTab::Releases
                                    | ChannelTab::Podcasts => {
                                        render_playlist_grid(ui, playlists, &mut self.thumbs, actions);
                                    }
                                    ChannelTab::Posts => {
                                        render_posts(ui, posts, &mut self.thumbs, is_loading, actions);
                                    }
                                    tab => {
                                        render_video_grid(
                                            ui,
                                            videos,
                                            &mut self.thumbs,
                                            &self.watch_later_ids,
                                            hide_shorts && tab != ChannelTab::Shorts,
                                            None,
                                            actions,
                                        );
                                        if tab == ChannelTab::Home && !playlists.is_empty() {
                                            ui.add_space(10.0);
                                            render_playlist_grid(ui, playlists, &mut self.thumbs, actions);
                                        }
                                    }
                                }
                                render_load_more_footer(
                                    ui,
                                    continuation.is_some(),
                                    is_loading,
                                    actions,
                                );
                            }

                            TabPage::Watch {
                                video_id,
                                details,
                                comment_draft,
                                description_expanded,
                                related_loading,
                                ..
                            } => {
                                let vid = video_id.clone();
                                let notes =
                                    self.notes_cache.get(&vid).cloned().unwrap_or_default();
                                let n_draft = self.note_drafts.entry(vid.clone()).or_default();
                                render_watch_page(
                                    ui,
                                    WatchRenderCtx {
                                        details: details.as_ref(),
                                        video_id: &vid,
                                        stream: self.resolved_stream.as_ref(),
                                        stream_error: self.stream_error.as_deref(),
                                        stream_loading: self.stream_loading,
                                        current_quality: self.current_quality,
                                        subtitles_on: self.subtitles_on,
                                        player: &self.player,
                                        status: &self.player_status,
                                        theater_mode: self.theater_mode,
                                        fullscreen_mode: self.fullscreen_mode,
                                        thumbs: &mut self.thumbs,
                                        watch_later_ids: &self.watch_later_ids,
                                        notes: &notes,
                                        comment_draft,
                                        note_draft: n_draft,
                                        description_expanded,
                                        related_loading: *related_loading,
                                        related_open: &mut self.related_open,
                                        is_logged_in: logged_in,
                                        prefs: PlayerPrefs::from_settings(&self.settings),
                                        channel_category: category_of(
                                            &self.subscribed_channels,
                                            details.as_ref().map_or("", |d| d.channel_id.as_str()),
                                        ),
                                        channel_pinned: pinned_of(
                                            &self.subscribed_channels,
                                            details.as_ref().map_or("", |d| d.channel_id.as_str()),
                                        ),
                                    },
                                    actions,
                                );
                            }

                            TabPage::MediaPlayerPlaylists { .. } => {
                                // 下の専用レンダラで描画（self借用回避のため後続で処理）
                            }
                        }
                        self.sub_feed_category_filter = next_sub_filter;

                        if matches!(
                            self.tabs[self.active_tab_idx].page,
                            TabPage::MediaPlayerPlaylists { .. }
                        ) {
                            self.render_mylists(ui, actions);
                        }
                    });

                let near_bottom = scroll_out.content_size.y > 10.0
                    && (scroll_out.state.clamped_offset().y + scroll_out.inner_rect.height())
                        >= scroll_out.content_size.y - 360.0;
                let tab = &self.tabs[self.active_tab_idx];
                if near_bottom && !tab.page.is_loading() {
                    if let Some(cont) = tab.page.continuation_token() {
                        if tab.auto_load_blocked_token.as_deref() != Some(cont) {
                            actions.push(UiAction::LoadMore);
                        }
                    }
                }
            });

        // ミニプレイヤー（Watch 画面以外にいて再生中のとき、またはピン留め中）
        let on_watch_page = matches!(self.tabs[self.active_tab_idx].page, TabPage::Watch { .. });
        if let Some(vid) = active_vid_opt {
            if !on_watch_page || self.mini_player_pinned {
                self.render_mini_player(ui.ctx(), &vid, 0, actions);
            }
        }
        // 裏の枠は、いつも小窓に出す（見えないまま音だけ鳴らさない）。
        if let Some(vid) = self.back.active_video_id.clone() {
            let place = usize::from(self.active_video_id.is_some() && (!on_watch_page || self.mini_player_pinned));
            let mut back_actions = Vec::new();
            self.swap_slots();
            self.render_mini_player(ui.ctx(), &vid, place, &mut back_actions);
            self.swap_slots();
            self.back_actions.append(&mut back_actions);
        }
    }

    fn render_mylists(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let player_dir = resolve_media_player_dir(&self.settings.media_player_dir);
        let mut requests = Vec::new();
        self.mylists.show(ui, &mut self.thumbs, player_dir, &mut requests);
        self.handle_mylist_requests(requests, actions);
    }

    fn handle_mylist_requests(
        &mut self,
        requests: Vec<crate::ui::mylists::Request>,
        actions: &mut Vec<UiAction>,
    ) {
        for r in requests {
            match r {
                crate::ui::mylists::Request::Play { video, queue } => {
                    self.playback_queue = queue;
                    self.play_from_queue = true;
                    actions.push(UiAction::PlayVideoFromContext(*video, false));
                }
                crate::ui::mylists::Request::AddTemp(video) => {
                    actions.push(UiAction::AddToTemp(*video));
                }
                crate::ui::mylists::Request::OpenManager => {
                    actions.push(UiAction::NavigateCurrent(NavTarget::MediaPlayerPlaylists));
                }
                crate::ui::mylists::Request::Toast(message, is_error) => {
                    self.show_toast(message, is_error);
                }
            }
        }
    }

    fn render_mini_player(
        &mut self,
        ctx: &egui::Context,
        video_id: &str,
        // 右から何番目の小窓か
        place: usize,
        actions: &mut Vec<UiAction>,
    ) {
        let title = self
            .find_watch_details(video_id)
            .map(|d| d.title.as_str())
            .or_else(|| self.resolved_stream.as_ref().map(|s| s.title.as_str()))
            .unwrap_or(video_id)
            .to_string();

        let screen = ctx.content_rect();
        let mini_w = 360.0;
        let mini_h = 202.0;
        let pos = egui::pos2(screen.right() - (mini_w + 20.0) * (place + 1) as f32, screen.bottom() - mini_h - 68.0);

        egui::Area::new(egui::Id::new(("floating_mini_player", place)))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.5, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        ui.set_width(mini_w);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(title).size(12.0).strong().color(TEXT_PRIMARY),
                                )
                                .truncate(),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .small_button("×")
                                    .on_hover_text("停止して閉じる")
                                    .clicked()
                                {
                                    actions.push(UiAction::PlayerStop);
                                }
                                if ui
                                    .small_button("拡大")
                                    .on_hover_text("視聴ページへ戻る")
                                    .clicked()
                                {
                                    actions.push(UiAction::FocusWatchTab);
                                }
                            });
                        });
                        render_player_box(
                            ui,
                            Vec2::new(mini_w - 12.0, mini_h),
                            &self.player,
                            &self.player_status,
                            self.resolved_stream.as_ref(),
                            self.stream_error.as_deref(),
                            self.stream_loading,
                            self.current_quality,
                            self.subtitles_on,
                            false,
                            false,
                            false,
                            None,
                            &PlayerPrefs::from_settings(&self.settings),
                            &mut self.thumbs,
                            actions,
                        );
                    });
            });
    }

    /// 残してあるログインから、画面を出さずに Cookie を取り直す。
    fn keep_login_alive(&mut self, ctx: &egui::Context) {
        if !self.session.is_logged_in() {
            return;
        }
        // 操作していなくても予定の時刻に動けるようにする。
        ctx.request_repaint_after(std::time::Duration::from_secs(if self.refresh_in_progress {
            2
        } else {
            60
        }));
        let now = Instant::now();
        if self.login_in_progress
            || self.refresh_in_progress
            || !self.keep_alive.due(now, self.innertube.session_rejected())
        {
            return;
        }
        let profile = login_profile_dir(&self.data_dir);
        if !profile.is_dir() {
            return; // 以前の版のログインは、一度ログインし直すと更新できるようになる。
        }
        self.keep_alive.started(now);
        self.refresh_in_progress = true;
        let (job, tx, epoch) = (self.job.clone(), self.bg_tx.clone(), self.auth_epoch);
        std::thread::spawn(move || {
            let res = refresh_login(job.as_deref(), &profile);
            let _ = tx.send(BgEvent::LoginRefreshed(epoch, res));
        });
    }

    fn web_backend(&self, method: WriteMethod) -> Option<Arc<dyn playlist_core::remote::WebBackend>> {
        match method {
            WriteMethod::Api => None,
            WriteMethod::Web => Some(Arc::new(WebPlaylists(self.innertube.clone()))),
        }
    }

    /// ログイン・API の取得・接続の3タブを描き、操作を実行する。
    fn render_connect_tab(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let credentials = self.mylists.credentials_status();
        let status = ConnectStatus {
            method: self.settings.write_method,
            authorized: std::path::Path::new(&credentials.dir).join("token.json").exists(),
            configured: credentials.configured,
            embedded: credentials.embedded,
            dir: credentials.dir,
            logged_in: self.session.is_logged_in(),
            session_rejected: self.innertube.session_rejected(),
            busy: self.mylists.is_busy(),
        };
        let event = match self.settings_tab {
            SettingsTab::Login => login_tab(ui, &status),
            SettingsTab::ApiGuide => api_guide_tab(ui),
            _ => connect_tab(ui, &mut self.connect, &status),
        };
        let Some(event) = event else {
            return;
        };
        let result = match event {
            ConnectEvent::SetMethod(method) => {
                let web = self.web_backend(method);
                self.mylists.switch_backend(web).map(|()| {
                    self.settings.write_method = method;
                    self.settings_draft.write_method = method;
                    let _ = lock_db(&self.db).save_settings(&self.settings);
                    Some("接続の方式を切り替えました。リストは開くときに取り直します")
                })
            }
            ConnectEvent::ImportDownloaded => self
                .mylists
                .save_credentials(None)
                .map(|()| Some("クライアント情報を取り込みました。次に「接続テスト」を押してください")),
            ConnectEvent::SaveCredentials => {
                let typed = (self.connect.client_id.clone(), self.connect.client_secret.clone());
                self.mylists.save_credentials(Some(typed)).map(|()| {
                    self.connect = ConnectState::default();
                    Some("保存しました。次に「接続テスト」を押してください")
                })
            }
            ConnectEvent::ClearAuth => self.mylists.clear_auth().map(|()| Some("許可を解除しました")),
            ConnectEvent::Test => {
                self.mylists.test_connection();
                Ok(None)
            }
            ConnectEvent::Login => {
                actions.push(UiAction::StartGoogleLogin);
                Ok(None)
            }
            ConnectEvent::Logout => {
                actions.push(UiAction::LogoutGoogle);
                Ok(None)
            }
            ConnectEvent::ShowTab(tab) => {
                self.settings_tab = tab;
                Ok(None)
            }
        };
        match result {
            Ok(Some(message)) => self.show_toast(message, false),
            Ok(None) => {}
            Err(e) => self.show_toast(e, true),
        }
    }

    fn render_settings_modal(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        if !self.show_settings_modal {
            return;
        }
        let mut open = self.show_settings_modal;
        egui::Window::new("設定")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.horizontal_wrapped(|ui| {
                    for (tab, label) in SettingsTab::ALL {
                        ui.selectable_value(&mut self.settings_tab, tab, label);
                    }
                });
                ui.separator();
                // タブを替えても窓の大きさが変わらないよう、高さを固定する。
                let height = (ctx.content_rect().height() - 200.0).clamp(200.0, 420.0);
                egui::ScrollArea::vertical()
                    .id_salt(("settings_tab", self.settings_tab as u8))
                    .max_height(height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                let tab = self.settings_tab;
                if matches!(tab, SettingsTab::Login | SettingsTab::ApiGuide | SettingsTab::Connect) {
                    self.render_connect_tab(ui, actions);
                }
                if tab == SettingsTab::Login {
                    ui.add_space(6.0);
                    ui.checkbox(
                        &mut self.settings_draft.sync_google_history,
                        "Googleアカウントの視聴履歴・途中再生を同期する",
                    );
                }
                if tab == SettingsTab::View {
                ui.horizontal(|ui| {
                    ui.label("優先画質:");
                    egui::ComboBox::from_id_salt("settings_quality")
                        .selected_text(format!("{}p", self.settings_draft.preferred_quality_height))
                        .show_ui(ui, |ui| {
                            for h in [2160u32, 1440, 1080, 720, 480, 360] {
                                ui.selectable_value(
                                    &mut self.settings_draft.preferred_quality_height,
                                    h,
                                    format!("{h}p"),
                                );
                            }
                        });
                });
                ui.add_space(4.0);
                readahead_rows(ui, &mut self.settings_draft);
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("スクロール量:");
                    ui.add(
                        egui::Slider::new(&mut self.settings_draft.scroll_speed, 0.25..=5.0)
                            .step_by(0.05)
                            .suffix("x"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("プリセット:").size(11.5).color(TEXT_SECONDARY));
                    for preset in [0.5_f32, 1.0, 1.5, 2.0, 3.0] {
                        let selected = (self.settings_draft.scroll_speed - preset).abs() < 0.01;
                        if ui
                            .selectable_label(selected, format!("{preset:.1}x"))
                            .clicked()
                        {
                            self.settings_draft.scroll_speed = preset;
                        }
                    }
                    ui.label(
                        RichText::new("(変更中も即反映)")
                            .size(11.0)
                            .color(TEXT_SECONDARY),
                    );
                });
                ui.add_space(4.0);
                ui.checkbox(
                    &mut self.settings_draft.autoplay_next,
                    "再生終了後に次の関連動画を自動再生する",
                );
                ui.checkbox(
                    &mut self.settings_draft.hide_shorts,
                    "一覧からショート動画を隠す",
                );
                ui.add_space(4.0);
                ui.label("Youtube_MediaPlayer フォルダパス:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings_draft.media_player_dir)
                        .hint_text(r"空欄なら自動検出 (例: C:\path\to\Youtube_MediaPlayer)")
                        .desired_width(400.0),
                );

                }
                if tab == SettingsTab::Gesture {
                    gesture_tab(ui, &mut self.settings_draft.gestures);
                }
                if tab == SettingsTab::Ai {
                ui.label(RichText::new("🤖 AI チャンネル分類設定").strong());
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.label("AI プロバイダ:");
                    let before = self.settings_draft.ai_provider;
                    egui::ComboBox::from_id_salt("settings_ai_provider")
                        .width(280.0)
                        .selected_text(self.settings_draft.ai_provider.label())
                        .show_ui(ui, |ui| {
                            let selected = self.settings_draft.ai_provider;
                            let mut list = vec![AiProvider::Gemini, AiProvider::OpenAi, AiProvider::LocalLlm];
                            list.extend(&self.ai_clis);
                            if !list.contains(&selected) {
                                list.push(selected);
                            }
                            for p in list {
                                ui.selectable_value(&mut self.settings_draft.ai_provider, p, p.label());
                            }
                        });
                    // 別のプロバイダのモデル名は使えないので消す。
                    if self.settings_draft.ai_provider != before {
                        self.settings_draft.ai_model.clear();
                        self.settings_draft.ai_cli_model.clear();
                    }
                    if ui.button("プロバイダを読み込む").clicked() {
                        actions.push(UiAction::ReloadAiProviders);
                    }
                });
                if self.ai_clis.is_empty() {
                    ui.label(RichText::new("対応する CLI（claude / codex / gemini / grok）は見つかりませんでした").size(11.0).color(TEXT_SECONDARY));
                }
                let provider = self.settings_draft.ai_provider;
                if let Some(command) = crate::ai_cli::command_name(provider) {
                    if !self.ai_clis.contains(&provider) {
                        ui.label(RichText::new(format!("{command} がこの PC に見つかりません")).color(YT_RED));
                    }
                    ui.label(RichText::new(format!(
                        "{command} にログイン済みなら、API キーは要りません。チャンネル名とハンドルが、そのサービスへ送られます。"
                    )).size(11.0).color(TEXT_SECONDARY));
                    self.model_row(ui, provider, "CLI の既定", actions);
                } else {
                ui.label("エンドポイント URL（空欄ならデフォルトを使用）:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings_draft.ai_endpoint)
                        .hint_text(self.settings_draft.ai_provider.default_endpoint())
                        .desired_width(420.0),
                );

                let key_hint = if self.settings_draft.ai_provider == AiProvider::LocalLlm {
                    "ローカルLLMでは通常空欄可（Windows DPAPIで暗号化保存）"
                } else {
                    "APIキーを入力（Windows DPAPIで暗号化保存）"
                };
                ui.label("API キー:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.ai_api_key)
                            .password(!self.ai_show_api_key)
                            .hint_text(key_hint)
                            .desired_width(355.0),
                    );
                    ui.checkbox(&mut self.ai_show_api_key, "表示");
                });
                self.model_row(ui, provider, provider.default_model(), actions);
                }

                if ui
                    .add_enabled(!self.ai_test_running, egui::Button::new("この AI を試す"))
                    .clicked()
                {
                    actions.push(UiAction::TestAi);
                }
                if self.ai_test_running {
                    ui.spinner();
                }

                ui.label("希望する大分類（任意・カンマ区切り）:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings_draft.ai_custom_categories)
                        .hint_text("例: ゲーム, 音楽, 技術・IT, VTuber, ニュース, 雑学")
                        .desired_width(420.0),
                );
                }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("保存").clicked() {
                        actions.push(UiAction::SaveSettings);
                    }
                    if self.settings_tab == SettingsTab::Ai
                        && ui.button("保存して未分類をAI分類").clicked()
                    {
                        actions.push(UiAction::SaveSettings);
                        actions.push(UiAction::StartAiCategorize {
                            only_uncategorized: true,
                        });
                    }
                    if ui.button("キャンセル").clicked() {
                        actions.push(UiAction::ToggleSettingsModal);
                    }
                    ui.label(
                        RichText::new("ログインと接続の操作は、すぐに反映されます")
                            .size(11.0)
                            .color(TEXT_SECONDARY),
                    );
                });
            });
        self.show_settings_modal = open;
    }

    /// モデルの選択。一覧にない名前は、横の欄に入力する。
    fn model_row(
        &mut self,
        ui: &mut egui::Ui,
        provider: AiProvider,
        default: &str,
        actions: &mut Vec<UiAction>,
    ) {
        let models = match &self.ai_models {
            Some((p, list)) if *p == provider => list.as_slice(),
            _ => &[],
        };
        let value = if crate::ai_cli::command_name(provider).is_some() {
            &mut self.settings_draft.ai_cli_model
        } else {
            &mut self.settings_draft.ai_model
        };
        let default_label = format!("既定（{default}）");
        ui.label("モデル:");
        ui.horizontal(|ui| {
            let selected = if value.is_empty() { default_label.clone() } else { value.clone() };
            egui::ComboBox::from_id_salt("settings_ai_model")
                .width(260.0)
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    ui.selectable_value(value, String::new(), &default_label);
                    for m in models {
                        ui.selectable_value(value, m.clone(), m);
                    }
                    if models.is_empty() {
                        ui.label(RichText::new("「モデルを読み込む」で一覧が出ます").weak().size(11.0));
                    }
                });
            if ui
                .add_enabled(!self.ai_models_loading, egui::Button::new("モデルを読み込む"))
                .clicked()
            {
                actions.push(UiAction::LoadAiModels);
            }
            if self.ai_models_loading {
                ui.spinner();
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("一覧にない名前は入力:").size(11.0).color(TEXT_SECONDARY));
            ui.add(egui::TextEdit::singleline(value).desired_width(260.0));
        });
    }

    fn render_channel_category_modal(
        &mut self,
        ctx: &egui::Context,
        actions: &mut Vec<UiAction>,
    ) {
        let Some((channel_id, channel_title, mut draft)) = self.editing_channel_category.take()
        else {
            return;
        };
        let categories: Vec<String> = channel_sort::flatten(&channel_sort::tree(
            self.subscribed_channels.iter().map(|ch| (ch.category.as_str(), ())),
        ))
        .into_iter()
        .map(|row| row.2)
        .collect();
        let CategoryAnswer { commit, cancel, unsubscribe, .. } =
            category_window(ctx, &channel_title, &categories, &mut draft);

        if unsubscribe {
            actions.push(UiAction::ToggleSubscribe {
                channel_id,
                subscribe: false,
                params: None,
            });
        } else if commit {
            actions.push(UiAction::SetChannelCategory {
                channel_id,
                category: draft.trim().to_string(),
            });
        } else if !cancel {
            self.editing_channel_category = Some((channel_id, channel_title, draft));
        }
    }

    /// 登録したばかりのチャンネルを一覧に加え、区分を選ぶ画面を出す。
    fn ask_category(&mut self, channel_id: &str) {
        if !self.subscribed_channels.iter().any(|c| c.channel_id == channel_id) {
            // 区分は一覧にあるチャンネルにしか保存できないので、同期を待たずに加える
            let ch = channel_on_pages(self.tabs.iter().map(|t| &t.page), channel_id);
            let mut guard = lock_db(&self.db);
            let added = guard
                .replace_subscriptions(std::slice::from_ref(&ch))
                .and_then(|()| guard.list_subscriptions());
            drop(guard);
            match added {
                Ok(list) => self.subscribed_channels = list,
                Err(e) => return self.show_toast(e.to_string(), true),
            }
        }
        if self.ai_categorize_in_progress {
            return;
        }
        if let Some(c) = self.subscribed_channels.iter().find(|c| c.channel_id == channel_id) {
            self.editing_channel_category =
                Some((c.channel_id.clone(), c.title.clone(), c.category.clone()));
        }
    }

    /// 開いている画面の登録ボタンをそろえる。
    fn mark_subscribed(&mut self, channel: &str, subscribed: bool) {
        for tab in &mut self.tabs {
            match &mut tab.page {
                TabPage::Watch { details: Some(d), .. } if d.channel_id == channel => {
                    d.is_subscribed = subscribed;
                }
                TabPage::Channel { channel_id, is_subscribed, .. } if channel_id == channel => {
                    *is_subscribed = subscribed;
                }
                _ => {}
            }
        }
    }

    fn change_subscription(&mut self, channel_id: String, subscribe: bool, params: Option<String>) {
        self.mark_subscribed(&channel_id, subscribe);
        let client = self.innertube.clone();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let result = client
                .set_subscribe(&channel_id, subscribe, params.as_deref())
                .map_err(|e| e.to_string());
            let _ = tx.send(BgEvent::SubscriptionChanged { channel_id, subscribe, result });
        });
    }

    fn render_unsubscribe_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        let Some((channel_id, title, params)) = self.confirm_unsubscribe.take() else {
            return;
        };
        match unsubscribe_dialog(ctx, &title) {
            Some(true) => actions.push(UiAction::ConfirmUnsubscribe { channel_id, params }),
            Some(false) => {}
            None => self.confirm_unsubscribe = Some((channel_id, title, params)),
        }
    }

    fn render_enlarged_thumbnail(&mut self, ctx: &egui::Context) {
        let Some(video_id) = self.enlarged_thumbnail.take() else {
            return;
        };
        // 戻る操作などで別の画面になったら閉じる
        let shown = matches!(
            &self.tabs[self.active_tab_idx].page,
            TabPage::Watch { video_id: shown, .. } if *shown == video_id
        );
        if shown && !thumbnail_dialog(ctx, &mut self.thumbs, &video_id) {
            self.enlarged_thumbnail = Some(video_id);
        }
    }

    fn persist_settings(&mut self) {
        let saved = lock_db(&self.db).save_settings(&self.settings);
        if let Err(e) = saved {
            self.show_toast(e.to_string(), true);
        }
    }

    fn show_category_editor(&mut self, ctx: &egui::Context) {
        let changes = self.category_editor.show(
            &mut self.thumbs,
            ctx,
            &self.subscribed_channels,
            self.ai_categorize_in_progress,
        );
        if changes.is_empty() {
            return;
        }
        let res = {
            let mut guard = lock_db(&self.db);
            guard
                .update_channel_categories(&changes)
                .and_then(|n| Ok((n, guard.list_subscriptions()?)))
        };
        match res {
            Ok((count, merged)) => {
                self.subscribed_channels = merged;
                self.show_toast(format!("{count} チャンネルの区分を変更しました"), false);
            }
            Err(e) => self.show_toast(e.to_string(), true),
        }
    }

    fn render_toast(&mut self, ctx: &egui::Context) {
        if let Some((msg, is_err, at)) = &self.toast_msg {
            if at.elapsed() > Duration::from_secs(4) {
                self.toast_msg = None;
                return;
            }
            let bg = if *is_err {
                Color32::from_rgb(130, 30, 30)
            } else {
                Color32::from_rgb(35, 85, 55)
            };
            egui::Area::new(egui::Id::new("toast_overlay"))
                .order(egui::Order::Tooltip)
                .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(bg)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(14, 8))
                        .show(ui, |ui| {
                            ui.label(RichText::new(msg).color(Color32::WHITE).size(13.0));
                        });
                });
        }
    }
}

/// 左ペインのチャンネル1行。先頭の星でお気に入りを切り替える。
fn channel_row(
    ui: &mut egui::Ui,
    thumbs: &mut ThumbnailCache,
    ch: &ChannelSummary,
    actions: &mut Vec<UiAction>,
    open_cat_editor: &mut Option<(String, String, String)>,
) {
    ui.horizontal(|ui| {
        let pin_icon = if ch.pinned { "★" } else { "☆" };
        if ui.small_button(pin_icon).clicked() {
            actions.push(UiAction::ToggleChannelPin(ch.channel_id.clone()));
        }
        let icon = thumbs.avatar(ui, &ch.avatar_url, 20.0);
        let prefix = if ch.is_live { "🔴 " } else { "" };
        let label = ui.add(
            egui::Label::new(
                RichText::new(format!("{prefix}{}", ch.title)).size(12.5),
            )
            .truncate()
            .sense(Sense::click()),
        );
        let resp = icon | label;
        let target = NavTarget::Channel {
            channel_id: ch.channel_id.clone(),
            title: ch.title.clone(),
        };
        if resp.middle_clicked() {
            actions.push(UiAction::OpenInNewTab(target.clone(), false));
        } else if resp.clicked() {
            actions.push(UiAction::NavigateCurrent(target.clone()));
        }
        resp.context_menu(|ui| {
            if ui.button("新しいタブで開く").clicked() {
                actions.push(UiAction::OpenInNewTab(target, false));
                ui.close();
            }
            let pin_txt = if ch.pinned {
                "お気に入りから外す"
            } else {
                "お気に入りに追加"
            };
            if ui.button(pin_txt).clicked() {
                actions.push(UiAction::ToggleChannelPin(
                    ch.channel_id.clone(),
                ));
                ui.close();
            }
            if ui.button("チャンネル登録を解除...").clicked() {
                actions.push(UiAction::ToggleSubscribe {
                    channel_id: ch.channel_id.clone(),
                    subscribe: false,
                    params: None,
                });
                ui.close();
            }
            ui.separator();
            if ui.button("カテゴリを変更...").clicked() {
                *open_cat_editor = Some((
                    ch.channel_id.clone(),
                    ch.title.clone(),
                    ch.category.clone(),
                ));
                ui.close();
            }
        });
    });
}

/// 区分の新着なら、対象のチャンネル ID。区分の中身が変わったら読み直すために使う。
fn member_ids(channels: &[ChannelSummary], target: &NavTarget) -> Vec<String> {
    match target {
        NavTarget::CategoryFeed { path } => {
            category_feed::members(channels, path).into_iter().map(|c| c.channel_id).collect()
        }
        _ => Vec::new(),
    }
}

/// 星を付けたチャンネル（お気に入り）と、外した直後で残しているもの。
fn favorites<'a>(
    channels: &'a [ChannelSummary],
    kept: &std::collections::HashSet<String>,
) -> Vec<&'a ChannelSummary> {
    channels.iter().filter(|c| c.pinned || kept.contains(&c.channel_id)).collect()
}

/// 星の付け外し。並びは変えず、外したものは `kept` に覚える。
fn toggle_star(
    channels: &mut [ChannelSummary],
    kept: &mut std::collections::HashSet<String>,
    channel_id: &str,
) {
    if let Some(ch) = channels.iter_mut().find(|c| c.channel_id == channel_id) {
        ch.pinned = !ch.pinned;
        if ch.pinned {
            kept.remove(channel_id);
        } else {
            kept.insert(channel_id.to_string());
        }
    }
}

/// 登録解除の確認。Some(true) は解除、Some(false) は取りやめ、None は開いたまま。
/// 開くと「登録解除」が選ばれ、Tab でキャンセルと行き来し、Enter で決める。
/// 拡大したサムネイル。画像か外側を押すか、Esc で閉じる。閉じるなら true。
fn thumbnail_dialog(ctx: &egui::Context, thumbs: &mut ThumbnailCache, video_id: &str) -> bool {
    let screen = ctx.content_rect().size();
    let width = (screen.x * 0.8).min(screen.y * 0.8 * 16.0 / 9.0).min(1280.0);
    let size = Vec2::new(width, width * 9.0 / 16.0);
    let mut clicked = false;
    let modal = egui::Modal::new(egui::Id::new("enlarged_thumbnail")).show(ctx, |ui| {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        // 大きい画像が無い動画や、届くまでの間は、一覧と同じ小さい画像を引き伸ばす
        let large = format!("https://i.ytimg.com/vi/{video_id}/maxresdefault.jpg");
        let texture = match thumbs.get_or_request(&large).map(|t| t.id()) {
            Some(id) => Some(id),
            None => thumbs
                .get_or_request(&thumbnail_url_16x9(video_id))
                .map(|t| t.id()),
        };
        if let Some(id) = texture {
            egui::Image::from_texture((id, rect.size())).paint_at(ui, rect);
        }
        clicked = resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
    });
    clicked || modal.should_close()
}

fn unsubscribe_dialog(ctx: &egui::Context, title: &str) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new("confirm_unsubscribe")).show(ctx, |ui| {
        ui.set_max_width(360.0);
        ui.label(format!("「{title}」のチャンネル登録を解除しますか？"));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let remove = ui.button("登録解除");
            let cancel = ui.button("キャンセル");
            if remove.clicked() {
                answer = Some(true);
            }
            if cancel.clicked() {
                answer = Some(false);
            }
            // Tab は egui の順送りに任せず、2つのボタンの間だけで動かす
            let on_cancel = cancel.has_focus();
            let tab = ui.input(|i| i.key_pressed(Key::Tab));
            let next = if on_cancel != tab { &cancel } else { &remove };
            next.request_focus();
            ui.memory_mut(|m| {
                let filter = egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: false,
                };
                m.set_focus_lock_filter(next.id, filter);
            });
        });
    });
    if answer.is_none() && modal.should_close() {
        answer = Some(false);
    }
    answer
}

/// いま開いているチャンネルが登録済みなら、解除の確認に出す（ID, 名前, 解除用の値）。
fn unsubscribe_target(
    page: &TabPage,
    subscribed: &[ChannelSummary],
) -> Option<(String, String, Option<String>)> {
    let TabPage::Channel { channel_id, title, is_subscribed, unsubscribe_params, .. } = page else {
        return None;
    };
    let listed = subscribed.iter().find(|c| c.channel_id == *channel_id);
    if listed.is_none() && !is_subscribed {
        return None;
    }
    let name = listed.map_or(title, |c| &c.title);
    Some((channel_id.clone(), name.clone(), unsubscribe_params.clone()))
}

/// 登録一覧から、チャンネルの区分を引く。一覧に無ければ空。
fn category_of<'a>(channels: &'a [ChannelSummary], channel_id: &str) -> &'a str {
    channels
        .iter()
        .find(|c| c.channel_id == channel_id)
        .map_or("", |c| c.category.as_str())
}

/// 登録一覧から、お気に入りかどうかを引く。一覧に無ければ None。
fn pinned_of(channels: &[ChannelSummary], channel_id: &str) -> Option<bool> {
    channels.iter().find(|c| c.channel_id == channel_id).map(|c| c.pinned)
}

/// 開いている画面から、そのチャンネルの名前と画像を拾う。見つからなければ ID を名前にする。
fn channel_on_pages<'a>(
    pages: impl Iterator<Item = &'a TabPage>,
    channel_id: &str,
) -> ChannelSummary {
    let mut found = None;
    for page in pages {
        found = match page {
            TabPage::Watch { details: Some(d), .. } if d.channel_id == channel_id => {
                Some(ChannelSummary {
                    title: d.channel.clone(),
                    avatar_url: d.channel_avatar_url.clone(),
                    ..Default::default()
                })
            }
            TabPage::Channel { channel_id: id, title, handle, avatar_url, .. }
                if id == channel_id =>
            {
                Some(ChannelSummary {
                    title: title.clone(),
                    handle: handle.clone(),
                    avatar_url: avatar_url.clone(),
                    ..Default::default()
                })
            }
            TabPage::Search { channels, .. } => {
                channels.iter().find(|c| c.channel_id == channel_id).cloned()
            }
            TabPage::Home { videos, .. } => videos
                .iter()
                .find(|v| v.channel_id == channel_id)
                .map(|v| ChannelSummary { title: v.channel.clone(), ..Default::default() }),
            _ => None,
        };
        if found.is_some() {
            break;
        }
    }
    let mut ch = found.unwrap_or_default();
    ch.channel_id = channel_id.to_string();
    if ch.title.is_empty() {
        ch.title = channel_id.to_string();
    }
    ch.category.clear();
    ch
}

/// 区分の画面で押されたもの。
struct CategoryAnswer {
    commit: bool,
    cancel: bool,
    unsubscribe: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    rect: egui::Rect,
}

/// 画面の上下に残す余白。
const DIALOG_MARGIN: f32 = 60.0;

/// チャンネルの区分を選ぶ画面。区分が多いときは、一覧だけがスクロールする。
fn category_window(
    ctx: &egui::Context,
    channel_title: &str,
    categories: &[String],
    draft: &mut String,
) -> CategoryAnswer {
    let mut open = true;
    let mut commit = false;
    let mut cancel = false;
    let mut unsubscribe = false;
    // 一覧以外（見出し、入力欄、ボタン）が使う高さを引く
    let list_height = (ctx.content_rect().height() - DIALOG_MARGIN * 2.0 - 190.0).max(80.0);

    let shown = egui::Window::new("チャンネルの区分")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_width(320.0);
            ui.label(RichText::new(channel_title).strong());
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height(list_height)
                .min_scrolled_height(list_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if ui.selectable_label(draft.trim().is_empty(), "未分類").clicked() {
                        draft.clear();
                    }
                    for c in categories {
                        let resp = ui.selectable_label(draft.as_str() == c, c);
                        if resp.clicked() {
                            *draft = c.clone();
                        }
                        if resp.double_clicked() {
                            commit = true;
                        }
                    }
                });
            ui.add_space(6.0);
            ui.label("区分（大/中/小 の形。空欄で「未分類」）:");
            let resp = ui.add(
                egui::TextEdit::singleline(draft)
                    .hint_text("例: ゲーム, 音楽, 技術・IT")
                    .desired_width(300.0),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                commit = true;
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("保存").clicked() {
                    commit = true;
                }
                if ui.button("あとで").clicked() {
                    cancel = true;
                }
                ui.separator();
                if ui.button("チャンネル登録を解除...").clicked() {
                    unsubscribe = true;
                }
            });
        });

    CategoryAnswer {
        commit,
        cancel: cancel || !open,
        unsubscribe,
        rect: shown.map_or(egui::Rect::NOTHING, |r| r.response.rect),
    }
}

/// 先読みの長さと方法の設定欄。
fn readahead_rows(ui: &mut egui::Ui, settings: &mut AppSettings) {
    let label = |secs: u32| if secs < 60 { format!("{secs}秒") } else { format!("{}分", secs / 60) };
    ui.horizontal(|ui| {
        ui.label("先読みの長さ:");
        egui::ComboBox::from_id_salt("settings_readahead")
            .selected_text(label(settings.readahead_secs))
            .show_ui(ui, |ui| {
                for secs in [30u32, 60, 120, 300] {
                    ui.selectable_value(&mut settings.readahead_secs, secs, label(secs));
                }
            });
    });
    ui.horizontal(|ui| {
        ui.label("先読みの方法:");
        ui.radio_value(&mut settings.readahead_batch, true, "まとめて読む");
        ui.radio_value(&mut settings.readahead_batch, false, "常に読み足す");
    });
    let secs = settings.readahead_secs;
    let note = if settings.readahead_batch {
        format!("残りが{}秒を切ったら、また{}先まで読みます。長くするほど使用メモリが増えます。", secs * 3 / 4, label(secs))
    } else {
        format!("常に{}先まで読み足します。長くするほど使用メモリが増えます。", label(secs))
    };
    ui.label(RichText::new(note).size(11.0).color(TEXT_SECONDARY));
}

fn gesture_tab(ui: &mut egui::Ui, settings: &mut GestureSettings) {
    ui.checkbox(&mut settings.enabled, "マウスジェスチャーを使う");
    ui.label(
        RichText::new("右ボタンを押したまま動かして、離すと実行します。動かさなければ、いつもの右クリックです。")
            .size(11.5)
            .color(TEXT_SECONDARY),
    );
    ui.add_space(6.0);
    ui.add_enabled_ui(settings.enabled, |ui| {
        egui::Grid::new("gesture_grid").striped(true).spacing([24.0, 6.0]).show(ui, |ui| {
            for (pattern, arrows) in gesture::PATTERNS {
                ui.label(RichText::new(arrows).size(16.0));
                let mut action = settings.action(pattern);
                egui::ComboBox::from_id_salt(("gesture", pattern))
                    .width(240.0)
                    .selected_text(action.label())
                    .show_ui(ui, |ui| {
                        for (value, label) in GestureAction::ALL {
                            ui.selectable_value(&mut action, value, label);
                        }
                    });
                if action != settings.action(pattern) {
                    settings.actions.insert(pattern.to_string(), action);
                }
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        if ui.button("初期設定に戻す").clicked() {
            settings.actions = GestureSettings::default().actions;
        }
    });
}

fn render_search_channel_card(
    ui: &mut egui::Ui,
    ch: &ChannelSummary,
    thumbs: &mut ThumbnailCache,
    actions: &mut Vec<UiAction>,
) {
    egui::Frame::new()
        .fill(BG_CARD)
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let resp = thumbs.avatar(ui, &ch.avatar_url, 48.0);
                if resp.clicked() {
                    actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                        channel_id: ch.channel_id.clone(),
                        title: ch.title.clone(),
                    }));
                }
                ui.vertical(|ui| {
                    let r = ui.add(
                        egui::Label::new(
                            RichText::new(&ch.title)
                                .size(14.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        )
                        .sense(Sense::click()),
                    );
                    if r.clicked() {
                        actions.push(UiAction::NavigateCurrent(NavTarget::Channel {
                            channel_id: ch.channel_id.clone(),
                            title: ch.title.clone(),
                        }));
                    }
                    if !ch.subscriber_count_text.is_empty() || !ch.handle.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "{}  {}",
                                ch.handle, ch.subscriber_count_text
                            ))
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                        );
                    }
                });
            });
        });
}

#[allow(clippy::too_many_arguments)]
/// 再生リストの動画を、続きのページも含めてすべて取得する（InnerTube。クォータは使わない）。
fn collect_playlist_videos(
    client: &InnerTubeClient,
    playlist_id: &str,
) -> Result<Vec<VideoSummary>, String> {
    let mut all = Vec::new();
    let mut continuation: Option<String> = None;
    loop {
        let feed = client
            .fetch_playlist(playlist_id, continuation.as_deref())
            .map_err(|e| e.to_string())?;
        let added = extend_unique_videos(&mut all, feed.videos);
        continuation = feed.continuation;
        // YouTube の再生リストの上限は 5,000本
        if continuation.is_none() || added == 0 || all.len() >= 5000 {
            return Ok(all);
        }
    }
}

fn render_channel_header(
    ui: &mut egui::Ui,
    thumbs: &mut ThumbnailCache,
    avatar_url: &str,
    channel_id: &str,
    title: &str,
    subscriber_text: &str,
    is_subscribed: bool,
    category: &str,
    subscribe_params: Option<&str>,
    unsubscribe_params: Option<&str>,
    tabs: &[ChannelTab],
    active_tab: ChannelTab,
    is_loading: bool,
    actions: &mut Vec<UiAction>,
) {
    egui::Frame::new()
        .fill(BG_CARD)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                thumbs.avatar(ui, avatar_url, 56.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).size(20.0).strong());
                        if is_loading {
                            ui.spinner();
                        }
                    });
                    if !subscriber_text.is_empty() {
                        ui.label(
                            RichText::new(subscriber_text)
                                .size(12.5)
                                .color(TEXT_SECONDARY),
                        );
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if is_subscribed {
                        category_button(ui, channel_id, category, unsubscribe_params, actions);
                        return;
                    }
                    let btn = egui::Button::new(
                        RichText::new("チャンネル登録").color(Color32::BLACK),
                    )
                    .fill(Color32::WHITE);
                    if ui.add(btn).clicked() {
                        actions.push(UiAction::ToggleSubscribe {
                            channel_id: channel_id.to_string(),
                            subscribe: true,
                            params: subscribe_params.map(|s| s.to_string()),
                        });
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for &tab in tabs {
                    if ui.selectable_label(active_tab == tab, tab.label()).clicked() {
                        actions.push(UiAction::SwitchChannelTab(tab));
                    }
                }
            });
        });
}

fn render_posts(
    ui: &mut egui::Ui,
    posts: &[crate::model::PostItem],
    thumbs: &mut ThumbnailCache,
    is_loading: bool,
    actions: &mut Vec<UiAction>,
) {
    if posts.is_empty() && !is_loading {
        ui.label(RichText::new("投稿が見つかりませんでした。").color(TEXT_SECONDARY));
    }
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    for p in posts {
        egui::Frame::new()
            .fill(BG_CARD)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width().min(720.0));
                ui.label(RichText::new(format!("{}  {}", p.author, p.published)).color(TEXT_SECONDARY));
                ui.label(&p.text);
                if !p.image_url.is_empty()
                    && let Some(tex) = thumbs.get_or_request(&p.image_url)
                {
                    let size = tex.size_vec2();
                    let w = size.x.min(420.0);
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(w, w * size.y / size.x.max(1.0)),
                        egui::Sense::hover(),
                    );
                    ui.painter().image(tex.id(), rect, uv, Color32::WHITE);
                }
                if let Some(v) = &p.video
                    && ui.link(format!("▶ {}", v.title)).clicked()
                {
                    actions.push(UiAction::PlayVideoFromContext(v.clone(), false));
                }
                if !p.likes.is_empty() {
                    ui.label(RichText::new(format!("👍 {}", p.likes)).color(TEXT_SECONDARY));
                }
            });
        ui.add_space(8.0);
    }
}

impl eframe::App for YoutubeBrowserApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let speed = if self.show_settings_modal {
            self.settings_draft.clamped_scroll_speed()
        } else {
            self.settings.clamped_scroll_speed()
        };
        if (speed - 1.0).abs() > f32::EPSILON {
            let zoom_mod = ctx.options(|o| o.input_options.zoom_modifier);
            scale_scroll_events(&mut raw_input.events, speed, zoom_mod);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut mylist_requests = Vec::new();
        self.mylists.poll(&mut mylist_requests);
        self.mylists.show_dialogs(&mut mylist_requests);
        let mut mylist_actions = Vec::new();
        self.handle_mylist_requests(mylist_requests, &mut mylist_actions);
        for a in mylist_actions {
            self.apply_action(a, ui.ctx());
        }
        let ctx = ui.ctx().clone();
        let marked: Arc<HashSet<String>> =
            Arc::new(self.library.bookmarks.iter().map(|v| v.video_id.clone()).collect());
        ctx.data_mut(|d| d.insert_temp(bookmarked_ids_key(), marked));

        self.thumbs.poll_uploads(&ctx);
        self.handle_ipc(&ctx);
        self.poll_bg_events(&ctx);
        self.keep_login_alive(&ctx);
        self.tick_players(&ctx);
        self.update_suggestions_if_needed();
        self.handle_shortcuts(&ctx);
        self.handle_gestures(&ctx);

        // ウィンドウの画面モード（最大化・通常サイズ・位置）を保持・保存
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        let (minimized, maximized, viewport_fullscreen, outer_rect, inner_rect) = ctx.input(|i| {
            let vp = i.viewport();
            (
                vp.minimized.unwrap_or(false),
                vp.maximized.unwrap_or(false),
                vp.fullscreen.unwrap_or(false),
                vp.outer_rect,
                vp.inner_rect,
            )
        });
        let is_fullscreen = viewport_fullscreen || self.fullscreen_mode;
        if !minimized {
            let mut mode_changed = false;
            if !is_fullscreen {
                if self.window_bounds.maximized != maximized {
                    self.window_bounds.maximized = maximized;
                    self.window_bounds_dirty = true;
                    mode_changed = true;
                }
                if !maximized {
                    if let Some(outer) = outer_rect {
                        if outer.left() > -10000.0 && outer.top() > -10000.0 {
                            let nx = outer.left();
                            let ny = outer.top();
                            if (self.window_bounds.x - nx).abs() > 0.5
                                || (self.window_bounds.y - ny).abs() > 0.5
                            {
                                self.window_bounds.x = nx;
                                self.window_bounds.y = ny;
                                self.window_bounds_dirty = true;
                            }
                        }
                    }
                    if let Some(inner) = inner_rect {
                        if inner.width() >= 640.0 && inner.height() >= 480.0 {
                            let nw = inner.width();
                            let nh = inner.height();
                            if (self.window_bounds.width - nw).abs() > 0.5
                                || (self.window_bounds.height - nh).abs() > 0.5
                            {
                                self.window_bounds.width = nw;
                                self.window_bounds.height = nh;
                                self.window_bounds_dirty = true;
                            }
                        }
                    }
                }
            }
            if close_requested
                || mode_changed
                || (self.window_bounds_dirty
                    && self.last_window_save_at.elapsed() >= Duration::from_secs(2))
            {
                self.last_window_save_at = Instant::now();
                self.window_bounds_dirty = false;
                save_window_bounds(&self.data_dir, self.window_bounds);
            }
        }

        // 名前の変更や移動で無くなった区分は、絞り込みから外す。
        for filter in [&mut self.sidebar_selected_category, &mut self.sub_feed_category_filter] {
            if filter.as_deref().is_some_and(|f| channel_sort::is_gone(&self.subscribed_channels, f)) {
                *filter = None;
            }
        }

        let mut actions = Vec::new();
        if !self.fullscreen_mode {
            self.render_top_chrome(ui, &mut actions);
            self.render_sidebar(ui, &mut actions);
        }
        self.render_central_page(ui, &mut actions);
        self.render_settings_modal(&ctx, &mut actions);
        self.render_channel_category_modal(&ctx, &mut actions);
        self.show_category_editor(&ctx);
        self.render_unsubscribe_dialog(&ctx, &mut actions);
        self.render_enlarged_thumbnail(&ctx);
        self.render_toast(&ctx);

        for a in actions {
            self.apply_action(a, &ctx);
        }
        let back_actions = std::mem::take(&mut self.back_actions);
        if !back_actions.is_empty() {
            self.swap_slots();
            for a in back_actions {
                self.apply_action(a, &ctx);
            }
            self.swap_slots();
        }
        self.start_shown_tab();
        if self.settings_dirty && !ctx.input(|i| i.pointer.any_down()) {
            self.settings_dirty = false;
            self.persist_settings();
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.sleep_inhibitor.set_active(false);
        self.mylists.save_on_exit();
        if self.settings_dirty {
            self.persist_settings();
        }
        self.save_current_position();
        self.settings.resume_video = video_to_resume(
            self.active_video_id.as_deref(),
            self.incognito_session,
            self.player_status.position_secs,
            self.player_status.duration_secs,
        );
        save_window_bounds(&self.data_dir, self.window_bounds);
        let _ = lock_db(&self.db).save_settings(&self.settings);
        self.player.shutdown(gl);
        self.swap_slots();
        self.save_current_position();
        self.player.shutdown(gl);
    }
}

/// 起動して最初に開く場所。指定が無ければ、閉じたときに見ていた動画、それも無ければホーム。
fn start_target(requested: Option<NavTarget>, resume_video: String) -> NavTarget {
    requested.unwrap_or(if resume_video.is_empty() {
        NavTarget::Home {
            category_params: None,
            category_title: None,
        }
    } else {
        NavTarget::Watch {
            video_id: resume_video,
            start_secs: None,
        }
    })
}

/// 次の起動で開き直す動画。非公開の視聴と、見終わった動画は残さない。
fn video_to_resume(playing: Option<&str>, incognito: bool, position: f64, duration: f64) -> String {
    let finished = duration > 0.0 && position + 10.0 >= duration;
    match playing {
        Some(id) if !incognito && !finished => id.to_string(),
        _ => String::new(),
    }
}

fn scale_scroll_events(
    events: &mut [egui::Event],
    speed: f32,
    zoom_mod: egui::Modifiers,
) {
    for ev in events.iter_mut() {
        if let egui::Event::MouseWheel {
            unit,
            delta,
            modifiers,
            ..
        } = ev
        {
            let is_zoom = !zoom_mod.is_none() && modifiers.matches_any(zoom_mod);
            if !is_zoom
                && matches!(
                    unit,
                    egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Point
                )
            {
                *delta *= speed;
            }
        }
    }
}

/// 最後に選んだ言語の字幕。無ければ最初のもの。
fn preferred_subtitle(subs: &[crate::stream::SubtitleTrack], lang: &str) -> Option<String> {
    subs.iter()
        .find(|s| s.lang == lang)
        .or_else(|| subs.first())
        .map(|s| s.url.clone())
}

fn lock_db(db: &Mutex<BrowserDb>) -> MutexGuard<'_, BrowserDb> {
    db.lock().unwrap_or_else(|e| e.into_inner())
}

fn extend_unique_videos(target: &mut Vec<VideoSummary>, incoming: Vec<VideoSummary>) -> usize {
    let mut existing: HashSet<String> = target.iter().map(|v| v.video_id.clone()).collect();
    let mut added = 0;
    for v in incoming {
        if !v.video_id.is_empty() && existing.insert(v.video_id.clone()) {
            target.push(v);
            added += 1;
        }
    }
    added
}

fn extend_unique_playlists(
    target: &mut Vec<PlaylistSummary>,
    incoming: Vec<PlaylistSummary>,
) -> usize {
    let mut existing: HashSet<String> = target.iter().map(|p| p.playlist_id.clone()).collect();
    let mut added = 0;
    for p in incoming {
        if !p.playlist_id.is_empty() && existing.insert(p.playlist_id.clone()) {
            target.push(p);
            added += 1;
        }
    }
    added
}

fn render_load_more_footer(
    ui: &mut egui::Ui,
    has_continuation: bool,
    is_loading: bool,
    actions: &mut Vec<UiAction>,
) {
    if !has_continuation {
        return;
    }
    ui.add_space(8.0);
    if is_loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                RichText::new("さらに読み込み中...")
                    .size(13.0)
                    .color(TEXT_SECONDARY),
            );
        });
    } else if ui.button("さらに読み込む").clicked() {
        actions.push(UiAction::LoadMore);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_while_watching_reopens_that_video() {
        let id = video_to_resume(Some("abc"), false, 50.0, 200.0);
        assert!(matches!(start_target(None, id), NavTarget::Watch { video_id, .. } if video_id == "abc"));
        for (playing, incognito, position) in [(None, false, 0.0), (Some("abc"), true, 50.0), (Some("abc"), false, 195.0)] {
            let id = video_to_resume(playing, incognito, position, 200.0);
            assert!(matches!(start_target(None, id), NavTarget::Home { .. }));
        }
        // 起動時にURLを渡されたら、そちらを開く。
        assert!(matches!(start_target(Some(NavTarget::History), "abc".into()), NavTarget::History));
    }

    #[test]
    fn frequent_categories_line_up_under_subscriptions_by_name() {
        let mut settings = AppSettings::default();
        assert!(settings.toggle_nav_category("趣味/料理/和食"));
        assert!(settings.toggle_nav_category(""));
        let items = nav_items(&settings.nav_categories);
        let labels: Vec<&str> = items.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(labels[1..4], ["📺 登録チャンネル", "📁 和食", "📁 未分類"]);
        assert_eq!(items[2].1, NavTarget::CategoryFeed { path: "趣味/料理/和食".into() });

        // 追加した並びは、次の起動でも残る
        let saved = serde_json::to_string(&settings).unwrap();
        let loaded: AppSettings = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.nav_categories, settings.nav_categories);

        assert!(!settings.toggle_nav_category("趣味/料理/和食"));
        assert_eq!(settings.nav_categories, [""]);
    }

    #[test]
    fn category_window_keeps_margins_with_many_categories() {
        for height in [480.0, 720.0, 1080.0] {
            let ctx = egui::Context::default();
            let categories: Vec<String> = (0..200).map(|i| format!("区分{i}")).collect();
            let mut draft = String::new();
            let mut rect = egui::Rect::NOTHING;
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, height));
            for _ in 0..4 {
                let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    rect = category_window(ui.ctx(), "ch", &categories, &mut draft).rect;
                });
                out.textures_delta.clear();
            }
            assert!(rect.top() >= 40.0, "{height}: {rect:?}");
            assert!(rect.bottom() <= height - 40.0, "{height}: {rect:?}");
            assert!(rect.height() >= height * 0.5, "{height}: {rect:?}");
        }
    }

    /// 確認画面を開いてからキーを順に押し、最後に返った答えを調べる。
    fn answer_after(keys: &[Key]) -> Option<bool> {
        let ctx = egui::Context::default();
        let frame = |events: Vec<egui::Event>| {
            let mut answer = None;
            let input = egui::RawInput { events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| answer = unsubscribe_dialog(ui.ctx(), "ch"));
            out.textures_delta.clear();
            answer
        };
        for _ in 0..3 {
            assert_eq!(frame(Vec::new()), None);
        }
        let mut answer = None;
        for &key in keys {
            let press = |pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            answer = frame(vec![press(true)]);
            if answer.is_none() {
                frame(vec![press(false)]);
                frame(Vec::new());
            }
        }
        answer
    }

    #[test]
    fn enlarged_thumbnail_closes_on_click_or_escape() {
        let ctx = egui::Context::default();
        let mut thumbs = ThumbnailCache::new(ctx.clone());
        let mut frame = |events: Vec<egui::Event>| {
            let mut closed = false;
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(1600.0, 900.0));
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| closed = thumbnail_dialog(ui.ctx(), &mut thumbs, "x"));
            out.textures_delta.clear();
            closed
        };
        let at = egui::pos2(800.0, 450.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for _ in 0..3 {
            assert!(!frame(Vec::new()));
        }
        // 画像を押すと閉じる
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![button(true)]);
        assert!(frame(vec![button(false)]));
        frame(Vec::new());
        let escape = egui::Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(frame(vec![escape]));
    }

    #[test]
    fn favorites_are_only_the_starred_channels() {
        let ch = |id: &str, pinned| ChannelSummary { channel_id: id.into(), pinned, ..Default::default() };
        let all = [ch("a", false), ch("b", true), ch("c", false)];
        let ids: Vec<&str> =
            favorites(&all, &Default::default()).iter().map(|c| c.channel_id.as_str()).collect();
        assert_eq!(ids, ["b"]);
        assert_eq!(pinned_of(&all, "b"), Some(true));
        assert_eq!(pinned_of(&all, "a"), Some(false));
        assert_eq!(pinned_of(&all, "x"), None);
    }

    #[test]
    fn tree_state_survives_a_restart() {
        let click = |state: &mut TreeState, ctx: &egui::Context, events: Vec<egui::Event>| {
            let mut shown = (egui::Rect::NOTHING, false);
            let input = egui::RawInput { events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                let header = egui::CollapsingHeader::new("音楽").id_salt("k");
                let start = ui.cursor().min;
                state.header(ui, header, "音楽", true, false, |_, _| shown.1 = true);
                shown.0 = egui::Rect::from_min_size(start, egui::vec2(60.0, 16.0));
            });
            output.textures_delta.clear();
            shown
        };
        let ctx = egui::Context::default();
        let mut state = TreeState { open: Default::default(), changed: false };
        let (rect, open) = click(&mut state, &ctx, Vec::new());
        assert!(open && !state.changed);
        let pos = rect.center();
        let press = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        click(&mut state, &ctx, vec![egui::Event::PointerMoved(pos), press(true)]);
        click(&mut state, &ctx, vec![press(false)]);
        assert!(state.changed);
        assert_eq!(state.open.get("音楽"), Some(&false));
        // 再起動（新しい画面）でも閉じたまま
        let mut restored = TreeState { open: state.open.clone(), changed: false };
        assert!(!click(&mut restored, &egui::Context::default(), Vec::new()).1);
    }

    #[test]
    fn background_results_ask_for_a_repaint() {
        let ctx = egui::Context::default();
        let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = asked.clone();
        ctx.set_request_repaint_callback(move |_| flag.store(true, std::sync::atomic::Ordering::SeqCst));
        let (tx, rx) = channel();
        BgSender { tx, ctx }.send(BgEvent::AiTested(Ok(()))).ok().unwrap();
        assert!(rx.try_recv().is_ok());
        assert!(asked.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn unstarring_keeps_the_row_in_place() {
        let ch = |id: &str, pinned| ChannelSummary { channel_id: id.into(), pinned, ..Default::default() };
        let mut all = [ch("a", true), ch("b", false), ch("c", true)];
        let mut kept = Default::default();
        let ids = |all: &[ChannelSummary], kept: &_| {
            favorites(all, kept).iter().map(|c| c.channel_id.clone()).collect::<Vec<_>>()
        };
        toggle_star(&mut all, &mut kept, "a");
        assert!(!all[0].pinned);
        assert_eq!(ids(&all, &kept), ["a", "c"]);
        toggle_star(&mut all, &mut kept, "b");
        assert_eq!(ids(&all, &kept), ["a", "b", "c"]);
        toggle_star(&mut all, &mut kept, "a");
        assert!(all[0].pinned && kept.is_empty());
    }

    #[test]
    fn unsubscribe_dialog_keyboard() {
        assert_eq!(answer_after(&[Key::Enter]), Some(true));
        assert_eq!(answer_after(&[Key::Tab, Key::Enter]), Some(false));
        assert_eq!(answer_after(&[Key::Tab, Key::Tab, Key::Enter]), Some(true));
        assert_eq!(answer_after(&[Key::Tab, Key::Tab, Key::Tab, Key::Enter]), Some(false));
        assert_eq!(answer_after(&[Key::Escape]), Some(false));
    }

    #[test]
    fn delete_key_targets_only_a_subscribed_channel_page() {
        let page = TabPage::placeholder_for(&NavTarget::Channel {
            channel_id: "UCa".into(),
            title: "Page Title".into(),
        });
        let listed = [ChannelSummary {
            channel_id: "UCa".into(),
            title: "Listed".into(),
            ..Default::default()
        }];
        assert_eq!(unsubscribe_target(&page, &listed).map(|t| t.1), Some("Listed".to_string()));
        assert_eq!(unsubscribe_target(&page, &[]), None);
        let home = TabPage::placeholder_for(&NavTarget::Subscriptions);
        assert_eq!(unsubscribe_target(&home, &listed), None);
    }

    #[test]
    fn category_shown_in_place_of_the_subscribe_button() {
        let channels = [ChannelSummary {
            channel_id: "UCa".into(),
            category: "ゲーム/RPG".into(),
            ..Default::default()
        }];
        let label = |id| crate::ui::views::category_label(category_of(&channels, id));
        assert_eq!(label("UCa"), "ゲーム/RPG");
        assert_eq!(label("UCb"), "未分類");

        // ホームのタイル: 登録済みは区分、未登録は登録ボタン、投稿者不明は何も出さない
        use crate::ui::views::tile_subscription;
        assert_eq!(tile_subscription(&channels, "UCa"), Some(Some("ゲーム/RPG")));
        assert_eq!(tile_subscription(&channels, "UCb"), Some(None));
        assert_eq!(tile_subscription(&channels, ""), None);
    }

    #[test]
    fn subscribed_channel_is_named_from_the_open_page() {
        let pages = [TabPage::Watch {
            video_id: String::new(),
            details: Some(WatchDetails {
                channel_id: "UCnew".into(),
                channel: "New Channel".into(),
                ..Default::default()
            }),
            comment_draft: String::new(),
            comment_sort_new: false,
            description_expanded: false,
            related_loading: false,
            loading: false,
            error: None,
        }];
        assert_eq!(channel_on_pages(pages.iter(), "UCnew").title, "New Channel");
        let unknown = channel_on_pages(pages.iter(), "UCother");
        assert_eq!((unknown.channel_id.as_str(), unknown.title.as_str()), ("UCother", "UCother"));
    }

    #[test]
    fn gesture_tab_draws_and_keeps_the_assignments() {
        let ctx = egui::Context::default();
        let mut settings = GestureSettings::default();
        let before = settings.actions.clone();
        let mut out = ctx.run_ui(Default::default(), |ui| gesture_tab(ui, &mut settings));
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
        assert_eq!(settings.actions, before);
    }

    #[test]
    fn scale_scroll_events_scales_wheel_and_skips_zoom() {
        let mut events = vec![
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0.0, -3.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, 12.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Trackpad,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0.0, 2.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::CTRL,
            },
        ];

        scale_scroll_events(&mut events, 2.5, egui::Modifiers::CTRL);

        if let egui::Event::MouseWheel { delta, .. } = events[0] {
            assert_eq!(delta, Vec2::new(0.0, -7.5));
        } else {
            panic!("expected MouseWheel");
        }
        if let egui::Event::MouseWheel { delta, .. } = events[1] {
            assert_eq!(delta, Vec2::new(0.0, 30.0));
        } else {
            panic!("expected MouseWheel");
        }
        if let egui::Event::MouseWheel { delta, .. } = events[2] {
            assert_eq!(delta, Vec2::new(0.0, 2.0));
        } else {
            panic!("expected MouseWheel");
        }
    }

    #[test]
    fn app_settings_scroll_speed_defaults_and_clamps() {
        let legacy: AppSettings = serde_json::from_str(r#"{"preferred_quality_height":720}"#).unwrap();
        assert_eq!(legacy.scroll_speed, 1.0);
        assert_eq!(legacy.clamped_scroll_speed(), 1.0);

        let low = AppSettings {
            scroll_speed: 0.01,
            ..Default::default()
        };
        assert_eq!(low.clamped_scroll_speed(), 0.25);

        let high = AppSettings {
            scroll_speed: 99.0,
            ..Default::default()
        };
        assert_eq!(high.clamped_scroll_speed(), 5.0);

        let nan = AppSettings {
            scroll_speed: f32::NAN,
            ..Default::default()
        };
        assert_eq!(nan.clamped_scroll_speed(), 1.0);
    }
}
