# 実装計画

1. **共通ライブラリ** `crates/playlist-core`: Player の `model.rs` / `youtube.rs` / `quota.rs` を移す
   （Tauri に依存していない）。保存先フォルダを指定できるようにする。
2. **操作層**: Player の `main.rs` にある状態管理（読み込み・保存、編集、コピー、Push）を、
   Tauri に依存しない形で core に移す。
3. **画面**: egui に「マイリスト」画面を作る。今の `bridge.rs`（cache.json の読み取り専用）を置き換える。
4. US4・US5 を移し、確認後に Player を終了する。

非同期の処理は、Browser 側で tokio ランタイムを1つ持って実行する。
認証は2系統のまま（閲覧 = session.dat、リストの反映 = OAuth の token.json）。
