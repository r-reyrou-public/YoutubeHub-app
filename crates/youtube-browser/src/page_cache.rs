//! 読み込んだページを少しの間だけ覚えて、戻る・開き直しをすぐに表示する。

use crate::model::{NavTarget, TabPage};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(180);
const MAX_PAGES: usize = 30;

struct Entry {
    target: NavTarget,
    /// 区分の新着を作ったときのチャンネル。ほかのページは空。
    members: Vec<String>,
    page: TabPage,
    at: Instant,
}

#[derive(Default)]
pub struct PageCache(Vec<Entry>);

/// 覚えてよいのは、読み終わった閲覧用のページだけ（編集する一覧は毎回読む）。
fn cacheable(page: &TabPage) -> bool {
    matches!(
        page,
        TabPage::Home { .. }
            | TabPage::Subscriptions { .. }
            | TabPage::Search { .. }
            | TabPage::Channel { .. }
            | TabPage::CategoryFeed { .. }
    ) && !page.is_loading()
        && page.error_msg().is_none()
}

impl PageCache {
    pub fn put(&mut self, target: &NavTarget, members: Vec<String>, page: &TabPage, now: Instant) {
        if !cacheable(page) {
            return;
        }
        self.0.retain(|e| &e.target != target);
        if self.0.len() >= MAX_PAGES {
            self.0.remove(0);
        }
        self.0.push(Entry { target: target.clone(), members, page: page.clone(), at: now });
    }

    /// 続きを足した分を反映する。読んだ時刻は変えない。
    pub fn update(&mut self, target: &NavTarget, page: &TabPage) {
        if let Some(e) = self.0.iter_mut().find(|e| &e.target == target).filter(|_| cacheable(page)) {
            e.page = page.clone();
        }
    }

    pub fn get(&self, target: &NavTarget, members: &[String], now: Instant) -> Option<TabPage> {
        self.0
            .iter()
            .find(|e| &e.target == target && e.members == members && now.duration_since(e.at) < TTL)
            .map(|e| e.page.clone())
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fresh_loaded_pages_come_back() {
        let target = NavTarget::Subscriptions;
        let mut page = TabPage::placeholder_for(&target);
        let now = Instant::now();
        let mut cache = PageCache::default();
        cache.put(&target, Vec::new(), &page, now);
        assert!(cache.get(&target, &[], now).is_none(), "読み込み中は覚えない");

        page.set_loading(false);
        cache.put(&target, vec!["a".into()], &page, now);
        assert!(cache.get(&target, &["a".into()], now).is_some());
        assert!(cache.get(&target, &["b".into()], now).is_none(), "区分の中身が変わった");
        assert!(cache.get(&target, &["a".into()], now + TTL).is_none(), "古い");
        cache.clear();
        assert!(cache.get(&target, &["a".into()], now).is_none());

        let edited = NavTarget::WatchLater;
        let mut page = TabPage::placeholder_for(&edited);
        page.set_loading(false);
        cache.put(&edited, Vec::new(), &page, now);
        assert!(cache.get(&edited, &[], now).is_none(), "編集する一覧は覚えない");
    }
}
