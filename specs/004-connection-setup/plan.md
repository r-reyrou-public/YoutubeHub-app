# 計画
- `playlist-core/src/remote.rs`: `WebBackend` と `Client`（Api / Web）。`Library` は接続先を差し替える。Web は API の上限を数えない。
- `youtube-browser/src/webplaylist.rs`: InnerTube の `browse/edit_playlist` 等で実装と応答の解析（テスト）。
- `ui/connect.rs`: 設定画面の「YouTube 接続」。
