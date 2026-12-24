//! プレイリストの状態と操作（Youtube_MediaPlayer の main.rs から移植）。
//! 画面に依存しない。変化は Event として通知する。
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::model::{self, Op, Playlist, VideoInfo};
use crate::quota;
use crate::remote::{Client, WebBackend};
use crate::youtube::{self, PlaylistSummary, YouTube};

/// 画面側へ知らせる変化。
#[derive(Clone, Debug)]
pub enum Event {
    PlaylistChanged(String),
    PlaylistIdChanged { old_id: String, new_id: String },
    Push(PushProgress),
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Serialize, Clone, Debug)]
pub struct PushProgress {
    /// running / waiting / done / deferred / cancelled / error
    pub state: &'static str,
    pub done: usize,
    pub total: usize,
    pub message: String,
    /// waiting のとき、再開予定の時刻（UNIX 秒）。
    pub resume_at: i64,
}

struct Shared {
    state: Mutex<Inner>,
    /// 接続（クライアント生成）を直列化するためのロック。通信中の共有状態ロックとは別にしてある。
    conn: Mutex<()>,
    save_pending: AtomicBool,
    push_running: AtomicBool,
    push_cancel: AtomicBool,
    sink: EventSink,
    /// 設定されていれば、API の代わりにこちらで反映する。
    web: std::sync::Mutex<Option<Arc<dyn WebBackend>>>,
    /// 退避を直列化する（退避先を二重に作らないため）。
    evacuation: Mutex<()>,
}

/// ショート動画の退避先のリスト名。
pub const SHORTS_LIST: &str = "ショート退避";

/// プレイリスト操作の窓口。複製しても同じ状態を指す。メソッドは tokio ランタイム上で呼ぶ。
#[derive(Clone)]
pub struct Library(Arc<Shared>);

#[derive(Default)]
struct Inner {
    client: Option<YouTube>,
    summaries: Vec<PlaylistSummary>,
    playlists: HashMap<String, Playlist>,
    /// local-N から実際の YouTube プレイリストID へのエイリアス
    id_aliases: HashMap<String, String>,
    /// 「公開リストを開く」で取得中の他人のリスト（コピー用）。
    peek: Option<Playlist>,
    /// ウィンドウ間ドラッグの移動元（playlist_id, 動画の playlist_item_id 複数）。
    drag: Option<(String, Vec<String>)>,
    /// Ctrl+C でコピーした動画（メモリ上のみ。ウィンドウ間で共有する）。
    clipboard: Vec<VideoInfo>,
    next_local: u32,
    next_item: u32,
}

impl Inner {
    fn resolve_id<'a>(&'a self, id: &'a str) -> &'a str {
        let mut cur = id;
        while let Some(next) = self.id_aliases.get(cur) {
            cur = next.as_str();
        }
        cur
    }

    fn cleanup_duplicate_summaries(&mut self) {
        // 1. 各 playlist の remote_id と id の整合性をとる
        let mut local_to_remote: Vec<(String, String)> = Vec::new();
        for (id, pl) in &self.playlists {
            if id.starts_with("local-") {
                if let Some(rid) = &pl.remote_id {
                    local_to_remote.push((id.clone(), rid.clone()));
                }
            } else if let Some(rid) = &pl.remote_id {
                if rid != id {
                    local_to_remote.push((id.clone(), rid.clone()));
                }
            }
        }
        for (local_id, remote_id) in local_to_remote {
            self.id_aliases.insert(local_id.clone(), remote_id.clone());
            if let Some(mut pl) = self.playlists.remove(&local_id) {
                pl.playlist_id = remote_id.clone();
                // 未反映の変更を持つ local 側を優先して格納
                self.playlists.insert(remote_id.clone(), pl);
            }
            let has_remote = self.summaries.iter().any(|s| s.id == remote_id);
            if has_remote {
                self.summaries.retain(|s| s.id != local_id);
            } else if let Some(s) = self.summaries.iter_mut().find(|s| s.id == local_id) {
                s.id = remote_id;
                s.is_new = false;
            }
        }

        // 全ての pl.playlist_id をキーと一致させる
        for (k, pl) in self.playlists.iter_mut() {
            if pl.playlist_id != *k {
                pl.playlist_id = k.clone();
            }
        }

        // 2. summaries 内の重複 ID を除外（最初に見つかったものを保持）
        let mut seen_ids = HashSet::new();
        self.summaries.retain(|s| seen_ids.insert(s.id.clone()));
    }

    fn upsert_summary(&mut self, s: PlaylistSummary) {
        let id = self.resolve_id(&s.id).to_string();
        let mut s = s;
        s.id = id;
        match self.summaries.iter_mut().find(|x| x.id == s.id) {
            Some(x) => *x = s,
            None => self.summaries.push(s),
        }
    }

    /// 一覧の並びを変える: from_id のリストを target_id の before または after へ移す。
    fn move_summary(&mut self, from_id: &str, target_id: Option<&str>, position: Option<&str>) {
        let Some(from_pos) = self.summaries.iter().position(|s| s.id == from_id) else { return };
        let item = self.summaries.remove(from_pos);

        let at = match (target_id, position) {
            (Some(tid), Some("after")) => {
                self.summaries.iter().position(|s| s.id == tid).map(|p| p + 1).unwrap_or(self.summaries.len())
            }
            (Some(tid), Some("before")) => {
                self.summaries.iter().position(|s| s.id == tid).unwrap_or(self.summaries.len())
            }
            (Some(tid), None) => {
                // 旧API互換: tid の直前に配置
                self.summaries.iter().position(|s| s.id == tid).unwrap_or(self.summaries.len())
            }
            _ => self.summaries.len(),
        };
        self.summaries.insert(at.min(self.summaries.len()), item);
    }

    /// 一覧用の要約。読み込み済みのリストは、編集中の件数・タイトル・新規かどうかを反映する。
    fn list_summaries(&self) -> Vec<PlaylistSummary> {
        self.summaries
            .iter()
            .filter(|s| !self.playlists.get(&s.id).is_some_and(|p| p.deleted))
            .map(|s| {
                let mut s = s.clone();
                if let Some(p) = self.playlists.get(&s.id) {
                    s.item_count = p.items.len();
                    s.title = p.title.clone();
                    s.is_new = p.remote_id.is_none();
                    let secs = p.total_duration_secs();
                    s.total_duration_secs = secs;
                    s.total_duration = p.total_duration();
                }
                s
            })
            .collect()
    }

    fn next_item_id(&mut self) -> String {
        self.next_item += 1;
        format!("new-{}", self.next_item)
    }

    fn next_local_id(&mut self) -> String {
        self.next_local += 1;
        format!("local-{}", self.next_local)
    }
}

#[derive(Serialize)]
pub struct ImportResult {
    pub added: usize,
    pub skipped: usize,
}

#[derive(Serialize)]
pub struct PeekItem {
    pub video_id: String,
    pub title: String,
    pub channel: String,
}

#[derive(Serialize)]
pub struct PeekResult {
    pub title: String,
    pub items: Vec<PeekItem>,
}

#[derive(Serialize)]
pub struct CopyResult {
    pub id: String,
    pub title: String,
    pub added: usize,
    pub skipped: usize,
}

#[derive(Serialize)]
pub struct CopyCount {
    pub id: String,
    pub title: String,
    pub added: usize,
    pub skipped: usize,
}

#[derive(Serialize)]
pub struct DedupOutcome {
    pub playlist: Option<Playlist>,
    pub removed_count: usize,
}

#[derive(Deserialize)]
pub struct DeleteTarget {
    pub playlist_id: String,
    pub playlist_item_ids: Vec<String>,
}

#[derive(Serialize)]
pub struct PendingPlaylist {
    pub id: String,
    pub title: String,
    pub count: usize,
    /// リストの削除（YouTube からも削除する）。
    pub deleting: bool,
}

#[derive(Serialize)]
pub struct PushPlan {
    pub lists: Vec<PendingPlaylist>,
    pub ops: usize,
    pub cost: u32,
    pub limit: u32,
    pub used: u32,
    pub remaining: u32,
    /// 今日の残りで全件実行できるか。
    pub fits: bool,
    /// 今日の残りで実行できる件数。
    pub affordable_ops: usize,
    /// 全件の実行に必要な日数（今日を含む）。
    pub days_needed: u32,
    pub reset_in_secs: i64,
    pub running: bool,
}

#[derive(Serialize)]
pub struct CredentialsStatus {
    pub configured: bool,
    pub embedded: bool,
    pub dir: String,
}

/// 保存済みの内容を状態に取り込む。
fn restore(g: &mut Inner, d: quota::Deferred) {
    g.next_local = g.next_local.max(d.next_local);
    g.next_item = g.next_item.max(d.next_item);
    for s in d.summaries {
        g.upsert_summary(s);
    }
    for mut p in d.playlists {
        let id = g.resolve_id(&p.playlist_id).to_string();
        p.playlist_id = id.clone();
        g.playlists.insert(id, p);
    }
    g.cleanup_duplicate_summaries();
}

