//! 「マイリスト」画面。プレイリストの一覧・編集・コピー・Push（処理は playlist_core）。

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Color32, RichText};
use playlist_core::library::{Event, Library, PushPlan, PushProgress};
use playlist_core::model::{Playlist, PlaylistItem, VideoInfo};
use playlist_core::youtube::PlaylistSummary;

use crate::model::VideoSummary;
use crate::ui::sidepane::video_grid;
use playlist_core::library::CredentialsStatus;
use playlist_core::remote::WebBackend;
use crate::ui::thumbnails::ThumbnailCache;

/// Playlist Player から引き継ぐファイル。
const PLAYER_FILES: [&str; 5] = [
    "cache.json",
    "deferred.json",
    "quota.json",
    "client_secret.json",
    "token.json",
];

/// src にある Player のデータを dst へコピーする。dst にある同名のファイルは .bak に残す。
/// コピーしたファイル名を返す。src は変更しない。
pub fn import_player_data(src: &Path, dst: &Path) -> Result<Vec<&'static str>, String> {
    let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y);
    if same(src, dst) {
        return Err("取り込み元と保存先が同じフォルダです".into());
    }
    let found: Vec<&str> = PLAYER_FILES
        .into_iter()
        .filter(|f| src.join(f).is_file())
        .collect();
    if found.is_empty() {
        return Err("取り込めるデータがありません".into());
    }
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for f in &found {
        let to = dst.join(f);
        if to.exists() {
            std::fs::copy(&to, dst.join(format!("{f}.bak"))).map_err(|e| e.to_string())?;
        }
        std::fs::copy(src.join(f), &to).map_err(|e| format!("{f} のコピーに失敗しました: {e}"))?;
    }
    Ok(found)
}

fn to_video(i: &PlaylistItem) -> VideoSummary {
    VideoSummary {
        video_id: i.video_id.clone(),
        title: i.title.clone(),
        channel: i.channel.clone(),
        channel_id: i.channel_id.clone(),
        channel_url: if i.channel_id.is_empty() {
            String::new()
        } else {
            format!("https://www.youtube.com/channel/{}", i.channel_id)
        },
        duration_secs: u64::from(i.duration_secs),
        duration: i.duration.clone(),
        thumbnail_url: if i.thumbnail_url.is_empty() {
            format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", i.video_id)
        } else {
            i.thumbnail_url.clone()
        },
        playlist_item_id: i.playlist_item_id.clone(),
        source_context: "mylist".to_string(),
        ..Default::default()
    }
}

fn to_info(v: &VideoSummary) -> VideoInfo {
    VideoInfo {
        video_id: v.video_id.clone(),
        title: v.title.clone(),
        thumbnail_url: v.thumbnail_url.clone(),
        channel: v.channel.clone(),
        channel_url: v.channel_url.clone(),
        duration_secs: u32::try_from(v.duration_secs).unwrap_or(0),
        duration: v.duration.clone(),
    }
}

/// 画面から app へ依頼すること。
pub enum Request {
    /// video を再生し、続けて queue を順に再生する。
    Play {
        video: Box<VideoSummary>,
        queue: Vec<VideoSummary>,
    },
    Toast(String, bool),
    AddTemp(Box<VideoSummary>),
    OpenManager,
}

enum Msg {
    Lists(Vec<PlaylistSummary>),
    Opened(Box<Playlist>),
    Plan(PushPlan),
    Info(String),
    Error(String),
    Event(Event),
}

enum Dialog {
    Copy {
        item_ids: Vec<String>,
        targets: HashSet<String>,
        new_name: String,
    },
    Push(PushPlan),
    CopyIn {
        videos: Vec<VideoInfo>,
        selected: Vec<bool>,
        targets: HashSet<String>,
        new_name: String,
        use_new: bool,
    },
    Delete {
        id: String,
        title: String,
    },
    Import {
        from: PathBuf,
    },
}

pub struct MyLists {
    dir: PathBuf,
    rt: tokio::runtime::Runtime,
    lib: Library,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    lists: Vec<PlaylistSummary>,
    current: Option<String>,
    items: Option<Playlist>,
    selected: HashSet<String>,
    dialog: Option<Dialog>,
    push: Option<PushProgress>,
    busy: usize,
    /// API を使わない方式を選んでいる。
    web: bool,
    url_input: String,
    new_name: String,
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime")
}

fn open_library(rt: &tokio::runtime::Runtime, tx: &Sender<Msg>, ctx: &egui::Context) -> Library {
    let (tx, ctx) = (tx.clone(), ctx.clone());
    let _guard = rt.enter();
    Library::open(Arc::new(move |e| {
        let _ = tx.send(Msg::Event(e));
        ctx.request_repaint();
    }))
}

