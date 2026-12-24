//! 登録チャンネルの区分（大/中/小）と、更新が止まったチャンネルの判定。
//!
//! 区分は「ゲーム/RPG/実況」のように `/` でつないだ1つの文字列で保存する。
//! これまでの区分（`/` なし）は、大分類だけのものとして扱う。

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::blocking::Client;

use crate::model::ChannelSummary;

/// 1年以上投稿がないチャンネルの区分。
pub const STALE: &str = "未更新ch";
const STALE_DAYS: i64 = 365;
const WORKERS: usize = 8;

/// 大・中・小をつなぐ。空の段より下は捨て、名前の中の `/` は置き換える。
pub fn join<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts
        .into_iter()
        .map(|p| p.trim().replace('/', "・"))
        .take_while(|p| !p.is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join("/")
}

/// 手で入力した区分を、同じ形にそろえる。
pub fn normalize(path: &str) -> String {
    join(path.split(['/', '／']).filter(|p| !p.trim().is_empty()))
}

/// 大分類。
pub fn top(path: &str) -> &str {
    path.trim().split('/').next().unwrap_or("")
}

/// 絞り込みの判定。`selected` が空なら未分類。上の区分を選ぶと下の区分も含む。
pub fn matches(path: &str, selected: &str) -> bool {
    let path = path.trim();
    if selected.is_empty() {
        return path.is_empty();
    }
    path.strip_prefix(selected).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// 区分 `from` を `to` に変える。下の区分も一緒に移る。
pub fn rename(channels: &[ChannelSummary], from: &str, to: &str) -> Vec<(String, String)> {
    if from.is_empty() {
        return Vec::new();
    }
    channels
        .iter()
        .filter(|c| matches(&c.category, from))
        .map(|c| {
            let rest = c.category.trim().strip_prefix(from).unwrap_or("");
            (c.channel_id.clone(), normalize(&format!("{to}{rest}")))
        })
        .collect()
}

/// 名前を変えても4段以上にならないか。超える分は切り捨てられるので、先に確かめる。
pub fn rename_fits(channels: &[ChannelSummary], from: &str, to: &str) -> bool {
    channels.iter().filter(|c| matches(&c.category, from)).all(|c| {
        let rest = c.category.trim().strip_prefix(from).unwrap_or("");
        format!("{to}{rest}").split('/').filter(|p| !p.trim().is_empty()).count() <= 3
    })
}

/// 絞り込みに選んだ区分が、もう無いか。
pub fn is_gone(channels: &[ChannelSummary], selected: &str) -> bool {
    !selected.is_empty() && !channels.iter().any(|c| matches(&c.category, selected))
}

/// 区分の木。
#[derive(Debug)]
pub struct Node<T> {
    pub name: String,
    /// ここから下の `/` つきの区分名。
    pub path: String,
    /// 下の区分も含めた件数。
    pub count: usize,
    pub items: Vec<T>,
    pub children: Vec<Node<T>>,
}

#[derive(Default)]
struct Builder<T> {
    items: Vec<T>,
    children: BTreeMap<String, Builder<T>>,
}

impl<T: Default> Builder<T> {
    fn into_nodes(self, prefix: &str) -> Vec<Node<T>> {
        let mut nodes: Vec<Node<T>> = self
            .children
            .into_iter()
            .map(|(name, child)| {
                let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
                let items_len = child.items.len();
                let mut rest = Builder { items: Vec::new(), children: child.children };
                let children = std::mem::take(&mut rest).into_nodes(&path);
                let count = items_len + children.iter().map(|c| c.count).sum::<usize>();
                Node { name, path, count, items: child.items, children }
            })
            .collect();
        // 未更新ch は最後に置く。
        nodes.sort_by_key(|n| n.path == STALE);
        nodes
    }
}

/// (区分, 中身) を木にする。区分が空のものは含めない。
pub fn tree<'a, T: Default>(entries: impl IntoIterator<Item = (&'a str, T)>) -> Vec<Node<T>> {
    let mut root: Builder<T> = Builder::default();
    for (path, item) in entries {
        let mut node = &mut root;
        let mut used = false;
        for part in path.split('/').map(str::trim).filter(|p| !p.is_empty()) {
            node = node.children.entry(part.to_string()).or_default();
            used = true;
        }
        if used {
            node.items.push(item);
        }
    }
    root.into_nodes("")
}

