//! 区分に入れたチャンネルの新着動画を、公開フィードから集める（API の利用枠は使わない）。

use crate::channel_sort;
use crate::innertube::InnerTubeClient;
use crate::model::{ChannelSummary, VideoSummary};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const WORKERS: usize = 8;
/// 一覧に出す上限。
const LIMIT: usize = 200;

/// `path` の区分（下の区分も含む。空なら未分類）のチャンネル。
pub fn members(channels: &[ChannelSummary], path: &str) -> Vec<ChannelSummary> {
    channels.iter().filter(|c| channel_sort::matches(&c.category, path)).cloned().collect()
}

fn between<'a>(block: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = block.find(open)? + open.len();
    let end = start + block[start..].find(close)?;
    Some(&block[start..end])
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn ago(date: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let d = now.signed_duration_since(date);
    match (d.num_days(), d.num_hours(), d.num_minutes()) {
        (days, ..) if days >= 365 => format!("{}年前", days / 365),
        (days, ..) if days >= 30 => format!("{}か月前", days / 30),
        (days, ..) if days >= 1 => format!("{days}日前"),
        (_, hours, _) if hours >= 1 => format!("{hours}時間前"),
        (.., minutes) => format!("{}分前", minutes.max(0)),
    }
}

/// フィードの XML を、公開日時と動画の組にする。
pub fn parse(xml: &str, channel: &ChannelSummary, now: DateTime<Utc>) -> Vec<(DateTime<Utc>, VideoSummary)> {
    xml.split("<entry>")
        .skip(1)
        .filter_map(|entry| {
            let id = between(entry, "<yt:videoId>", "</yt:videoId>")?;
            let date = DateTime::parse_from_rfc3339(between(entry, "<published>", "</published>")?.trim())
                .ok()?
                .with_timezone(&Utc);
            let views = between(entry, "<media:statistics views=\"", "\"");
            Some((
                date,
                VideoSummary {
                    video_id: id.to_string(),
                    title: unescape(between(entry, "<title>", "</title>").unwrap_or_default()),
                    channel: channel.title.clone(),
                    channel_id: channel.channel_id.clone(),
                    channel_avatar_url: channel.avatar_url.clone(),
                    thumbnail_url: format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"),
                    view_count_text: views.map(|v| format!("{v} 回視聴")).unwrap_or_default(),
                    published_text: ago(date, now),
                    is_short: entry.contains("youtube.com/shorts/"),
                    ..Default::default()
                },
            ))
        })
        .collect()
}

/// `items` を WORKERS 本で手分けして処理する。
fn in_parallel<T: Sync>(items: &[T], work: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(items.len()) {
            scope.spawn(|| {
                while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                    work(item);
                }
            });
        }
    });
}

/// チャンネルの全投稿が並ぶ再生リストの ID。
fn uploads_id(channel_id: &str) -> Option<String> {
    channel_id.strip_prefix("UC").map(|rest| format!("UU{rest}"))
}

/// `from` に長さがある動画へ写す。
fn copy_durations(videos: &mut [VideoSummary], from: &[VideoSummary]) {
    let known: HashMap<&str, &VideoSummary> =
        from.iter().filter(|v| !v.duration.is_empty()).map(|v| (v.video_id.as_str(), v)).collect();
    for video in videos {
        if let Some(found) = known.get(video.video_id.as_str()) {
            video.duration = found.duration.clone();
            video.duration_secs = found.duration_secs;
        }
    }
}

