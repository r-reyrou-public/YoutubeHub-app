//! ブックマーク・後で見る・保存した再生リストを、YouTube と同期する。
//! ブックマークは、YouTube に専用の枠が無いので、非公開の再生リスト「ブックマーク」に置く。

use std::sync::{Arc, Mutex, PoisonError};

use playlist_core::remote::WebBackend;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::innertube::{InnerTubeClient, videos_in};
use crate::model::{PlaylistSummary, VideoSummary};
use crate::webplaylist::{WebPlaylists, find, find_token, list_node, text};

pub const PLAYLIST_TITLE: &str = "ブックマーク";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub bookmarks: Vec<VideoSummary>,
    /// ほかの人の再生リストで、ライブラリに保存したもの。
    pub saved: Vec<PlaylistSummary>,
    /// 自分の再生リストの ID。保存ボタンを出さないために使う。
    pub own_ids: Vec<String>,
}

/// ブックマーク用の再生リストの ID。書き込みと同期を1つずつ行うための鍵も兼ねる。
pub type Target = Arc<Mutex<Option<String>>>;

fn web(client: &Arc<InnerTubeClient>) -> WebPlaylists {
    WebPlaylists(client.clone())
}

/// 再生リストの全ページを読む。
pub fn all_videos(client: &Arc<InnerTubeClient>, playlist_id: &str) -> Result<Vec<VideoSummary>, String> {
    let mut out = Vec::new();
    web(client).pages(&format!("VL{playlist_id}"), |val| page_videos(val, playlist_id, &mut out))?;
    Ok(out)
}

/// 1ページ分の動画を足し、続きの印を返す。
/// 一覧の外にある「おすすめ」とその続きは、リストの中身ではないので見ない。
fn page_videos(val: &Value, playlist_id: &str, out: &mut Vec<VideoSummary>) -> Option<String> {
    let node = list_node(val)?;
    out.extend(videos_in(node, playlist_id));
    find_token(node)
}

/// 覚えているリストが YouTube から消えていたら、忘れる（次に一覧から探し直す）。
fn forget_if_missing(client: &Arc<InnerTubeClient>, id: &mut Option<String>) {
    if id.as_deref().is_some_and(|list| web(client).playlist_summary(list).is_err()) {
        *id = None;
    }
}

/// ライブラリの一覧を、自分のものと保存したものに分ける。投稿者へのリンクがあれば、ほかの人のもの。
fn parse_library(val: &Value, out: &mut Library) {
    match val {
        Value::Object(map) => {
            if let Some(l) = map.get("lockupViewModel")
                && let Some(id) = l["contentId"].as_str()
                // RD はミックスリスト（自動で作られる）
                && !id.starts_with("RD")
                && matches!(
                    l["contentType"].as_str(),
                    Some("LOCKUP_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_ALBUM" | "LOCKUP_CONTENT_TYPE_PODCAST")
                )
            {
                let meta = &l["metadata"]["lockupMetadataViewModel"];
                let first = &meta["metadata"]["contentMetadataViewModel"]["metadataRows"][0]["metadataParts"][0]["text"];
                let by_channel = first["commandRuns"][0]["onTap"]["innertubeCommand"]["browseEndpoint"]["browseId"]
                    .as_str()
                    .is_some_and(|b| b.starts_with("UC"));
                if by_channel {
                    if !out.saved.iter().any(|p| p.playlist_id == id) {
                        out.saved.push(PlaylistSummary {
                            playlist_id: id.to_string(),
                            title: text(&meta["title"]),
                            author: text(first),
                            thumbnail_url: find(l, "thumbnailViewModel")
                                .and_then(|t| t["image"]["sources"][0]["url"].as_str())
                                .unwrap_or_default()
                                .to_string(),
                            ..Default::default()
                        });
                    }
                } else if !out.own_ids.iter().any(|o| o == id) {
                    out.own_ids.push(id.to_string());
                    if text(&meta["title"]) == PLAYLIST_TITLE {
                        out.bookmarks.push(VideoSummary { playlist_item_id: id.to_string(), ..Default::default() });
                    }
                }
            }
            map.values().for_each(|v| parse_library(v, out));
        }
        Value::Array(arr) => arr.iter().for_each(|v| parse_library(v, out)),
        _ => {}
    }
}

/// ライブラリを読み、ブックマーク用のリストの ID も返す（中身はまだ読まない）。
fn read_library(client: &Arc<InnerTubeClient>) -> Result<(Library, Option<String>), String> {
    let mut lib = Library::default();
    web(client).pages("FEplaylist_aggregation", |val| {
        parse_library(val, &mut lib);
        find_token(val)
    })?;
    if lib.own_ids.is_empty() && lib.saved.is_empty() {
        return Err("ライブラリを読み取れませんでした（YouTube の画面の形が変わった可能性があります）".into());
    }
    // parse_library は、見つけたリストの ID をここに一時的に入れる
    let target = lib.bookmarks.drain(..).next().map(|v| v.playlist_item_id);
    Ok((lib, target))
}

/// YouTube の内容を読み直す。2つ目は「後で見る」の全件。
pub fn sync(client: &Arc<InnerTubeClient>, target: &Target) -> Result<(Library, Vec<VideoSummary>), String> {
    let mut id = target.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut lib, found) = read_library(client)?;
    // 作ったばかりのリストは一覧に出るのが遅れるので、覚えている ID も使う
    if found.is_some() {
        *id = found;
    } else {
        forget_if_missing(client, &mut id);
    }
    if let Some(list) = id.as_deref() {
        lib.bookmarks = all_videos(client, list)?;
    }
    let watch_later = all_videos(client, "WL")?;
    Ok((lib, watch_later))
}