/// リストから、指定した項目の動画情報を元の並び順で取り出す（リストは変えない）。
fn pick_videos(p: &Playlist, item_ids: &[String]) -> Vec<VideoInfo> {
    let ids: HashSet<&str> = item_ids.iter().map(String::as_str).collect();
    p.items
        .iter()
        .filter(|i| ids.contains(i.playlist_item_id.as_str()))
        .map(|i| VideoInfo {
            video_id: i.video_id.clone(),
            title: i.title.clone(),
            thumbnail_url: i.thumbnail_url.clone(),
            channel: i.channel.clone(),
            channel_url: String::new(),
            duration_secs: i.duration_secs,
            duration: i.duration.clone(),
        })
        .collect()
}

/// videos を各コピー先の末尾へ追加する。すでにある動画（同じ動画ID）は飛ばす。
/// コピー先がひとつでも未読み込みなら、何も変更せずにエラーにする。
fn copy_into(g: &mut Inner, videos: &[VideoInfo], targets: &[String]) -> Result<Vec<CopyCount>, String> {
    let targets: Vec<String> = targets.iter().map(|t| g.resolve_id(t).to_string()).collect();
    if targets.iter().any(|t| !g.playlists.contains_key(t)) {
        return Err("コピー先のリストが読み込まれていません".into());
    }
    let mut out = Vec::new();
    for id in targets {
        let (mut added, mut skipped) = (0usize, 0usize);
        for v in videos {
            let new_id = g.next_item_id();
            let p = g.playlists.get_mut(&id).ok_or("コピー先のリストが読み込まれていません")?;
            if p.contains_video(&v.video_id) {
                skipped += 1;
            } else {
                p.add_video(v.clone(), new_id, None);
                added += 1;
            }
        }
        let title = g.summaries.iter().find(|s| s.id == id).map(|s| s.title.clone()).unwrap_or_default();
        out.push(CopyCount { id, title, added, skipped });
    }
    Ok(out)
}

fn selection(g: &Inner, playlist_id: &str, item_ids: &[String]) -> Result<Vec<VideoInfo>, String> {
    let p = g.playlists.get(g.resolve_id(playlist_id)).ok_or("コピー元のリストが読み込まれていません")?;
    let videos = pick_videos(p, item_ids);
    if videos.is_empty() {
        return Err("コピーする動画が見つかりません".into());
    }
    Ok(videos)
}

