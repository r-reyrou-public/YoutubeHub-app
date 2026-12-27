//! API を使わずに、ブラウザのログイン（InnerTube）で自分の再生リストを読み書きする方式。非公式。

use std::collections::HashSet;
use std::sync::Arc;

use playlist_core::model::PlaylistItem;
use playlist_core::remote::WebBackend;
use playlist_core::youtube::PlaylistSummary;
use serde_json::{Value, json};

use crate::innertube::InnerTubeClient;

/// 1ページ100件。これを超える大きさのリストは扱わない（途中までの内容で編集しないため）。
const MAX_PAGES: usize = 100;
/// 編集に使う ID が無い（自分のリストではない）項目の印。
const READ_ONLY: &str = "ro-";

pub struct WebPlaylists(pub Arc<InnerTubeClient>);

impl WebPlaylists {
    pub(crate) fn call(&self, endpoint: &str, body: Value) -> Result<Value, String> {
        if !self.0.current_session().is_logged_in() {
            return Err("Google にログインしていません。右上の「Googleログイン」でログインしてください".into());
        }
        let val = self.0.call(endpoint, body).map_err(|e| e.to_string())?;
        if self.0.session_rejected() {
            return Err("ログインの期限が切れています。右上の「再ログイン」からログインし直してください".into());
        }
        Ok(val)
    }

    pub(crate) fn edit(&self, playlist_id: &str, action: Value) -> Result<Value, String> {
        let val = self.call("browse/edit_playlist", json!({ "playlistId": playlist_id, "actions": [action] }))?;
        if val["status"] == "STATUS_SUCCEEDED" {
            Ok(val)
        } else {
            Err("YouTube が変更を受け付けませんでした".into())
        }
    }

    /// 全ページを読む。
    pub(crate) fn pages(&self, browse_id: &str, mut each: impl FnMut(&Value) -> Option<String>) -> Result<(), String> {
        let mut body = json!({ "browseId": browse_id });
        for _ in 0..MAX_PAGES {
            let val = self.call("browse", body)?;
            match each(&val) {
                Some(token) => body = json!({ "continuation": token }),
                None => return Ok(()),
            }
        }
        Err("項目が多すぎるため、この方式では扱えません".into())
    }
}

impl WebBackend for WebPlaylists {
    fn my_playlists(&self) -> Result<Vec<PlaylistSummary>, String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        self.pages("FEplaylist_aggregation", |val| {
            for (id, title, count) in parse_library(val) {
                if seen.insert(id.clone()) {
                    out.push(summary(id, title, count));
                }
            }
            find_token(val)
        })?;
        if out.is_empty() {
            return Err("再生リストを読み取れませんでした（YouTube の画面の形が変わった可能性があります）".into());
        }
        Ok(out)
    }

    fn playlist_summary(&self, id: &str) -> Result<PlaylistSummary, String> {
        let val = self.call("browse", json!({ "browseId": format!("VL{id}") }))?;
        let title = find(&val, "playlistMetadataRenderer")
            .and_then(|m| m["title"].as_str())
            .ok_or_else(|| format!("プレイリストが見つかりません: {id}"))?;
        Ok(summary(id.to_string(), title.to_string(), parse_items(&val).len()))
    }

    fn playlist_items(&self, id: &str) -> Result<Vec<PlaylistItem>, String> {
        let mut items = Vec::new();
        self.pages(&format!("VL{id}"), |val| {
            items.extend(parse_items(val));
            find_token(list_node(val)?)
        })?;
        for (i, item) in items.iter_mut().enumerate() {
            item.original_position = i;
            item.current_position = i;
            if item.playlist_item_id.is_empty() {
                item.playlist_item_id = format!("{READ_ONLY}{i}");
            }
        }
        Ok(items)
    }

    fn create_playlist(&self, title: &str) -> Result<String, String> {
        let val = self.call("playlist/create", json!({ "title": title, "privacyStatus": "PRIVATE" }))?;
        val["playlistId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "作成したリストの ID を取得できません".into())
    }

    fn append_item(&self, playlist_id: &str, video_id: &str) -> Result<String, String> {
        let val = self.edit(playlist_id, json!({ "action": "ACTION_ADD_VIDEO", "addedVideoId": video_id }))?;
        find(&val, "playlistEditVideoAddedResultData")
            .and_then(|r| r["setVideoId"].as_str())
            .map(str::to_string)
            .ok_or_else(|| "追加した動画の ID を取得できません。YouTube で内容を確認してください".into())
    }

    fn delete_item(&self, playlist_id: &str, item_id: &str) -> Result<(), String> {
        check_editable(item_id)?;
        self.edit(playlist_id, json!({ "action": "ACTION_REMOVE_VIDEO", "setVideoId": item_id }))
            .map(|_| ())
    }

    fn move_item(&self, playlist_id: &str, item_id: &str, position: usize) -> Result<(), String> {
        check_editable(item_id)?;
        let ids: Vec<String> = self.playlist_items(playlist_id)?.into_iter().map(|i| i.playlist_item_id).collect();
        self.edit(playlist_id, move_action(&ids, item_id, position)?).map(|_| ())
    }

    fn delete_playlist(&self, playlist_id: &str) -> Result<(), String> {
        self.call("playlist/delete", json!({ "playlistId": playlist_id })).map(|_| ())
    }
}