/// ブックマークへの追加と削除。リストが無ければ非公開で作る。
pub fn set_bookmark(
    client: &Arc<InnerTubeClient>,
    target: &Target,
    video_id: &str,
    add: bool,
) -> Result<(), String> {
    let mut id = target.lock().unwrap_or_else(PoisonError::into_inner);
    if id.is_none() {
        *id = read_library(client)?.1;
    }
    let list = match id.clone() {
        Some(list) => list,
        None if !add => return Ok(()),
        None => {
            let created = web(client).create_playlist(PLAYLIST_TITLE)?;
            *id = Some(created.clone());
            created
        }
    };
    let action = if add {
        json!({ "action": "ACTION_ADD_VIDEO", "addedVideoId": video_id })
    } else {
        json!({ "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": video_id })
    };
    let result = web(client).edit(&list, action).map(|_| ());
    if result.is_err() {
        // リストが消されていた場合、次の操作で作り直せるようにする
        forget_if_missing(client, &mut id);
    }
    result
}

/// ほかの人の再生リストを、ライブラリに保存する・外す。
pub fn set_playlist_saved(
    client: &Arc<InnerTubeClient>,
    target: &Target,
    playlist_id: &str,
    save: bool,
) -> Result<(), String> {
    // 同期と重なると古い一覧に戻るので、順番を待つ
    let _lock = target.lock().unwrap_or_else(PoisonError::into_inner);
    let endpoint = if save { "like/like" } else { "like/removelike" };
    web(client)
        .call(endpoint, json!({ "target": { "playlistId": playlist_id } }))
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "実際の YouTube を読む（変更はしない）"]
    fn live_library_is_read() {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let client = Arc::new(InnerTubeClient::new(crate::auth::load_session(&data)));
        let (lib, watch_later) = sync(&client, &Target::default()).unwrap();
        println!(
            "counts own={} saved={} bookmarks={} watch_later={} saved_with_thumb={} saved_with_author={}",
            lib.own_ids.len(),
            lib.saved.len(),
            lib.bookmarks.len(),
            watch_later.len(),
            lib.saved.iter().filter(|p| !p.thumbnail_url.is_empty()).count(),
            lib.saved.iter().filter(|p| !p.author.is_empty()).count(),
        );
        assert!(!lib.own_ids.is_empty());
    }

    fn lockup(id: &str, title: &str, owner: Option<&str>) -> Value {
        let mut first = json!({ "content": owner.unwrap_or("非公開") });
        if owner.is_some() {
            first["commandRuns"] = json!([{ "onTap": { "innertubeCommand": { "browseEndpoint": { "browseId": "UCx" } } } }]);
        }
        json!({ "lockupViewModel": {
            "contentId": id,
            "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
            "metadata": { "lockupMetadataViewModel": {
                "title": { "content": title },
                "metadata": { "contentMetadataViewModel": { "metadataRows": [ { "metadataParts": [ { "text": first } ] } ] } }
            } }
        } })
    }

    #[test]
    fn suggestions_outside_the_list_are_not_read() {
        let video = |id: &str| json!({ "playlistVideoRenderer": { "videoId": id, "title": { "simpleText": id } } });
        let next = |token: &str| {
            json!({ "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": token } } } })
        };
        // 一覧の後ろに、おすすめの区画とその続きがある
        let page = json!({ "sectionListRenderer": { "contents": [
            { "itemSectionRenderer": { "contents": [ { "playlistVideoListRenderer": { "contents": [ video("aaaaaaaaaaa") ] } } ] } },
            { "itemSectionRenderer": { "contents": [ video("bbbbbbbbbbb") ] } },
            next("suggestions"),
        ] } });
        let mut out = Vec::new();
        assert_eq!(page_videos(&page, "WL", &mut out), None);
        assert_eq!(out.iter().map(|v| v.video_id.as_str()).collect::<Vec<_>>(), ["aaaaaaaaaaa"]);

        let more = json!({ "onResponseReceivedActions": [ { "appendContinuationItemsAction": {
            "continuationItems": [ video("ccccccccccc"), next("more") ] } } ] });
        assert_eq!(page_videos(&more, "WL", &mut out).as_deref(), Some("more"));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn playlist_save_waits_for_sync() {
        // ログインしていないので、順番が来ても YouTube へは何も送らない
        let client = Arc::new(InnerTubeClient::new(Default::default()));
        let target = Target::default();
        let sync_running = target.lock().unwrap();
        let (c, t) = (client.clone(), target.clone());
        let save = std::thread::spawn(move || set_playlist_saved(&c, &t, "PLx", true));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!save.is_finished());
        drop(sync_running);
        assert!(save.join().unwrap().is_err());
    }

    #[test]
    fn library_is_split_into_own_and_saved() {
        let page = json!([
            lockup("PLmine", "ブックマーク", None),
            lockup("PLother", "ブックマーク", Some("誰か")),
            lockup("RDmix", "ミックス", None),
        ]);
        let mut lib = Library::default();
        parse_library(&page, &mut lib);
        assert_eq!(lib.own_ids, ["PLmine"]);
        assert_eq!(lib.saved.len(), 1);
        assert_eq!((lib.saved[0].playlist_id.as_str(), lib.saved[0].author.as_str()), ("PLother", "誰か"));
        // 同じ名前でも、ほかの人のリストはブックマーク先にしない
        assert_eq!(lib.bookmarks.len(), 1);
        assert_eq!(lib.bookmarks[0].playlist_item_id, "PLmine");
    }
}
