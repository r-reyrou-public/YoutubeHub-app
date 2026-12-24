//! 投稿者が動画に設定した重ね表示（終了画面・カード・透かし）の読み取り。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 押したときの行き先。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Target {
    Video(String),
    Playlist(String),
    Channel(String),
    Url(String),
}

/// 終了画面の1枚。位置と大きさは、映像の幅・高さに対する割合。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EndElement {
    pub round: bool,
    pub title: String,
    pub image: String,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    /// 幅 ÷ 高さ。
    pub aspect: f32,
    pub start_ms: u64,
    pub end_ms: u64,
    pub target: Option<Target>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Card {
    pub start_ms: u64,
    pub teaser: String,
    pub title: String,
    pub target: Option<Target>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Watermark {
    pub image: String,
    pub channel_id: String,
    pub name: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Overlays {
    pub end_screen: Vec<EndElement>,
    pub cards: Vec<Card>,
    pub watermark: Option<Watermark>,
}

/// カードの予告を出しておく長さ。
pub const TEASER_MS: u64 = 6_000;

fn millis(v: &Value) -> u64 {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_u64())
        .unwrap_or(0)
}

fn text(v: &Value) -> String {
    if let Some(s) = v["simpleText"].as_str() {
        return s.to_string();
    }
    v["runs"]
        .as_array()
        .map(|runs| runs.iter().filter_map(|r| r["text"].as_str()).collect())
        .unwrap_or_default()
}

/// いちばん大きい画像。
fn image(v: &Value) -> String {
    v["thumbnails"]
        .as_array()
        .and_then(|a| a.iter().max_by_key(|t| t["width"].as_u64().unwrap_or(0)))
        .and_then(|t| t["url"].as_str())
        .map(|u| {
            if u.starts_with("//") {
                format!("https:{u}")
            } else {
                u.to_string()
            }
        })
        .unwrap_or_default()
}

/// 行き先。外部の URL は https だけを通す。
fn target(endpoint: &Value) -> Option<Target> {
    let watch = &endpoint["watchEndpoint"];
    if let Some(id) = watch["videoId"].as_str() {
        return Some(Target::Video(id.to_string()));
    }
    if let Some(id) = watch["playlistId"].as_str() {
        return Some(Target::Playlist(id.to_string()));
    }
    if let Some(id) = endpoint["browseEndpoint"]["browseId"].as_str() {
        return Some(match id.strip_prefix("VL") {
            Some(list) => Target::Playlist(list.to_string()),
            None => Target::Channel(id.to_string()),
        });
    }
    endpoint["urlEndpoint"]["url"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
        .map(|u| Target::Url(u.to_string()))
}

/// `player` の応答から読み取る。
pub fn parse(player: &Value) -> Overlays {
    let empty = Vec::new();
    let end_screen = player["endscreen"]["endscreenRenderer"]["elements"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|e| &e["endscreenElementRenderer"])
        .filter_map(|e| {
            let number = |key: &str| e[key].as_f64().map(|v| v as f32);
            Some(EndElement {
                round: e["style"].as_str() == Some("CHANNEL"),
                title: text(&e["title"]),
                image: image(&e["image"]),
                left: number("left")?,
                top: number("top")?,
                width: number("width")?,
                aspect: number("aspectRatio").filter(|a| *a > 0.0)?,
                start_ms: millis(&e["startMs"]),
                end_ms: millis(&e["endMs"]),
                target: target(&e["endpoint"]),
            })
        })
        .collect();

    let cards = player["cards"]["cardCollectionRenderer"]["cards"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|c| &c["cardRenderer"])
        .map(|c| {
            // 中身の型は動画・再生リスト・リンクなどで名前が違う。
            let content = c["content"].as_object().and_then(|o| o.values().next());
            let title = content
                .map(|x| {
                    ["videoTitle", "playlistTitle", "title", "channelName"]
                        .iter()
                        .map(|k| text(&x[*k]))
                        .find(|s| !s.is_empty())
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            Card {
                start_ms: millis(&c["cueRanges"][0]["startCardActiveMs"]),
                teaser: text(&c["teaser"]["simpleCardTeaserRenderer"]["message"]),
                title,
                target: content.and_then(|x| {
                    target(&x["action"])
                        .or_else(|| target(&x["command"]))
                        .or_else(|| target(&x["endpoint"]))
                }),
            }
        })
        .filter(|c| !c.title.is_empty() || !c.teaser.is_empty() || c.target.is_some())
        .collect();

    let watermark = player["annotations"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .find_map(|a| {
            let f = &a["playerAnnotationsExpandedRenderer"]["featuredChannel"];
            let image = image(&f["watermark"]);
            (!image.is_empty()).then(|| Watermark {
                image,
                channel_id: f["navigationEndpoint"]["browseEndpoint"]["browseId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
                name: f["channelName"].as_str().unwrap_or("").to_string(),
                start_ms: millis(&f["startTimeMs"]),
                end_ms: millis(&f["endTimeMs"]),
            })
        });

    Overlays {
        end_screen,
        cards,
        watermark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn end_screen_card_and_watermark_are_read() {
        let player = json!({
            "endscreen": { "endscreenRenderer": { "elements": [{ "endscreenElementRenderer": {
                "style": "VIDEO", "left": 0.1, "top": 0.2, "width": 0.3, "aspectRatio": 1.78,
                "startMs": "1000", "endMs": "2000", "title": { "simpleText": "次の動画" },
                "image": { "thumbnails": [{ "url": "//a/s", "width": 10 }, { "url": "//a/l", "width": 90 }] },
                "endpoint": { "watchEndpoint": { "videoId": "vid" } }
            }}]}},
            "cards": { "cardCollectionRenderer": { "cards": [{ "cardRenderer": {
                "cueRanges": [{ "startCardActiveMs": "5000" }],
                "teaser": { "simpleCardTeaserRenderer": { "message": { "simpleText": "これも" } } },
                "content": { "playlistInfoCardContentRenderer": {
                    "playlistTitle": { "simpleText": "まとめ" },
                    "action": { "browseEndpoint": { "browseId": "VLPL1" } }
                }}
            }}]}},
            "annotations": [{ "playerAnnotationsExpandedRenderer": { "featuredChannel": {
                "channelName": "ch", "startTimeMs": "0", "endTimeMs": "9000",
                "watermark": { "thumbnails": [{ "url": "https://a/w", "width": 40 }] },
                "navigationEndpoint": { "browseEndpoint": { "browseId": "UC1" } }
            }}}]
        });
        let o = parse(&player);
        assert_eq!(o.end_screen[0].image, "https://a/l");
        assert_eq!(o.end_screen[0].target, Some(Target::Video("vid".into())));
        assert_eq!(
            (o.cards[0].start_ms, o.cards[0].title.as_str()),
            (5000, "まとめ")
        );
        assert_eq!(o.cards[0].target, Some(Target::Playlist("PL1".into())));
        assert_eq!(o.watermark.unwrap().channel_id, "UC1");
        assert!(parse(&json!({})).end_screen.is_empty());
    }

    #[test]
    fn only_https_links_are_followed() {
        assert_eq!(
            target(&json!({ "urlEndpoint": { "url": "file:///c:/x" } })),
            None
        );
        assert_eq!(
            target(&json!({ "urlEndpoint": { "url": "https://example.com/" } })),
            Some(Target::Url("https://example.com/".into()))
        );
    }

    #[test]
    #[ignore = "実際の YouTube を読む（変更はしない）"]
    fn live_overlays_are_found() {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let it = crate::innertube::InnerTubeClient::new(crate::auth::load_session(&data));
        let feed = it.fetch_subscriptions_feed(None).unwrap();
        let (mut ends, mut cards, mut marks) = (0, 0, 0);
        for v in feed.videos.iter().take(12) {
            let o = it.fetch_watch(&v.video_id).unwrap().overlays;
            ends += o.end_screen.len();
            cards += o.cards.len();
            marks += usize::from(o.watermark.is_some());
        }
        println!("OVERLAY end={ends} cards={cards} watermark={marks}");
        assert!(ends > 0 && marks > 0);
    }
}
