use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rand_cpn::generate_cpn;
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use serde_json::{Value, json};
use thiserror::Error;

use crate::auth::AuthSession;
use crate::model::{
    AccountProfile, CategoryChip, ChannelSummary, ChannelTab, ChapterItem, CommentItem,
    LikeStatus, PlaylistSummary, PostItem, VideoSummary, WatchDetails, parse_duration_text,
};

mod rand_cpn {
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn generate_cpn() -> String {
        const ALPHABET: &[u8] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x1234_5678_9abc_def0);
        let mut out = String::with_capacity(16);
        for _ in 0..16 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let idx = ((seed >> 32) as usize) % ALPHABET.len();
            out.push(ALPHABET[idx] as char);
        }
        out
    }
}

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DEFAULT_CLIENT_VERSION: &str = "2.20251101.01.00";

#[derive(Debug, Error)]
pub enum InnerTubeError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("API error: {0}")]
    Api(String),
}

#[derive(Debug, Clone)]
struct ClientConfig {
    api_key: String,
    client_version: String,
    visitor_data: String,
    session_index: String,
    delegated_session_id: String,
    js_url: String,
    sts: Option<u64>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            client_version: DEFAULT_CLIENT_VERSION.to_string(),
            visitor_data: String::new(),
            session_index: "0".to_string(),
            delegated_session_id: String::new(),
            js_url: String::new(),
            sts: None,
        }
    }
}

#[derive(Clone)]
pub struct InnerTubeClient {
    http: Client,
    session: Arc<RwLock<AuthSession>>,
    cfg: Arc<RwLock<ClientConfig>>,
    /// ログイン情報を送ったのに、YouTube が未ログインと答えた。
    session_rejected: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Default)]
pub struct FeedPage {
    pub videos: Vec<VideoSummary>,
    pub channels: Vec<ChannelSummary>,
    pub playlists: Vec<PlaylistSummary>,
    pub chips: Vec<CategoryChip>,
    pub continuation: Option<String>,
    pub posts: Vec<PostItem>,
}

#[derive(Debug, Clone, Default)]
pub struct ChannelPageData {
    pub channel_id: String,
    pub title: String,
    pub handle: String,
    pub avatar_url: String,
    pub subscriber_text: String,
    pub is_subscribed: bool,
    pub subscribe_params: Option<String>,
    pub unsubscribe_params: Option<String>,
    pub videos: Vec<VideoSummary>,
    pub playlists: Vec<PlaylistSummary>,
    pub continuation: Option<String>,
    pub tabs: Vec<ChannelTab>,
    pub posts: Vec<PostItem>,
}

