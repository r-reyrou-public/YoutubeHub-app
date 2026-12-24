//! 反映先の切り替え。公式の Data API か、画面側が用意する「ブラウザのログイン」方式（非公式）。

use std::collections::HashMap;
use std::sync::Arc;

use crate::model::{Playlist, PlaylistItem};
use crate::youtube::{ChannelPlaylistsResult, PlaylistSummary, YouTube};

/// API を使わない方式。通信は呼び出し元を止めるので、[`Client`] が別スレッドで呼ぶ。
pub trait WebBackend: Send + Sync {
    fn my_playlists(&self) -> Result<Vec<PlaylistSummary>, String>;
    fn playlist_summary(&self, id: &str) -> Result<PlaylistSummary, String>;
    /// 並び順の項目。再生時間は分かる範囲で入れる。
    fn playlist_items(&self, id: &str) -> Result<Vec<PlaylistItem>, String>;
    fn create_playlist(&self, title: &str) -> Result<String, String>;
    /// 末尾に追加し、項目の ID を返す。
    fn append_item(&self, playlist_id: &str, video_id: &str) -> Result<String, String>;
    fn delete_item(&self, playlist_id: &str, item_id: &str) -> Result<(), String>;
    fn move_item(&self, playlist_id: &str, item_id: &str, position: usize) -> Result<(), String>;
    fn delete_playlist(&self, playlist_id: &str) -> Result<(), String>;
}

#[derive(Clone)]
pub enum Client {
    Api(YouTube),
    Web(Arc<dyn WebBackend>),
}

async fn web<T: Send + 'static>(
    backend: &Arc<dyn WebBackend>,
    job: impl FnOnce(&dyn WebBackend) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let backend = backend.clone();
    tokio::task::spawn_blocking(move || job(backend.as_ref()))
        .await
        .map_err(|e| e.to_string())?
}

const API_ONLY: &str = "この操作は公式 API の方式でだけ使えます（設定 → YouTube 接続）";

impl Client {
    pub async fn my_playlists(&self) -> Result<Vec<PlaylistSummary>, String> {
        match self {
            Client::Api(c) => c.my_playlists().await,
            Client::Web(b) => web(b, |b| b.my_playlists()).await,
        }
    }

    pub async fn playlist_summary(&self, id: &str) -> Result<PlaylistSummary, String> {
        match self {
            Client::Api(c) => c.playlist_summary(id).await,
            Client::Web(b) => {
                let id = id.to_string();
                web(b, move |b| b.playlist_summary(&id)).await
            }
        }
    }

    pub async fn fetch_playlist(&self, playlist_id: &str, title: &str) -> Result<Playlist, String> {
        match self {
            Client::Api(c) => c.fetch_playlist(playlist_id, title).await,
            Client::Web(b) => {
                let id = playlist_id.to_string();
                let items = web(b, move |b| b.playlist_items(&id)).await?;
                Ok(Playlist::new(playlist_id.to_string(), title.to_string(), items))
            }
        }
    }

    /// Web の方式は一覧の取得時に再生時間も読むので、追加の取得はしない。
    pub async fn fetch_video_durations(&self, ids: &[String]) -> Result<HashMap<String, u32>, String> {
        match self {
            Client::Api(c) => c.fetch_video_durations(ids).await,
            Client::Web(_) => Ok(HashMap::new()),
        }
    }

    pub async fn channel_playlists(&self, input: &str) -> Result<ChannelPlaylistsResult, String> {
        match self {
            Client::Api(c) => c.channel_playlists(input).await,
            Client::Web(_) => Err(API_ONLY.into()),
        }
    }

    pub async fn video_channel(&self, video_id: &str) -> Result<String, String> {
        match self {
            Client::Api(c) => c.video_channel(video_id).await,
            Client::Web(_) => Err(API_ONLY.into()),
        }
    }

    pub async fn create_playlist(&self, title: &str) -> Result<String, String> {
        match self {
            Client::Api(c) => c.create_playlist(title).await,
            Client::Web(b) => {
                let title = title.to_string();
                web(b, move |b| b.create_playlist(&title)).await
            }
        }
    }

    pub async fn insert_item(&self, playlist_id: &str, video_id: &str, position: Option<usize>) -> Result<String, String> {
        match self {
            Client::Api(c) => c.insert_item(playlist_id, video_id, position).await,
            // 位置は指定できない。呼び出し側は 400 を受けると末尾に追加し、あとで移動する（通信はしない）
            Client::Web(_) if position.is_some() => Err("400 位置を指定した追加はできません".into()),
            Client::Web(b) => {
                let (p, v) = (playlist_id.to_string(), video_id.to_string());
                web(b, move |b| b.append_item(&p, &v)).await
            }
        }
    }

    pub async fn delete_playlist(&self, playlist_id: &str) -> Result<(), String> {
        match self {
            Client::Api(c) => c.delete_playlist(playlist_id).await,
            Client::Web(b) => {
                let id = playlist_id.to_string();
                web(b, move |b| b.delete_playlist(&id)).await
            }
        }
    }

    pub async fn delete_item(&self, playlist_id: &str, item_id: &str) -> Result<(), String> {
        match self {
            Client::Api(c) => c.delete_item(item_id).await,
            Client::Web(b) => {
                let (p, i) = (playlist_id.to_string(), item_id.to_string());
                web(b, move |b| b.delete_item(&p, &i)).await
            }
        }
    }

    pub async fn move_item(&self, playlist_id: &str, id: &str, video_id: &str, position: usize) -> Result<(), String> {
        match self {
            Client::Api(c) => c.move_item(playlist_id, id, video_id, position).await,
            Client::Web(b) => {
                let (p, i) = (playlist_id.to_string(), id.to_string());
                web(b, move |b| b.move_item(&p, &i, position)).await
            }
        }
    }
}
