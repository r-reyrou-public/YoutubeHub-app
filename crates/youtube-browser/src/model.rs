use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum NavTarget {
    Home { category_params: Option<String>, category_title: Option<String> },
    Subscriptions,
    /// 区分のチャンネルの新着（空なら未分類）。
    CategoryFeed { path: String },
    History,
    WatchLater,
    Liked,
    Playlists,
    MediaPlayerPlaylists,
    Playlist { playlist_id: String, title: String },
    Search { query: String },
    Channel { channel_id: String, title: String },
    Watch { video_id: String, start_secs: Option<f64> },
}

impl NavTarget {
    pub fn display_url(&self) -> String {
        match self {
            NavTarget::Home { .. } => "https://www.youtube.com/".to_string(),
            NavTarget::Subscriptions => "https://www.youtube.com/feed/subscriptions".to_string(),
            NavTarget::CategoryFeed { path } => format!("youtubehub://category/{path}"),
            NavTarget::History => "https://www.youtube.com/feed/history".to_string(),
            NavTarget::WatchLater => "https://www.youtube.com/playlist?list=WL".to_string(),
            NavTarget::Liked => "https://www.youtube.com/playlist?list=LL".to_string(),
            NavTarget::Playlists => "https://www.youtube.com/feed/playlists".to_string(),
            NavTarget::MediaPlayerPlaylists => "mediaplayer://playlists".to_string(),
            NavTarget::Playlist { playlist_id, .. } => {
                format!("https://www.youtube.com/playlist?list={playlist_id}")
            }
            NavTarget::Search { query } => {
                format!("https://www.youtube.com/results?search_query={query}")
            }
            NavTarget::Channel { channel_id, .. } => {
                if channel_id.starts_with('@') {
                    format!("https://www.youtube.com/{channel_id}")
                } else {
                    format!("https://www.youtube.com/channel/{channel_id}")
                }
            }
            NavTarget::Watch { video_id, .. } => {
                format!("https://www.youtube.com/watch?v={video_id}")
            }
        }
    }

    pub fn default_title(&self) -> String {
        match self {
            NavTarget::Home { category_title, .. } => category_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!("ホーム - {s}"))
                .unwrap_or_else(|| "YouTube - ホーム".to_string()),
            NavTarget::Subscriptions => "登録チャンネル".to_string(),
            NavTarget::CategoryFeed { path } if path.is_empty() => "未分類の新着".to_string(),
            NavTarget::CategoryFeed { path } => format!("{path} の新着"),
            NavTarget::History => "視聴履歴".to_string(),
            NavTarget::WatchLater => "後で見る".to_string(),
            NavTarget::Liked => "高く評価した動画".to_string(),
            NavTarget::Playlists => "再生リスト".to_string(),
            NavTarget::MediaPlayerPlaylists => "マイリスト".to_string(),
            NavTarget::Playlist { title, .. } => {
                if title.is_empty() {
                    "再生リスト".to_string()
                } else {
                    title.clone()
                }
            }
            NavTarget::Search { query } => format!("検索: {query}"),
            NavTarget::Channel { title, channel_id } => {
                if title.is_empty() {
                    channel_id.clone()
                } else {
                    title.clone()
                }
            }
            NavTarget::Watch { video_id, .. } => format!("視聴: {video_id}"),
        }
    }
}

