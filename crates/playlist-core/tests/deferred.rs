// 一時フォルダだけを使う。ネットワークも実機のデータも使わない
use std::sync::Arc;

use playlist_core::library::Library;
use playlist_core::youtube;

/// 持ち越し（deferred.json）のあとで取り消した変更が、開き直しても戻らない。
#[tokio::test]
async fn old_deferred_file_does_not_bring_back_discarded_edits() {
    let dir = tempfile::tempdir().unwrap();
    assert!(youtube::set_storage_dir(dir.path().to_path_buf()));
    let lib = Library::open(Arc::new(|_| {}));
    let id = lib.create_playlist("持ち越し".into()).await.unwrap()[0].id.clone();
    let video = serde_json::from_value(serde_json::json!({
        "video_id": "abcdefghijk", "title": "曲", "thumbnail_url": ""
    }))
    .unwrap();
    lib.add_videos(vec![video], vec![id.clone()]).await.unwrap();
    lib.save_now().await;
    // 持ち越した時点の内容を再現する
    std::fs::copy(dir.path().join("cache.json"), dir.path().join("deferred.json")).unwrap();

    let item = lib.get_playlist(id.clone()).await.unwrap().items[0].playlist_item_id.clone();
    lib.remove_items(id.clone(), vec![item]).await.unwrap();
    lib.save_now().await;

    let reopened = Library::open(Arc::new(|_| {}));
    assert!(reopened.get_playlist(id).await.unwrap().items.is_empty());
    assert_eq!(reopened.push_plan(None).await.unwrap().ops, 1); // リストの作成だけ
}