impl InnerTubeClient {
    pub fn new(session: AuthSession) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(DEFAULT_USER_AGENT)
            .build()
            .expect("failed to build reqwest client");
        Self {
            http,
            session: Arc::new(RwLock::new(session)),
            cfg: Arc::new(RwLock::new(ClientConfig::default())),
            session_rejected: Arc::default(),
        }
    }

    /// 保存してあるログインが無効になっていれば true（再ログインが必要）。
    pub fn session_rejected(&self) -> bool {
        self.session_rejected.load(Ordering::Relaxed)
    }

    /// ログインの更新で、切れていると分かったとき。
    pub fn mark_session_rejected(&self) {
        self.session_rejected.store(true, Ordering::Relaxed);
    }

    pub fn update_session(&self, session: AuthSession) {
        self.session_rejected.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = self.session.write() {
            *guard = session;
        }
        // Reset config so next call re-fetches visitor_data / api_key under new auth
        if let Ok(mut guard) = self.cfg.write() {
            *guard = ClientConfig::default();
        }
    }

    pub fn current_session(&self) -> AuthSession {
        self.session
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn is_logged_in(&self) -> bool {
        self.session
            .read()
            .map(|g| g.is_logged_in())
            .unwrap_or(false)
    }

    fn ensure_config(&self) -> Result<ClientConfig, InnerTubeError> {
        {
            let cfg = self.cfg.read().unwrap_or_else(|e| e.into_inner());
            if !cfg.api_key.is_empty() {
                return Ok(cfg.clone());
            }
        }

        let mut req = self
            .http
            .get("https://www.youtube.com/?hl=ja&gl=JP")
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .header("Accept-Language", "ja,en-US;q=0.9,en;q=0.8");

        let cookie_hdr = self
            .session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .cookie_header();
        if !cookie_hdr.is_empty() {
            req = req.header(COOKIE, cookie_hdr);
        }

        let html = req.send()?.text()?;
        let api_key = extract_json_str(&html, "\"INNERTUBE_API_KEY\":\"")
            .unwrap_or_default();
        let client_version = extract_json_str(&html, "\"INNERTUBE_CLIENT_VERSION\":\"")
            .unwrap_or_else(|| DEFAULT_CLIENT_VERSION.to_string());
        let visitor_data = extract_json_str(&html, "\"VISITOR_DATA\":\"")
            .unwrap_or_default();
        let session_index = extract_json_str(&html, "\"SESSION_INDEX\":\"")
            .or_else(|| extract_json_scalar(&html, "\"SESSION_INDEX\":"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "0".to_string());
        let delegated_session_id = extract_json_str(&html, "\"DELEGATED_SESSION_ID\":\"")
            .unwrap_or_default();
        let js_url = extract_json_str(&html, "\"jsUrl\":\"")
            .unwrap_or_default();
        let sts = extract_json_scalar(&html, "\"STS\":")
            .and_then(|s| s.parse::<u64>().ok());

        if api_key.is_empty() {
            return Err(InnerTubeError::Api(
                "YouTubeページから INNERTUBE_API_KEY を取得できませんでした".to_string(),
            ));
        }

        let updated = ClientConfig {
            api_key,
            client_version,
            visitor_data,
            session_index,
            delegated_session_id,
            js_url,
            sts,
        };
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = updated.clone();
        Ok(updated)
    }

    pub fn player_js_info(&self) -> Result<(String, Option<u64>), InnerTubeError> {
        let cfg = self.ensure_config()?;
        Ok((cfg.js_url, cfg.sts))
    }

    pub fn fetch_url_text(&self, url: &str) -> Result<String, InnerTubeError> {
        let full = if url.starts_with("http://") || url.starts_with("https://") {
            url.to_string()
        } else {
            format!("https://www.youtube.com{url}")
        };
        let text = self
            .http
            .get(&full)
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .send()?
            .error_for_status()?
            .text()?;
        Ok(text)
    }

    pub fn fetch_player_with_client(
        &self,
        video_id: &str,
        client_name: &str,
        client_version: &str,
        client_id_hdr: &str,
        sts: Option<u64>,
    ) -> Result<Value, InnerTubeError> {
        let cfg = self.ensure_config()?;
        let url = format!(
            "https://www.youtube.com/youtubei/v1/player?key={}&prettyPrint=false",
            cfg.api_key
        );
        let mut body = json!({
            "videoId": video_id,
            "racyCheckOk": true,
            "contentCheckOk": true,
            "context": {
                "client": {
                    "hl": "ja",
                    "gl": "JP",
                    "clientName": client_name,
                    "clientVersion": client_version,
                    "visitorData": cfg.visitor_data,
                    "utcOffsetMinutes": 540
                }
            }
        });
        if let Some(s) = sts {
            body["playbackContext"] = json!({
                "contentPlaybackContext": {
                    "signatureTimestamp": s,
                    "html5Preference": "HTML5_PREF_WANTS"
                }
            });
        }
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static("https://www.youtube.com"));
        headers.insert(REFERER, HeaderValue::from_static("https://www.youtube.com/"));
        if let Ok(v) = HeaderValue::from_str(client_id_hdr) {
            headers.insert("X-YouTube-Client-Name", v);
        }
        if let Ok(v) = HeaderValue::from_str(client_version) {
            headers.insert("X-YouTube-Client-Version", v);
        }
        if !cfg.visitor_data.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&cfg.visitor_data) {
                headers.insert("X-Goog-Visitor-Id", v);
            }
        }
        let session = self.session.read().unwrap_or_else(|e| e.into_inner()).clone();
        let cookie_hdr = session.cookie_header();
        if !cookie_hdr.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&cookie_hdr) {
                headers.insert(COOKIE, v);
            }
            if let Some(auth) = session.authorization_header("https://www.youtube.com") {
                if let Ok(v) = HeaderValue::from_str(&auth) {
                    headers.insert(AUTHORIZATION, v);
                }
                if let Ok(v) = HeaderValue::from_str(&cfg.session_index) {
                    headers.insert("X-Goog-AuthUser", v);
                }
            }
        }
        let resp = self.http.post(url).headers(headers).json(&body).send()?;
        let val: Value = resp.json()?;
        Ok(val)
    }

    /// 再生リストの編集（API を使わない方式）用。
    pub(crate) fn call(&self, endpoint: &str, body: Value) -> Result<Value, InnerTubeError> {
        self.post_innertube(endpoint, body)
    }

    fn post_innertube(&self, endpoint: &str, mut body: Value) -> Result<Value, InnerTubeError> {
        let cfg = self.ensure_config()?;
        let url = format!("https://www.youtube.com/youtubei/v1/{endpoint}?key={}&prettyPrint=false", cfg.api_key);

        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "context".to_string(),
                json!({
                    "client": {
                        "hl": "ja",
                        "gl": "JP",
                        "clientName": "WEB",
                        "clientVersion": cfg.client_version,
                        "visitorData": cfg.visitor_data,
                        "platform": "DESKTOP",
                        "osName": "Windows",
                        "osVersion": "10.0",
                        "utcOffsetMinutes": 540
                    }
                }),
            );
        }

        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static("https://www.youtube.com"));
        headers.insert(REFERER, HeaderValue::from_static("https://www.youtube.com/"));
        headers.insert("X-YouTube-Client-Name", HeaderValue::from_static("1"));
        if let Ok(v) = HeaderValue::from_str(&cfg.client_version) {
            headers.insert("X-YouTube-Client-Version", v);
        }
        if !cfg.visitor_data.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&cfg.visitor_data) {
                headers.insert("X-Goog-Visitor-Id", v);
            }
        }
        headers.insert("X-Origin", HeaderValue::from_static("https://www.youtube.com"));

        let session = self.session.read().unwrap_or_else(|e| e.into_inner()).clone();
        let cookie_hdr = session.cookie_header();
        if !cookie_hdr.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&cookie_hdr) {
                headers.insert(COOKIE, v);
            }
            if let Some(auth) = session.authorization_header("https://www.youtube.com") {
                if let Ok(v) = HeaderValue::from_str(&auth) {
                    headers.insert(AUTHORIZATION, v);
                }
                if let Ok(v) = HeaderValue::from_str(&cfg.session_index) {
                    headers.insert("X-Goog-AuthUser", v);
                } else {
                    headers.insert("X-Goog-AuthUser", HeaderValue::from_static("0"));
                }
                if !cfg.delegated_session_id.is_empty() {
                    if let Ok(v) = HeaderValue::from_str(&cfg.delegated_session_id) {
                        headers.insert("X-Goog-PageId", v);
                    }
                }
            }
        }

        let resp = self.http.post(url).headers(headers).json(&body).send()?;
        let status = resp.status();
        let val: Value = resp.json()?;
        if !status.is_success() {
            let msg = val
                .pointer("/error/message")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown InnerTube HTTP error");
            return Err(InnerTubeError::Api(format!("HTTP {status}: {msg}")));
        }
        if session.is_logged_in()
            && let Some(logged_in) = server_logged_in(&val)
        {
            self.session_rejected.store(!logged_in, Ordering::Relaxed);
        }
        Ok(val)
    }

    pub fn fetch_account_profile(&self) -> Result<AccountProfile, InnerTubeError> {
        if !self.is_logged_in() {
            return Ok(AccountProfile::default());
        }
        let val = self.post_innertube("account/account_menu", json!({ "deviceTheme": "DEVICE_THEME_SUPPORTED" }))?;
        let mut profile = AccountProfile {
            logged_in: true,
            ..Default::default()
        };
        if let Some(hdr) = find_first_object(&val, "activeAccountHeaderRenderer") {
            profile.name = extract_text(hdr.get("accountName"));
            profile.handle = extract_text(hdr.get("channelHandle"));
            profile.avatar_url = extract_best_thumbnail(hdr.get("accountPhoto"));
        }
        if profile.name.is_empty() {
            profile.name = "Googleアカウント".to_string();
        }
        Ok(profile)
    }

    pub fn fetch_home(
        &self,
        params: Option<&str>,
        continuation: Option<&str>,
    ) -> Result<FeedPage, InnerTubeError> {
        let body = if let Some(cont) = continuation {
            json!({ "continuation": cont })
        } else if let Some(p) = params {
            if let Some(cont_tok) = p.strip_prefix("cont:") {
                json!({ "continuation": cont_tok })
            } else {
                json!({ "browseId": "FEwhat_to_watch", "params": p })
            }
        } else {
            json!({ "browseId": "FEwhat_to_watch" })
        };
        let val = self.post_innertube("browse", body)?;
        Ok(parse_feed_response(&val, "home"))
    }

    pub fn fetch_subscriptions_feed(&self, continuation: Option<&str>) -> Result<FeedPage, InnerTubeError> {
        let body = if let Some(cont) = continuation {
            json!({ "continuation": cont })
        } else {
            json!({ "browseId": "FEsubscriptions" })
        };
        let val = self.post_innertube("browse", body)?;
        Ok(parse_feed_response(&val, "subscriptions"))
    }

    pub fn fetch_guide_channels(&self) -> Result<Vec<ChannelSummary>, InnerTubeError> {
        if !self.is_logged_in() {
            return Ok(Vec::new());
        }
        let val = self.post_innertube("guide", json!({}))?;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        if let Some(subs_section) = find_first_object(&val, "guideSubscriptionsSectionRenderer") {
            collect_guide_channels(subs_section, &mut seen, &mut out);
        }
        Ok(out)
    }

    pub fn fetch_history(&self, continuation: Option<&str>) -> Result<FeedPage, InnerTubeError> {
        let body = if let Some(cont) = continuation {
            json!({ "continuation": cont })
        } else {
            json!({ "browseId": "FEhistory" })
        };
        let val = self.post_innertube("browse", body)?;
        Ok(parse_feed_response(&val, "history"))
    }

    pub fn fetch_playlist(
        &self,
        playlist_id: &str,
        continuation: Option<&str>,
    ) -> Result<FeedPage, InnerTubeError> {
        let browse_id = if playlist_id.starts_with("VL") || playlist_id.starts_with("FE") {
            playlist_id.to_string()
        } else {
            format!("VL{playlist_id}")
        };
        let body = if let Some(cont) = continuation {
            json!({ "continuation": cont })
        } else {
            json!({ "browseId": browse_id })
        };
        let val = self.post_innertube("browse", body)?;
        Ok(parse_feed_response(&val, playlist_id))
    }

    pub fn fetch_playlists(&self) -> Result<Vec<PlaylistSummary>, InnerTubeError> {
        let val = self.post_innertube("browse", json!({ "browseId": "FEplaylist_aggregation" }))?;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        collect_playlists(&val, &mut seen, &mut out);
        Ok(out)
    }

    pub fn search(
        &self,
        query: &str,
        continuation: Option<&str>,
    ) -> Result<FeedPage, InnerTubeError> {
        let body = if let Some(cont) = continuation {
            json!({ "continuation": cont })
        } else {
            json!({ "query": query })
        };
        let val = self.post_innertube("search", body)?;
        Ok(parse_feed_response(&val, "search"))
    }

    pub fn search_suggestions(&self, query: &str) -> Vec<String> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let Ok(url) = reqwest::Url::parse_with_params(
            "https://suggestqueries.google.com/complete/search",
            &[("client", "firefox"), ("ds", "yt"), ("hl", "ja"), ("q", q)],
        ) else {
            return Vec::new();
        };
        let Ok(resp) = self.http.get(url).send() else {
            return Vec::new();
        };
        let Ok(val) = resp.json::<Value>() else {
            return Vec::new();
        };
        val.get(1)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .take(8)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn resolve_channel_id(&self, handle_or_id: &str) -> Result<String, InnerTubeError> {
        if handle_or_id.starts_with("UC") && handle_or_id.len() == 24 {
            return Ok(handle_or_id.to_string());
        }
        let url_path = if handle_or_id.starts_with("http") {
            handle_or_id.to_string()
        } else if handle_or_id.starts_with('@') {
            format!("https://www.youtube.com/{handle_or_id}")
        } else {
            format!("https://www.youtube.com/@{handle_or_id}")
        };
        let val = self.post_innertube("navigation/resolve_url", json!({ "url": url_path }))?;
        if let Some(bid) = val
            .pointer("/endpoint/browseEndpoint/browseId")
            .and_then(|v| v.as_str())
        {
            return Ok(bid.to_string());
        }
        Ok(handle_or_id.to_string())
    }

    pub fn fetch_channel(
        &self,
        channel_id_or_handle: &str,
        tab: ChannelTab,
        continuation: Option<&str>,
    ) -> Result<ChannelPageData, InnerTubeError> {
        let browse_id = self.resolve_channel_id(channel_id_or_handle)?;
        let tab_params = tab.params();
        let body = if let Some(cont) = continuation {
            json!({ "continuation": cont })
        } else {
            json!({ "browseId": browse_id, "params": tab_params })
        };
        let val = self.post_innertube("browse", body)?;

        let mut data = ChannelPageData {
            channel_id: browse_id,
            ..Default::default()
        };

        if let Some(meta) = find_first_object(&val, "channelMetadataRenderer") {
            data.title = meta
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            data.avatar_url = extract_best_thumbnail(meta.get("avatar"));
            if let Some(ext) = meta.get("externalId").and_then(|v| v.as_str()) {
                data.channel_id = ext.to_string();
            }
        }
        if let Some(hdr) = find_first_object(&val, "c4TabbedHeaderRenderer") {
            if data.title.is_empty() {
                data.title = hdr
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
            }
            if data.avatar_url.is_empty() {
                data.avatar_url = extract_best_thumbnail(hdr.get("avatar"));
            }
            data.subscriber_text = extract_text(hdr.get("subscriberCountText"));
            data.handle = extract_text(hdr.get("channelHandleText"));
            if let Some(sub_btn) = find_first_object(hdr, "subscribeButtonRenderer") {
                data.is_subscribed = sub_btn
                    .get("subscribed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                data.subscribe_params = extract_service_param(sub_btn, "subscribeEndpoint");
                data.unsubscribe_params = extract_service_param(sub_btn, "unsubscribeEndpoint");
            }
        }
        if let Some(hdr) = find_first_object(&val, "pageHeaderViewModel") {
            if let Some(subscribed) = header_subscribed(&val, hdr) {
                data.is_subscribed = subscribed;
            }
            if data.title.is_empty() {
                data.title = hdr
                    .pointer("/title/dynamicTextViewModel/text/content")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
            }
            if data.avatar_url.is_empty() {
                data.avatar_url = hdr
                    .pointer("/image/decoratedAvatarViewModel/avatar/avatarViewModel/image/sources/0/url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
            }
        }

        let mut feed = parse_feed_response(&val, "channel");
        for v in &mut feed.videos {
            if v.channel.is_empty() && !data.title.is_empty() {
                v.channel = data.title.clone();
            }
            if v.channel_id.is_empty() && !data.channel_id.is_empty() {
                v.channel_id = data.channel_id.clone();
                v.channel_url = format!("https://www.youtube.com/channel/{}", data.channel_id);
            }
        }
        data.videos = feed.videos;
        data.continuation = feed.continuation;
        data.tabs = parse_channel_tabs(&val);
        if continuation.is_none() {
            // 概要のポップアップなどの続きを拾わないように、開いているタブの中だけを見る
            data.continuation = selected_tab_continuation(&val);
        }
        if matches!(tab, ChannelTab::Shorts | ChannelTab::Home) {
            let mut seen: HashSet<String> = data.videos.iter().map(|v| v.video_id.clone()).collect();
            collect_shorts(&val, &mut seen, &mut data.videos);
            for v in &mut data.videos {
                if v.channel.is_empty() {
                    v.channel = data.title.clone();
                }
                if v.channel_id.is_empty() {
                    v.channel_id = data.channel_id.clone();
                }
            }
        }
        if tab == ChannelTab::Posts {
            collect_posts(&val, &mut HashSet::new(), &mut data.posts);
            data.videos.clear(); // 投稿の添付動画は、投稿の中に表示する
        }

        let mut pl_seen = HashSet::new();
        collect_playlists(&val, &mut pl_seen, &mut data.playlists);
        Ok(data)
    }

    pub fn fetch_watch(&self, video_id: &str) -> Result<WatchDetails, InnerTubeError> {
        let next_val = self.post_innertube("next", json!({ "videoId": video_id }))?;
        let player_val = self.post_innertube("player", json!({ "videoId": video_id })).ok();

        let mut details = WatchDetails {
            video_id: video_id.to_string(),
            thumbnail_url: format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg"),
            cpn: generate_cpn(),
            ..Default::default()
        };

        if let Some(p) = &player_val {
            if let Some(vd) = p.get("videoDetails") {
                details.title = vd
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                details.channel = vd
                    .get("author")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                details.channel_id = vd
                    .get("channelId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !details.channel_id.is_empty() {
                    details.channel_url =
                        format!("https://www.youtube.com/channel/{}", details.channel_id);
                }
                if let Some(len_s) = vd.get("lengthSeconds").and_then(|v| v.as_str()) {
                    if let Ok(sec) = len_s.parse::<u64>() {
                        details.duration_secs = sec;
                        details.duration = crate::model::format_duration(sec);
                    }
                }
                if let Some(desc) = vd.get("shortDescription").and_then(|v| v.as_str()) {
                    details.description = desc.to_string();
                }
                let thumb = extract_best_thumbnail(vd.get("thumbnail"));
                if !thumb.is_empty() {
                    details.thumbnail_url = thumb;
                }
            }
            // 高評価の数は、画面用の応答に無いことがある。低評価の数は YouTube が公開していない。
            if let Some(likes) = p
                .pointer("/microformat/playerMicroformatRenderer/likeCount")
                .and_then(|v| v.as_str())
                .and_then(|v| v.parse::<u64>().ok())
            {
                details.like_count_text = short_count(likes);
            }
            details.playback_tracking_url = p
                .pointer("/playbackTracking/videostatsPlaybackUrl/baseUrl")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            details.watchtime_tracking_url = p
                .pointer("/playbackTracking/videostatsWatchtimeUrl/baseUrl")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }

        if let Some(primary) = find_first_object(&next_val, "videoPrimaryInfoRenderer") {
            if details.title.is_empty() {
                details.title = extract_text(primary.get("title"));
            }
            details.view_count_text = extract_text(
                primary.pointer("/viewCount/videoViewCountRenderer/viewCount"),
            );
            // 日時まで分かるのは player の応答だけ。無ければ画面の日付をそのまま出す。
            details.published_text = player_val
                .as_ref()
                .and_then(|p| p.pointer("/microformat/playerMicroformatRenderer/publishDate"))
                .and_then(|v| v.as_str())
                .and_then(|iso| publish_date_time(iso, &chrono::Local))
                .unwrap_or_else(|| extract_text(primary.get("dateText")));
            if let Some(seg_like) = find_first_object(primary, "segmentedLikeDislikeButtonViewModel") {
                if let Some(toggle) = find_first_object(seg_like, "likeButtonViewModel") {
                    let status = toggle
                        .pointer("/likeStatusEntity/likeStatus")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    details.like_status = match status {
                        "LIKE" => LikeStatus::Like,
                        "DISLIKE" => LikeStatus::Dislike,
                        _ => LikeStatus::None,
                    };
                    let title = if details.like_status == LikeStatus::Like {
                        toggle
                            .pointer("/toggleButtonViewModel/toggleButtonViewModel/toggledButtonViewModel/buttonViewModel/title")
                            .or_else(|| toggle.pointer("/toggleButtonViewModel/toggleButtonViewModel/defaultButtonViewModel/buttonViewModel/title"))
                    } else {
                        toggle
                            .pointer("/toggleButtonViewModel/toggleButtonViewModel/defaultButtonViewModel/buttonViewModel/title")
                            .or_else(|| toggle.pointer("/toggleButtonViewModel/toggleButtonViewModel/toggledButtonViewModel/buttonViewModel/title"))
                    }
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                    if !title.is_empty() && details.like_count_text.is_empty() {
                        details.like_count_text = title.to_string();
                    }
                }
                if details.like_params.is_none() {
                    details.like_params = extract_service_param(seg_like, "likeEndpoint");
                }
            }
            if let Some(like_btn) = find_first_object(primary, "toggleButtonRenderer") {
                let is_toggled = like_btn
                    .get("isToggled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if is_toggled {
                    details.like_status = LikeStatus::Like;
                }
                let txt = extract_text(like_btn.get("defaultText"));
                if !txt.is_empty() {
                    details.like_count_text = txt;
                }
                details.like_params = extract_service_param(like_btn, "likeEndpoint");
            }
        }

        if let Some(secondary) = find_first_object(&next_val, "videoSecondaryInfoRenderer") {
            if let Some(owner) = find_first_object(secondary, "videoOwnerRenderer") {
                if details.channel.is_empty() {
                    details.channel = extract_text(owner.get("title"));
                }
                if details.channel_avatar_url.is_empty() {
                    details.channel_avatar_url = extract_best_thumbnail(owner.get("thumbnail"));
                }
                if details.subscriber_count_text.is_empty() {
                    details.subscriber_count_text = extract_text(owner.get("subscriberCountText"));
                }
                if details.channel_id.is_empty() {
                    if let Some(bid) = owner
                        .pointer("/navigationEndpoint/browseEndpoint/browseId")
                        .and_then(|v| v.as_str())
                    {
                        details.channel_id = bid.to_string();
                        details.channel_url = format!("https://www.youtube.com/channel/{bid}");
                    }
                }
            }
            if let Some(sub_btn) = find_first_object(secondary, "subscribeButtonRenderer") {
                details.is_subscribed = sub_btn
                    .get("subscribed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                details.subscribe_params = extract_service_param(sub_btn, "subscribeEndpoint");
                details.unsubscribe_params = extract_service_param(sub_btn, "unsubscribeEndpoint");
            }
            if let Some(subscribed) = header_subscribed(&next_val, secondary) {
                details.is_subscribed = subscribed;
            }
            if details.description.is_empty() {
                details.description = extract_text(secondary.get("attributedDescription"));
            }
        }

        // Chapters parsed from description timestamps (reliable across InnerTube variants)
        details.chapters = parse_chapters_from_description(&details.description);
        if let Some(p) = &player_val {
            details.overlays = crate::overlay::parse(p);
        }

        // Related videos
        let mut seen = HashSet::new();
        seen.insert(video_id.to_string());
        if let Some(sec_results) = next_val.pointer(
            "/contents/twoColumnWatchNextResults/secondaryResults/secondaryResults/results",
        ) {
            collect_videos(sec_results, &mut seen, &mut details.related, "related");
            details.related_continuation = find_feed_continuation_token(sec_results);
        }

        // Comments continuation token + sort tokens
        if let Some(primary_results) =
            next_val.pointer("/contents/twoColumnWatchNextResults/results/results/contents")
        {
            if let Some(arr) = primary_results.as_array() {
                for item in arr {
                    if let Some(section) = item.get("itemSectionRenderer") {
                        if let Some(tok) = find_continuation_token(section) {
                            details.comments_continuation = Some(tok);
                        }
                    }
                }
            }
        }
        // Fallback: look for comment section continuation anywhere
        if details.comments_continuation.is_none() {
            if let Some(entry_point) = find_first_object(&next_val, "commentsEntryPointHeaderRenderer") {
                let _ = entry_point;
            }
            if let Some(tok) = find_comments_continuation(&next_val) {
                details.comments_continuation = Some(tok);
            }
        }

        Ok(details)
    }

    pub fn fetch_related_continuation(&self, continuation: &str) -> Result<FeedPage, InnerTubeError> {
        let val = self.post_innertube("next", json!({ "continuation": continuation }))?;
        Ok(parse_feed_response(&val, "related"))
    }

    pub fn fetch_comments(&self, continuation: &str) -> Result<(Vec<CommentItem>, Option<String>, Option<String>), InnerTubeError> {
        let val = self.post_innertube("next", json!({ "continuation": continuation }))?;
        let mut comments = Vec::new();
        let mut seen = HashSet::new();
        collect_comments(&val, &mut seen, &mut comments);

        // Next continuation
        let next_cont = find_comments_next_continuation(&val);
        // Comment create params (if logged in)
        let create_params = find_comment_create_params(&val);
        Ok((comments, next_cont, create_params))
    }

    pub fn post_comment(&self, create_params: &str, text: &str) -> Result<(), InnerTubeError> {
        if !self.is_logged_in() {
            return Err(InnerTubeError::Api("コメント投稿にはGoogleログインが必要です".into()));
        }
        let val = self.post_innertube(
            "comment/create_comment",
            json!({
                "createCommentParams": create_params,
                "commentText": text
            }),
        )?;
        let _ = val;
        Ok(())
    }

    pub fn set_like(&self, video_id: &str, status: LikeStatus) -> Result<(), InnerTubeError> {
        if !self.is_logged_in() {
            return Err(InnerTubeError::Api("高評価/低評価にはGoogleログインが必要です".into()));
        }
        let endpoint = match status {
            LikeStatus::Like => "like/like",
            LikeStatus::Dislike => "like/dislike",
            LikeStatus::None => "like/removelike",
        };
        self.post_innertube(endpoint, json!({ "target": { "videoId": video_id } }))?;
        Ok(())
    }

    pub fn set_subscribe(
        &self,
        channel_id: &str,
        subscribe: bool,
        params: Option<&str>,
    ) -> Result<(), InnerTubeError> {
        if !self.is_logged_in() {
            return Err(InnerTubeError::Api("チャンネル登録にはGoogleログインが必要です".into()));
        }
        let endpoint = if subscribe {
            "subscription/subscribe"
        } else {
            "subscription/unsubscribe"
        };
        let mut body = json!({ "channelIds": [channel_id] });
        if let Some(p) = params
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("params".to_string(), Value::String(p.to_string()));
        }
        self.post_innertube(endpoint, body)?;
        Ok(())
    }

    pub fn edit_watch_later(&self, video_id: &str, add: bool) -> Result<(), InnerTubeError> {
        if !self.is_logged_in() {
            return Err(InnerTubeError::Api("アカウントの「後で見る」同期にはログインが必要です".into()));
        }
        let actions = if add {
            json!([{ "action": "ACTION_ADD_VIDEO", "addedVideoId": video_id }])
        } else {
            json!([{ "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": video_id }])
        };
        self.post_innertube(
            "browse/edit_playlist",
            json!({ "playlistId": "WL", "actions": actions }),
        )?;
        Ok(())
    }

    /// 再生開始・視聴時間を Google 側（視聴履歴・途中から再生）へレポートする
    pub fn report_playback(
        &self,
        tracking_url: &str,
        video_id: &str,
        cpn: &str,
        position_secs: f64,
        is_watchtime: bool,
    ) {
        if !self.is_logged_in() || tracking_url.is_empty() {
            return;
        }
        let Ok(mut parsed) = reqwest::Url::parse(tracking_url) else {
            return;
        };
        {
            let mut q = parsed.query_pairs_mut();
            q.append_pair("ver", "2");
            q.append_pair("c", "WEB");
            q.append_pair("cpn", cpn);
            q.append_pair("docid", video_id);
            if is_watchtime {
                q.append_pair("st", &format!("{:.1}", (position_secs - 10.0).max(0.0)));
                q.append_pair("et", &format!("{:.1}", position_secs));
                q.append_pair("cmt", &format!("{:.1}", position_secs));
                q.append_pair("state", "playing");
            }
        }
        let cookie_hdr = self.session.read().unwrap_or_else(|e| e.into_inner()).cookie_header();
        let mut req = self
            .http
            .get(parsed)
            .header(REFERER, "https://www.youtube.com/");
        if !cookie_hdr.is_empty() {
            req = req.header(COOKIE, cookie_hdr);
        }
        let _ = req.send();
    }
}

/// 応答が「ログイン中の利用者への返事」かどうか。記載が無ければ None。
fn server_logged_in(val: &Value) -> Option<bool> {
    val.pointer("/responseContext/serviceTrackingParams")?
        .as_array()?
        .iter()
        .filter_map(|s| s.get("params")?.as_array())
        .flatten()
        .find(|p| p["key"] == "logged_in")
        .map(|p| p["value"] == "1")
}

/// 応答の中の、渡した範囲にある動画だけを拾う。
pub(crate) fn videos_in(val: &Value, context_tag: &str) -> Vec<VideoSummary> {
    let mut out = Vec::new();
    collect_videos(val, &mut HashSet::new(), &mut out, context_tag);
    out
}

fn parse_feed_response(val: &Value, context_tag: &str) -> FeedPage {
    let mut page = FeedPage::default();
    let mut seen_videos = HashSet::new();
    let mut seen_channels = HashSet::new();

    collect_chips(val, &mut page.chips);
    collect_videos(val, &mut seen_videos, &mut page.videos, context_tag);
    collect_channels(val, &mut seen_channels, &mut page.channels);
    page.continuation = find_feed_continuation_token(val);
    page
}

fn collect_chips(val: &Value, out: &mut Vec<CategoryChip>) {
    match val {
        Value::Object(map) => {
            if let Some(chip) = map.get("chipCloudChipRenderer") {
                let title = extract_text(chip.get("text"));
                let selected = chip
                    .get("isSelected")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let token_opt = chip
                    .pointer("/navigationEndpoint/continuationCommand/token")
                    .and_then(|v| v.as_str())
                    .map(|t| format!("cont:{t}"))
                    .or_else(|| {
                        chip.pointer("/navigationEndpoint/browseEndpoint/params")
                            .and_then(|v| v.as_str())
                            .map(|p| p.to_string())
                    });
                if let Some(params) = token_opt {
                    if !title.is_empty() && !out.iter().any(|c| c.title == title) {
                        out.push(CategoryChip {
                            title,
                            params,
                            selected,
                        });
                    }
                }
            }
            for v in map.values() {
                collect_chips(v, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_chips(v, out);
            }
        }
        _ => {}
    }
}

fn collect_videos(
    val: &Value,
    seen: &mut HashSet<String>,
    out: &mut Vec<VideoSummary>,
    context_tag: &str,
) {
    match val {
        Value::Object(map) => {
            for key in [
                "videoRenderer",
                "gridVideoRenderer",
                "compactVideoRenderer",
                "playlistVideoRenderer",
                "playlistPanelVideoRenderer",
            ] {
                if let Some(vr) = map.get(key) {
                    if let Some(v) = parse_classic_video_renderer(vr, context_tag) {
                        if seen.insert(v.video_id.clone()) {
                            out.push(v);
                        }
                    }
                }
            }
            if let Some(lvm) = map.get("lockupViewModel") {
                if let Some(v) = parse_lockup_view_model(lvm, context_tag) {
                    if seen.insert(v.video_id.clone()) {
                        out.push(v);
                    }
                }
            }
            for v in map.values() {
                collect_videos(v, seen, out, context_tag);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_videos(v, seen, out, context_tag);
            }
        }
        _ => {}
    }
}

/// 一覧の1件に付いているチャンネルのアイコン。形式ごとに置き場所が違う。
fn tile_avatar(item: &Value) -> String {
    const PATHS: [&str; 3] = [
        "/metadata/lockupMetadataViewModel/image/decoratedAvatarViewModel/avatar/avatarViewModel/image/sources/0/url",
        // 共同投稿は、先頭のチャンネルのもの
        "/metadata/lockupMetadataViewModel/image/avatarStackViewModel/avatars/0/avatarViewModel/image/sources/0/url",
        "/channelThumbnailSupportedRenderers/channelThumbnailWithLinkRenderer/thumbnail/thumbnails/0/url",
    ];
    PATHS
        .iter()
        .find_map(|p| item.pointer(p).and_then(Value::as_str))
        .map(|u| if u.starts_with("//") { format!("https:{u}") } else { u.to_string() })
        .unwrap_or_default()
}

fn parse_classic_video_renderer(vr: &Value, context_tag: &str) -> Option<VideoSummary> {
    let video_id = vr.get("videoId")?.as_str()?.to_string();
    if video_id.is_empty() {
        return None;
    }
    let title = extract_text(vr.get("title"));
    if title.is_empty() {
        return None;
    }

    let owner = vr
        .get("ownerText")
        .or_else(|| vr.get("shortBylineText"))
        .or_else(|| vr.get("longBylineText"));
    let channel = extract_text(owner);
    let channel_id = owner
        .and_then(|o| o.pointer("/runs/0/navigationEndpoint/browseEndpoint/browseId"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let channel_url = if channel_id.is_empty() {
        String::new()
    } else {
        format!("https://www.youtube.com/channel/{channel_id}")
    };

    let duration = extract_text(vr.get("lengthText"));
    let duration_secs = parse_duration_text(&duration);
    let view_count_text = extract_text(
        vr.get("shortViewCountText")
            .or_else(|| vr.get("viewCountText")),
    );
    let published_text = extract_text(vr.get("publishedTimeText"));
    let mut thumbnail_url = extract_best_thumbnail(vr.get("thumbnail"));
    if thumbnail_url.is_empty() {
        thumbnail_url = format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg");
    }

    let progress_ratio = find_first_object(vr, "thumbnailOverlayResumePlaybackRenderer")
        .and_then(|r| r.get("percentDurationWatched"))
        .and_then(|v| v.as_f64())
        .map(|p| (p as f32 / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);

    let is_live = duration.is_empty()
        && vr
            .pointer("/badges/0/metadataBadgeRenderer/style")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.contains("LIVE"));

    let is_short = vr
        .pointer("/navigationEndpoint/commandMetadata/webCommandMetadata/url")
        .and_then(|v| v.as_str())
        .is_some_and(|u| u.starts_with("/shorts/"));

    let playlist_item_id = vr
        .get("playlistItemId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Some(VideoSummary {
        video_id,
        title,
        channel,
        channel_id,
        channel_url,
        channel_avatar_url: tile_avatar(vr),
        duration_secs,
        duration,
        thumbnail_url,
        view_count_text,
        published_text,
        progress_ratio,
        is_live,
        is_short,
        playlist_item_id,
        source_context: context_tag.to_string(),
    })
}

fn parse_lockup_view_model(lvm: &Value, context_tag: &str) -> Option<VideoSummary> {
    let content_type = lvm
        .get("contentType")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !content_type.is_empty() && !content_type.contains("VIDEO") {
        return None;
    }
    let video_id = lvm
        .get("contentId")
        .and_then(|v| v.as_str())
        .or_else(|| {
            lvm.pointer("/rendererContext/commandContext/onTap/innertubeCommand/watchEndpoint/videoId")
                .and_then(|v| v.as_str())
        })?
        .to_string();
    if !crate::model::is_valid_video_id(&video_id) {
        return None;
    }

    let title = lvm
        .pointer("/metadata/lockupMetadataViewModel/title/content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if title.is_empty() {
        return None;
    }

    let mut channel = String::new();
    let mut view_count_text = String::new();
    let mut published_text = String::new();
    if let Some(rows) = lvm
        .pointer("/metadata/lockupMetadataViewModel/metadata/contentMetadataViewModel/metadataRows")
        .and_then(|v| v.as_array())
    {
        for (idx, row) in rows.iter().enumerate() {
            if let Some(parts) = row.get("metadataParts").and_then(|v| v.as_array()) {
                for (p_idx, part) in parts.iter().enumerate() {
                    if let Some(txt) = part.pointer("/text/content").and_then(|v| v.as_str()) {
                        if idx == 0 && channel.is_empty() {
                            channel = txt.to_string();
                        } else if p_idx == 0 && view_count_text.is_empty() {
                            view_count_text = txt.to_string();
                        } else if published_text.is_empty() {
                            published_text = txt.to_string();
                        }
                    }
                }
            }
        }
    }

    let channel_id = lvm
        .pointer("/metadata/lockupMetadataViewModel/image/decoratedAvatarViewModel/rendererContext/commandContext/onTap/innertubeCommand/browseEndpoint/browseId")
        .and_then(|v| v.as_str())
        .or_else(|| {
            lvm.pointer("/metadata/lockupMetadataViewModel/metadata/contentMetadataViewModel/metadataRows/0/metadataParts/0/text/commandRuns/0/onTap/innertubeCommand/browseEndpoint/browseId")
                .and_then(|v| v.as_str())
        })
        .unwrap_or("")
        .to_string();
    let channel_url = if channel_id.is_empty() {
        String::new()
    } else {
        format!("https://www.youtube.com/channel/{channel_id}")
    };

    let mut thumbnail_url = lvm
        .pointer("/contentImage/thumbnailViewModel/image/sources")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.last())
        .and_then(|s| s.get("url"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if thumbnail_url.is_empty() {
        thumbnail_url = format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg");
    }

    let badge = find_first_object(lvm, "thumbnailBadgeViewModel");
    let duration = badge
        .and_then(|b| b.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let badge_style = badge
        .and_then(|b| b.get("badgeStyle"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let duration_secs = parse_duration_text(&duration);
    let is_live = badge_style.contains("LIVE")
        || duration.eq_ignore_ascii_case("LIVE")
        || duration.contains("ライブ");
    let is_short = badge_style.contains("SHORTS")
        || lvm
            .pointer("/rendererContext/commandContext/onTap/innertubeCommand/reelWatchEndpoint")
            .is_some();

    let progress_ratio = find_first_object(lvm, "thumbnailOverlayProgressBarViewModel")
        .and_then(|p| p.get("startPercent"))
        .and_then(|v| v.as_f64())
        .map(|p| (p as f32 / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);

    Some(VideoSummary {
        video_id,
        title,
        channel,
        channel_id,
        channel_url,
        channel_avatar_url: tile_avatar(lvm),
        duration_secs,
        duration,
        thumbnail_url,
        view_count_text,
        published_text,
        progress_ratio,
        is_live,
        is_short,
        playlist_item_id: String::new(),
        source_context: context_tag.to_string(),
    })
}

fn collect_channels(val: &Value, seen: &mut HashSet<String>, out: &mut Vec<ChannelSummary>) {
    match val {
        Value::Object(map) => {
            if let Some(cr) = map.get("channelRenderer") {
                if let Some(cid) = cr.get("channelId").and_then(|v| v.as_str()) {
                    if seen.insert(cid.to_string()) {
                        out.push(ChannelSummary {
                            channel_id: cid.to_string(),
                            title: extract_text(cr.get("title")),
                            handle: String::new(),
                            avatar_url: extract_best_thumbnail(cr.get("thumbnail")),
                            is_live: false,
                            pinned: false,
                            category: String::new(),
                            subscriber_count_text: extract_text(cr.get("subscriberCountText")),
                        });
                    }
                }
            }
            for v in map.values() {
                collect_channels(v, seen, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_channels(v, seen, out);
            }
        }
        _ => {}
    }
}

fn collect_guide_channels(val: &Value, seen: &mut HashSet<String>, out: &mut Vec<ChannelSummary>) {
    match val {
        Value::Object(map) => {
            if let Some(entry) = map.get("guideEntryRenderer") {
                if let Some(cid) = entry
                    .pointer("/navigationEndpoint/browseEndpoint/browseId")
                    .and_then(|v| v.as_str())
                {
                    if cid.starts_with("UC") && seen.insert(cid.to_string()) {
                        let title = extract_text(entry.get("formattedTitle"));
                        let avatar_url = extract_best_thumbnail(entry.get("thumbnail"));
                        let is_live = entry
                            .pointer("/badges/liveBroadcasting")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if !title.is_empty() {
                            out.push(ChannelSummary {
                                channel_id: cid.to_string(),
                                title,
                                handle: String::new(),
                                avatar_url,
                                is_live,
                                pinned: false,
                                category: String::new(),
                                subscriber_count_text: String::new(),
                            });
                        }
                    }
                }
            }
            for v in map.values() {
                collect_guide_channels(v, seen, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_guide_channels(v, seen, out);
            }
        }
        _ => {}
    }
}

fn collect_playlists(val: &Value, seen: &mut HashSet<String>, out: &mut Vec<PlaylistSummary>) {
    match val {
        Value::Object(map) => {
            for key in ["playlistRenderer", "gridPlaylistRenderer"] {
                if let Some(pr) = map.get(key) {
                    if let Some(pid) = pr.get("playlistId").and_then(|v| v.as_str()) {
                        if seen.insert(pid.to_string()) {
                            out.push(PlaylistSummary {
                                playlist_id: pid.to_string(),
                                title: extract_text(pr.get("title")),
                                thumbnail_url: extract_best_thumbnail(
                                    pr.pointer("/thumbnails/0").or_else(|| pr.get("thumbnail")),
                                ),
                                video_count_text: extract_text(
                                    pr.get("videoCountText").or_else(|| pr.get("videoCountShortText")),
                                ),
                                author: extract_text(pr.get("shortBylineText")),
                                is_local_mediaplayer: false,
                            });
                        }
                    }
                }
            }
            if let Some(lvm) = map.get("lockupViewModel") {
                if matches!(lvm.get("contentType").and_then(|v| v.as_str()), Some("LOCKUP_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_ALBUM" | "LOCKUP_CONTENT_TYPE_PODCAST")) {
                    if let Some(pid) = lvm.get("contentId").and_then(|v| v.as_str()) {
                        if seen.insert(pid.to_string()) {
                            let title = lvm
                                .pointer("/metadata/lockupMetadataViewModel/title/content")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let thumb = lvm
                                .pointer("/contentImage/collectionThumbnailViewModel/primaryThumbnail/thumbnailViewModel/image/sources/0/url")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            out.push(PlaylistSummary {
                                playlist_id: pid.to_string(),
                                title,
                                thumbnail_url: thumb,
                                video_count_text: String::new(),
                                author: String::new(),
                                is_local_mediaplayer: false,
                            });
                        }
                    }
                }
            }
            for v in map.values() {
                collect_playlists(v, seen, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_playlists(v, seen, out);
            }
        }
        _ => {}
    }
}

/// チャンネルが持つメニュー（表示順のまま）。
fn parse_channel_tabs(val: &Value) -> Vec<ChannelTab> {
    let tabs = val
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")
        .and_then(|v| v.as_array());
    let mut out = Vec::new();
    for t in tabs.into_iter().flatten() {
        let tab = t
            .pointer("/tabRenderer/endpoint/commandMetadata/webCommandMetadata/url")
            .and_then(|v| v.as_str())
            .and_then(ChannelTab::from_url);
        if let Some(tab) = tab
            && !out.contains(&tab)
        {
            out.push(tab);
        }
    }
    out
}

fn selected_tab_continuation(val: &Value) -> Option<String> {
    fn last_token(val: &Value, out: &mut Option<String>) {
        match val {
            Value::Object(map) => {
                if let Some(t) = map
                    .get("continuationItemRenderer")
                    .and_then(|c| c.pointer("/continuationEndpoint/continuationCommand/token"))
                    .and_then(|v| v.as_str())
                {
                    *out = Some(t.to_string());
                }
                for v in map.values() {
                    last_token(v, out);
                }
            }
            Value::Array(arr) => {
                for v in arr {
                    last_token(v, out);
                }
            }
            _ => {}
        }
    }
    let tabs = val
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")?
        .as_array()?;
    let content = tabs
        .iter()
        .filter_map(|t| t.get("tabRenderer"))
        .find(|t| t.get("selected").and_then(|v| v.as_bool()) == Some(true))?
        .get("content")?;
    let mut out = None;
    last_token(content, &mut out);
    out
}

fn collect_shorts(val: &Value, seen: &mut HashSet<String>, out: &mut Vec<VideoSummary>) {
    match val {
        Value::Object(map) => {
            if let Some(s) = map.get("shortsLockupViewModel")
                && let Some(id) = s
                    .pointer("/onTap/innertubeCommand/reelWatchEndpoint/videoId")
                    .and_then(|v| v.as_str())
                && crate::model::is_valid_video_id(id)
                && seen.insert(id.to_string())
            {
                let text = |p: &str| s.pointer(p).and_then(|v| v.as_str()).unwrap_or("").to_string();
                out.push(VideoSummary {
                    video_id: id.to_string(),
                    title: text("/overlayMetadata/primaryText/content"),
                    view_count_text: text("/overlayMetadata/secondaryText/content"),
                    thumbnail_url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
                    is_short: true,
                    source_context: "channel".to_string(),
                    ..Default::default()
                });
            }
            for v in map.values() {
                collect_shorts(v, seen, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_shorts(v, seen, out);
            }
        }
        _ => {}
    }
}

fn collect_posts(val: &Value, seen: &mut HashSet<String>, out: &mut Vec<PostItem>) {
    match val {
        Value::Object(map) => {
            if let Some(p) = map.get("backstagePostRenderer")
                && let Some(id) = p.get("postId").and_then(|v| v.as_str())
                && seen.insert(id.to_string())
            {
                let image = find_first_object(p, "backstageImageRenderer")
                    .map(|i| extract_best_thumbnail(i.get("image")))
                    .unwrap_or_default();
                out.push(PostItem {
                    post_id: id.to_string(),
                    author: extract_text(p.get("authorText")),
                    text: extract_text(p.get("contentText")),
                    published: extract_text(p.get("publishedTimeText")),
                    likes: extract_text(p.get("voteCount")),
                    image_url: if image.starts_with("//") { format!("https:{image}") } else { image },
                    video: find_first_object(p, "videoRenderer")
                        .and_then(|v| parse_classic_video_renderer(v, "post")),
                });
                return; // 共有元の投稿を、別の投稿として数えない
            }
            for v in map.values() {
                collect_posts(v, seen, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_posts(v, seen, out);
            }
        }
        _ => {}
    }
}

fn collect_comments(val: &Value, seen: &mut HashSet<String>, out: &mut Vec<CommentItem>) {
    match val {
        Value::Object(map) => {
            if let Some(cr) = map.get("commentRenderer") {
                if let Some(cid) = cr.get("commentId").and_then(|v| v.as_str()) {
                    if seen.insert(cid.to_string()) {
                        out.push(CommentItem {
                            comment_id: cid.to_string(),
                            author: extract_text(cr.get("authorText")),
                            author_avatar_url: extract_best_thumbnail(cr.get("authorThumbnail")),
                            published_text: extract_text(cr.get("publishedTimeText")),
                            text: extract_text(cr.get("contentText")),
                            like_count_text: extract_text(cr.get("voteCount")),
                            reply_count: cr
                                .get("replyCount")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0) as u32,
                            ..Default::default()
                        });
                    }
                }
            }
            if let Some(cp) = map.get("commentEntityPayload") {
                if let Some(cid) = cp.pointer("/properties/commentId").and_then(|v| v.as_str()) {
                    if seen.insert(cid.to_string()) {
                        out.push(CommentItem {
                            comment_id: cid.to_string(),
                            author: cp
                                .pointer("/author/displayName")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            author_avatar_url: cp
                                .pointer("/author/avatarThumbnailUrl")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            published_text: cp
                                .pointer("/properties/publishedTime")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            text: cp
                                .pointer("/properties/content/content")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            like_count_text: cp
                                .pointer("/toolbar/likeCountNotliked")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            reply_count: cp
                                .pointer("/toolbar/replyCount")
                                .and_then(|v| v.as_str())
                                .and_then(|s| s.parse::<u32>().ok())
                                .unwrap_or(0),
                            ..Default::default()
                        });
                    }
                }
            }
            for v in map.values() {
                collect_comments(v, seen, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_comments(v, seen, out);
            }
        }
        _ => {}
    }
}

fn find_any_continuation_command_token(val: &Value, depth: u8) -> Option<String> {
    if depth > 6 {
        return None;
    }
    match val {
        Value::Object(map) => {
            if let Some(tok) = map
                .get("continuationCommand")
                .and_then(|c| c.get("token"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return Some(tok.to_string());
            }
            if let Some(cmds) = map
                .get("commandExecutorCommand")
                .and_then(|c| c.get("commands"))
                .and_then(|v| v.as_array())
            {
                for c in cmds {
                    if let Some(tok) = find_any_continuation_command_token(c, depth + 1) {
                        return Some(tok);
                    }
                }
            }
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "innertubeCommand" | "command" | "navigationEndpoint" | "onTap" | "getContinuationCommand"
                ) {
                    if let Some(tok) = find_any_continuation_command_token(v, depth + 1) {
                        return Some(tok);
                    }
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(tok) = find_any_continuation_command_token(v, depth + 1) {
                    return Some(tok);
                }
            }
        }
        _ => {}
    }
    None
}

fn extract_token_from_continuation_node(node: &Value) -> Option<String> {
    if let Some(ep) = node.get("continuationEndpoint") {
        if let Some(tok) = find_any_continuation_command_token(ep, 0) {
            return Some(tok);
        }
    }
    if let Some(tok) = node
        .pointer("/nextContinuationData/continuation")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return Some(tok.to_string());
    }
    for ptr in [
        "/button/buttonRenderer/command",
        "/button/buttonRenderer/navigationEndpoint",
        "/button/buttonViewModel/onTap/innertubeCommand",
        "/button/buttonViewModel/onTap",
        "/showMoreButton/buttonRenderer/command",
        "/buttonRenderer/command",
        "/buttonRenderer/navigationEndpoint",
        "/buttonViewModel/onTap",
    ] {
        if let Some(sub) = node.pointer(ptr) {
            if let Some(tok) = find_any_continuation_command_token(sub, 0) {
                return Some(tok);
            }
        }
    }
    None
}

fn extract_token_from_items_tail(items: &[Value]) -> Option<String> {
    for item in items.iter().rev() {
        if let Some(cir) = item.get("continuationItemRenderer") {
            if let Some(tok) = extract_token_from_continuation_node(cir) {
                return Some(tok);
            }
        }
        if let Some(tok) = extract_token_from_continuation_node(item) {
            return Some(tok);
        }
        if let Some(sec_items) = item
            .pointer("/itemSectionRenderer/contents")
            .and_then(|v| v.as_array())
        {
            if let Some(tok) = extract_token_from_items_tail(sec_items) {
                return Some(tok);
            }
        }
    }
    None
}

fn should_skip_non_feed_key(key: &str) -> bool {
    matches!(
        key,
        "header"
            | "topbar"
            | "engagementPanel"
            | "engagementPanels"
            | "chipCloudRenderer"
            | "chipCloudChipRenderer"
            | "feedFilterChipBarRenderer"
            | "guideRenderer"
            | "microformat"
            | "frameworkUpdates"
    )
}

fn collect_feed_continuation_fallback(val: &Value, last: &mut Option<String>) {
    match val {
        Value::Object(map) => {
            if let Some(cir) = map.get("continuationItemRenderer") {
                if let Some(tok) = extract_token_from_continuation_node(cir) {
                    *last = Some(tok);
                }
            }
            if let Some(tok) = extract_token_from_continuation_node(val) {
                *last = Some(tok);
            }
            for (k, v) in map {
                if should_skip_non_feed_key(k) {
                    continue;
                }
                collect_feed_continuation_fallback(v, last);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_feed_continuation_fallback(v, last);
            }
        }
        _ => {}
    }
}

fn find_feed_continuation_token(val: &Value) -> Option<String> {
    // 1. Continuation responses: onResponseReceivedActions / onResponseReceivedEndpoints
    for actions_key in ["onResponseReceivedActions", "onResponseReceivedEndpoints"] {
        if let Some(actions) = val.get(actions_key).and_then(|v| v.as_array()) {
            for act in actions.iter().rev() {
                if let Some(items) = act
                    .pointer("/appendContinuationItemsAction/continuationItems")
                    .and_then(|v| v.as_array())
                {
                    if let Some(tok) = extract_token_from_items_tail(items) {
                        return Some(tok);
                    }
                }
                if let Some(reload) = act.get("reloadContinuationItemsCommand") {
                    let target_id = reload
                        .get("targetId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !target_id.contains("chip") {
                        if let Some(items) =
                            reload.get("continuationItems").and_then(|v| v.as_array())
                        {
                            if let Some(tok) = extract_token_from_items_tail(items) {
                                return Some(tok);
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Direct array (e.g. secondaryResults/results passed directly)
    if let Some(arr) = val.as_array() {
        if let Some(tok) = extract_token_from_items_tail(arr) {
            return Some(tok);
        }
    }

    // 3. Initial browse / search feed containers (prioritize tail of main feed list)
    for (container_key, items_key) in [
        ("richGridRenderer", "contents"),
        ("playlistVideoListRenderer", "contents"),
        ("sectionListRenderer", "contents"),
        ("gridRenderer", "items"),
    ] {
        if let Some(container) = find_first_object(val, container_key) {
            if let Some(items) = container.get(items_key).and_then(|v| v.as_array()) {
                if let Some(tok) = extract_token_from_items_tail(items) {
                    return Some(tok);
                }
            }
            if let Some(tok) = container
                .pointer("/continuations/0/nextContinuationData/continuation")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return Some(tok.to_string());
            }
        }
    }

    // 4. Fallback scan excluding header/chips/engagement panels (take last found)
    let mut last = None;
    collect_feed_continuation_fallback(val, &mut last);
    last
}

fn find_continuation_token(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(tok) = extract_token_from_continuation_node(val) {
                return Some(tok);
            }
            for v in map.values() {
                if let Some(t) = find_continuation_token(v) {
                    return Some(t);
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(t) = find_continuation_token(v) {
                    return Some(t);
                }
            }
        }
        _ => {}
    }
    None
}

fn find_comments_continuation(val: &Value) -> Option<String> {
    if let Some(item) = find_first_object(val, "continuationItemRenderer") {
        if let Some(tok) = extract_token_from_continuation_node(item) {
            return Some(tok);
        }
    }
    None
}

fn find_comments_next_continuation(val: &Value) -> Option<String> {
    for actions_key in ["onResponseReceivedEndpoints", "onResponseReceivedActions"] {
        if let Some(actions) = val.get(actions_key).and_then(|v| v.as_array()) {
            for act in actions.iter().rev() {
                if let Some(append) = act.get("appendContinuationItemsAction") {
                    let target_id = append
                        .get("targetId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !target_id.contains("replies") && !target_id.contains("chip") {
                        if let Some(items) =
                            append.get("continuationItems").and_then(|v| v.as_array())
                        {
                            if let Some(tok) = extract_token_from_items_tail(items) {
                                return Some(tok);
                            }
                        }
                    }
                }
                if let Some(reload) = act.get("reloadContinuationItemsCommand") {
                    let target_id = reload
                        .get("targetId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !target_id.contains("replies") && !target_id.contains("chip") {
                        if let Some(items) =
                            reload.get("continuationItems").and_then(|v| v.as_array())
                        {
                            if let Some(tok) = extract_token_from_items_tail(items) {
                                return Some(tok);
                            }
                        }
                    }
                }
            }
        }
    }
    find_top_level_comment_continuation_fallback(val)
}

fn find_top_level_comment_continuation_fallback(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(cir) = map.get("continuationItemRenderer") {
                if let Some(tok) = extract_token_from_continuation_node(cir) {
                    return Some(tok);
                }
            }
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "replies" | "commentRepliesRenderer" | "engagementPanels" | "header"
                ) {
                    continue;
                }
                if let Some(tok) = find_top_level_comment_continuation_fallback(v) {
                    return Some(tok);
                }
            }
        }
        Value::Array(arr) => {
            for v in arr.iter().rev() {
                if let Some(tok) = find_top_level_comment_continuation_fallback(v) {
                    return Some(tok);
                }
            }
        }
        _ => {}
    }
    None
}

fn find_comment_create_params(val: &Value) -> Option<String> {
    find_first_object(val, "createCommentEndpoint")
        .and_then(|e| e.get("createCommentParams"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// 新しい形の登録ボタン（`subscribeButtonViewModel`）の状態。
/// 状態はボタンではなく `frameworkUpdates` の側にあり、ボタンが持つキーで対応する。
fn header_subscribed(response: &Value, header: &Value) -> Option<bool> {
    fn has_string(val: &Value, text: &str) -> bool {
        match val {
            Value::String(s) => s == text,
            Value::Object(map) => map.values().any(|v| has_string(v, text)),
            Value::Array(arr) => arr.iter().any(|v| has_string(v, text)),
            _ => false,
        }
    }
    let button = find_first_object(header, "subscribeButtonViewModel")?;
    response
        .pointer("/frameworkUpdates/entityBatchUpdate/mutations")?
        .as_array()?
        .iter()
        .filter_map(|m| m.pointer("/payload/subscriptionStateEntity"))
        .find(|e| e["key"].as_str().is_some_and(|key| has_string(button, key)))
        .and_then(|e| e["subscribed"].as_bool())
}

fn find_first_object<'a>(val: &'a Value, key: &str) -> Option<&'a Value> {
    match val {
        Value::Object(map) => {
            if let Some(found) = map.get(key) {
                return Some(found);
            }
            for v in map.values() {
                if let Some(found) = find_first_object(v, key) {
                    return Some(found);
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(found) = find_first_object(v, key) {
                    return Some(found);
                }
            }
        }
        _ => {}
    }
    None
}

/// `2005-04-23T20:31:52-07:00` を、指定の時間帯の「2005/04/24 12:31」にする。日付だけの値は None。
fn publish_date_time<Tz: chrono::TimeZone>(iso: &str, tz: &Tz) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let date = chrono::DateTime::parse_from_rfc3339(iso).ok()?;
    Some(date.with_timezone(tz).format("%Y/%m/%d %H:%M").to_string())
}

/// YouTube の画面と同じ書き方（9999 / 1.2万 / 2021万 / 1.5億）。端数は切り捨て。
fn short_count(n: u64) -> String {
    let (unit, name) = match n {
        0..10_000 => return n.to_string(),
        10_000..100_000_000 => (10_000, "万"),
        _ => (100_000_000, "億"),
    };
    let (whole, tenth) = (n / unit, n % unit * 10 / unit);
    if whole < 10 && tenth > 0 {
        format!("{whole}.{tenth}{name}")
    } else {
        format!("{whole}{name}")
    }
}

fn extract_text(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(s) = v.get("simpleText").and_then(|x| x.as_str()) {
        return s.to_string();
    }
    if let Some(s) = v.get("content").and_then(|x| x.as_str()) {
        return s.to_string();
    }
    if let Some(runs) = v.get("runs").and_then(|x| x.as_array()) {
        let mut out = String::new();
        for r in runs {
            if let Some(t) = r.get("text").and_then(|x| x.as_str()) {
                out.push_str(t);
            }
        }
        return out;
    }
    String::new()
}

fn extract_best_thumbnail(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    let mut url = v
        .get("thumbnails")
        .and_then(|t| t.as_array())
        .and_then(|arr| arr.last())
        .and_then(|item| item.get("url"))
        .and_then(|u| u.as_str())
        .unwrap_or("")
        .to_string();
    if url.starts_with("//") {
        url = format!("https:{url}");
    }
    url
}

fn extract_service_param(val: &Value, endpoint_key: &str) -> Option<String> {
    find_first_object(val, endpoint_key)
        .and_then(|ep| ep.get("params"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn extract_json_str(haystack: &str, prefix: &str) -> Option<String> {
    let idx = haystack.find(prefix)?;
    let rest = &haystack[idx + prefix.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_json_scalar(haystack: &str, prefix: &str) -> Option<String> {
    let idx = haystack.find(prefix)?;
    let rest = haystack[idx + prefix.len()..].trim_start();
    let end = rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len());
    let val = rest[..end].trim().trim_matches('"');
    if val.is_empty() || val == "null" {
        None
    } else {
        Some(val.to_string())
    }
}

pub fn parse_chapters_from_description(desc: &str) -> Vec<ChapterItem> {
    let mut out = Vec::new();
    for line in desc.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((ts_str, title)) = split_leading_timestamp(trimmed) {
            let secs = parse_duration_text(ts_str);
            out.push(ChapterItem {
                title: title.trim_start_matches([' ', '-', '–', ':', '・']).trim().to_string(),
                start_secs: secs,
                start_text: ts_str.to_string(),
            });
        }
    }
    out
}

fn split_leading_timestamp(line: &str) -> Option<(&str, &str)> {
    let first = line.split_whitespace().next()?;
    let clean = first.trim_matches(['[', ']', '(', ')']);
    let parts: Vec<&str> = clean.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    if parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        let rest = line[first.len()..].trim();
        if !rest.is_empty() {
            return Some((clean, rest));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn tile_channel_icon_is_read_from_every_shape() {
        let img = |u: &str| serde_json::json!({ "avatarViewModel": { "image": { "sources": [{ "url": u }] } } });
        let lockup = serde_json::json!({ "metadata": { "lockupMetadataViewModel": {
            "image": { "decoratedAvatarViewModel": { "avatar": img("https://a/1") } } } } });
        let collab = serde_json::json!({ "metadata": { "lockupMetadataViewModel": {
            "image": { "avatarStackViewModel": { "avatars": [img("https://a/2"), img("https://a/3")] } } } } });
        let classic = serde_json::json!({ "channelThumbnailSupportedRenderers": { "channelThumbnailWithLinkRenderer": {
            "thumbnail": { "thumbnails": [{ "url": "//a/4" }] } } } });
        assert_eq!(super::tile_avatar(&lockup), "https://a/1");
        assert_eq!(super::tile_avatar(&collab), "https://a/2");
        assert_eq!(super::tile_avatar(&classic), "https://a/4");
        assert_eq!(super::tile_avatar(&serde_json::json!({})), "");
    }

    /// 実際の YouTube を読むだけの確認（手動: cargo test live_channel -- --ignored）
    #[test]
    #[ignore]
    fn live_channel_tabs_return_content() {
        let client = InnerTubeClient::new(Default::default());
        let id = "UCqECaJ8Gagnn7YCbPEzWH6g";
        for tab in [ChannelTab::Home, ChannelTab::Videos, ChannelTab::Shorts, ChannelTab::Releases, ChannelTab::Playlists, ChannelTab::Posts] {
            let d = client.fetch_channel(id, tab, None).unwrap();
            let (v, l, p) = (d.videos.len(), d.playlists.len(), d.posts.len());
            println!("{tab:?}: videos={v} playlists={l} posts={p} continuation={} tabs={:?}", d.continuation.is_some(), d.tabs);
            if let Some(c) = d.continuation.as_deref() {
                let m = client.fetch_channel(id, tab, Some(c)).unwrap();
                println!("{tab:?} 続き: videos={} playlists={} posts={}", m.videos.len(), m.playlists.len(), m.posts.len());
            }
        }
    }

    #[test]
    fn publish_date_is_shown_to_the_minute() {
        let jst = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
        assert_eq!(publish_date_time("2005-04-23T20:31:52-07:00", &jst).as_deref(), Some("2005/04/24 12:31"));
        assert_eq!(publish_date_time("2005-04-23", &jst), None);
    }

    #[test]
    fn like_count_is_shortened_like_youtube() {
        let shown: Vec<_> = [0, 9_999, 10_000, 12_999, 20_216_549, 100_000_000, 150_000_000].map(short_count).to_vec();
        assert_eq!(shown, ["0", "9999", "1万", "1.2万", "2021万", "1億", "1.5億"]);
    }

    /// 実際の YouTube を読むだけの確認（手動: cargo test live_like -- --ignored）
    #[test]
    #[ignore]
    fn live_like_count_is_read() {
        let d = InnerTubeClient::new(Default::default()).fetch_watch("jNQXAC9IVRw").unwrap();
        assert!(!d.like_count_text.is_empty(), "高評価の数が空");
        println!("{}", d.like_count_text);
    }

    #[test]
    fn logged_out_answer_is_detected() {
        let answer = |v: &str| serde_json::json!({ "responseContext": { "serviceTrackingParams": [
            { "params": [{ "key": "c", "value": "WEB" }] },
            { "params": [{ "key": "logged_in", "value": v }] }
        ] } });
        assert_eq!(server_logged_in(&answer("0")), Some(false));
        assert_eq!(server_logged_in(&answer("1")), Some(true));
        assert_eq!(server_logged_in(&serde_json::json!({})), None);
    }

    #[test]
    fn channel_continuation_comes_from_the_selected_tab_only() {
        let item = |t: &str| serde_json::json!({ "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": t } } } });
        let mut val = serde_json::json!({ "contents": { "twoColumnBrowseResultsRenderer": { "tabs": [
            { "tabRenderer": { "selected": true, "content": [] } }
        ] } }, "popup": [] });
        val["popup"] = item("PAGE_POPUP");
        assert_eq!(selected_tab_continuation(&val), None);
        val["contents"]["twoColumnBrowseResultsRenderer"]["tabs"][0]["tabRenderer"]["content"] = item("PAGE_GRID");
        assert_eq!(selected_tab_continuation(&val).as_deref(), Some("PAGE_GRID"));
    }

    #[test]
    fn channel_tabs_shorts_and_posts_are_parsed() {
        let tab = |url: &str| serde_json::json!({ "tabRenderer": { "endpoint": { "commandMetadata": { "webCommandMetadata": { "url": url } } } } });
        let val = serde_json::json!({ "contents": { "twoColumnBrowseResultsRenderer": { "tabs": [
            tab("/@a/featured"), tab("/@a/shorts"), tab("/@a/store"), tab("/@a/posts")
        ] } } });
        assert_eq!(parse_channel_tabs(&val), [ChannelTab::Home, ChannelTab::Shorts, ChannelTab::Posts]);

        let val = serde_json::json!([{ "shortsLockupViewModel": {
            "onTap": { "innertubeCommand": { "reelWatchEndpoint": { "videoId": "abcdefghijk" } } },
            "overlayMetadata": { "primaryText": { "content": "短い動画" } }
        } }]);
        let mut shorts = Vec::new();
        collect_shorts(&val, &mut HashSet::new(), &mut shorts);
        assert_eq!((shorts[0].title.as_str(), shorts[0].is_short), ("短い動画", true));

        let val = serde_json::json!([{ "backstagePostRenderer": {
            "postId": "p1",
            "authorText": { "runs": [{ "text": "投稿者" }] },
            "contentText": { "runs": [{ "text": "本文" }] },
            "voteCount": { "simpleText": "12" }
        } }]);
        let mut posts = Vec::new();
        collect_posts(&val, &mut HashSet::new(), &mut posts);
        assert_eq!((posts[0].author.as_str(), posts[0].text.as_str(), posts[0].likes.as_str()), ("投稿者", "本文", "12"));
    }

    use super::*;

    #[test]
    fn chapters_from_desc() {
        let desc = "概要\n00:00 イントロ\n01:25 本編開始\n1:02:10 まとめ";
        let chapters = parse_chapters_from_description(desc);
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[1].start_secs, 85);
        assert_eq!(chapters[2].start_secs, 3730);
    }

    #[test]
    fn extract_json_scalar_handles_numbers_and_strings() {
        let html = r#"{"SESSION_INDEX":0,"OTHER":"1","EMPTY":null}"#;
        assert_eq!(extract_json_scalar(html, "\"SESSION_INDEX\":").as_deref(), Some("0"));
        assert_eq!(extract_json_scalar(html, "\"OTHER\":").as_deref(), Some("1"));
        assert_eq!(extract_json_scalar(html, "\"EMPTY\":"), None);
    }

    #[test]
    fn subscribed_state_comes_from_the_entity_of_the_button() {
        let header = json!({ "actions": [{ "subscribeButtonViewModel": { "stateEntityStoreKey": "k2" } }] });
        let response = json!({ "frameworkUpdates": { "entityBatchUpdate": { "mutations": [
            { "payload": { "subscriptionStateEntity": { "key": "k1", "subscribed": false } } },
            { "payload": { "subscriptionStateEntity": { "key": "k2", "subscribed": true } } }
        ] } } });
        assert_eq!(header_subscribed(&response, &header), Some(true));
        assert_eq!(header_subscribed(&json!({}), &header), None);
    }

    #[test]
    #[ignore = "実際の YouTube を読む（変更はしない）"]
    fn live_subscribed_channel_is_read_as_subscribed() {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let it = InnerTubeClient::new(crate::auth::load_session(&data));
        let subs = it.fetch_guide_channels().unwrap();
        for c in subs.iter().take(3) {
            let page = it.fetch_channel(&c.channel_id, crate::model::ChannelTab::Home, None).unwrap();
            assert!(page.is_subscribed, "{}", c.channel_id);
        }
    }

    #[test]
    fn guide_subscriptions_section_excludes_generic_explore_channels() {
        let val = json!({
            "items": [
                {
                    "guideSectionRenderer": {
                        "items": [
                            {
                                "guideEntryRenderer": {
                                    "formattedTitle": { "simpleText": "音楽" },
                                    "navigationEndpoint": {
                                        "browseEndpoint": { "browseId": "UC-9-kyTW8ZkZNDHQJ6FgpwQ" }
                                    }
                                }
                            }
                        ]
                    }
                },
                {
                    "guideSubscriptionsSectionRenderer": {
                        "items": [
                            {
                                "guideEntryRenderer": {
                                    "formattedTitle": { "simpleText": "登録チャンネルA" },
                                    "navigationEndpoint": {
                                        "browseEndpoint": { "browseId": "UCaaaaaaaaaaaaaaaaaaaaaa" }
                                    }
                                }
                            }
                        ]
                    }
                }
            ]
        });
        let subs_sec = find_first_object(&val, "guideSubscriptionsSectionRenderer").unwrap();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        collect_guide_channels(subs_sec, &mut seen, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].channel_id, "UCaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(out[0].title, "登録チャンネルA");
    }

    #[test]
    fn feed_continuation_handles_command_executor_and_button_renderer() {
        let exec_val = json!({
            "onResponseReceivedActions": [
                {
                    "reloadContinuationItemsCommand": {
                        "targetId": "feed-filter-chip-bar",
                        "continuationItems": [
                            { "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": "WRONG_CHIP_TOK" } } } }
                        ]
                    }
                },
                {
                    "appendContinuationItemsAction": {
                        "continuationItems": [
                            { "richItemRenderer": { "content": { "videoRenderer": { "videoId": "abc123" } } } },
                            {
                                "continuationItemRenderer": {
                                    "continuationEndpoint": {
                                        "commandExecutorCommand": {
                                            "commands": [
                                                { "innertubeCommand": {} },
                                                { "continuationCommand": { "token": "MAIN_FEED_EXEC_TOK" } }
                                            ]
                                        }
                                    }
                                }
                            }
                        ]
                    }
                }
            ]
        });
        assert_eq!(
            find_feed_continuation_token(&exec_val).as_deref(),
            Some("MAIN_FEED_EXEC_TOK")
        );

        let btn_val = json!({
            "onResponseReceivedActions": [
                {
                    "appendContinuationItemsAction": {
                        "continuationItems": [
                            {
                                "continuationItemRenderer": {
                                    "button": {
                                        "buttonRenderer": {
                                            "command": {
                                                "continuationCommand": { "token": "BTN_CONT_TOK" }
                                            }
                                        }
                                    }
                                }
                            }
                        ]
                    }
                }
            ]
        });
        assert_eq!(
            find_feed_continuation_token(&btn_val).as_deref(),
            Some("BTN_CONT_TOK")
        );
    }

    #[test]
    fn feed_continuation_prefers_rich_grid_tail_over_engagement_panel() {
        let val = json!({
            "engagementPanels": [
                {
                    "continuationItemRenderer": {
                        "continuationEndpoint": {
                            "continuationCommand": { "token": "PANEL_TOK" }
                        }
                    }
                }
            ],
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [
                        {
                            "tabRenderer": {
                                "content": {
                                    "richGridRenderer": {
                                        "contents": [
                                            {
                                                "richSectionRenderer": {
                                                    "content": {
                                                        "continuationItemRenderer": {
                                                            "continuationEndpoint": {
                                                                "continuationCommand": { "token": "SHELF_TOK" }
                                                            }
                                                        }
                                                    }
                                                }
                                            },
                                            {
                                                "continuationItemRenderer": {
                                                    "continuationEndpoint": {
                                                        "continuationCommand": { "token": "GRID_TAIL_TOK" }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }
                            }
                        }
                    ]
                }
            }
        });
        assert_eq!(
            find_feed_continuation_token(&val).as_deref(),
            Some("GRID_TAIL_TOK")
        );
    }

    #[test]
    fn comments_continuation_skips_reply_continuations() {
        let val = json!({
            "onResponseReceivedEndpoints": [
                {
                    "appendContinuationItemsAction": {
                        "targetId": "comments-section",
                        "continuationItems": [
                            {
                                "commentThreadRenderer": {
                                    "replies": {
                                        "commentRepliesRenderer": {
                                            "contents": [
                                                {
                                                    "continuationItemRenderer": {
                                                        "continuationEndpoint": {
                                                            "continuationCommand": { "token": "REPLY_TOK_WRONG" }
                                                        }
                                                    }
                                                }
                                            ]
                                        }
                                    }
                                }
                            },
                            {
                                "continuationItemRenderer": {
                                    "continuationEndpoint": {
                                        "continuationCommand": { "token": "TOP_COMMENTS_NEXT" }
                                    }
                                }
                            }
                        ]
                    }
                }
            ]
        });
        assert_eq!(
            find_comments_next_continuation(&val).as_deref(),
            Some("TOP_COMMENTS_NEXT")
        );
    }
}