fn check_editable(item_id: &str) -> Result<(), String> {
    if item_id.starts_with(READ_ONLY) {
        Err("このリストは編集できません（自分のリストではないか、編集に必要な情報がありません）".into())
    } else {
        Ok(())
    }
}

/// item を position 番目にする指示。「直前に置く項目」を指定し、先頭なら指定しない。
fn move_action(ids: &[String], item_id: &str, position: usize) -> Result<Value, String> {
    let rest: Vec<&String> = ids.iter().filter(|i| *i != item_id).collect();
    if rest.len() == ids.len() {
        return Err("移動する動画が YouTube 上に見つかりません".into());
    }
    let mut action = json!({ "action": "ACTION_MOVE_VIDEO_AFTER", "setVideoId": item_id });
    if let Some(before) = position.min(rest.len()).checked_sub(1) {
        action["movedSetVideoIdPredecessor"] = json!(rest[before]);
    }
    Ok(action)
}

fn summary(id: String, title: String, item_count: usize) -> PlaylistSummary {
    PlaylistSummary {
        id,
        title,
        item_count,
        ..Default::default()
    }
}

/// 最初に見つかった key の中身。
pub(crate) fn find<'a>(val: &'a Value, key: &str) -> Option<&'a Value> {
    match val {
        Value::Object(map) => map.get(key).or_else(|| map.values().find_map(|v| find(v, key))),
        Value::Array(arr) => arr.iter().find_map(|v| find(v, key)),
        _ => None,
    }
}

pub(crate) fn find_token(val: &Value) -> Option<String> {
    find(val, "continuationCommand")?["token"].as_str().map(str::to_string)
}

