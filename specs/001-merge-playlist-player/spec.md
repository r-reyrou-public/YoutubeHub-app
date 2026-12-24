# 仕様: Playlist Player の統合

YouTube Browser の1つの exe で、Youtube_MediaPlayer のプレイリスト管理も行えるようにする。
土台は Browser（egui）。YouTube への反映は公式 Data API のまま（利用者の選択, 2026-12-22）。

## 利用者の操作
- US1 (P1): 自分のリストを取得し、一覧・再生する（既存の cache.json を引き継ぐ）。
- US2 (P1): リスト内の並べ替え・削除・追加、リスト間コピー（右クリック、Ctrl+C / Ctrl+V）、新規作成。
- US3 (P1): Push（件数・概算コスト・残りクォータの表示、超過分は持ち越し）。
- US4 (P2): 重複チェック、ショート削除、公開リスト・チャンネルのリストの取り込み。
- US5 (P3): メモ、総再生時間などの残りの機能。

## 成功の基準
Player を起動せずに US1〜US3 ができる。`youtube-playlist-player.exe` と同じデータを扱える。
Player は、US1〜US4 の確認が済むまで残す。