/// Youtube_MediaPlayer の VideoInfo / PlaylistItem とフィールド互換を持たせた共通動画サマリ
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSummary {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub channel_url: String,
    /// チャンネルのアイコン。一覧の情報に無ければ空。
    pub channel_avatar_url: String,
    pub duration_secs: u64,
    pub duration: String,
    pub thumbnail_url: String,
    pub view_count_text: String,
    pub published_text: String,
    /// 0.0..=1.0
    pub progress_ratio: f32,
    pub is_live: bool,
    pub is_short: bool,
    pub playlist_item_id: String,
    pub source_context: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryEntry {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub channel_url: String,
    pub duration_secs: u64,
    pub duration: String,
    pub thumbnail_url: String,
    pub watched_at: String,
    pub last_position_secs: u64,
    pub watch_count: u32,
    pub completed: bool,
    pub source_context: String,
    pub updated_at: String,
}

impl From<&HistoryEntry> for VideoSummary {
    fn from(h: &HistoryEntry) -> Self {
        let progress_ratio = if h.duration_secs > 0 {
            (h.last_position_secs as f32 / h.duration_secs as f32).clamp(0.0, 1.0)
        } else if h.completed {
            1.0
        } else {
            0.0
        };
        Self {
            video_id: h.video_id.clone(),
            title: h.title.clone(),
            channel: h.channel.clone(),
            channel_id: h.channel_id.clone(),
            channel_url: h.channel_url.clone(),
            channel_avatar_url: String::new(),
            duration_secs: h.duration_secs,
            duration: h.duration.clone(),
            thumbnail_url: h.thumbnail_url.clone(),
            view_count_text: format!("視聴 {}回", h.watch_count.max(1)),
            published_text: h.watched_at.clone(),
            progress_ratio,
            is_live: false,
            is_short: false,
            playlist_item_id: String::new(),
            source_context: h.source_context.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CategoryChip {
    pub title: String,
    pub params: String,
    pub selected: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSummary {
    pub channel_id: String,
    pub title: String,
    pub handle: String,
    pub avatar_url: String,
    pub is_live: bool,
    pub pinned: bool,
    pub subscriber_count_text: String,
    pub category: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistSummary {
    pub playlist_id: String,
    pub title: String,
    pub thumbnail_url: String,
    pub video_count_text: String,
    pub author: String,
    pub is_local_mediaplayer: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChapterItem {
    pub title: String,
    pub start_secs: u64,
    pub start_text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CommentItem {
    pub comment_id: String,
    pub author: String,
    pub author_avatar_url: String,
    pub published_text: String,
    pub text: String,
    pub like_count_text: String,
    pub reply_count: u32,
    pub replies_continuation: Option<String>,
    pub replies: Vec<CommentItem>,
    pub loading_replies: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LikeStatus {
    #[default]
    None,
    Like,
    Dislike,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchDetails {
    /// 投稿者が設定した終了画面・カード・透かし。
    pub overlays: crate::overlay::Overlays,
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub channel_url: String,
    pub channel_avatar_url: String,
    pub subscriber_count_text: String,
    pub is_subscribed: bool,
    pub subscribe_params: Option<String>,
    pub unsubscribe_params: Option<String>,
    pub like_status: LikeStatus,
    pub like_count_text: String,
    pub like_params: Option<String>,
    pub dislike_params: Option<String>,
    pub removelike_params: Option<String>,
    pub view_count_text: String,
    pub published_text: String,
    pub duration_secs: u64,
    pub duration: String,
    pub thumbnail_url: String,
    pub description: String,
    pub chapters: Vec<ChapterItem>,
    pub related: Vec<VideoSummary>,
    pub related_continuation: Option<String>,
    pub comments: Vec<CommentItem>,
    pub comments_continuation: Option<String>,
    pub comments_sort_top_token: Option<String>,
    pub comments_sort_new_token: Option<String>,
    pub comment_create_params: Option<String>,
    pub in_watch_later: bool,
    pub playback_tracking_url: Option<String>,
    pub watchtime_tracking_url: Option<String>,
    pub cpn: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelTab {
    Home,
    Videos,
    Shorts,
    Live,
    Releases,
    Podcasts,
    Playlists,
    Posts,
}

impl ChannelTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "ホーム",
            Self::Videos => "動画",
            Self::Shorts => "ショート",
            Self::Live => "ライブ",
            Self::Releases => "リリース",
            Self::Podcasts => "ポッドキャスト",
            Self::Playlists => "再生リスト",
            Self::Posts => "投稿",
        }
    }

    /// InnerTube の browse に渡すタブの指定。
    pub fn params(self) -> &'static str {
        match self {
            Self::Home => "EghmZWF0dXJlZPIGBAoCMgA=",
            Self::Videos => "EgZ2aWRlb3PyBgQKAjoA",
            Self::Shorts => "EgZzaG9ydHPyBgUKA5oBAA==",
            Self::Live => "EgdzdHJlYW1z8gYECgJ6AA==",
            Self::Releases => "EghyZWxlYXNlc_IGBQoDsgEA",
            Self::Podcasts => "Eghwb2RjYXN0c_IGBQoDugEA",
            Self::Playlists => "EglwbGF5bGlzdHPyBgQKAkIA",
            Self::Posts => "EgVwb3N0c_IGBAoCSgA=",
        }
    }

    /// タブの URL の末尾（/@name/shorts など）から判定する。扱わないタブは None。
    pub fn from_url(url: &str) -> Option<Self> {
        Some(match url.rsplit('/').next()? {
            "featured" => Self::Home,
            "videos" => Self::Videos,
            "shorts" => Self::Shorts,
            "streams" => Self::Live,
            "releases" => Self::Releases,
            "podcasts" => Self::Podcasts,
            "playlists" => Self::Playlists,
            "posts" | "community" => Self::Posts,
            _ => return None,
        })
    }
}

/// チャンネルの投稿。
#[derive(Debug, Clone, Default)]
pub struct PostItem {
    pub post_id: String,
    pub author: String,
    pub text: String,
    pub published: String,
    pub likes: String,
    pub image_url: String,
    pub video: Option<VideoSummary>,
}

#[derive(Debug, Clone)]
pub enum TabPage {
    Home {
        videos: Vec<VideoSummary>,
        chips: Vec<CategoryChip>,
        continuation: Option<String>,
        loading: bool,
        error: Option<String>,
    },
    Subscriptions {
        videos: Vec<VideoSummary>,
        continuation: Option<String>,
        loading: bool,
        error: Option<String>,
    },
    CategoryFeed {
        path: String,
        videos: Vec<VideoSummary>,
        /// 対象のチャンネル数と、読み込めなかった数。
        channels: usize,
        failed: usize,
        loading: bool,
        error: Option<String>,
    },
    History {
        search: String,
        only_incomplete: bool,
        local_items: Vec<HistoryEntry>,
        remote_items: Vec<VideoSummary>,
        continuation: Option<String>,
        show_remote: bool,
        loading: bool,
        error: Option<String>,
    },
    WatchLater {
        search: String,
        items: Vec<VideoSummary>,
        continuation: Option<String>,
        loading: bool,
        error: Option<String>,
    },
    Liked {
        items: Vec<VideoSummary>,
        continuation: Option<String>,
        loading: bool,
        error: Option<String>,
    },
    Playlists {
        lists: Vec<PlaylistSummary>,
        loading: bool,
        error: Option<String>,
    },
    MediaPlayerPlaylists {
        lists: Vec<MediaPlayerPlaylistView>,
        selected_id: Option<String>,
        error: Option<String>,
    },
    PlaylistDetail {
        playlist_id: String,
        title: String,
        items: Vec<VideoSummary>,
        continuation: Option<String>,
        loading: bool,
        error: Option<String>,
    },
    Search {
        query: String,
        videos: Vec<VideoSummary>,
        channels: Vec<ChannelSummary>,
        continuation: Option<String>,
        loading: bool,
        error: Option<String>,
    },
    Channel {
        channel_id: String,
        title: String,
        handle: String,
        avatar_url: String,
        subscriber_text: String,
        is_subscribed: bool,
        subscribe_params: Option<String>,
        unsubscribe_params: Option<String>,
        active_tab: ChannelTab,
        videos: Vec<VideoSummary>,
        tabs: Vec<ChannelTab>,
        posts: Vec<PostItem>,
        playlists: Vec<PlaylistSummary>,
        continuation: Option<String>,
        loading: bool,
        error: Option<String>,
    },
    Watch {
        video_id: String,
        details: Option<WatchDetails>,
        comment_draft: String,
        comment_sort_new: bool,
        description_expanded: bool,
        related_loading: bool,
        loading: bool,
        error: Option<String>,
    },
}

impl TabPage {
    pub fn placeholder_for(target: &NavTarget) -> Self {
        match target {
            NavTarget::Home { .. } => TabPage::Home {
                videos: Vec::new(),
                chips: Vec::new(),
                continuation: None,
                loading: true,
                error: None,
            },
            NavTarget::Subscriptions => TabPage::Subscriptions {
                videos: Vec::new(),
                continuation: None,
                loading: true,
                error: None,
            },
            NavTarget::CategoryFeed { path } => TabPage::CategoryFeed {
                path: path.clone(),
                videos: Vec::new(),
                channels: 0,
                failed: 0,
                loading: true,
                error: None,
            },
            NavTarget::History => TabPage::History {
                search: String::new(),
                only_incomplete: false,
                local_items: Vec::new(),
                remote_items: Vec::new(),
                continuation: None,
                show_remote: false,
                loading: true,
                error: None,
            },
            NavTarget::WatchLater => TabPage::WatchLater {
                search: String::new(),
                items: Vec::new(),
                continuation: None,
                loading: true,
                error: None,
            },
            NavTarget::Liked => TabPage::Liked {
                items: Vec::new(),
                continuation: None,
                loading: true,
                error: None,
            },
            NavTarget::Playlists => TabPage::Playlists {
                lists: Vec::new(),
                loading: true,
                error: None,
            },
            NavTarget::MediaPlayerPlaylists => TabPage::MediaPlayerPlaylists {
                lists: Vec::new(),
                selected_id: None,
                error: None,
            },
            NavTarget::Playlist { playlist_id, title } => TabPage::PlaylistDetail {
                playlist_id: playlist_id.clone(),
                title: title.clone(),
                items: Vec::new(),
                continuation: None,
                loading: true,
                error: None,
            },
            NavTarget::Search { query } => TabPage::Search {
                query: query.clone(),
                videos: Vec::new(),
                channels: Vec::new(),
                continuation: None,
                loading: true,
                error: None,
            },
            NavTarget::Channel { channel_id, title } => TabPage::Channel {
                channel_id: channel_id.clone(),
                title: title.clone(),
                handle: String::new(),
                avatar_url: String::new(),
                subscriber_text: String::new(),
                is_subscribed: false,
                subscribe_params: None,
                unsubscribe_params: None,
                active_tab: ChannelTab::Videos,
                videos: Vec::new(),
                tabs: Vec::new(),
                posts: Vec::new(),
                playlists: Vec::new(),
                continuation: None,
                loading: true,
                error: None,
            },
            NavTarget::Watch { video_id, .. } => TabPage::Watch {
                video_id: video_id.clone(),
                details: None,
                comment_draft: String::new(),
                comment_sort_new: false,
                description_expanded: false,
                related_loading: false,
                loading: true,
                error: None,
            },
        }
    }

    pub fn continuation_token(&self) -> Option<&str> {
        match self {
            TabPage::Home { continuation, .. }
            | TabPage::Subscriptions { continuation, .. }
            | TabPage::WatchLater { continuation, .. }
            | TabPage::Liked { continuation, .. }
            | TabPage::PlaylistDetail { continuation, .. }
            | TabPage::Search { continuation, .. }
            | TabPage::Channel { continuation, .. } => continuation.as_deref(),
            TabPage::History {
                show_remote: true,
                continuation,
                ..
            } => continuation.as_deref(),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        match self {
            TabPage::Home { loading, .. }
            | TabPage::Subscriptions { loading, .. }
            | TabPage::CategoryFeed { loading, .. }
            | TabPage::History { loading, .. }
            | TabPage::WatchLater { loading, .. }
            | TabPage::Liked { loading, .. }
            | TabPage::Playlists { loading, .. }
            | TabPage::PlaylistDetail { loading, .. }
            | TabPage::Search { loading, .. }
            | TabPage::Channel { loading, .. }
            | TabPage::Watch { loading, .. } => *loading,
            TabPage::MediaPlayerPlaylists { .. } => false,
        }
    }

    pub fn set_loading(&mut self, val: bool) {
        match self {
            TabPage::Home { loading, .. }
            | TabPage::Subscriptions { loading, .. }
            | TabPage::CategoryFeed { loading, .. }
            | TabPage::History { loading, .. }
            | TabPage::WatchLater { loading, .. }
            | TabPage::Liked { loading, .. }
            | TabPage::Playlists { loading, .. }
            | TabPage::PlaylistDetail { loading, .. }
            | TabPage::Search { loading, .. }
            | TabPage::Channel { loading, .. }
            | TabPage::Watch { loading, .. } => *loading = val,
            TabPage::MediaPlayerPlaylists { .. } => {}
        }
    }

    pub fn error_msg(&self) -> Option<&str> {
        match self {
            TabPage::Home { error, .. }
            | TabPage::Subscriptions { error, .. }
            | TabPage::CategoryFeed { error, .. }
            | TabPage::History { error, .. }
            | TabPage::WatchLater { error, .. }
            | TabPage::Liked { error, .. }
            | TabPage::Playlists { error, .. }
            | TabPage::MediaPlayerPlaylists { error, .. }
            | TabPage::PlaylistDetail { error, .. }
            | TabPage::Search { error, .. }
            | TabPage::Channel { error, .. }
            | TabPage::Watch { error, .. } => error.as_deref(),
        }
    }

    pub fn set_error(&mut self, err: Option<String>) {
        match self {
            TabPage::Home { error, .. }
            | TabPage::Subscriptions { error, .. }
            | TabPage::CategoryFeed { error, .. }
            | TabPage::History { error, .. }
            | TabPage::WatchLater { error, .. }
            | TabPage::Liked { error, .. }
            | TabPage::Playlists { error, .. }
            | TabPage::MediaPlayerPlaylists { error, .. }
            | TabPage::PlaylistDetail { error, .. }
            | TabPage::Search { error, .. }
            | TabPage::Channel { error, .. }
            | TabPage::Watch { error, .. } => *error = err,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BrowserTab {
    pub id: u64,
    pub title: String,
    pub current: NavTarget,
    pub back_stack: Vec<NavTarget>,
    pub forward_stack: Vec<NavTarget>,
    pub page: TabPage,
    pub load_seq: u64,
    pub empty_continuation_streak: u8,
    pub auto_load_blocked_token: Option<String>,
}

impl BrowserTab {
    pub fn new(id: u64, target: NavTarget) -> Self {
        Self {
            id,
            title: target.default_title(),
            page: TabPage::placeholder_for(&target),
            current: target,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            load_seq: 0,
            empty_continuation_streak: 0,
            auto_load_blocked_token: None,
        }
    }

    pub fn push_target(&mut self, target: NavTarget) {
        if self.current != target {
            self.back_stack.push(self.current.clone());
            self.forward_stack.clear();
            self.current = target;
        }
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    pub fn go_back(&mut self) -> Option<NavTarget> {
        let prev = self.back_stack.pop()?;
        self.forward_stack.push(self.current.clone());
        self.current = prev.clone();
        Some(prev)
    }

    /// 動画の画面を飛ばして、一つ前の一覧まで戻る。一覧を見ていなければホームを開く。
    pub fn back_to_list(&mut self) -> NavTarget {
        while let Some(prev) = self.go_back() {
            if !matches!(prev, NavTarget::Watch { .. }) {
                return prev;
            }
        }
        self.push_target(NavTarget::Home {
            category_params: None,
            category_title: None,
        });
        self.current.clone()
    }

    pub fn go_forward(&mut self) -> Option<NavTarget> {
        let next = self.forward_stack.pop()?;
        self.back_stack.push(self.current.clone());
        self.current = next.clone();
        Some(next)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountProfile {
    pub logged_in: bool,
    pub name: String,
    pub handle: String,
    pub avatar_url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaPlayerPlaylistView {
    pub playlist_id: String,
    pub title: String,
    pub item_count: usize,
    pub items: Vec<VideoSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerTransferItem {
    pub id: i64,
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub duration_secs: u64,
    pub duration: String,
    pub thumbnail_url: String,
    pub target_playlist_id: String,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoNote {
    pub id: i64,
    pub video_id: String,
    pub timestamp_secs: u64,
    pub note: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiProvider {
    #[default]
    Gemini,
    OpenAi,
    LocalLlm,
    ClaudeCli,
    CodexCli,
    GeminiCli,
    GrokCli,
}

impl AiProvider {
    pub fn label(self) -> &'static str {
        match self {
            Self::Gemini => "Google Gemini",
            Self::OpenAi => "OpenAI",
            Self::LocalLlm => "ローカルLLM (Ollama / LM Studio 等 OpenAI互換)",
            Self::ClaudeCli => "Claude Code（この PC の CLI）",
            Self::CodexCli => "Codex（この PC の CLI）",
            Self::GeminiCli => "Gemini CLI（この PC の CLI）",
            Self::GrokCli => "Grok（この PC の CLI）",
        }
    }

    pub fn default_endpoint(self) -> &'static str {
        match self {
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::OpenAi => "https://api.openai.com/v1",
            Self::LocalLlm => "http://127.0.0.1:11434/v1",
            Self::ClaudeCli | Self::CodexCli | Self::GeminiCli | Self::GrokCli => "",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Gemini => "gemini-2.5-flash",
            Self::OpenAi => "gpt-4o-mini",
            Self::LocalLlm => "qwen2.5:7b",
            Self::ClaudeCli | Self::CodexCli | Self::GeminiCli | Self::GrokCli => "",
        }
    }
}

fn default_scroll_speed() -> f32 {
    1.0
}

/// マイリストの取得と反映に使う方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WriteMethod {
    #[default]
    Api,
    Web,
}

/// 左ペインで開いているタブ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LeftTab {
    #[default]
    YouTube,
    MyLists,
    Temp,
    Bookmarks,
    Favorites,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub preferred_quality_height: u32,
    pub default_volume: f32,
    pub default_speed: f64,
    #[serde(default = "default_scroll_speed")]
    pub scroll_speed: f32,
    pub autoplay_next: bool,
    /// 再生で先読みする長さ（秒）。
    pub readahead_secs: u32,
    /// 先読みをまとめて行うか（残りが4分の3になったら再開）。false なら常に読み足す。
    pub readahead_batch: bool,
    pub sync_google_history: bool,
    pub hide_shorts: bool,
    pub media_player_dir: String,
    pub sidebar_open: bool,
    #[serde(default)]
    pub left_tab: LeftTab,
    /// 左ペインのツリーで、開閉を切り替えた見出し（区分のパス → 開いているか）。
    pub tree_open: std::collections::BTreeMap<String, bool>,
    /// 左ペインの並びに追加した、よく見るカテゴリ（区分のパス。空なら未分類）。追加した順。
    pub nav_categories: Vec<String>,
    /// 閉じたときに見ていた動画。次の起動で、続きから開く。
    #[serde(default)]
    pub resume_video: String,
    #[serde(default)]
    pub write_method: WriteMethod,
    pub theater_mode: bool,
    pub ai_provider: AiProvider,
    pub ai_endpoint: String,
    pub ai_api_key: String,
    pub ai_model: String,
    /// CLI を使うときのモデル指定（空欄なら CLI の既定）。
    pub ai_cli_model: String,
    pub ai_custom_categories: String,
    // 映像の上の操作で選んだもの
    pub muted: bool,
    pub subtitles_on: bool,
    /// 最後に選んだ字幕の言語。
    pub subtitle_lang: String,
    pub caption_scale: f32,
    pub caption_color: String,
    /// 字幕の背景の濃さ（0〜100）。
    pub caption_background: u8,
    pub show_creator_overlays: bool,
    pub gestures: crate::gesture::GestureSettings,
}

impl AppSettings {
    /// よく見るカテゴリを並びに追加する。もう並んでいれば外す。追加したら true。
    pub fn toggle_nav_category(&mut self, path: &str) -> bool {
        let added = !self.nav_categories.iter().any(|c| c == path);
        if added {
            self.nav_categories.push(path.to_string());
        } else {
            self.nav_categories.retain(|c| c != path);
        }
        added
    }

    pub fn clamped_scroll_speed(&self) -> f32 {
        if self.scroll_speed.is_finite() {
            self.scroll_speed.clamp(0.25, 5.0)
        } else {
            1.0
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            preferred_quality_height: 1080,
            default_volume: 0.8,
            default_speed: 1.0,
            scroll_speed: 1.0,
            autoplay_next: true,
            readahead_secs: 120,
            readahead_batch: true,
            sync_google_history: true,
            hide_shorts: false,
            media_player_dir: String::new(),
            sidebar_open: true,
            left_tab: LeftTab::default(),
            tree_open: Default::default(),
            nav_categories: Vec::new(),
            resume_video: String::new(),
            write_method: WriteMethod::default(),
            theater_mode: false,
            muted: false,
            subtitles_on: false,
            subtitle_lang: String::new(),
            caption_scale: 1.0,
            caption_color: "#FFFFFF".to_string(),
            caption_background: 75,
            show_creator_overlays: true,
            gestures: Default::default(),
            ai_provider: AiProvider::Gemini,
            ai_endpoint: String::new(),
            ai_api_key: String::new(),
            ai_model: String::new(),
            ai_cli_model: String::new(),
            ai_custom_categories: String::new(),
        }
    }
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn parse_duration_text(text: &str) -> u64 {
    let parts: Vec<&str> = text.trim().split(':').collect();
    match parts.len() {
        2 => {
            let m = parts[0].trim().parse::<u64>().unwrap_or(0);
            let s = parts[1].trim().parse::<u64>().unwrap_or(0);
            m * 60 + s
        }
        3 => {
            let h = parts[0].trim().parse::<u64>().unwrap_or(0);
            let m = parts[1].trim().parse::<u64>().unwrap_or(0);
            let s = parts[2].trim().parse::<u64>().unwrap_or(0);
            h * 3600 + m * 60 + s
        }
        _ => 0,
    }
}

fn is_youtube_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "youtube.com" || h.ends_with(".youtube.com")
}

fn is_youtu_be_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "youtu.be" || h.ends_with(".youtu.be")
}

fn is_valid_id_chars(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_valid_handle(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('@') else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 64
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// YouTube URL や ID 文字列を NavTarget へ解決する（オムニボックス & CLI 引数共通）
pub fn parse_youtube_input(input: &str) -> NavTarget {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return NavTarget::Home {
            category_params: None,
            category_title: None,
        };
    }

    if let Some(id) = extract_video_id(trimmed) {
        let start_secs = extract_start_time(trimmed);
        return NavTarget::Watch {
            video_id: id,
            start_secs,
        };
    }

    // 区分の新着ページ（アドレス欄に出した表記をそのまま受ける）
    if let Some(path) = trimmed.strip_prefix("youtubehub://category/") {
        return NavTarget::CategoryFeed { path: path.to_string() };
    }

    if let Ok(parsed) = url::Url::parse(trimmed) {
        if matches!(parsed.scheme(), "http" | "https") {
            let host = parsed.host_str().unwrap_or("");
            if is_youtube_host(host) || is_youtu_be_host(host) {
                let path = parsed.path();
                if path == "/" || path.is_empty() {
                    return NavTarget::Home {
                        category_params: None,
                        category_title: None,
                    };
                }
                if path == "/feed/subscriptions" {
                    return NavTarget::Subscriptions;
                }
                if path == "/feed/history" {
                    return NavTarget::History;
                }
                if path == "/feed/playlists" {
                    return NavTarget::Playlists;
                }
                if path == "/results" {
                    for (k, v) in parsed.query_pairs() {
                        if k == "search_query" {
                            return NavTarget::Search {
                                query: v.into_owned(),
                            };
                        }
                    }
                }
                if path == "/playlist" {
                    for (k, v) in parsed.query_pairs() {
                        if k == "list" && is_valid_id_chars(&v, 128) {
                            return match v.as_ref() {
                                "WL" => NavTarget::WatchLater,
                                "LL" => NavTarget::Liked,
                                other => NavTarget::Playlist {
                                    playlist_id: other.to_string(),
                                    title: String::new(),
                                },
                            };
                        }
                    }
                }
                if let Some(rest) = path.strip_prefix("/channel/") {
                    let cid = rest.split('/').next().unwrap_or("");
                    if is_valid_id_chars(cid, 64) {
                        return NavTarget::Channel {
                            channel_id: cid.to_string(),
                            title: String::new(),
                        };
                    }
                }
                if path.starts_with("/@") {
                    let handle = path.trim_start_matches('/').split('/').next().unwrap_or("");
                    if is_valid_handle(handle) {
                        return NavTarget::Channel {
                            channel_id: handle.to_string(),
                            title: String::new(),
                        };
                    }
                }
            }
        }
    }

    if trimmed.starts_with("UC") && trimmed.len() == 24 && is_valid_id_chars(trimmed, 24) {
        return NavTarget::Channel {
            channel_id: trimmed.to_string(),
            title: String::new(),
        };
    }
    if is_valid_handle(trimmed) {
        return NavTarget::Channel {
            channel_id: trimmed.to_string(),
            title: String::new(),
        };
    }
    if (trimmed.starts_with("PL") || trimmed.starts_with("UU") || trimmed.starts_with("OL"))
        && trimmed.len() >= 12
        && is_valid_id_chars(trimmed, 128)
    {
        return NavTarget::Playlist {
            playlist_id: trimmed.to_string(),
            title: String::new(),
        };
    }

    NavTarget::Search {
        query: trimmed.to_string(),
    }
}

pub fn extract_video_id(input: &str) -> Option<String> {
    let s = input.trim();
    if is_valid_video_id(s) {
        return Some(s.to_string());
    }
    let parsed = url::Url::parse(s).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    if is_youtu_be_host(host) {
        let seg = parsed.path().trim_start_matches('/').split('/').next()?;
        if is_valid_video_id(seg) {
            return Some(seg.to_string());
        }
    }
    if is_youtube_host(host) {
        if parsed.path() == "/watch" {
            for (k, v) in parsed.query_pairs() {
                if k == "v" && is_valid_video_id(&v) {
                    return Some(v.into_owned());
                }
            }
        }
        if let Some(rest) = parsed.path().strip_prefix("/shorts/") {
            let seg = rest.split('/').next()?;
            if is_valid_video_id(seg) {
                return Some(seg.to_string());
            }
        }
        if let Some(rest) = parsed.path().strip_prefix("/live/") {
            let seg = rest.split('/').next()?;
            if is_valid_video_id(seg) {
                return Some(seg.to_string());
            }
        }
        if let Some(rest) = parsed.path().strip_prefix("/embed/") {
            let seg = rest.split('/').next()?;
            if is_valid_video_id(seg) {
                return Some(seg.to_string());
            }
        }
    }
    None
}

fn extract_start_time(input: &str) -> Option<f64> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "t" || k == "start" {
            let raw = v.trim_end_matches('s');
            if let Ok(sec) = raw.parse::<f64>() {
                return Some(sec);
            }
        }
    }
    None
}

pub fn is_valid_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_to_list_skips_the_videos() {
        let watch = |id: &str| NavTarget::Watch { video_id: id.into(), start_secs: None };
        let list = NavTarget::Playlist { playlist_id: "PL".into(), title: String::new() };
        let mut tab = BrowserTab::new(1, list.clone());
        tab.push_target(watch("a"));
        tab.push_target(watch("b"));
        assert_eq!(tab.back_to_list(), list);

        // 動画を直接開いたタブは、ホームへ。
        let mut tab = BrowserTab::new(2, watch("a"));
        assert!(matches!(tab.back_to_list(), NavTarget::Home { .. }));
    }

    #[test]
    fn parse_various_inputs() {
        assert_eq!(
            parse_youtube_input("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s"),
            NavTarget::Watch {
                video_id: "dQw4w9WgXcQ".to_string(),
                start_secs: Some(42.0),
            }
        );
        assert_eq!(
            parse_youtube_input("https://youtu.be/dQw4w9WgXcQ"),
            NavTarget::Watch {
                video_id: "dQw4w9WgXcQ".to_string(),
                start_secs: None,
            }
        );
        assert_eq!(
            parse_youtube_input("https://www.youtube.com/@rustlang"),
            NavTarget::Channel {
                channel_id: "@rustlang".to_string(),
                title: String::new(),
            }
        );
        assert_eq!(
            parse_youtube_input("Rust egui tutorial"),
            NavTarget::Search {
                query: "Rust egui tutorial".to_string(),
            }
        );
        assert_eq!(
            parse_youtube_input("https://notyoutube.com/watch?v=dQw4w9WgXcQ"),
            NavTarget::Search {
                query: "https://notyoutube.com/watch?v=dQw4w9WgXcQ".to_string(),
            }
        );
        assert_eq!(
            parse_youtube_input("https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ"),
            NavTarget::Search {
                query: "https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ".to_string(),
            }
        );
        assert_eq!(
            parse_youtube_input("javascript:alert(1)//youtube.com/watch?v=dQw4w9WgXcQ"),
            NavTarget::Search {
                query: "javascript:alert(1)//youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
            }
        );
    }
}