/// 一覧用に、木を上から順にならべる。(深さ, 区分名, `/` つきの区分, 件数)
pub fn flatten<T>(nodes: &[Node<T>]) -> Vec<(usize, String, String, usize)> {
    fn walk<T>(nodes: &[Node<T>], depth: usize, out: &mut Vec<(usize, String, String, usize)>) {
        for n in nodes {
            out.push((depth, n.name.clone(), n.path.clone(), n.count));
            walk(&n.children, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(nodes, 0, &mut out);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Active,
    Stale,
    /// 確かめられなかった。区分は変えない。
    Unknown,
}

fn date_after(block: &str, tag: &str) -> Option<DateTime<Utc>> {
    let start = block.find(tag)? + tag.len();
    let end = start + block[start..].find('<')?;
    DateTime::parse_from_rfc3339(block[start..end].trim()).ok().map(|d| d.with_timezone(&Utc))
}

/// チャンネルの公開フィードから判定する。
pub fn judge_feed(xml: &str, now: DateTime<Utc>) -> Freshness {
    if !xml.contains("<feed") {
        return Freshness::Unknown;
    }
    let mut blocks = xml.split("<entry>");
    let header = blocks.next().unwrap_or("");
    let latest = blocks.filter_map(|b| date_after(b, "<published>")).max();
    // 動画が1本もなければ、チャンネルの開設日で見る。
    match latest.or_else(|| date_after(header, "<published>")) {
        Some(date) if now.signed_duration_since(date).num_days() >= STALE_DAYS => Freshness::Stale,
        Some(_) => Freshness::Active,
        None => Freshness::Unknown,
    }
}

fn fetch(client: &Client, channel_id: &str, now: DateTime<Utc>) -> Freshness {
    let url = format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}");
    for attempt in 0..2 {
        let body = client.get(&url).send().and_then(|r| r.error_for_status()).and_then(|r| r.text());
        match body {
            Ok(xml) => return judge_feed(&xml, now),
            Err(_) if attempt == 0 => std::thread::sleep(Duration::from_millis(500)),
            Err(_) => {}
        }
    }
    Freshness::Unknown
}

/// 全チャンネルの最終投稿を調べる（API の利用枠は使わない）。
pub fn check_all(channels: &[ChannelSummary], on_progress: impl Fn(usize, usize) + Sync) -> HashMap<String, Freshness> {
    let Ok(client) = Client::builder().timeout(Duration::from_secs(15)).build() else {
        return HashMap::new();
    };
    let now = Utc::now();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let found = Mutex::new(HashMap::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(channels.len()) {
            scope.spawn(|| {
                while let Some(ch) = channels.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let state = fetch(&client, &ch.channel_id, now);
                    found.lock().unwrap_or_else(|e| e.into_inner()).insert(ch.channel_id.clone(), state);
                    on_progress(done.fetch_add(1, Ordering::Relaxed) + 1, channels.len());
                }
            });
        }
    });
    found.into_inner().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Default)]
pub struct Plan {
    /// 保存する変更 (channel_id, 区分)。
    pub changes: Vec<(String, String)>,
    /// AI に分類させるチャンネル。
    pub targets: Vec<ChannelSummary>,
    pub stale: usize,
    pub unknown: usize,
}

