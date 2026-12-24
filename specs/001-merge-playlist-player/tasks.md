# タスク
## 段階1: 共通ライブラリ
- [x] T001 crates/playlist-core を作り、model / youtube / quota を移す
- [x] T002 保存先フォルダの指定（set_storage_dir）とテスト
- [x] T003 cargo test --workspace
## 段階2: 操作層
- [x] T010 状態の読み込み・保存（cache.json 互換）
- [x] T011 編集・コピー操作とテスト
- [x] T012 Push（クォータ・持ち越し・ID 昇格）とテスト
## 段階3: 画面（US1〜US3）
- [x] T020 マイリスト画面（一覧・再生）
- [x] T021 編集・コピー・キー操作
- [x] T022 Push の確認と進行表示
## 段階4: US4・US5 と Player の終了
- [ ] T030 重複・ショート・取り込み・メモ