impl MyLists {
    /// dir はプレイリストのデータを置くフォルダ。通信はしない。
    pub fn new(dir: PathBuf, ctx: egui::Context) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        playlist_core::youtube::set_storage_dir(dir.clone());
        let rt = runtime();
        let (tx, rx) = channel();
        let lib = open_library(&rt, &tx, &ctx);
        let mut me = Self {
            dir,
            rt,
            lib,
            tx,
            rx,
            ctx,
            lists: Vec::new(),
            current: None,
            items: None,
            selected: HashSet::new(),
            dialog: None,
            push: None,
            busy: 0,
            web: false,
            url_input: String::new(),
            new_name: String::new(),
        };
        me.reload_lists();
        me
    }

    pub fn is_busy(&self) -> bool {
        self.busy > 0 || self.push.is_some()
    }

    /// 起動時に、保存してある方式を設定する。
    pub fn use_backend(&mut self, web: Option<Arc<dyn WebBackend>>) {
        self.web = web.is_some();
        self.lib.use_backend(web);
    }

    /// 方式を切り替える。取得済みの内容は捨てるので、開いているリストは閉じる。
    pub fn switch_backend(&mut self, web: Option<Arc<dyn WebBackend>>) -> Result<(), String> {
        if self.busy > 0 {
            return Err("処理の実行中は切り替えられません".into());
        }
        let is_web = web.is_some();
        self.rt.block_on(self.lib.switch_backend(web))?;
        self.web = is_web;
        self.current = None;
        self.items = None;
        self.selected.clear();
        self.reload_lists();
        Ok(())
    }

    pub fn credentials_status(&self) -> CredentialsStatus {
        self.lib.credentials_status()
    }

    /// (ID, シークレット) が None ならダウンロード フォルダの JSON を取り込む。上書き前に控えを作る。
    pub fn save_credentials(&mut self, typed: Option<(String, String)>) -> Result<(), String> {
        let path = self.dir.join("client_secret.json");
        if path.exists() {
            std::fs::copy(&path, self.dir.join("client_secret.json.bak")).map_err(|e| e.to_string())?;
        }
        match typed {
            Some((id, secret)) => self.rt.block_on(self.lib.save_credentials(id, secret))?,
            None => self.rt.block_on(self.lib.import_downloaded_credentials())?,
        };
        Ok(())
    }

    pub fn clear_auth(&mut self) -> Result<(), String> {
        self.rt.block_on(self.lib.clear_auth())
    }

    /// 自分の再生リストを読んで、接続できることを確かめる（何も変更しない）。
    pub fn test_connection(&mut self) {
        self.run(|lib| async move {
            let lists = lib.list_my_playlists().await?;
            Ok(vec![
                Msg::Info(format!("接続できました（再生リスト {}件）", lists.len())),
                Msg::Lists(lists),
            ])
        });
    }

    pub fn save_on_exit(&self) {
        self.rt.block_on(self.lib.save_now());
    }

    /// 通信や状態の読み書きを裏で実行し、結果を画面へ返す。
    fn run<F>(&mut self, job: impl FnOnce(Library) -> F)
    where
        F: Future<Output = Result<Vec<Msg>, String>> + Send + 'static,
    {
        let fut = job(self.lib.clone());
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.busy += 1;
        self.rt.spawn(async move {
            let msgs = fut.await.unwrap_or_else(|e| vec![Msg::Error(e)]);
            for m in msgs {
                let _ = tx.send(m);
            }
            // 空文字の Info は「処理が終わった」の合図
            let _ = tx.send(Msg::Info(String::new()));
            ctx.request_repaint();
        });
    }

    fn reload_lists(&mut self) {
        self.run(|lib| async move { Ok(vec![Msg::Lists(lib.list_summaries().await?)]) });
    }

    fn open_list(&mut self, id: String) {
        if self.current.as_deref() != Some(id.as_str()) {
            self.selected.clear();
            self.items = None;
        }
        self.current = Some(id.clone());
        self.run(|lib| async move { Ok(vec![Msg::Opened(Box::new(lib.get_playlist(id).await?))]) });
    }

    /// 毎フレーム呼ぶ。裏の処理の結果を取り込む。
    pub fn poll(&mut self, requests: &mut Vec<Request>) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Lists(l) => {
                    if self.current.as_ref().is_some_and(|c| !l.iter().any(|s| &s.id == c)) {
                        self.current = None;
                        self.items = None;
                    }
                    self.lists = l;
                }
                Msg::Opened(p) => {
                    if self.current.as_deref() == Some(p.playlist_id.as_str()) {
                        self.selected
                            .retain(|id| p.items.iter().any(|i| &i.playlist_item_id == id));
                        self.items = Some(*p);
                    }
                }
                Msg::Plan(plan) => {
                    if plan.ops == 0 {
                        requests.push(Request::Toast("反映する変更はありません".into(), false));
                    } else {
                        self.dialog = Some(Dialog::Push(plan));
                    }
                }
                Msg::Info(s) if s.is_empty() => self.busy = self.busy.saturating_sub(1),
                Msg::Info(s) => requests.push(Request::Toast(s, false)),
                Msg::Error(e) => requests.push(Request::Toast(e, true)),
                Msg::Event(Event::PlaylistChanged(id)) => {
                    self.reload_lists();
                    if self.current.as_deref() == Some(id.as_str()) {
                        self.open_list(id);
                    }
                }
                Msg::Event(Event::PlaylistIdChanged { old_id, new_id }) => {
                    if self.current.as_deref() == Some(old_id.as_str()) {
                        self.current = Some(new_id);
                    }
                }
                Msg::Event(Event::Push(p)) => match p.state {
                    "running" | "waiting" => self.push = Some(p),
                    state => {
                        let (text, error) = match state {
                            "done" => (format!("YouTube への反映が終わりました（{}件）", p.done), false),
                            "deferred" => (format!("{}件を反映し、残りは次回に持ち越しました", p.done), false),
                            "cancelled" => ("反映を中止しました".to_string(), false),
                            _ => (p.message.clone(), true),
                        };
                        requests.push(Request::Toast(text, error));
                        self.push = None;
                        self.reload_lists();
                        if let Some(id) = self.current.clone() {
                            self.open_list(id);
                        }
                    }
                },
            }
        }
    }

    /// Ctrl+C / Ctrl+V / Del。入力欄やダイアログの使用中は何もしない。
    fn shortcuts(&mut self) {
        if self.dialog.is_some() || self.ctx.egui_wants_keyboard_input() {
            return;
        }
        let (copy, paste, delete) = self.ctx.input(|i| {
            (
                i.events.iter().any(|e| matches!(e, egui::Event::Copy)),
                i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))),
                i.key_pressed(egui::Key::Delete),
            )
        });
        if copy {
            self.copy_to_clipboard();
        }
        if paste && let Some(id) = self.current.clone() {
            self.paste(id);
        }
        if delete {
            self.remove_selected();
        }
    }

    /// 選択中の項目を、リストの並び順で返す。
    fn selected_ids(&self) -> Vec<String> {
        self.items.as_ref().map_or_else(Vec::new, |p| {
            p.items
                .iter()
                .filter(|i| self.selected.contains(&i.playlist_item_id))
                .map(|i| i.playlist_item_id.clone())
                .collect()
        })
    }

    fn copy_to_clipboard(&mut self) {
        let ids = self.selected_ids();
        let (Some(id), false) = (self.current.clone(), ids.is_empty()) else {
            return;
        };
        // OS のクリップボードにも URL を入れる（Ctrl+V の合図は、中身が空だと届かないため）
        if let Some(p) = &self.items {
            let urls: Vec<String> = p
                .items
                .iter()
                .filter(|i| self.selected.contains(&i.playlist_item_id))
                .map(|i| format!("https://www.youtube.com/watch?v={}", i.video_id))
                .collect();
            self.ctx.copy_text(urls.join("\n"));
        }
        self.run(|lib| async move {
            let n = lib.clip_copy(id, ids).await?;
            Ok(vec![Msg::Info(format!("{n}本をコピーしました。貼り付け先のリストで Ctrl+V を押してください"))])
        });
    }

    fn paste(&mut self, target: String) {
        self.run(|lib| async move {
            if lib.clip_count().await? == 0 {
                return Ok(Vec::new());
            }
            lib.get_playlist(target.clone()).await?;
            let out = lib.clip_paste(target).await?;
            Ok(out
                .iter()
                .map(|c| Msg::Info(format!("「{}」に{}本コピー（重複 {}本は飛ばしました）", c.title, c.added, c.skipped)))
                .collect())
        });
    }

    fn remove_selected(&mut self) {
        let ids = self.selected_ids();
        if let (Some(id), false) = (self.current.clone(), ids.is_empty()) {
            self.selected.clear();
            self.run(|lib| async move { Ok(vec![Msg::Opened(Box::new(lib.remove_items(id, ids).await?))]) });
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, thumbs: &mut ThumbnailCache, player_dir: Option<PathBuf>, requests: &mut Vec<Request>) {
        self.shortcuts();
        self.toolbar(ui, player_dir);
        if let Some(p) = &self.push {
            let (done, total, waiting) = (p.done, p.total, p.state == "waiting");
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if waiting {
                    format!("今日の上限に達しました。回復まで待機中（{done}/{total}件）")
                } else {
                    format!("YouTube へ反映中 {done}/{total}件")
                });
                if ui.button("中止").clicked() {
                    self.lib.push_cancel();
                }
            });
        }
        ui.separator();
        self.list_names(ui, true);
        ui.separator();
        self.videos(ui, thumbs, requests);
    }

    /// ほかの画面で開いた再生リストから、コピーする動画を選ぶ画面を開く。
    pub fn open_import(&mut self, title: String, videos: &[VideoSummary]) {
        let videos: Vec<VideoInfo> = videos.iter().map(to_info).collect();
        self.dialog = Some(Dialog::CopyIn {
            selected: vec![true; videos.len()],
            videos,
            targets: HashSet::new(),
            new_name: title.chars().take(150).collect(),
            use_new: false,
        });
        self.reload_lists();
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, player_dir: Option<PathBuf>) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("マイリスト").size(19.0).strong());
            if self.busy > 0 {
                ui.spinner();
            }
            if ui.button("マイリストを取得").clicked() {
                self.run(|lib| async move { Ok(vec![Msg::Lists(lib.list_my_playlists().await?)]) });
            }
            if ui.button("YouTube へ反映（Push）…").clicked() {
                self.run(|lib| async move { Ok(vec![Msg::Plan(lib.push_plan(None).await?)]) });
            }
            // Player のデータの項目 ID は公式 API の形なので、API を使わない方式では取り込まない
            let can_import = !self.web && player_dir.is_some() && self.push.is_none() && self.busy == 0;
            if ui.add_enabled(can_import, egui::Button::new("Player のデータを取り込む…")).clicked()
                && let Some(from) = player_dir
            {
                self.dialog = Some(Dialog::Import { from });
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.url_input).hint_text("再生リストの URL / ID").desired_width(260.0));
            if ui.button("一覧に追加").clicked() && !self.url_input.trim().is_empty() {
                let input = std::mem::take(&mut self.url_input);
                self.run(|lib| async move { Ok(vec![Msg::Lists(lib.add_playlist(input).await?)]) });
            }
            ui.add(egui::TextEdit::singleline(&mut self.new_name).hint_text("新しいリスト名").desired_width(180.0));
            if ui.button("＋ 作成").clicked() && !self.new_name.trim().is_empty() {
                let title = std::mem::take(&mut self.new_name);
                self.run(|lib| async move { Ok(vec![Msg::Lists(lib.create_playlist(title).await?)]) });
            }
        });
    }

    /// 左ペイン用。上にリスト名の一覧、下にサムネイルと動画名を並べる。
    pub fn show_pane(&mut self, ui: &mut egui::Ui, thumbs: &mut ThumbnailCache, requests: &mut Vec<Request>) {
        ui.horizontal(|ui| {
            if ui.button("管理画面を開く").on_hover_text("作成・取り込み・並べ替え・YouTube への反映").clicked() {
                requests.push(Request::OpenManager);
            }
            if self.busy > 0 {
                ui.spinner();
            }
        });
        let max_height = (ui.available_height() - 140.0).max(80.0);
        egui::Panel::top("pane_list_names")
            .resizable(true)
            .default_size(180.0)
            .min_size(60.0)
            .max_size(max_height)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.list_names(ui, false));
        ui.add_space(4.0);

        let Some(id) = self.current.clone() else {
            ui.label("上の一覧からリストを選んでください。");
            return;
        };
        let Some(p) = self.items.take() else {
            ui.label("読み込み中…");
            return;
        };
        ui.add(egui::Label::new(RichText::new(format!("{}（{}本）", p.title, p.items.len())).strong()).truncate());
        let mut picked = None;
        let clicked = video_grid(
            ui,
            &format!("pane_grid_{id}"),
            thumbs,
            p.items.len(),
            |i| (to_video(&p.items[i]).thumbnail_url, p.items[i].title.clone()),
            |_| false,
            |ui, i| {
                for (label, e) in [
                    ("ここから連続再生", PaneEdit::Play),
                    ("別のリストへコピー…", PaneEdit::CopyTo),
                    ("一時保存に追加", PaneEdit::AddTemp),
                    ("リストから外す", PaneEdit::Remove),
                ] {
                    if ui.button(label).clicked() {
                        picked = Some((i, e));
                        ui.close();
                    }
                }
            },
        );
        if let Some((i, e)) = picked.or(clicked.map(|i| (i, PaneEdit::Play))) {
            let item_id = p.items[i].playlist_item_id.clone();
            match e {
                PaneEdit::Play => requests.push(Request::Play {
                    video: Box::new(to_video(&p.items[i])),
                    queue: p.items[i + 1..].iter().map(to_video).collect(),
                }),
                PaneEdit::AddTemp => requests.push(Request::AddTemp(Box::new(to_video(&p.items[i])))),
                PaneEdit::CopyTo => {
                    self.selected = HashSet::from([item_id.clone()]);
                    self.dialog = Some(Dialog::Copy {
                        item_ids: vec![item_id],
                        targets: HashSet::new(),
                        new_name: String::new(),
                    });
                }
                PaneEdit::Remove => {
                    self.selected = HashSet::from([item_id]);
                    self.items = Some(p);
                    self.remove_selected();
                    return;
                }
            }
        }
        self.items = Some(p);
    }

    /// wrapped なら横に折り返し（管理画面）、そうでなければ縦に1件ずつ（左ペイン）。
    fn list_names(&mut self, ui: &mut egui::Ui, wrapped: bool) {
        if self.lists.is_empty() {
            ui.label("リストがありません。「マイリストを取得」か「Player のデータを取り込む」を使ってください。");
            return;
        }
        let mut open = None;
        let mut paste = None;
        let mut delete = None;
        let area = egui::ScrollArea::vertical().id_salt(("mylist_names", wrapped));
        let area = if wrapped { area.max_height(130.0) } else { area.auto_shrink([false, false]) };
        area.show(ui, |ui| {
            let layout = if wrapped {
                egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true)
            } else {
                egui::Layout::top_down_justified(egui::Align::Min)
            };
            ui.with_layout(layout, |ui| {
                for s in &self.lists {
                    let label = format!("{}{} ({})", if s.is_new { "● " } else { "" }, s.title, s.item_count);
                    let r = ui.selectable_label(self.current.as_deref() == Some(s.id.as_str()), label);
                    if r.clicked() {
                        open = Some(s.id.clone());
                    }
                    r.context_menu(|ui| {
                        if ui.button("コピーした動画を貼り付け").clicked() {
                            paste = Some(s.id.clone());
                            ui.close();
                        }
                        if ui.button("リストを削除…").clicked() {
                            delete = Some((s.id.clone(), s.title.clone()));
                            ui.close();
                        }
                    });
                }
            });
        });
        if let Some(id) = open {
            self.open_list(id);
        }
        if let Some(id) = paste {
            self.paste(id);
        }
        if let Some((id, title)) = delete {
            self.dialog = Some(Dialog::Delete { id, title });
        }
    }

    fn videos(&mut self, ui: &mut egui::Ui, thumbs: &mut ThumbnailCache, requests: &mut Vec<Request>) {
        let Some(id) = self.current.clone() else {
            return;
        };
        let Some(p) = self.items.take() else {
            ui.label("読み込み中…");
            return;
        };
        let mut edit: Option<Edit> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&p.title).size(16.0).strong());
            ui.label(format!("{}本 {}", p.items.len(), p.total_duration()));
            let mut all = !p.items.is_empty() && self.selected.len() == p.items.len();
            if ui.checkbox(&mut all, "全選択").changed() {
                self.selected = if all {
                    p.items.iter().map(|i| i.playlist_item_id.clone()).collect()
                } else {
                    HashSet::new()
                };
            }
            ui.menu_button("並べ替え・整理", |ui| {
                for (label, e) in [
                    ("タイトル順（昇順）", Edit::Sort("title", false)),
                    ("タイトル順（降順）", Edit::Sort("title", true)),
                    ("チャンネル順", Edit::Sort("channel", false)),
                    ("シャッフル", Edit::Shuffle),
                    ("元に戻す", Edit::Reset),
                    ("重複を削除", Edit::Dedup),
                    ("ショート動画を退避", Edit::Shorts),
                    ("YouTube から最新を取得（未反映の変更は破棄）", Edit::Refresh),
                ] {
                    if ui.button(label).clicked() {
                        edit = Some(e);
                        ui.close();
                    }
                }
            });
        });
        ui.label(
            RichText::new("クリックで選択（Ctrl で追加、Shift で範囲）。ダブルクリックで再生。⠿ をドラッグで並べ替え。右クリックでコピー。")
                .weak()
                .size(11.5),
        );

        let play_from = |idx: usize| Request::Play {
            video: Box::new(to_video(&p.items[idx])),
            queue: p.items[idx + 1..].iter().map(to_video).collect(),
        };
        for (idx, item) in p.items.iter().enumerate() {
            let selected = self.selected.contains(&item.playlist_item_id);
            let fill = if selected { ui.visuals().selection.bg_fill.gamma_multiply(0.45) } else { Color32::TRANSPARENT };
            let mut row_clicked = None;
            let frame = egui::Frame::new().fill(fill).inner_margin(3.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.dnd_drag_source(egui::Id::new(("mylist_drag", idx)), idx, |ui| ui.label("⠿"));
                    ui.label(format!("{:>3}", idx + 1));
                    let (rect, thumb) = ui.allocate_exact_size(egui::vec2(96.0, 54.0), egui::Sense::click());
                    let visible = ui.is_rect_visible(rect);
                    if let Some(tex) = thumbs.get_or_request_visible(&to_video(item).thumbnail_url, visible) {
                        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                        ui.painter().image(tex.id(), rect, uv, Color32::WHITE);
                    }
                    ui.vertical(|ui| {
                        let mut title = RichText::new(&item.title);
                        if item.is_new {
                            title = title.color(Color32::from_rgb(130, 200, 140));
                        }
                        let t = ui.add(egui::Label::new(title).truncate().selectable(false).sense(egui::Sense::click()));
                        ui.label(RichText::new(format!("{}  {}", item.channel, item.duration)).weak().size(11.5));
                        for r in [&t, &thumb] {
                            if r.double_clicked() {
                                requests.push(play_from(idx));
                            } else if r.clicked() {
                                row_clicked = Some(());
                            }
                            r.context_menu(|ui| {
                                if !self.selected.contains(&item.playlist_item_id) {
                                    self.selected = HashSet::from([item.playlist_item_id.clone()]);
                                }
                                let n = self.selected.len();
                                for (label, e) in [
                                    ("ここから連続再生".to_string(), Edit::Play(idx)),
                                    (format!("選んだ {n}本を別のリストへコピー…"), Edit::CopyTo),
                                    ("コピー（Ctrl+C）".to_string(), Edit::Copy),
                                    ("コピーした動画を貼り付け（Ctrl+V）".to_string(), Edit::Paste),
                                    ("先頭へ移動".to_string(), Edit::Move(idx, 0)),
                                    ("末尾へ移動".to_string(), Edit::Move(idx, p.items.len() - 1)),
                                    (format!("選んだ {n}本をリストから外す"), Edit::Remove),
                                ] {
                                    if ui.button(label).clicked() {
                                        edit = Some(e);
                                        ui.close();
                                    }
                                }
                            });
                        }
                    });
                });
            });
            if let Some(from) = frame.response.dnd_release_payload::<usize>() {
                edit = Some(Edit::Move(*from, idx));
            }
            if row_clicked.is_some() {
                let m = ui.input(|i| i.modifiers);
                let anchor = p.items.iter().position(|i| self.selected.contains(&i.playlist_item_id));
                if let (true, Some(a)) = (m.shift, anchor) {
                    for i in &p.items[a.min(idx)..=a.max(idx)] {
                        self.selected.insert(i.playlist_item_id.clone());
                    }
                } else if m.command {
                    if !self.selected.remove(&item.playlist_item_id) {
                        self.selected.insert(item.playlist_item_id.clone());
                    }
                } else {
                    self.selected = HashSet::from([item.playlist_item_id.clone()]);
                }
            }
        }
        if let Some(Edit::Play(idx)) = edit {
            requests.push(play_from(idx));
        }
        self.items = Some(p);
        if let Some(e) = edit {
            self.apply(id, e);
        }
    }

    fn apply(&mut self, id: String, edit: Edit) {
        let opened = |p: Playlist| Ok(vec![Msg::Opened(Box::new(p))]);
        match edit {
            Edit::Play(_) => {}
            Edit::Copy => self.copy_to_clipboard(),
            Edit::Paste => self.paste(id),
            Edit::Remove => self.remove_selected(),
            Edit::CopyTo => {
                self.dialog = Some(Dialog::Copy {
                    item_ids: self.selected_ids(),
                    targets: HashSet::new(),
                    new_name: String::new(),
                });
            }
            Edit::Move(from, to) if from != to => {
                self.run(|lib| async move { opened(lib.move_item(id, from, to).await?) });
            }
            Edit::Move(..) => {}
            Edit::Sort(key, desc) => {
                self.run(|lib| async move { opened(lib.sort_items(id, key.to_string(), desc).await?) });
            }
            Edit::Shuffle => self.run(|lib| async move { opened(lib.shuffle(id).await?) }),
            Edit::Reset => self.run(|lib| async move { opened(lib.reset(id).await?) }),
            Edit::Refresh => self.run(|lib| async move { opened(lib.refresh_playlist(id).await?) }),
            Edit::Dedup => self.run(|lib| async move {
                let r = lib.dedup_playlist(Some(id)).await?;
                Ok(vec![Msg::Info(format!("重複を {}件 削除しました", r.removed_count))])
            }),
            Edit::Shorts => self.run(|lib| async move {
                let n = lib.remove_shorts(Some(id)).await?;
                Ok(vec![Msg::Info(format!("ショート動画を {n}本「ショート退避」へ移しました"))])
            }),
        }
    }

    pub fn show_dialogs(&mut self, requests: &mut Vec<Request>) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let ctx = self.ctx.clone();
        let mut close = false;
        egui::Modal::new(egui::Id::new("mylist_dialog")).show(&ctx, |ui| {
            ui.set_width(420.0);
            match &mut dialog {
                Dialog::Copy { item_ids, targets, new_name } => {
                    ui.heading(format!("選んだ {}本を別のリストへコピー", item_ids.len()));
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        for s in self.lists.iter().filter(|s| Some(&s.id) != self.current.as_ref()) {
                            let mut on = targets.contains(&s.id);
                            if ui.checkbox(&mut on, format!("{} ({})", s.title, s.item_count)).changed() {
                                if on {
                                    targets.insert(s.id.clone());
                                } else {
                                    targets.remove(&s.id);
                                }
                            }
                        }
                    });
                    ui.add(egui::TextEdit::singleline(new_name).hint_text("新しいリストにもコピーする場合は名前を入力"));
                    ui.label("同じ動画は飛ばします。反映は Push で行います（1本 50 ユニット）。");
                    ui.horizontal(|ui| {
                        let ready = !targets.is_empty() || !new_name.trim().is_empty();
                        if ui.add_enabled(ready, egui::Button::new("コピー")).clicked()
                            && let Some(from) = self.current.clone()
                        {
                            self.copy_to(from, item_ids.clone(), targets.iter().cloned().collect(), new_name.trim().to_string());
                            close = true;
                        }
                        close |= ui.button("キャンセル").clicked();
                    });
                }
                Dialog::Push(plan) => {
                    ui.heading("YouTube へ反映");
                    for l in &plan.lists {
                        ui.label(format!("{}: {}件{}", l.title, l.count, if l.deleting { "（リストを削除）" } else { "" }));
                    }
                    if plan.limit == 0 {
                        ui.label(format!("合計 {}件。ブラウザのログインで反映します（非公式の方式）", plan.ops));
                    } else {
                        ui.label(format!("合計 {}件 / {}ユニット。今日の残り {}ユニット", plan.ops, plan.cost, plan.remaining));
                    }
                    let mut mode = None;
                    ui.horizontal(|ui| {
                        if plan.fits {
                            if ui.button("反映する").clicked() {
                                mode = Some("now");
                            }
                        } else {
                            if ui.button(format!("今日は {}件だけ", plan.affordable_ops)).clicked() {
                                mode = Some("defer");
                            }
                            if ui.button("回復を待って全部").clicked() {
                                mode = Some("wait");
                            }
                        }
                        close |= ui.button("キャンセル").clicked();
                    });
                    if let Some(mode) = mode {
                        self.run(|lib| async move {
                            lib.start_push(None, mode.to_string()).await?;
                            Ok(Vec::new())
                        });
                        close = true;
                    }
                }
                Dialog::CopyIn { videos, selected, targets, new_name, use_new } => {
                    let count = selected.iter().filter(|s| **s).count();
                    ui.heading("マイリストへコピー");
                    ui.horizontal(|ui| {
                        ui.label(format!("{}本中 {count}本を選択", videos.len()));
                        if ui.button("全選択").clicked() {
                            selected.fill(true);
                        }
                        if ui.button("全解除").clicked() {
                            selected.fill(false);
                        }
                    });
                    egui::ScrollArea::vertical().id_salt("copyin_videos").max_height(240.0).show_rows(ui, 20.0, videos.len(), |ui, range| {
                        for i in range {
                            ui.checkbox(&mut selected[i], videos[i].title.chars().take(48).collect::<String>());
                        }
                    });
                    ui.separator();
                    ui.label("コピー先");
                    egui::ScrollArea::vertical().id_salt("copyin_targets").max_height(140.0).show(ui, |ui| {
                        for s in &self.lists {
                            let mut on = targets.contains(&s.id);
                            if ui.checkbox(&mut on, format!("{} ({})", s.title, s.item_count)).changed() {
                                if on {
                                    targets.insert(s.id.clone());
                                } else {
                                    targets.remove(&s.id);
                                }
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(use_new, "新しいリスト");
                        ui.add_enabled(*use_new, egui::TextEdit::singleline(new_name));
                    });
                    ui.label("同じ動画は飛ばします。反映は Push で行います（1本 50 ユニット）。");
                    ui.horizontal(|ui| {
                        let new = if *use_new { new_name.trim().to_string() } else { String::new() };
                        let ready = count > 0 && (!targets.is_empty() || !new.is_empty());
                        if ui.add_enabled(ready, egui::Button::new("コピー")).clicked() {
                            let chosen = videos.iter().zip(selected.iter()).filter(|(_, s)| **s).map(|(v, _)| v.clone()).collect();
                            self.copy_in(chosen, targets.iter().cloned().collect(), new);
                            close = true;
                        }
                        close |= ui.button("キャンセル").clicked();
                    });
                }
                Dialog::Delete { id, title } => {
                    ui.heading("リストを削除");
                    ui.label(format!("「{title}」を削除します。YouTube にあるリストは、Push で YouTube からも削除されます。"));
                    ui.horizontal(|ui| {
                        if ui.button("削除する").clicked() {
                            let id = id.clone();
                            self.run(|lib| async move { Ok(vec![Msg::Lists(lib.remove_playlist(id).await?)]) });
                            close = true;
                        }
                        close |= ui.button("キャンセル").clicked();
                    });
                }
                Dialog::Import { from } => {
                    ui.heading("Player のデータを取り込む");
                    ui.label(format!("取り込み元: {}", from.display()));
                    ui.label("リスト、未反映の変更、認証情報をコピーします。今の Hub のデータは .bak に残ります。");
                    ui.label(RichText::new("取り込み後は Player と Hub が別々のデータになります。未反映の変更を両方から Push しないでください。").color(Color32::from_rgb(240, 180, 90)));
                    ui.horizontal(|ui| {
                        if ui.button("取り込む").clicked() {
                            match self.import(from) {
                                Ok(n) => requests.push(Request::Toast(format!("{n}個のファイルを取り込みました"), false)),
                                Err(e) => requests.push(Request::Toast(e, true)),
                            }
                            close = true;
                        }
                        close |= ui.button("キャンセル").clicked();
                    });
                }
            }
        });
        if !close && self.dialog.is_none() {
            self.dialog = Some(dialog);
        }
    }

    fn import(&mut self, from: &Path) -> Result<usize, String> {
        // 予約済みの保存が、取り込んだファイルを古い内容で上書きしないように、実行環境ごと作り直す
        let old = std::mem::replace(&mut self.rt, runtime());
        old.shutdown_background();
        self.busy = 0;
        let result = import_player_data(from, &self.dir);
        self.lib = open_library(&self.rt, &self.tx, &self.ctx);
        self.current = None;
        self.items = None;
        self.selected.clear();
        self.reload_lists();
        result.map(|f| f.len())
    }

    fn copy_in(&mut self, videos: Vec<VideoInfo>, mut targets: Vec<String>, new_name: String) {
        self.run(|lib| async move {
            if !new_name.is_empty() {
                let before: HashSet<String> = lib.list_summaries().await?.into_iter().map(|s| s.id).collect();
                let all = lib.create_playlist(new_name).await?;
                targets.extend(all.into_iter().filter(|s| !before.contains(&s.id)).map(|s| s.id));
            }
            for t in &targets {
                lib.get_playlist(t.clone()).await?;
            }
            let out = lib.add_videos(videos, targets).await?;
            let mut msgs: Vec<Msg> = out
                .iter()
                .map(|c| Msg::Info(format!("「{}」に{}本コピー（重複 {}本は飛ばしました）", c.title, c.added, c.skipped)))
                .collect();
            msgs.push(Msg::Lists(lib.list_summaries().await?));
            Ok(msgs)
        });
    }

    fn copy_to(&mut self, from: String, item_ids: Vec<String>, mut targets: Vec<String>, new_name: String) {
        self.run(|lib| async move {
            if !new_name.is_empty() {
                let before: HashSet<String> = lib.list_summaries().await?.into_iter().map(|s| s.id).collect();
                let all = lib.create_playlist(new_name).await?;
                targets.extend(all.into_iter().filter(|s| !before.contains(&s.id)).map(|s| s.id));
            }
            for t in &targets {
                lib.get_playlist(t.clone()).await?;
            }
            let out = lib.copy_items(from, item_ids, targets).await?;
            let mut msgs: Vec<Msg> = out
                .iter()
                .map(|c| Msg::Info(format!("「{}」に{}本コピー（重複 {}本は飛ばしました）", c.title, c.added, c.skipped)))
                .collect();
            msgs.push(Msg::Lists(lib.list_summaries().await?));
            Ok(msgs)
        });
    }
}