/// 公開フィードには長さが無いので、出すチャンネルごとにアップロード一覧を1回読んで補う。
/// 読めなかった分は空のまま。
pub fn fill_durations(client: &InnerTubeClient, videos: &mut [VideoSummary]) {
    let lists: Vec<String> = videos
        .iter()
        .map(|v| v.channel_id.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .filter_map(uploads_id)
        .collect();
    let found = Mutex::new(Vec::new());
    in_parallel(&lists, |id| {
        if let Ok(page) = client.fetch_playlist(id, None) {
            found.lock().unwrap_or_else(|e| e.into_inner()).extend(page.videos);
        }
    });
    copy_durations(videos, &found.into_inner().unwrap_or_else(|e| e.into_inner()));
}

/// 新しい順の動画と、読み込めなかったチャンネルの数。長さは `fill_durations` で足す。
pub fn fetch(channels: &[ChannelSummary]) -> Result<(Vec<VideoSummary>, usize), String> {
    let http = Client::builder().timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
    let now = Utc::now();
    let failed = AtomicUsize::new(0);
    let found = Mutex::new(Vec::new());
    in_parallel(channels, |ch| {
        let url = format!("https://www.youtube.com/feeds/videos.xml?channel_id={}", ch.channel_id);
        match http.get(&url).send().and_then(|r| r.error_for_status()).and_then(|r| r.text()) {
            Ok(xml) => found.lock().unwrap_or_else(|e| e.into_inner()).extend(parse(&xml, ch, now)),
            Err(_) => {
                failed.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    let failed = failed.into_inner();
    if !channels.is_empty() && failed == channels.len() {
        return Err("チャンネルの新着を読み込めませんでした".into());
    }
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    found.sort_by(|a, b| b.0.cmp(&a.0));
    Ok((found.into_iter().take(LIMIT).map(|(_, v)| v).collect(), failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_entries_become_videos() {
        let xml = "<feed><title>ch</title><entry><yt:videoId>abc</yt:videoId><title>A &amp; B</title>\
            <link rel=\"alternate\" href=\"https://www.youtube.com/shorts/abc\"/>\
            <published>2026-01-01T00:00:00+00:00</published><media:statistics views=\"5\"/></entry></feed>";
        let ch = ChannelSummary { channel_id: "UC1".into(), title: "名前".into(), ..Default::default() };
        let now = DateTime::parse_from_rfc3339("2026-01-04T00:00:00+00:00").unwrap().with_timezone(&Utc);
        let v = &parse(xml, &ch, now)[0].1;
        assert_eq!((v.title.as_str(), v.channel.as_str(), v.is_short), ("A & B", "名前", true));
        assert_eq!((v.published_text.as_str(), v.view_count_text.as_str()), ("3日前", "5 回視聴"));
    }

    #[test]
    fn members_include_lower_levels_and_uncategorized() {
        let ch = |id: &str, category: &str| ChannelSummary {
            channel_id: id.into(),
            category: category.into(),
            ..Default::default()
        };
        let all = [ch("a", "音楽"), ch("b", "音楽/ピアノ"), ch("c", "音楽劇"), ch("d", "")];
        let ids = |p: &str| members(&all, p).into_iter().map(|c| c.channel_id).collect::<Vec<_>>();
        assert_eq!(ids("音楽"), ["a", "b"]);
        assert_eq!(ids(""), ["d"]);
    }

    #[test]
    fn durations_are_matched_by_video_id() {
        let v = |id: &str, duration: &str| VideoSummary {
            video_id: id.into(),
            duration: duration.into(),
            ..Default::default()
        };
        let mut videos = [v("a", ""), v("b", "")];
        copy_durations(&mut videos, &[v("x", "1:00"), v("b", "12:34")]);
        assert_eq!((videos[0].duration.as_str(), videos[1].duration.as_str()), ("", "12:34"));
        assert_eq!(uploads_id("UCabc").as_deref(), Some("UUabc"));
    }

    #[test]
    #[ignore = "公開チャンネルを実際に読む"]
    fn live_feed_has_durations() {
        let ch = ChannelSummary { channel_id: "UC_x5XG1OV2P6uZZ5FSM9Ttw".into(), ..Default::default() };
        let client = InnerTubeClient::new(Default::default());
        let (mut videos, failed) = fetch(&[ch]).unwrap();
        fill_durations(&client, &mut videos);
        let with = videos.iter().filter(|v| !v.duration.is_empty()).count();
        println!("videos={} with_duration={with} failed={failed}", videos.len());
        for v in &videos {
            println!("{} short={} [{}]", v.video_id, v.is_short, v.duration);
        }
        assert!(with > 0);
    }
}