/// 判定の結果から、未更新ch への移動と、AI に渡す相手を決める。
pub fn plan(channels: &[ChannelSummary], found: &HashMap<String, Freshness>, only_uncategorized: bool) -> Plan {
    let mut plan = Plan::default();
    for ch in channels {
        let was_stale = ch.category.trim() == STALE;
        match found.get(&ch.channel_id).copied().unwrap_or(Freshness::Unknown) {
            Freshness::Stale => {
                plan.stale += 1;
                if !was_stale {
                    plan.changes.push((ch.channel_id.clone(), STALE.to_string()));
                }
                continue;
            }
            Freshness::Unknown => {
                plan.unknown += 1;
                if was_stale {
                    continue;
                }
            }
            // 投稿が再開したら、未分類に戻して分類し直す。
            Freshness::Active if was_stale => {
                plan.changes.push((ch.channel_id.clone(), String::new()));
            }
            Freshness::Active => {}
        }
        if !only_uncategorized || was_stale || ch.category.trim().is_empty() {
            plan.targets.push(ch.clone());
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    #[test]
    fn rename_that_would_drop_a_level_is_refused_and_gone_filters_are_found() {
        let channels = [super::ChannelSummary { category: "ゲーム/RPG/実況".into(), ..Default::default() }];
        assert!(!super::rename_fits(&channels, "ゲーム", "趣味/ゲーム"));
        assert!(super::rename_fits(&channels, "ゲーム", "遊び"));
        assert!(super::is_gone(&channels, "音楽"));
        assert!(!super::is_gone(&channels, "ゲーム"));
        assert!(!super::is_gone(&channels, ""));
    }

    #[test]
    fn rename_moves_lower_levels_too() {
        let ch = |id: &str, category: &str| super::ChannelSummary {
            channel_id: id.into(),
            category: category.into(),
            ..Default::default()
        };
        let channels = [ch("a", "ゲーム/RPG"), ch("b", "ゲーム"), ch("c", "ゲーム機")];
        assert_eq!(
            super::rename(&channels, "ゲーム", "遊び"),
            vec![("a".to_string(), "遊び/RPG".to_string()), ("b".to_string(), "遊び".to_string())]
        );
    }

    use super::*;

    #[test]
    fn three_levels_and_filtering() {
        assert_eq!(join(["ゲーム", " RPG ", "実況"]), "ゲーム/RPG/実況");
        assert_eq!(join(["ゲーム", "", "実況"]), "ゲーム");
        assert_eq!(normalize("音楽 ／ 歌/ /"), "音楽/歌");
        assert_eq!(top("ゲーム/RPG"), "ゲーム");
        assert!(matches("ゲーム/RPG/実況", "ゲーム/RPG"));
        assert!(!matches("ゲーム実況", "ゲーム"));
        assert!(matches("", "") && !matches("ゲーム", ""));
    }

    #[test]
    fn tree_counts_and_puts_stale_last() {
        let nodes = tree([(STALE, 1), ("音楽/歌", 2), ("音楽", 3), ("", 4), ("ゲーム/RPG/実況", 5)]);
        let rows: Vec<(usize, String, usize)> = flatten(&nodes).into_iter().map(|(d, n, _, c)| (d, n, c)).collect();
        let want = [(0, "ゲーム", 1), (1, "RPG", 1), (2, "実況", 1), (0, "音楽", 2), (1, "歌", 1), (0, STALE, 1)];
        assert_eq!(rows, want.map(|(d, n, c)| (d, n.to_string(), c)));
    }

    #[test]
    fn feed_uses_video_dates_not_channel_creation() {
        let now = DateTime::parse_from_rfc3339("2026-06-01T00:00:00+00:00").unwrap().with_timezone(&Utc);
        let feed = |entries: &str| format!("<feed><published>2010-01-01T00:00:00+00:00</published>{entries}</feed>");
        let entry = |d: &str| format!("<entry><published>{d}T00:00:00+00:00</published></entry>");
        assert_eq!(judge_feed(&feed(&entry("2026-05-01")), now), Freshness::Active);
        assert_eq!(judge_feed(&feed(&(entry("2020-01-01") + &entry("2025-07-01"))), now), Freshness::Active);
        assert_eq!(judge_feed(&feed(&entry("2025-05-31")), now), Freshness::Stale);
        assert_eq!(judge_feed(&feed(""), now), Freshness::Stale);
        assert_eq!(judge_feed("<html>error</html>", now), Freshness::Unknown);
    }

    #[test]
    fn stale_channels_skip_ai_and_revived_ones_return() {
        let ch = |id: &str, category: &str| ChannelSummary {
            channel_id: id.into(),
            category: category.into(),
            ..Default::default()
        };
        let channels = [ch("old", "音楽"), ch("back", STALE), ch("new", ""), ch("done", "ゲーム"), ch("err", STALE)];
        let found = HashMap::from([
            ("old".to_string(), Freshness::Stale),
            ("back".to_string(), Freshness::Active),
            ("new".to_string(), Freshness::Active),
            ("done".to_string(), Freshness::Active),
        ]);
        let plan = plan(&channels, &found, true);
        assert_eq!(plan.changes, [("old".into(), STALE.into()), ("back".into(), String::new())]);
        let ids: Vec<&str> = plan.targets.iter().map(|c| c.channel_id.as_str()).collect();
        assert_eq!(ids, ["back", "new"]);
        assert_eq!((plan.stale, plan.unknown), (1, 1));
    }

    /// 実際の公開フィードを読む（通信するので、普段は動かさない）。
    #[test]
    #[ignore]
    fn live_public_feed_is_judged() {
        let ch = ChannelSummary { channel_id: "UC_x5XG1OV2P6uZZ5FSM9Ttw".into(), ..Default::default() };
        let found = check_all(std::slice::from_ref(&ch), |_, _| {});
        assert_eq!(found.get(&ch.channel_id), Some(&Freshness::Active));
    }
}