pub(crate) fn text(val: &Value) -> String {
    val["simpleText"]
        .as_str()
        .or_else(|| val["content"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            val["runs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["text"].as_str())
                .collect()
        })
}

/// 再生リストの中身が入っている部分（おすすめ欄などは含めない）。
pub(crate) fn list_node(val: &Value) -> Option<&Value> {
    find(val, "appendContinuationItemsAction")
        .or_else(|| find(val, "playlistVideoListRenderer"))
        .or_else(|| find(val, "itemSectionRenderer"))
}

fn parse_items(val: &Value) -> Vec<PlaylistItem> {
    let Some(node) = list_node(val) else {
        return Vec::new();
    };
    let entries = node["continuationItems"].as_array().or_else(|| node["contents"].as_array());
    entries.into_iter().flatten().filter_map(parse_item).collect()
}

fn parse_item(entry: &Value) -> Option<PlaylistItem> {
    if let Some(r) = entry.get("playlistVideoRenderer") {
        let video_id = r["videoId"].as_str()?.to_string();
        let secs = r["lengthSeconds"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
        return Some(PlaylistItem {
            playlist_item_id: r["setVideoId"].as_str().unwrap_or_default().to_string(),
            title: text(&r["title"]),
            thumbnail_url: thumbnail(&video_id),
            channel: text(&r["shortBylineText"]),
            channel_id: find(&r["shortBylineText"], "browseId").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            duration_secs: secs,
            duration: text(&r["lengthText"]),
            video_id,
            ..Default::default()
        });
    }
    let l = entry.get("lockupViewModel")?;
    if l["contentType"].as_str().is_some_and(|t| !t.ends_with("VIDEO")) {
        return None;
    }
    let video_id = l["contentId"].as_str()?.to_string();
    Some(PlaylistItem {
        playlist_item_id: find(l, "setVideoId").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
        title: text(&l["metadata"]["lockupMetadataViewModel"]["title"]),
        thumbnail_url: thumbnail(&video_id),
        video_id,
        ..Default::default()
    })
}

fn thumbnail(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg")
}

/// ライブラリの再生リスト一覧から (ID, 名前, 本数) を取り出す。本数が読めなければ 0。
fn parse_library(val: &Value) -> Vec<(String, String, usize)> {
    fn walk(val: &Value, out: &mut Vec<(String, String, usize)>) {
        match val {
            Value::Object(map) => {
                for key in ["playlistRenderer", "gridPlaylistRenderer"] {
                    if let Some(p) = map.get(key)
                        && let Some(id) = p["playlistId"].as_str()
                    {
                        out.push((id.to_string(), text(&p["title"]), count(&text(&p["videoCountText"]))));
                    }
                }
                if let Some(l) = map.get("lockupViewModel")
                    && l["contentType"] == "LOCKUP_CONTENT_TYPE_PLAYLIST"
                    && let Some(id) = l["contentId"].as_str()
                {
                    let badge = find(l, "thumbnailBadgeViewModel").and_then(|b| b["text"].as_str()).unwrap_or_default();
                    out.push((id.to_string(), text(&l["metadata"]["lockupMetadataViewModel"]["title"]), count(badge)));
                }
                map.values().for_each(|v| walk(v, out));
            }
            Value::Array(arr) => arr.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(val, &mut out);
    out
}

fn count(label: &str) -> usize {
    label.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_action_names_the_item_before_the_new_position() {
        let ids: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let pred = |id, pos| move_action(&ids, id, pos).unwrap()["movedSetVideoIdPredecessor"].clone();
        assert_eq!(pred("c", 0), Value::Null);
        assert_eq!(pred("c", 1), "a");
        assert_eq!(pred("a", 2), "c");
        assert_eq!(pred("a", 99), "c");
        assert!(move_action(&ids, "x", 0).is_err());
        assert!(check_editable("ro-1").is_err());
    }

    #[test]
    fn playlist_items_and_library_are_parsed() {
        let page = json!({ "contents": [
            { "playlistVideoListRenderer": { "contents": [
                { "playlistVideoRenderer": { "videoId": "v1", "setVideoId": "S1", "title": { "runs": [{ "text": "一" }] }, "lengthSeconds": "125" } },
                { "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": "NEXT" } } } }
            ] } },
            { "itemSectionRenderer": { "contents": [ { "lockupViewModel": { "contentId": "recommended", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO" } } ] } }
        ] });
        let items = parse_items(&page);
        assert_eq!(items.len(), 1);
        assert_eq!((items[0].playlist_item_id.as_str(), items[0].title.as_str(), items[0].duration_secs), ("S1", "一", 125));
        assert_eq!(list_node(&page).and_then(find_token).as_deref(), Some("NEXT"));

        let library = json!([{ "lockupViewModel": {
            "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST", "contentId": "PL1",
            "metadata": { "lockupMetadataViewModel": { "title": { "content": "曲" } } },
            "contentImage": { "thumbnailBadgeViewModel": { "text": "12 本の動画" } }
        } }]);
        assert_eq!(parse_library(&library), [("PL1".to_string(), "曲".to_string(), 12)]);
    }
}