#[derive(Clone, Copy)]
enum PaneEdit {
    Play,
    CopyTo,
    AddTemp,
    Remove,
}

#[derive(Clone, Copy)]
enum Edit {
    Play(usize),
    Copy,
    CopyTo,
    Paste,
    Remove,
    Move(usize, usize),
    Sort(&'static str, bool),
    Shuffle,
    Reset,
    Refresh,
    Dedup,
    Shorts,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_copies_player_data_and_keeps_a_backup() {
        let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(src.path().join("cache.json"), "new").unwrap();
        std::fs::write(src.path().join("other.txt"), "x").unwrap();
        std::fs::write(dst.path().join("cache.json"), "old").unwrap();
        let copied = import_player_data(src.path(), dst.path()).unwrap();
        assert_eq!(copied, ["cache.json"]);
        assert_eq!(std::fs::read_to_string(dst.path().join("cache.json")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(dst.path().join("cache.json.bak")).unwrap(), "old");
        assert!(!dst.path().join("other.txt").exists());
        assert!(import_player_data(src.path(), src.path()).is_err());
    }

    /// 通信せずに画面を組み立て、左ペインに一覧と動画名が描かれることを確かめる。
    #[test]
    fn pane_draws_list_names_and_video_titles() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut me = MyLists::new(dir.path().to_path_buf(), ctx.clone());
        let mut thumbs = ThumbnailCache::new(ctx.clone());
        let mut list = Playlist::new_local("local-1".into(), "テストのリスト".into());
        list.items.push(PlaylistItem {
            video_id: String::new(),
            title: "テストの動画".into(),
            playlist_item_id: "i1".into(),
            ..Default::default()
        });
        me.lists = vec![PlaylistSummary {
            id: "local-1".into(),
            title: "テストのリスト".into(),
            item_count: 1,
            is_new: true,
            ..Default::default()
        }];
        me.current = Some("local-1".into());
        me.items = Some(list);
        let mut texts = Vec::new();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 700.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| me.show_pane(ui, &mut thumbs, &mut Vec::new()));
            out.textures_delta.clear();
            texts = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect();
        }
        for want in ["● テストのリスト (1)", "テストの動画", "管理画面を開く"] {
            assert!(texts.iter().any(|t| t == want), "{want}: {texts:?}");
        }
    }
}
