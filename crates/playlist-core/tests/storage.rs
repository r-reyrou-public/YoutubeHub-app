// 別プロセスで動く統合テストなので、指定したフォルダはほかのテストに影響しない
#[test]
fn storage_dir_uses_the_specified_folder() {
    let dir = tempfile::tempdir().unwrap();
    assert!(playlist_core::youtube::set_storage_dir(dir.path().to_path_buf()));
    assert_eq!(playlist_core::youtube::storage_dir(), dir.path());
}