fn pending_lists(g: &Inner, ids: &Option<Vec<String>>) -> Vec<PendingPlaylist> {
    let resolved_ids: Option<HashSet<String>> = ids.as_ref().map(|v| {
        v.iter().map(|id| g.resolve_id(id).to_string()).collect()
    });
    let mut out: Vec<PendingPlaylist> = g
        .playlists
        .iter()
        .filter(|(k, p)| {
            let pid = g.resolve_id(&p.playlist_id);
            p.title == SHORTS_LIST || resolved_ids.as_ref().is_none_or(|set| set.contains(k.as_str()) || set.contains(pid))
        })
        .filter_map(|(k, p)| {
            let count = p.plan().len();
            let id = g.resolve_id(k).to_string();
            (count > 0).then(|| PendingPlaylist { id, title: p.title.clone(), count, deleting: p.deleted })
        })
        .collect();
    // 退避先を先頭にする。追加に失敗すると反映はそこで止まるので、元のリストからの削除だけが進むことはない
    out.sort_by(|a, b| {
        (a.title != SHORTS_LIST)
            .cmp(&(b.title != SHORTS_LIST))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// 未反映の変更を、別日・次回起動時に回すために保存する（変更が無ければ保存ファイルを消す）。
fn save_deferred(g: &Inner) {
    let playlists: Vec<Playlist> = g.playlists.values().filter(|p| !p.plan().is_empty()).cloned().collect();
    let ids: HashSet<String> = playlists.iter().map(|p| g.resolve_id(&p.playlist_id).to_string()).collect();
    let summaries = g.summaries.iter().filter(|s| ids.contains(g.resolve_id(&s.id))).cloned().collect();
    quota::save_deferred(&quota::Deferred { playlists, summaries, next_local: g.next_local, next_item: g.next_item });
}

/// エラー表示用の操作名。
fn op_label(op: &Op) -> String {
    match op {
        Op::CreatePlaylist => "リストの作成".into(),
        Op::DeletePlaylist => "リストの削除".into(),
        Op::Delete { item_id } => format!("動画の削除（{item_id}）"),
        Op::Insert { video_id, position, .. } => format!("動画の追加（動画 {video_id} / 位置 {position}）"),
        Op::Move { video_id, position, .. } => format!("動画の位置変更（動画 {video_id} / 位置 {position}）"),
    }
}

async fn exec_op(client: &Client, op: &Op, remote: &Option<String>, title: &str, appended: &mut bool) -> Result<Option<String>, String> {
    const NOT_CREATED: &str = "リストがまだ YouTube に作成されていません";
    match op {
        Op::CreatePlaylist => client.create_playlist(title).await.map(Some),
        Op::DeletePlaylist => match remote {
            Some(rid) => match client.delete_playlist(rid).await {
                // すでに無い、または自分のリストではない（他人のリストを一覧へ追加していた）場合は、一覧から外すだけにする
                Err(e) if e.contains("404") || e.contains("403") => Ok(None),
                r => r.map(|_| None),
            },
            None => Ok(None),
        },
        Op::Delete { item_id } => match client.delete_item(remote.as_deref().unwrap_or_default(), item_id).await {
            Err(e) if e.contains("404") => Ok(None),
            r => r.map(|_| None),
        },
        Op::Insert { video_id, position, .. } => match remote {
            Some(rid) => {
                let mut retry = 0;
                loop {
                    match client.insert_item(rid, video_id, Some(*position)).await {
                        // 位置を受け付けないリスト（並び順が「手動」でない等）は、末尾に追加する
                        Err(e) if e.contains("400") => {
                            *appended = true;
                            break client.insert_item(rid, video_id, None).await.map(Some);
                        }
                        // 新規リスト作成直後のレプリケーション遅延対策（YouTube API の結果整合性により数秒間 404 が返る場合がある）
                        // ただし動画自体が存在しないことが明示されている場合はリトライせず即時終了
                        Err(e) if e.contains("404") && !e.to_lowercase().contains("video") && retry < 3 => {
                            retry += 1;
                            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                            continue;
                        }
                        r => break r.map(Some),
                    }
                }
            }
            None => Err(NOT_CREATED.into()),
        },
        Op::Move { item_id, video_id, position } => match remote {
            Some(rid) => client.move_item(rid, item_id, video_id, *position).await.map(|_| None),
            None => Err(NOT_CREATED.into()),
        },
    }
}

fn credentials_status_now() -> CredentialsStatus {
    CredentialsStatus {
        configured: youtube::credentials_configured(),
        embedded: youtube::using_embedded(),
        dir: youtube::storage_dir().display().to_string(),
    }
}

impl Library {
    /// 保存済みの内容（cache.json と、別日に回した変更）を読み込んで開く。通信はしない。
    pub fn open(sink: EventSink) -> Self {
        let mut inner = Inner::default();
        if let Some(d) = quota::load_cache() {
            restore(&mut inner, d);
        }
        if let Some(d) = quota::load_deferred() {
            restore(&mut inner, d);
        }
        Library(Arc::new(Shared {
            state: Mutex::new(inner),
            conn: Mutex::new(()),
            save_pending: AtomicBool::new(false),
            push_running: AtomicBool::new(false),
            push_cancel: AtomicBool::new(false),
            sink,
            web: Default::default(),
            evacuation: Mutex::new(()),
        }))
    }

    fn web(&self) -> Option<Arc<dyn WebBackend>> {
        self.0.web.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// API の上限を数える。API を使わない方式では何もしない。
    fn charge(&self, units: u32) {
        if self.web().is_none() {
            quota::add(units);
        }
    }

    /// 次の1件が今日の上限を超えるか。
    fn out_of_quota(&self) -> bool {
        self.web().is_none() && quota::remaining() < quota::OP_COST
    }

    /// 起動時の設定。取得済みの内容は、この方式で取得したものとして扱う。
    pub fn use_backend(&self, web: Option<Arc<dyn WebBackend>>) {
        *self.0.web.lock().unwrap_or_else(|e| e.into_inner()) = web;
    }

    /// 方式の切り替え。項目の ID の形が違うので、未反映の変更があれば断り、取得済みの内容は捨てる。
    pub async fn switch_backend(&self, web: Option<Arc<dyn WebBackend>>) -> Result<(), String> {
        if self.0.push_running.load(Ordering::SeqCst) {
            return Err("反映の実行中は切り替えられません".into());
        }
        {
            let mut g = self.0.state.lock().await;
            if !pending_lists(&g, &None).is_empty() {
                return Err("未反映の変更があります。反映するか元に戻してから切り替えてください".into());
            }
            g.playlists.retain(|_, p| p.remote_id.is_none() || p.deleted);
        }
        self.use_backend(web);
        self.save_now().await;
        Ok(())
    }

    async fn client(&self) -> Result<Client, String> {
        if let Some(web) = self.web() {
            return Ok(Client::Web(web));
        }
        let _serial = self.0.conn.lock().await;
        let existing = self.0.state.lock().await.client.clone();
        if let Some(c) = existing {
            return Ok(Client::Api(c));
        }
        let c = YouTube::connect().await?;
        self.0.state.lock().await.client = Some(c.clone());
        Ok(Client::Api(c))
    }

    fn emit(&self, event: Event) {
        (self.0.sink)(event)
    }

    fn progress(&self, state: &'static str, done: usize, total: usize, message: String, resume_at: i64) {
        self.emit(Event::Push(PushProgress { state, done, total, message, resume_at }));
    }

    fn notify(&self, playlist_id: &str) {
        self.emit(Event::PlaylistChanged(playlist_id.to_string()));
        self.schedule_save();
    }

    /// 取得済みの内容を cache.json に保存する（短時間の連続変更はまとめて1回）。
    fn schedule_save(&self) {
        if self.0.save_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let lib = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            lib.0.save_pending.store(false, Ordering::SeqCst);
            lib.save_now().await;
        });
    }

    /// すぐに保存する（終了前に呼ぶ）。
    pub async fn save_now(&self) {
        #[derive(Serialize)]
        struct Snapshot<'a> {
            playlists: Vec<&'a Playlist>,
            summaries: &'a [PlaylistSummary],
            next_local: u32,
            next_item: u32,
        }
        let json = {
            let g = self.0.state.lock().await;
            // 持ち越し分も今の内容にそろえる。古いままだと、次回起動時に取り消した変更が戻る。
            save_deferred(&g);
            serde_json::to_string(&Snapshot {
                playlists: g.playlists.values().collect(),
                summaries: &g.summaries,
                next_local: g.next_local,
                next_item: g.next_item,
            })
        };
        if let Ok(j) = json {
            quota::save_cache_json(&j);
        }
    }

    /// 自分のプレイリスト一覧を取得（playlists.list: 1ユニット/50件）。手動追加分は保持する。
    pub async fn list_my_playlists(&self) -> Result<Vec<PlaylistSummary>, String> {
        let c = self.client().await?;
        let mine = c.my_playlists().await?; // 通信中は共有状態をロックしない
        let mut g = self.0.state.lock().await;
        for s in mine {
            let rid = g.resolve_id(&s.id).to_string();
            if g.playlists.get(&rid).is_some_and(|p| p.deleted) {
                continue; // 削除を Push するまで、一覧には出さない
            }
            g.upsert_summary(s);
        }
        g.cleanup_duplicate_summaries();
        let out = g.list_summaries();
        drop(g);
        self.schedule_save();
        Ok(out)
    }

    /// URL または ID でプレイリストを一覧へ追加。
    pub async fn add_playlist(&self, playlist_input: String,
    ) -> Result<Vec<PlaylistSummary>, String> {
        let id = youtube::parse_playlist_id(&playlist_input);
        let c = self.client().await?;
        let s = c.playlist_summary(&id).await?;
        let mut g = self.0.state.lock().await;
        if g.playlists.get(&s.id).is_some_and(|p| p.deleted) {
            g.playlists.remove(&s.id); // 削除の予約を取り消す（内容は必要になったとき取得し直す）
        }
        g.upsert_summary(s);
        let out = g.list_summaries();
        drop(g);
        self.schedule_save();
        Ok(out)
    }

    /// チャンネルURLやハンドル名からチャンネル情報および公開再生リスト一覧を取得する。
    pub async fn fetch_channel_playlists(&self, channel_input: String,
    ) -> Result<youtube::ChannelPlaylistsResult, String> {
        let c = self.client().await?;
        let res = c.channel_playlists(&channel_input).await?;
        let cost = 1 + ((res.playlists.len() + 49) / 50).max(1) as u32;
        self.charge(cost);
        Ok(res)
    }

    /// 複数のプレイリストを一括で一覧へ追加する。
    pub async fn add_playlists(&self, playlist_ids: Vec<String>,
    ) -> Result<Vec<PlaylistSummary>, String> {
        let c = self.client().await?;
        let mut g = self.0.state.lock().await;
        for id in playlist_ids {
            if let Ok(s) = c.playlist_summary(&id).await {
                if g.playlists.get(&s.id).is_some_and(|p| p.deleted) {
                    g.playlists.remove(&s.id);
                }
                g.upsert_summary(s);
            }
        }
        let out = g.list_summaries();
        drop(g);
        self.schedule_save();
        Ok(out)
    }

    /// 一覧でのリストの並び順を変える（通信なし）。target_id の before/after、または before の直前へ。並びは cache.json に保存される。
    pub async fn move_summary(&self, from_id: Option<String>,
        playlist_id: Option<String>,
        target_id: Option<String>,
        before: Option<String>,
        position: Option<String>,
    ) -> Result<Vec<PlaylistSummary>, String> {
        let out = {
            let mut g = self.0.state.lock().await;
            let fid = from_id.or(playlist_id).unwrap_or_default();
            let pos = position.as_deref().or(Some("before"));
            let tid = target_id.as_deref().or(before.as_deref());
            g.move_summary(&fid, tid, pos);
            g.list_summaries()
        };
        self.schedule_save();
        Ok(out)
    }

    /// 通信なしで、現在の一覧（編集中の件数・新規リストを含む）を返す。
    pub async fn list_summaries(&self) -> Result<Vec<PlaylistSummary>, String> {
        Ok(self.0.state.lock().await.list_summaries())
    }

    /// 新しいリストを手元に作る（YouTube への作成は Push のとき。非公開で作成される）。
    pub async fn create_playlist(&self, title: String) -> Result<Vec<PlaylistSummary>, String> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err("リスト名を入力してください".into());
        }
        if title.chars().count() > 150 {
            return Err("リスト名は150文字以内にしてください".into());
        }
        let (id, list) = {
            let mut g = self.0.state.lock().await;
            let id = g.next_local_id();
            g.playlists.insert(id.clone(), Playlist::new_local(id.clone(), title.clone()));
            g.summaries.push(PlaylistSummary {
                id: id.clone(),
                title,
                item_count: 0,
                is_new: true,
                total_duration_secs: 0,
                total_duration: String::new(),
            });
            (id, g.list_summaries())
        };
        self.notify(&id);
        Ok(list)
    }

    /// 動画の保存先リストを変更する（add に入れ、remove から外す）。反映は Push のとき。
    /// 外すときは、そのリスト内の同じ動画をすべて取り除く。対象のリストは取得済みである必要がある。
    pub async fn set_video_playlists(&self, video: VideoInfo,
        add: Vec<String>,
        remove: Vec<String>,
    ) -> Result<(), String> {
        let mut changed = Vec::new();
        {
            let mut g = self.0.state.lock().await;
            for id in &remove {
                if let Some(p) = g.playlists.get_mut(id) {
                    if p.remove_video(&video.video_id) > 0 {
                        changed.push(id.clone());
                    }
                }
            }
            for id in &add {
                let new_id = g.next_item_id();
                let p = g.playlists.get_mut(id).ok_or("プレイリストが読み込まれていません")?;
                if !p.contains_video(&video.video_id) {
                    p.add_video(video.clone(), new_id, None);
                    changed.push(id.clone());
                }
            }
        }
        for id in changed {
            self.notify(&id);
        }
        Ok(())
    }

    /// 別のリストの動画を、target リストの末尾へまとめてコピーする（元のリストは変わらない）。
    /// すでに target に入っている動画（同じ動画ID）はスキップする。反映は Push のとき。
    /// sources は取得済みである必要がある。
    pub async fn import_playlists(&self, target: String,
        sources: Vec<String>,
    ) -> Result<ImportResult, String> {
        let (added, skipped) = {
            let mut g = self.0.state.lock().await;
            if !g.playlists.contains_key(&target) {
                return Err("取り込み先のリストが読み込まれていません".into());
            }
            let mut videos: Vec<VideoInfo> = Vec::new();
            for id in sources.iter().filter(|id| **id != target) {
                let p = g.playlists.get(id).ok_or("取り込み元のリストが読み込まれていません")?;
                videos.extend(p.items.iter().map(|i| VideoInfo {
                    video_id: i.video_id.clone(),
                    title: i.title.clone(),
                    thumbnail_url: i.thumbnail_url.clone(),
                    channel: i.channel.clone(),
                    channel_url: String::new(),
                    duration_secs: i.duration_secs,
                    duration: i.duration.clone(),
                }));
            }
            let (mut added, mut skipped) = (0usize, 0usize);
            for v in videos {
                let new_id = g.next_item_id();
                let t = g.playlists.get_mut(&target).ok_or("取り込み先のリストが読み込まれていません")?;
                if t.contains_video(&v.video_id) {
                    skipped += 1;
                } else {
                    t.add_video(v, new_id, None);
                    added += 1;
                }
            }
            (added, skipped)
        };
        self.notify(&target);
        Ok(ImportResult { added, skipped })
    }

    /// 公開リストの URL / ID から全動画を取得して返す（一覧には追加しない）。取得は playlistItems.list（1ユニット/50件）。
    /// 取得した内容は copy_peeked のために保持する。
    pub async fn peek_public_playlist(&self, playlist_input: String) -> Result<PeekResult, String> {
        let src_id = youtube::parse_playlist_id(&playlist_input);
        let c = self.client().await?;
        let summary = c.playlist_summary(&src_id).await?;
        let mut src = c.fetch_playlist(&src_id, &summary.title).await?;
        src.remove_shorts(); // 通信中は共有状態をロックしない
        let out = PeekResult {
            title: summary.title.clone(),
            items: src
                .items
                .iter()
                .map(|i| PeekItem { video_id: i.video_id.clone(), title: i.title.clone(), channel: i.channel.clone() })
                .collect(),
        };
        self.0.state.lock().await.peek = Some(src);
        Ok(out)
    }

    /// peek_public_playlist で開いたリストのうち、選んだ動画（video_ids。元の並び順を保つ）を自分のリストへコピーする。
    /// target が None なら、title の新規リスト（Push で非公開リストとして作成）を手元に作る。Some なら、そのリストの末尾に追加する。
    pub async fn copy_peeked(&self, video_ids: Vec<String>,
        target: Option<String>,
        title: String,
    ) -> Result<CopyResult, String> {
        let chosen: HashSet<String> = video_ids.into_iter().collect();
        let (id, title, added, skipped) = {
            let mut g = self.0.state.lock().await;
            let src = g.peek.clone().ok_or("コピー元のリストが開かれていません")?;
            let (id, title, mut pl, is_new) = match &target {
                Some(t) => {
                    let p = g.playlists.remove(t).ok_or("コピー先のリストが読み込まれていません")?;
                    (t.clone(), p.title.clone(), p, false)
                }
                None => {
                    let title: String = title.trim().chars().take(150).collect();
                    if title.is_empty() {
                        return Err("リスト名を入力してください".into());
                    }
                    let id = g.next_local_id();
                    (id.clone(), title.clone(), Playlist::new_local(id, title), true)
                }
            };
            let (mut added, mut skipped) = (0usize, 0usize);
            for i in src.items.iter().filter(|i| chosen.contains(&i.video_id)) {
                if pl.contains_video(&i.video_id) {
                    skipped += 1;
                    continue;
                }
                let new_id = g.next_item_id();
                pl.add_video(
                    VideoInfo {
                        video_id: i.video_id.clone(),
                        title: i.title.clone(),
                        thumbnail_url: i.thumbnail_url.clone(),
                        channel: i.channel.clone(),
                        channel_url: String::new(),
                        duration_secs: i.duration_secs,
                        duration: i.duration.clone(),
                    },
                    new_id,
                    None,
                );
                added += 1;
            }
            let total_items = pl.items.len();
            let total_secs = pl.total_duration_secs();
            let dur_str = pl.total_duration();
            g.playlists.insert(id.clone(), pl);
            if is_new {
                g.summaries.push(PlaylistSummary {
                    id: id.clone(),
                    title: title.clone(),
                    item_count: added,
                    is_new: true,
                    total_duration_secs: total_secs,
                    total_duration: dur_str,
                });
            } else if let Some(s) = g.summaries.iter_mut().find(|s| s.id == id) {
                s.item_count = total_items;
                s.total_duration_secs = total_secs;
                s.total_duration = dur_str;
            }
            (id, title, added, skipped)
        };
        self.schedule_save();
        self.notify(&id);
        Ok(CopyResult { id, title, added, skipped })
    }

    /// 動画1本の情報（タイトル・サムネイル）を oEmbed で取得する。API のクォータは消費せず、ログインも不要。
    pub async fn video_info(&self, video_id: String) -> Result<VideoInfo, String> {
        youtube::fetch_oembed(&video_id).await
    }

    /// 動画IDから、その動画のチャンネルIDまたはチャンネルURLを取得する。
    pub async fn get_video_channel(&self, video_id: String,
    ) -> Result<String, String> {
        if let Ok(info) = youtube::fetch_oembed(&video_id).await {
            if !info.channel_url.trim().is_empty() {
                return Ok(info.channel_url);
            }
        }
        let c = self.client().await?;
        let ch = c.video_channel(&video_id).await?;
        self.charge(1);
        Ok(ch)
    }

    /// 選んだ動画を、複数のリストへコピーする。反映は Push のとき。
    pub async fn copy_items(&self, playlist_id: String,
        item_ids: Vec<String>,
        targets: Vec<String>,
    ) -> Result<Vec<CopyCount>, String> {
        let out = {
            let mut g = self.0.state.lock().await;
            let videos = selection(&g, &playlist_id, &item_ids)?;
            copy_into(&mut g, &videos, &targets)?
        };
        for c in out.iter().filter(|c| c.added > 0) {
            self.notify(&c.id);
        }
        Ok(out)
    }

    /// 外部で集めた動画（公開の再生リストなど）を、複数のリストの末尾へ追加する。同じ動画は飛ばす。
    pub async fn add_videos(&self, videos: Vec<VideoInfo>, targets: Vec<String>) -> Result<Vec<CopyCount>, String> {
        let out = {
            let mut g = self.0.state.lock().await;
            copy_into(&mut g, &videos, &targets)?
        };
        for c in out.iter().filter(|c| c.added > 0) {
            self.notify(&c.id);
        }
        Ok(out)
    }

    pub async fn clip_copy(&self, playlist_id: String, item_ids: Vec<String>) -> Result<usize, String> {
        let mut g = self.0.state.lock().await;
        let videos = selection(&g, &playlist_id, &item_ids)?;
        let n = videos.len();
        g.clipboard = videos;
        Ok(n)
    }

    pub async fn clip_count(&self) -> Result<usize, String> {
        Ok(self.0.state.lock().await.clipboard.len())
    }

    pub async fn clip_paste(&self, target: String) -> Result<Vec<CopyCount>, String> {
        let out = {
            let mut g = self.0.state.lock().await;
            if g.clipboard.is_empty() {
                return Err("コピーした動画がありません".into());
            }
            let videos = g.clipboard.clone();
            copy_into(&mut g, &videos, &[target])?
        };
        for c in out.iter().filter(|c| c.added > 0) {
            self.notify(&c.id);
        }
        Ok(out)
    }

    /// ウィンドウ間ドラッグの開始: 移動元を覚えておく（ドロップ側のウィンドウが move_between で使う）。
    pub async fn drag_begin(&self, playlist_id: String, item_ids: Vec<String>) -> Result<(), String> {
        self.0.state.lock().await.drag = Some((playlist_id, item_ids));
        Ok(())
    }

    /// 別ウィンドウのリストへ動画を移す（元のリストからは取り除く）。反映は Push のとき。
    pub async fn move_between(&self, to_playlist: String,
        to_index: usize,
    ) -> Result<Playlist, String> {
        let (from, out) = {
            let mut g = self.0.state.lock().await;
            let (from, item_ids) = g.drag.take().ok_or("移動元の情報がありません。もう一度ドラッグしてください")?;
            if from == to_playlist {
                return Err("同じリスト内の移動は、ウィンドウ内でドラッグしてください".into());
            }
            if !g.playlists.contains_key(&from) || !g.playlists.contains_key(&to_playlist) {
                return Err("プレイリストが読み込まれていません".into());
            }
            // 元のリストでの並び順を保ったまま、すべて取り出す
            let order: Vec<String> = g.playlists[&from]
                .items
                .iter()
                .filter(|i| item_ids.contains(&i.playlist_item_id))
                .map(|i| i.playlist_item_id.clone())
                .collect();
            if order.is_empty() {
                return Err("移動する動画が見つかりません".into());
            }
            let mut moved = Vec::new();
            for id in &order {
                if let Some(item) = g.playlists.get_mut(&from).and_then(|p| p.take_item(id)) {
                    moved.push(item);
                }
            }
            for (k, item) in moved.into_iter().enumerate() {
                let new_id = g.next_item_id();
                let target = g.playlists.get_mut(&to_playlist).ok_or("プレイリストが読み込まれていません")?;
                target.add_video(
                    VideoInfo {
                        video_id: item.video_id,
                        title: item.title,
                        thumbnail_url: item.thumbnail_url,
                        channel: item.channel,
                        channel_url: String::new(),
                        duration_secs: item.duration_secs,
                        duration: item.duration,
                    },
                    new_id,
                    Some(to_index + k),
                );
            }
            let out = g.playlists[&to_playlist].clone();
            (from, out)
        };
        self.notify(&from);
        self.notify(&to_playlist);
        Ok(out)
    }

    /// 動画一覧を返す。未取得なら playlistItems.list で取得（1ユニット/50件）、取得済みならキャッシュ。
    /// 動画一覧を返す。未取得なら playlistItems.list で取得（1ユニット/50件）、取得済みならキャッシュ。
    /// リストを開いた際に再生時間を取得し、ショート動画（60秒以下）は削除する。
    pub async fn get_playlist(&self, playlist_id: String) -> Result<Playlist, String> {
        let loaded = self.load_playlist(playlist_id).await?;
        // 退避できなければ、そのまま表示して次の機会にやり直す（反映の前にも必ず行う）
        if self.evacuate_shorts(&loaded.playlist_id).await.unwrap_or(0) == 0 {
            return Ok(loaded);
        }
        let g = self.0.state.lock().await;
        Ok(g.playlists.get(g.resolve_id(&loaded.playlist_id)).cloned().unwrap_or(loaded))
    }

    /// ショート動画を「ショート退避」へ写してから、元のリストから外す。外した本数を返す。
    /// 反映（Push）すると、YouTube 上でも移る。
    async fn evacuate_shorts(&self, playlist_id: &str) -> Result<usize, String> {
        let _serial = self.0.evacuation.lock().await;
        let (id, found, videos) = {
            let g = self.0.state.lock().await;
            let id = g.resolve_id(playlist_id).to_string();
            let Some(p) = g.playlists.get(&id) else { return Ok(0) };
            // 高く評価した動画などの特別なリスト（PL で始まらないもの）は触らない
            if p.deleted || p.title == SHORTS_LIST || p.remote_id.as_ref().is_some_and(|r| !r.starts_with("PL")) {
                return Ok(0);
            }
            let held: HashSet<&str> = g
                .playlists
                .values()
                .filter(|h| h.title == SHORTS_LIST && !h.deleted)
                .flat_map(|h| h.items.iter().map(|i| i.video_id.as_str()))
                .collect();
            let shorts = p.shorts();
            let found = shorts.iter().filter(|s| p.items.iter().any(|i| i.playlist_item_id == s.playlist_item_id)).count();
            let videos: Vec<VideoInfo> = shorts
                .into_iter()
                .filter(|s| !held.contains(s.video_id.as_str()))
                .map(|s| VideoInfo {
                    video_id: s.video_id.clone(),
                    title: s.title.clone(),
                    thumbnail_url: s.thumbnail_url.clone(),
                    channel: s.channel.clone(),
                    duration_secs: s.duration_secs,
                    duration: s.duration.clone(),
                    ..Default::default()
                })
                .collect();
            (id, found, videos)
        };
        if found == 0 && videos.is_empty() {
            return Ok(0);
        }
        if !videos.is_empty() {
            let holding = self.shorts_list().await?;
            self.add_videos(videos, vec![holding]).await?;
        }
        if found == 0 {
            return Ok(0);
        }
        let mut g = self.0.state.lock().await;
        let Some(p) = g.playlists.get_mut(&id) else { return Ok(0) };
        let removed = p.remove_shorts();
        let (len, secs) = (p.items.len(), p.total_duration_secs());
        if let Some(s) = g.summaries.iter_mut().find(|s| s.id == id) {
            s.item_count = len;
            s.total_duration_secs = secs;
            s.total_duration = crate::model::format_duration(secs);
        }
        drop(g);
        self.notify(&id);
        Ok(removed)
    }

    /// 退避先のリスト（無ければ作る）。内容を読み込んだ状態にして ID を返す。
    async fn shorts_list(&self) -> Result<String, String> {
        let (cached, listed) = {
            let g = self.0.state.lock().await;
            let cached = g.playlists.iter().find(|(_, p)| p.title == SHORTS_LIST && !p.deleted).map(|(k, _)| k.clone());
            let listed = g
                .summaries
                .iter()
                .find(|s| s.title == SHORTS_LIST && !g.playlists.get(&s.id).is_some_and(|p| p.deleted))
                .map(|s| s.id.clone());
            (cached, listed)
        };
        if let Some(id) = cached {
            return Ok(id);
        }
        if let Some(id) = listed {
            self.load_playlist(id.clone()).await?;
            return Ok(id);
        }
        self.create_playlist(SHORTS_LIST.to_string()).await?;
        let g = self.0.state.lock().await;
        g.playlists
            .iter()
            .find(|(_, p)| p.title == SHORTS_LIST && !p.deleted)
            .map(|(k, _)| k.clone())
            .ok_or_else(|| "退避先のリストを作れませんでした".to_string())
    }

    /// 取得済みのすべてのリストを退避する。反映の前に呼び、ショート動画が削除だけされないようにする。
    async fn evacuate_all(&self) -> Result<usize, String> {
        let ids: Vec<String> = self.0.state.lock().await.playlists.keys().cloned().collect();
        let mut total = 0;
        for id in ids {
            total += self.evacuate_shorts(&id).await?;
        }
        Ok(total)
    }

    async fn load_playlist(&self, playlist_id: String) -> Result<Playlist, String> {
        let playlist_id = {
            let g = self.0.state.lock().await;
            g.resolve_id(&playlist_id).to_string()
        };
        let (cached, title) = {
            let g = self.0.state.lock().await;
            let title = g.summaries
                .iter()
                .find(|s| s.id == playlist_id)
                .map(|s| s.title.clone())
                .unwrap_or_default();
            (g.playlists.get(&playlist_id).cloned(), title)
        };

        if let Some(mut pl) = cached {
            let missing_ids: Vec<String> = pl.items.iter()
                .filter(|it| it.duration_secs == 0 && !it.video_id.is_empty())
                .map(|it| it.video_id.clone())
                .collect();

            let mut changed = false;
            if !missing_ids.is_empty() {
                if let Ok(c) = self.client().await {
                    if let Ok(durations) = c.fetch_video_durations(&missing_ids).await {
                        if pl.update_durations(&durations) {
                            changed = true;
                        }
                    }
                }
            }

            let total_secs = pl.total_duration_secs();
            {
                let mut g = self.0.state.lock().await;
                if let Some(s) = g.summaries.iter_mut().find(|s| s.id == playlist_id) {
                    if s.total_duration_secs == 0 && total_secs > 0 {
                        s.total_duration_secs = total_secs;
                        s.total_duration = pl.total_duration();
                        changed = true;
                    }
                }
            }

            if changed {
                let mut g = self.0.state.lock().await;
                g.playlists.insert(playlist_id.clone(), pl.clone());
                if let Some(s) = g.summaries.iter_mut().find(|s| s.id == playlist_id) {
                    s.item_count = pl.items.len();
                    let secs = pl.total_duration_secs();
                    s.total_duration_secs = secs;
                    s.total_duration = pl.total_duration();
                }
                drop(g);
                self.schedule_save();
                self.notify(&playlist_id);
            }
            return Ok(pl);
        }

        let c = self.client().await?;
        let pl = c.fetch_playlist(&playlist_id, &title).await?; // 通信中は共有状態をロックしない
        let mut g = self.0.state.lock().await;
        if let Some(s) = g.summaries.iter_mut().find(|s| s.id == playlist_id) {
            s.item_count = pl.items.len();
            let secs = pl.total_duration_secs();
            s.total_duration_secs = secs;
            s.total_duration = pl.total_duration();
        }
        let out = g.playlists.entry(playlist_id.clone()).or_insert(pl).clone();
        drop(g);
        self.schedule_save();
        self.notify(&playlist_id);
        Ok(out)
    }

    /// ショート動画を「ショート退避」へ移す。playlist_id が None なら取得済みの全リスト。移した本数を返す。
    pub async fn remove_shorts(&self, playlist_id: Option<String>) -> Result<usize, String> {
        match playlist_id {
            Some(id) => self.evacuate_shorts(&id).await,
            None => self.evacuate_all().await,
        }
    }

    /// YouTube から最新を取得し直す（手元の未反映の変更は破棄される）。手元だけの新規リストは対象外。
    pub async fn refresh_playlist(&self, playlist_id: String) -> Result<Playlist, String> {
        let playlist_id = {
            let g = self.0.state.lock().await;
            g.resolve_id(&playlist_id).to_string()
        };
        let (remote, title) = {
            let g = self.0.state.lock().await;
            let title = g.summaries.iter().find(|s| s.id == playlist_id).map(|s| s.title.clone()).unwrap_or_default();
            match g.playlists.get(&playlist_id) {
                Some(p) if p.remote_id.is_none() => return Err("まだ YouTube に作成されていない新規リストは、取得し直せません".into()),
                Some(p) => (p.remote_id.clone().unwrap_or_default(), p.title.clone()),
                None => (playlist_id.clone(), title),
            }
        };
        let c = self.client().await?;
        let pl = c.fetch_playlist(&remote, &title).await?; // 通信中は共有状態をロックしない
        self.0.state.lock().await.playlists.insert(playlist_id.clone(), pl);
        self.notify(&playlist_id);
        self.get_playlist(playlist_id).await
    }

    async fn edit(&self, playlist_id: &str,
        op: impl FnOnce(&mut Playlist) -> Result<(), String>,
    ) -> Result<Playlist, String> {
        let mut g = self.0.state.lock().await;
        let resolved = g.resolve_id(playlist_id).to_string();
        let p = g
            .playlists
            .get_mut(&resolved)
            .ok_or("プレイリストが読み込まれていません")?;
        op(p)?;
        let out = p.clone();
        self.notify(&resolved);
        Ok(out)
    }

    pub async fn sort_title(&self, playlist_id: String, descending: bool) -> Result<Playlist, String> {
        self.edit(&playlist_id, |p| Ok(p.sort_by_title(descending))).await
    }

    pub async fn sort_items(&self, playlist_id: String, key: String, descending: bool) -> Result<Playlist, String> {
        self.edit(&playlist_id, |p| Ok(p.sort_by(&key, descending))).await
    }

    pub async fn shuffle(&self, playlist_id: String) -> Result<Playlist, String> {
        self.edit(&playlist_id, |p| Ok(p.shuffle())).await
    }

    pub async fn move_item(&self, playlist_id: String,
        from_index: usize,
        to_index: usize,
    ) -> Result<Playlist, String> {
        self.edit(&playlist_id, |p| p.move_item(from_index, to_index)).await
    }

    /// リストから動画を取り除く（YouTube からの削除は Push のとき。「元に戻す」で復活できる）。
    pub async fn remove_items(&self, playlist_id: String, item_ids: Vec<String>) -> Result<Playlist, String> {
        self.edit(&playlist_id, |p| {
            for id in &item_ids {
                p.take_item(id);
            }
            Ok(())
        })
        .await
    }

    pub async fn reset(&self, playlist_id: String) -> Result<Playlist, String> {
        self.edit(&playlist_id, |p| Ok(p.reset())).await
    }

    /// プレイリスト内の重複動画（同じ video_id）を削除する。playlist_id が None の場合はすべてのプレイリストを対象にする。
    pub async fn dedup_playlist(&self, playlist_id: Option<String>) -> Result<DedupOutcome, String> {
        let mut total_removed = 0;
        let mut target_playlist = None;

        if let Some(pid) = playlist_id {
            let pl = self.edit(&pid, |p| {
                total_removed = p.dedup();
                Ok(())
            }).await?;
            target_playlist = Some(pl);
        } else {
            let pids: Vec<String> = {
                let g = self.0.state.lock().await;
                g.playlists.keys().cloned().collect()
            };
            for pid in pids {
                let _ = self.edit(&pid, |p| {
                    total_removed += p.dedup();
                    Ok(())
                }).await;
            }
        }
        Ok(DedupOutcome { playlist: target_playlist, removed_count: total_removed })
    }

    /// 重複動画を検出してグループ化して返す。playlist_id が None の場合は全プレイリストを対象にする。
    pub async fn find_duplicates(&self, playlist_id: Option<String>) -> Result<Vec<model::DuplicateGroup>, String> {
        let g = self.0.state.lock().await;
        let mut groups = Vec::new();
        if let Some(pid) = playlist_id {
            let rid = g.resolve_id(&pid);
            if let Some(p) = g.playlists.get(rid) {
                groups.extend(p.find_duplicates());
            }
        } else {
            for s in &g.summaries {
                let rid = g.resolve_id(&s.id);
                if let Some(p) = g.playlists.get(rid) {
                    groups.extend(p.find_duplicates());
                }
            }
        }
        Ok(groups)
    }

    /// 指定された複数のプレイリスト同士（または全プレイリスト間）を比較し、共通して含まれる重複動画を抽出する。
    /// playlist_ids が空の場合は全プレイリストを比較対象とする。
    pub async fn compare_duplicates(&self, playlist_ids: Vec<String>,
    ) -> Result<Vec<model::DuplicateGroup>, String> {
        let g = self.0.state.lock().await;
        let target_ids: Vec<String> = if playlist_ids.is_empty() {
            g.summaries.iter().map(|s| g.resolve_id(&s.id).to_string()).collect()
        } else {
            playlist_ids.iter().map(|id| g.resolve_id(id).to_string()).collect()
        };

        let mut pls = Vec::new();
        for pid in &target_ids {
            if let Some(p) = g.playlists.get(pid) {
                pls.push(p);
            }
        }
        Ok(model::find_cross_duplicates(&pls))
    }

    /// 選択された重複動画を削除する。削除した合計件数を返す。
    pub async fn remove_selected_duplicates(&self, targets: Vec<DeleteTarget>,
    ) -> Result<usize, String> {
        let mut total_removed = 0;
        for t in targets {
            if t.playlist_item_ids.is_empty() {
                continue;
            }
            let _ = self.edit(&t.playlist_id, |p| {
                for id in &t.playlist_item_ids {
                    if p.take_item(id).is_some() {
                        total_removed += 1;
                    }
                }
                Ok(())
            }).await;
        }
        Ok(total_removed)
    }

    pub async fn pending_count(&self, playlist_id: String) -> Result<usize, String> {
        let g = self.0.state.lock().await;
        let rid = g.resolve_id(&playlist_id);
        Ok(g.playlists.get(rid).map_or(0, |p| p.plan().len()))
    }

    /// YouTube へ未反映の変更があるプレイリストと、その更新件数（Push 対象）。
    pub async fn pending_summary(&self) -> Result<Vec<PendingPlaylist>, String> {
        Ok(pending_lists(&*self.0.state.lock().await, &None))
    }

    /// Push の前に、対象・件数・概算コスト・今日の残りクォータを返す（通信なし）。playlist_ids が None なら全リスト。
    pub async fn push_plan(&self, playlist_ids: Option<Vec<String>>) -> Result<PushPlan, String> {
        self.evacuate_all().await?;
        let lists = pending_lists(&*self.0.state.lock().await, &playlist_ids);
        let ops: usize = lists.iter().map(|p| p.count).sum();
        let api = self.web().is_none();
        let cost = if api { ops as u32 * quota::OP_COST } else { 0 };
        let used = quota::used_today();
        let remaining = quota::DAILY_LIMIT.saturating_sub(used);
        Ok(PushPlan {
            lists,
            ops,
            cost,
            limit: if api { quota::DAILY_LIMIT } else { 0 },
            used,
            remaining,
            fits: cost <= remaining,
            affordable_ops: if api { quota::affordable_ops() } else { ops },
            days_needed: if api { quota::days_needed(ops) } else { 1 },
            reset_in_secs: quota::secs_until_reset(quota::now_secs()),
            running: self.0.push_running.load(Ordering::SeqCst),
        })
    }

    /// クォータの回復（太平洋時間の0時）まで待つ。ウィンドウは最小化する。中止されたら false。
    async fn wait_for_reset(&self, done: usize, total: usize) -> bool {
        save_deferred(&*self.0.state.lock().await); // 待機中にアプリを閉じても、次回起動時に続きから行えるようにする
        let now = quota::now_secs();
        let resume_at = now + quota::secs_until_reset(now);
        self.progress("waiting", done, total, "今日の API 上限に達しました。回復まで待機します".into(), resume_at);
        while quota::remaining() < quota::OP_COST {
            if self.0.push_cancel.load(Ordering::SeqCst) {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        self.progress("running", done, total, String::new(), 0);
        true
    }

    /// mode: now（今すぐ全件）/ defer（今日の残り分だけ行い、残りは保存して次回起動時に）/ wait（上限に達したら回復まで待って最後まで）
    async fn push_inner(&self, ids: &Option<Vec<String>>, mode: &str, progress: &mut (usize, usize)) -> Result<&'static str, String> {
        self.evacuate_all().await?;
        let client = self.client().await?;
        progress.1 = pending_lists(&*self.0.state.lock().await, ids).iter().map(|p| p.count).sum();
        let mut touched: Vec<String> = Vec::new();
        let mut synced: Vec<String> = Vec::new();
        let outcome = loop {
            if self.0.push_cancel.load(Ordering::SeqCst) {
                break Ok("cancelled");
            }
            let next = {
                let g = self.0.state.lock().await;
                pending_lists(&g, ids).into_iter().find_map(|pl| {
                    let rid = g.resolve_id(&pl.id).to_string();
                    let p = g.playlists.get(&rid).or_else(|| g.playlists.get(&pl.id))?;
                    Some((rid, p.plan().into_iter().next()?, p.remote_id.clone(), p.title.clone()))
                })
            };
            let Some((mut pid, op, remote, title)) = next else { break Ok("done") };
            if mode != "now" && self.out_of_quota() {
                if mode == "defer" {
                    break Ok("deferred");
                }
                if !self.wait_for_reset(progress.0, progress.1).await {
                    break Ok("cancelled");
                }
                continue;
            }
            // 位置の変更の前に、YouTube 上の実際の並びを取得し直す（追加時に位置を指定できなかった場合や、並び順を「手動」に切り替えた場合に、
            // 手元の想定とずれているため）。リストごとに1回だけ
            if matches!(op, Op::Move { .. }) && remote.is_some() && !synced.contains(&pid) {
                synced.push(pid.clone());
                if let Ok(fresh) = client.fetch_playlist(remote.as_deref().unwrap_or_default(), &title).await {
                    self.charge(((fresh.items.len() + 49) / 50).max(1) as u32);
                    let server_ids: Vec<String> = fresh.items.iter().map(|i| i.playlist_item_id.clone()).collect();
                    {
                        let mut g = self.0.state.lock().await;
                        let rpid = g.resolve_id(&pid).to_string();
                        let key = if g.playlists.contains_key(&rpid) { rpid } else { pid.clone() };
                        if let Some(p) = g.playlists.get_mut(&key) {
                            p.set_server(server_ids);
                        }
                    }
                    progress.1 = pending_lists(&*self.0.state.lock().await, ids).iter().map(|p| p.count).sum::<usize>() + progress.0;
                    continue;
                }
            }
            let label = op_label(&op);
            let mut appended = false;
            let result = exec_op(&client, &op, &remote, &title, &mut appended).await;
            // 位置を指定できず末尾に追加した場合は、サーバー側の並びもそのとおりに記録する（以降の位置変更で整える）
            let op = match &op {
                Op::Insert { item_id, video_id, .. } if appended => Op::Insert { item_id: item_id.clone(), video_id: video_id.clone(), position: usize::MAX },
                _ => op,
            };
            match result {
                Ok(result_id) => {
                    self.charge(quota::OP_COST);
                    let mut g = self.0.state.lock().await;
                    if op == Op::DeletePlaylist {
                        let rpid = g.resolve_id(&pid).to_string();
                        g.playlists.remove(&rpid);
                        g.playlists.remove(&pid);
                        g.summaries.retain(|s| s.id != pid && s.id != rpid);
                    } else if op == Op::CreatePlaylist {
                        if let Some(new_rid) = result_id {
                            // 新しい YouTube プレイリストID に昇格（二重リスト生成を防止）
                            if let Some(mut p) = g.playlists.remove(&pid) {
                                p.playlist_id = new_rid.clone();
                                p.remote_id = Some(new_rid.clone());
                                p.refresh();
                                g.playlists.insert(new_rid.clone(), p);
                            }
                            if let Some(s) = g.summaries.iter_mut().find(|s| s.id == pid) {
                                s.id = new_rid.clone();
                                s.is_new = false;
                            }
                            g.id_aliases.insert(pid.clone(), new_rid.clone());

                            if let Some(pos) = touched.iter().position(|x| x == &pid) {
                                touched[pos] = new_rid.clone();
                            } else {
                                touched.push(new_rid.clone());
                            }

                            self.emit(Event::PlaylistIdChanged { old_id: pid.clone(), new_id: new_rid.clone() });
                            pid = new_rid;
                        }
                    } else {
                        let rpid = g.resolve_id(&pid).to_string();
                        let key = if g.playlists.contains_key(&rpid) { rpid } else { pid.clone() };
                        if let Some(p) = g.playlists.get_mut(&key) {
                            p.apply(&op, result_id);
                        }
                    }
                    if !touched.contains(&pid) {
                        touched.push(pid);
                    }
                    progress.0 += 1;
                    self.progress("running", progress.0, progress.1, String::new(), 0);
                }
                Err(e) if quota::is_quota_error(&e) && mode != "now" => quota::mark_exhausted(),
                // 他人の公開リストなど、YouTube 上で削除権限のないリストを一覧から削除した場合は、手元から破棄して完了扱いにする
                Err(e) if op == Op::DeletePlaylist && e.contains("403") => {
                    let mut g = self.0.state.lock().await;
                    g.playlists.remove(&pid);
                    g.summaries.retain(|s| s.id != pid);
                    progress.0 += 1;
                    self.progress("running", progress.0, progress.1, String::new(), 0);
                }
                // 404エラーが出た場合、自動的にプッシュリストから削除し次の項目に移る
                Err(e) if e.contains("404") => {
                    eprintln!("[push] 404 Not Found for op {:?} on playlist {}: {}", op, pid, e);
                    let mut g = self.0.state.lock().await;
                    let rpid = g.resolve_id(&pid).to_string();
                    let key = if g.playlists.contains_key(&rpid) { rpid } else { pid.clone() };

                    // プレイリスト自体が見つからない場合、またはリスト削除操作の場合
                    if e.contains("playlistNotFound") || op == Op::DeletePlaylist {
                        g.playlists.remove(&key);
                        g.playlists.remove(&pid);
                        g.summaries.retain(|s| s.id != pid && s.id != key);
                    } else {
                        // アイテム単位の操作（Insert, Move, Delete）で404の場合
                        if let Some(p) = g.playlists.get_mut(&key) {
                            match &op {
                                Op::Insert { item_id, .. } | Op::Move { item_id, .. } | Op::Delete { item_id } => {
                                    p.purge_item(item_id);
                                }
                                _ => {}
                            }
                        }
                    }
                    if !touched.contains(&pid) {
                        touched.push(pid);
                    }
                    progress.0 += 1;
                    self.progress("running", progress.0, progress.1, String::new(), 0);
                }
                Err(e) => {
                    let hint = if e.contains("403") && !quota::is_quota_error(&e) {
                        "\n\n【原因】このプレイリスト（または動画）の編集権限がありません（他人が作成した公開リストなど）。\nYouTube 側を変更できないため、ツリーで対象リストを右クリックして「YouTubeから最新を取得」を押して手元の未反映の変更を破棄するか、「一覧から削除」してください。"
                    } else if e.contains("400") && matches!(op, Op::Insert { .. } | Op::Move { .. }) {
                        "\nこのリストの並び順が「手動」になっていない可能性があります。YouTube でリストの並び順を「手動」にしてからやり直してください"
                    } else if e.contains("404") && matches!(op, Op::Insert { .. }) {
                        "\n【原因】追加しようとした動画が YouTube 上で削除または非公開になっている可能性があります。"
                    } else {
                        ""
                    };
                    break Err(format!("「{title}」で{}に失敗しました: {e}{hint}", label));
                }
            }
        };
        save_deferred(&*self.0.state.lock().await);
        for id in &touched {
            self.notify(id);
        }
        outcome
    }

    /// 手元の変更を YouTube へ反映する（リスト作成・動画の削除/追加・位置の変更。いずれも1件50ユニット）。
    /// バックグラウンドで実行し、進捗は push-progress イベントで通知する。
    /// 1操作ごとに結果をモデルへ反映するので、途中で止まっても状態は一貫し、続きから反映できる。通信中は共有状態をロックしない。
    pub async fn start_push(&self, playlist_ids: Option<Vec<String>>, mode: String) -> Result<(), String> {
        if !matches!(mode.as_str(), "now" | "defer" | "wait") {
            return Err("unknown mode".into());
        }
        if self.0.push_running.swap(true, Ordering::SeqCst) {
            return Err("すでに反映処理を実行中です".into());
        }
        self.0.push_cancel.store(false, Ordering::SeqCst);
        let lib = self.clone();
        tokio::spawn(async move {
            let mut progress = (0usize, 0usize);
            let result = lib.push_inner(&playlist_ids, &mode, &mut progress).await;
            let (done, total) = progress;
            lib.0.push_running.store(false, Ordering::SeqCst);
            match result {
                Ok(state) => lib.progress(state, done, total, String::new(), 0),
                Err(e) => lib.progress("error", done, total, e, 0),
            }
        });
        Ok(())
    }

    pub fn push_cancel(&self) {
        self.0.push_cancel.store(true, Ordering::SeqCst);
    }

    /// リストを削除する。YouTube にあるリストは、一覧から隠したうえで Push 時に YouTube からも削除する。
    pub async fn remove_playlist(&self, playlist_id: String) -> Result<Vec<PlaylistSummary>, String> {
        let list = {
            let mut g = self.0.state.lock().await;
            let remote = match g.playlists.get(&playlist_id) {
                Some(p) => p.remote_id.clone(),
                None => Some(playlist_id.clone()),
            };
            match remote {
                // YouTube にあるリスト: 一覧から隠し、Push で YouTube からも削除する
                Some(rid) => {
                    let title = g.summaries.iter().find(|s| s.id == playlist_id).map(|s| s.title.clone()).unwrap_or_default();
                    let p = g.playlists.entry(playlist_id.clone()).or_insert_with(|| Playlist::new(rid, title, Vec::new()));
                    p.deleted = true;
                }
                // 手元だけの新規リスト: そのまま破棄
                None => {
                    g.summaries.retain(|s| s.id != playlist_id);
                    g.playlists.remove(&playlist_id);
                }
            }
            g.list_summaries()
        };
        self.schedule_save();
        Ok(list)
    }

    pub fn credentials_status(&self) -> CredentialsStatus {
        credentials_status_now()
    }

    /// クライアントID/シークレットを保存。接続済みクライアントは破棄し、次回アクセス時に再認可する。
    pub async fn save_credentials(&self, client_id: String, client_secret: String) -> Result<CredentialsStatus, String> {
        youtube::save_credentials(&client_id, &client_secret)?;
        self.0.state.lock().await.client = None;
        Ok(credentials_status_now())
    }

    /// JSON の中身（ファイル選択で読み込んだ文字列）から認証情報を取り込む。
    pub async fn import_credentials_json(&self, text: String) -> Result<CredentialsStatus, String> {
        let (id, secret) = youtube::parse_client_json(&text)?;
        self.save_credentials(id, secret).await
    }

    /// ダウンロード フォルダの最新の client_secret*.json から認証情報を取り込む。
    pub async fn import_downloaded_credentials(&self) -> Result<CredentialsStatus, String> {
        let text = youtube::read_downloaded_client_json()?;
        self.import_credentials_json(text).await
    }

    /// 保存済みの認可（token.json）を削除。
    pub async fn clear_auth(&self) -> Result<(), String> {
        youtube::clear_token()?;
        self.0.state.lock().await.client = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PlaylistItem;

    fn video(id: &str) -> VideoInfo {
        VideoInfo { video_id: id.into(), title: format!("t-{id}"), channel: "ch".into(), duration_secs: 90, ..Default::default() }
    }

    fn list_with(g: &mut Inner, id: &str, videos: &[&str]) {
        let mut p = Playlist::new_local(id.into(), id.into());
        for v in videos {
            let new_id = g.next_item_id();
            p.add_video(video(v), new_id, None);
        }
        g.playlists.insert(id.into(), p);
        g.summaries.push(make_summary(id));
    }

    fn ids(g: &Inner, id: &str) -> Vec<String> {
        g.playlists[id].items.iter().map(|i| i.video_id.clone()).collect()
    }

    #[test]
    fn copy_into_keeps_source_order_and_skips_duplicates() {
        let mut g = Inner::default();
        list_with(&mut g, "a", &["v1", "v2", "v3"]);
        list_with(&mut g, "b", &["v3"]);
        list_with(&mut g, "c", &[]);
        let picked: Vec<String> = [2, 0].iter().map(|&n| g.playlists["a"].items[n].playlist_item_id.clone()).collect();
        let videos = selection(&g, "a", &picked).unwrap();
        let out = copy_into(&mut g, &videos, &["b".into(), "c".into()]).unwrap();
        assert_eq!((out[0].added, out[0].skipped), (1, 1));
        assert_eq!((out[1].added, out[1].skipped), (2, 0));
        assert_eq!(ids(&g, "a"), ["v1", "v2", "v3"]);
        assert_eq!(ids(&g, "b"), ["v3", "v1"]);
        assert_eq!(ids(&g, "c"), ["v1", "v3"]);
        assert_eq!(g.playlists["c"].items[0].channel, "ch");
        assert_eq!(g.playlists["c"].items[0].duration_secs, 90);
    }

    #[test]
    fn copy_into_changes_nothing_when_a_target_is_not_loaded() {
        let mut g = Inner::default();
        list_with(&mut g, "b", &[]);
        assert!(copy_into(&mut g, &[video("v1")], &["b".into(), "missing".into()]).is_err());
        assert!(ids(&g, "b").is_empty());
    }

    fn make_summary(id: &str) -> PlaylistSummary {
        PlaylistSummary {
            id: id.to_string(),
            title: id.to_string(),
            item_count: 0,
            is_new: false,
            total_duration_secs: 0,
            total_duration: String::new(),
        }
    }

    #[test]
    fn test_move_summary_before_and_after() {
        let mut inner = Inner::default();
        inner.summaries = vec![
            make_summary("A"),
            make_summary("B"),
            make_summary("C"),
            make_summary("D"),
        ];

        // C を A の前に移動 -> [C, A, B, D]
        inner.move_summary("C", Some("A"), Some("before"));
        let ids: Vec<&str> = inner.summaries.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["C", "A", "B", "D"]);

        // A を D の後に移動 -> [C, B, D, A]
        inner.move_summary("A", Some("D"), Some("after"));
        let ids: Vec<&str> = inner.summaries.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["C", "B", "D", "A"]);

        // D を B の後に移動 -> [C, B, D, A]
        inner.move_summary("D", Some("B"), Some("after"));
        let ids: Vec<&str> = inner.summaries.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["C", "B", "D", "A"]);

        // A を C の前に移動 -> [A, C, B, D]
        inner.move_summary("A", Some("C"), Some("before"));
        let ids: Vec<&str> = inner.summaries.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["A", "C", "B", "D"]);

        // A を None (末尾) に移動 -> [C, B, D, A]
        inner.move_summary("A", None, None);
        let ids: Vec<&str> = inner.summaries.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["C", "B", "D", "A"]);
    }

    #[test]
    fn test_cleanup_duplicate_summaries_promotes_local_and_removes_duplicate() {
        let mut inner = Inner::default();
        let mut local_pl = Playlist::new_local("local-1".into(), "My List".into());
        local_pl.remote_id = Some("PL_remote123".into());
        inner.playlists.insert("local-1".into(), local_pl);

        let mut s_local = make_summary("local-1");
        s_local.is_new = true;
        inner.summaries.push(s_local);

        let s_remote = make_summary("PL_remote123");
        inner.summaries.push(s_remote);

        assert_eq!(inner.summaries.len(), 2);
        inner.cleanup_duplicate_summaries();

        // local-1 が PL_remote123 に統合され、重複が解消されて1件になる
        assert_eq!(inner.summaries.len(), 1);
        assert_eq!(inner.summaries[0].id, "PL_remote123");
        assert!(!inner.summaries[0].is_new);
        assert_eq!(inner.playlists.get("PL_remote123").unwrap().playlist_id, "PL_remote123");
        assert_eq!(inner.resolve_id("local-1"), "PL_remote123");
    }

    #[test]
    fn test_resolve_id_chain() {
        let mut inner = Inner::default();
        inner.id_aliases.insert("local-1".into(), "temp-1".into());
        inner.id_aliases.insert("temp-1".into(), "PL_final".into());
        assert_eq!(inner.resolve_id("local-1"), "PL_final");
        assert_eq!(inner.resolve_id("PL_final"), "PL_final");
    }

    #[test]
    fn test_restore_retains_pending_plan_and_resolves_id_for_push() {
        let mut inner = Inner::default();
        let cache = quota::Deferred {
            playlists: vec![],
            summaries: vec![make_summary("PL_remote123")],
            next_local: 1,
            next_item: 1,
        };
        let mut deferred_pl = Playlist::new_local("local-1".into(), "My List".into());
        deferred_pl.remote_id = Some("PL_remote123".into());
        // 1件未反映の変更（Insert）を持たせる
        deferred_pl.items.push(PlaylistItem {
            playlist_item_id: "item-1".into(),
            video_id: "vid123".into(),
            title: "Test".into(),
            original_position: 0,
            current_position: 0,
            thumbnail_url: String::new(),
            channel: String::new(),
            channel_id: String::new(),
            is_new: true,
            duration_secs: 100,
            duration: "1:40".into(),
        });

        let deferred = quota::Deferred {
            playlists: vec![deferred_pl],
            summaries: vec![],
            next_local: 1,
            next_item: 1,
        };

        restore(&mut inner, cache);
        restore(&mut inner, deferred);

        // 全体Pushの pending_lists
        let pending_all = pending_lists(&inner, &None);
        assert_eq!(pending_all.len(), 1);
        assert_eq!(pending_all[0].id, "PL_remote123");
        assert_eq!(pending_all[0].count, 1);

        // 指定Push（エディタ画面からのPush: ["PL_remote123"]）
        let pending_specific = pending_lists(&inner, &Some(vec!["PL_remote123".into()]));
        assert_eq!(pending_specific.len(), 1);
        assert_eq!(pending_specific[0].id, "PL_remote123");

        // push_inner での探索
        let target_id = inner.resolve_id(&pending_all[0].id);
        let pl_obj = inner.playlists.get(target_id).or_else(|| inner.playlists.get(&pending_all[0].id));
        assert!(pl_obj.is_some());
        assert_eq!(pl_obj.unwrap().playlist_id, "PL_remote123");
    }

    #[test]
    fn test_push_404_purges_item_and_advances_to_next() {
        let mut inner = Inner::default();
        let mut pl = Playlist::new("PL_test".into(), "Test".into(), vec![]);
        // 2つのアイテムを追加（未反映）
        pl.items.push(PlaylistItem {
            playlist_item_id: "item-bad".into(),
            video_id: "vid-bad".into(),
            title: "Bad Video".into(),
            is_new: true,
            ..Default::default()
        });
        pl.items.push(PlaylistItem {
            playlist_item_id: "item-good".into(),
            video_id: "vid-good".into(),
            title: "Good Video".into(),
            is_new: true,
            ..Default::default()
        });
        inner.playlists.insert("PL_test".into(), pl);
        inner.summaries.push(make_summary("PL_test"));

        // 未反映操作が2つある
        let pl_mut = inner.playlists.get_mut("PL_test").unwrap();
        let plan = pl_mut.plan();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0], Op::Insert { item_id: "item-bad".into(), video_id: "vid-bad".into(), position: 0 });

        // 最初のアイテムで404が発生したとシミュレート（purge_item を呼び出す）
        pl_mut.purge_item("item-bad");

        // 404のアイテムがリストから削除され、次の操作（item-good の追加）に移る
        let new_plan = pl_mut.plan();
        assert_eq!(new_plan.len(), 1);
        assert_eq!(new_plan[0], Op::Insert { item_id: "item-good".into(), video_id: "vid-good".into(), position: 0 });
        assert_eq!(pl_mut.items.len(), 1);
        assert_eq!(pl_mut.items[0].playlist_item_id, "item-good");
    }
}
