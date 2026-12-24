use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::model::{MediaPlayerPlaylistView, VideoSummary};

#[derive(Debug, Deserialize)]
struct MpCacheSnapshot {
    #[serde(default)]
    playlists: Vec<MpPlaylist>,
}

#[derive(Debug, Deserialize)]
struct MpPlaylist {
    playlist_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    items: Vec<MpPlaylistItem>,
}

#[derive(Debug, Deserialize)]
struct MpPlaylistItem {
    #[serde(default)]
    playlist_item_id: String,
    video_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    thumbnail_url: String,
    #[serde(default)]
    channel: String,
    #[serde(default)]
    channel_id: String,
    #[serde(default)]
    duration_secs: u64,
    #[serde(default)]
    duration: String,
}

pub fn resolve_media_player_dir(configured: &str) -> Option<PathBuf> {
    if !configured.trim().is_empty() {
        let p = PathBuf::from(configured.trim());
        if p.is_dir() {
            return Some(p);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("Youtube_MediaPlayer"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("Youtube_MediaPlayer"));
                if dir.ends_with("debug") || dir.ends_with("release") {
                    if let Some(root_parent) = parent.parent().and_then(|p| p.parent()) {
                        candidates.push(root_parent.join("Youtube_MediaPlayer"));
                    }
                }
            }
        }
    }
    for c in candidates {
        if c.join("cache.json").is_file() || c.join("youtube-playlist-player.exe").is_file() {
            return Some(c);
        }
    }
    None
}

pub fn load_mediaplayer_playlists(
    configured_dir: &str,
) -> Result<(PathBuf, Vec<MediaPlayerPlaylistView>), String> {
    let dir = resolve_media_player_dir(configured_dir).ok_or_else(|| {
        "Youtube_MediaPlayer のフォルダが見つかりません（設定でパスを指定してください）。"
            .to_string()
    })?;
    let cache_path = dir.join("cache.json");
    if !cache_path.is_file() {
        return Ok((dir, Vec::new()));
    }
    let bytes = std::fs::read(&cache_path)
        .map_err(|e| format!("cache.json の読み込みに失敗しました: {e}"))?;
    let snap: MpCacheSnapshot = serde_json::from_slice(&bytes)
        .map_err(|e| format!("cache.json の解析に失敗しました: {e}"))?;

    let mut out = Vec::new();
    for pl in snap.playlists {
        if pl.deleted {
            continue;
        }
        let items: Vec<VideoSummary> = pl
            .items
            .into_iter()
            .filter(|i| !i.video_id.is_empty())
            .map(|i| {
                let channel_url = if i.channel_id.is_empty() {
                    String::new()
                } else {
                    format!("https://www.youtube.com/channel/{}", i.channel_id)
                };
                let thumb = if i.thumbnail_url.is_empty() {
                    format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", i.video_id)
                } else {
                    i.thumbnail_url
                };
                VideoSummary {
                    video_id: i.video_id,
                    title: i.title,
                    channel: i.channel,
                    channel_id: i.channel_id,
                    channel_url,
                    duration_secs: i.duration_secs,
                    duration: i.duration,
                    thumbnail_url: thumb,
                    playlist_item_id: i.playlist_item_id,
                    source_context: "mediaplayer".to_string(),
                    ..Default::default()
                }
            })
            .collect();
        let count = items.len();
        out.push(MediaPlayerPlaylistView {
            playlist_id: pl.playlist_id,
            title: pl.title,
            item_count: count,
            items,
        });
    }
    out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    Ok((dir, out))
}

pub fn launch_mediaplayer(dir: &Path, import_from_browser_db: Option<&Path>) -> Result<(), String> {
    let exe = dir.join("youtube-playlist-player.exe");
    if !exe.is_file() {
        return Err(format!("{} が見つかりません", exe.display()));
    }
    let mut cmd = std::process::Command::new(&exe);
    if let Some(db) = import_from_browser_db {
        cmd.arg("--import-browser-db").arg(db);
    }
    cmd.spawn()
        .map_err(|e| format!("Youtube_MediaPlayer の起動に失敗: {e}"))?;
    Ok(())
}
