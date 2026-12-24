// 偽の接続先で、API を使わない方式の反映を通しで確かめる。ネットワークは使わない。
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use playlist_core::library::{Event, Library};
use playlist_core::model::PlaylistItem;
use playlist_core::remote::WebBackend;
use playlist_core::youtube::{self, PlaylistSummary};

/// リスト ID → (項目 ID, 動画 ID) の並び。
#[derive(Default)]
struct Fake(Mutex<(BTreeMap<String, Vec<(String, String)>>, u32)>, Mutex<Vec<String>>);

impl WebBackend for Fake {
    fn my_playlists(&self) -> Result<Vec<PlaylistSummary>, String> {
        Ok(Vec::new())
    }
    fn playlist_summary(&self, id: &str) -> Result<PlaylistSummary, String> {
        Ok(PlaylistSummary { id: id.into(), ..Default::default() })
    }
    fn playlist_items(&self, id: &str) -> Result<Vec<PlaylistItem>, String> {
        let g = self.0.lock().unwrap();
        Ok(g.0[id]
            .iter()
            .enumerate()
            .map(|(i, (item, video))| PlaylistItem {
                playlist_item_id: item.clone(),
                video_id: video.clone(),
                title: if video.starts_with('s') { format!("{video} #shorts") } else { video.clone() },
                original_position: i,
                current_position: i,
                ..Default::default()
            })
            .collect())
    }
    fn create_playlist(&self, _title: &str) -> Result<String, String> {
        let mut g = self.0.lock().unwrap();
        let id = if g.0.contains_key("PLfake") { "PLheld" } else { "PLfake" };
        g.0.insert(id.into(), Vec::new());
        Ok(id.into())
    }
    fn append_item(&self, playlist_id: &str, video_id: &str) -> Result<String, String> {
        let mut g = self.0.lock().unwrap();
        self.1.lock().unwrap().push(format!("add {playlist_id} {video_id}"));
        g.1 += 1;
        let item = format!("S{}", g.1);
        g.0.get_mut(playlist_id).unwrap().push((item.clone(), video_id.into()));
        Ok(item)
    }
    fn delete_item(&self, playlist_id: &str, item_id: &str) -> Result<(), String> {
        self.1.lock().unwrap().push(format!("delete {playlist_id} {item_id}"));
        self.0.lock().unwrap().0.get_mut(playlist_id).unwrap().retain(|(i, _)| i != item_id);
        Ok(())
    }
    fn move_item(&self, playlist_id: &str, item_id: &str, position: usize) -> Result<(), String> {
        let mut g = self.0.lock().unwrap();
        let list = g.0.get_mut(playlist_id).unwrap();
        let from = list.iter().position(|(i, _)| i == item_id).ok_or("missing")?;
        let e = list.remove(from);
        list.insert(position.min(list.len()), e);
        Ok(())
    }
    fn delete_playlist(&self, playlist_id: &str) -> Result<(), String> {
        self.0.lock().unwrap().0.remove(playlist_id);
        Ok(())
    }
}

async fn push(lib: &Library, events: &Mutex<Vec<Event>>) {
    events.lock().unwrap().clear();
    lib.start_push(None, "now".into()).await.unwrap();
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        for e in events.lock().unwrap().iter() {
            if let Event::Push(p) = e {
                assert_ne!(p.state, "error", "{}", p.message);
                if p.state == "done" {
                    return;
                }
            }
        }
    }
    panic!("反映が終わりません");
}

#[tokio::test]
async fn web_backend_pushes_edits_and_switching_is_guarded() {
    let dir = tempfile::tempdir().unwrap();
    assert!(youtube::set_storage_dir(dir.path().to_path_buf()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let lib = Library::open(Arc::new(move |e| sink.lock().unwrap().push(e)));
    let fake = Arc::new(Fake::default());
    lib.use_backend(Some(fake.clone()));
    let videos = |fake: &Fake| fake.0.lock().unwrap().0["PLfake"].iter().map(|e| e.1.clone()).collect::<Vec<_>>();

    let a = lib.create_playlist("曲".into()).await.unwrap()[0].id.clone();
    let add = serde_json::from_value(serde_json::json!([
        { "video_id": "aaaaaaaaaaa", "title": "一", "thumbnail_url": "" },
        { "video_id": "bbbbbbbbbbb", "title": "二", "thumbnail_url": "" }
    ]))
    .unwrap();
    lib.add_videos(add, vec![a]).await.unwrap();
    let plan = lib.push_plan(None).await.unwrap();
    assert_eq!((plan.cost, plan.limit, plan.fits), (0, 0, true));
    assert!(lib.switch_backend(None).await.is_err(), "未反映の変更があれば切り替えない");

    push(&lib, &events).await;
    assert_eq!(videos(&fake), ["aaaaaaaaaaa", "bbbbbbbbbbb"]);

    lib.move_item("PLfake".into(), 1, 0).await.unwrap();
    push(&lib, &events).await;
    assert_eq!(videos(&fake), ["bbbbbbbbbbb", "aaaaaaaaaaa"]);

    let first = lib.get_playlist("PLfake".into()).await.unwrap().items[0].playlist_item_id.clone();
    lib.remove_items("PLfake".into(), vec![first]).await.unwrap();
    push(&lib, &events).await;
    assert_eq!(videos(&fake), ["aaaaaaaaaaa"]);

    // ショート動画は「ショート退避」へ。追加してから、元のリストから削除する
    let src = vec![("A1".to_string(), "aaaaaaaaaaa".to_string()), ("A2".to_string(), "sssssssssss".to_string())];
    fake.0.lock().unwrap().0.insert("PLsrc".into(), src);
    let shown = lib.get_playlist("PLsrc".into()).await.unwrap();
    assert_eq!(shown.items.len(), 1);
    lib.get_playlist("PLsrc".into()).await.unwrap();
    let plan = lib.push_plan(None).await.unwrap();
    assert_eq!(plan.lists[0].title, "ショート退避");
    assert_eq!(plan.ops, 3); // 退避先の作成と追加、元からの削除
    fake.1.lock().unwrap().clear();
    push(&lib, &events).await;
    assert_eq!(*fake.1.lock().unwrap(), ["add PLheld sssssssssss", "delete PLsrc A2"]);

    lib.switch_backend(None).await.unwrap();
}
