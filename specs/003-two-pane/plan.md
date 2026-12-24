# 計画
- `model.rs`: `LeftTab` と `AppSettings.left_tab`（古い設定は既定値で読む）。
- `db.rs`: `player_transfer_queue` の pending をそのまま一時保存として使う（表は変えない）。
- `ui/sidepane.rs`: サムネイル格子と一時保存タブ。
- `ui/mylists.rs`: `show_pane`。中央の管理画面（Push・取り込み・並べ替え）は残す。
- `ui/app.rs`: サイドバーをタブ付きの左ペインにする。
