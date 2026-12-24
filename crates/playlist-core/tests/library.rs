// 一時フォルダだけを使う通しのテスト。ネットワークは使わず、実機のデータにも触れない
use std::sync::{Arc, Mutex};
use std::time::Duration;

use playlist_core::library::{Event, Library};
use playlist_core::youtube;

#[tokio::test]
async fn edit_save_reopen_and_push_error_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    assert!(youtube::set_storage_dir(dir.path().to_path_buf()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let lib = Library::open(Arc::new(move |e| sink.lock().unwrap().push(e)));

    let a = lib.create_playlist("コピー元".into()).await.unwrap()[0].id.clone();
    let all = lib.create_playlist("コピー先".into()).await.unwrap();
    let b = all.iter().find(|s| s.id != a).unwrap().id.clone();
    let video = serde_json::from_value(serde_json::json!({
        "video_id": "abcdefghijk", "title": "曲", "thumbnail_url": ""
    }))
    .unwrap();
    lib.set_video_playlists(video, vec![a.clone()], vec![]).await.unwrap();
    let item = lib.get_playlist(a.clone()).await.unwrap().items[0].playlist_item_id.clone();
    let out = lib.copy_items(a.clone(), vec![item], vec![b.clone()]).await.unwrap();
    assert_eq!(out[0].added, 1);
    let more = serde_json::from_value(serde_json::json!([
        { "video_id": "abcdefghijk", "title": "曲", "thumbnail_url": "" },
        { "video_id": "lmnopqrstuv", "title": "別の曲", "thumbnail_url": "" }
    ]))
    .unwrap();
    let added = lib.add_videos(more, vec![a.clone()]).await.unwrap();
    assert_eq!((added[0].added, added[0].skipped), (1, 1));
    lib.save_now().await;

    let reopened = Library::open(Arc::new(|_| {}));
    assert_eq!(reopened.get_playlist(b.clone()).await.unwrap().items[0].video_id, "abcdefghijk");
    let plan = reopened.push_plan(None).await.unwrap();
    assert_eq!(plan.ops, 5); // リスト作成2件と動画の追加3件

    // 認証情報が無いので通信せずに失敗し、エラーがイベントで届く。続けてもう一度実行できる
    for _ in 0..2 {
        events.lock().unwrap().clear();
        lib.start_push(None, "now".into()).await.unwrap();
        let mut error = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            error = events.lock().unwrap().iter().any(|e| matches!(e, Event::Push(p) if p.state == "error"));
            if error {
                break;
            }
        }
        assert!(error);
    }
}
