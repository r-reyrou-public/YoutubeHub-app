use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Local;
use rusqlite::{Connection, OptionalExtension, params};
use thiserror::Error;

use crate::model::{
    AppSettings, ChannelSummary, HistoryEntry, PlayerTransferItem, VideoNote, VideoSummary,
};

pub const SCHEMA_VERSION: &str = "1";

#[derive(Debug, Error)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Encryption error: {0}")]
    Encryption(String),
}

pub struct BrowserDb {
    path: PathBuf,
    conn: Connection,
}

impl BrowserDb {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(2_000))?;
        // アプリ間でのSQLite共有ルールに準拠：単一ファイルコピー互換のため DELETE モードを維持
        let _: String = conn.query_row("PRAGMA journal_mode = DELETE;", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;

        init_schema(&conn)?;

        Ok(Self {
            path: path.to_path_buf(),
            conn,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// バックグラウンドスレッドから呼び出し可能な日次バックアップ（UI スレッドをブロックしない）
    pub fn run_daily_backup(db_path: &Path) {
        if !db_path.is_file() {
            return;
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        let Some(parent) = db_path.parent() else {
            return;
        };
        let backup_dir = parent.join("backups");
        if std::fs::create_dir_all(&backup_dir).is_err() {
            return;
        }
        let target = backup_dir.join(format!("browser_{today}.db"));
        if !target.exists() {
            let tmp = backup_dir.join(format!("browser_{today}.db.tmp"));
            let _ = std::fs::remove_file(&tmp);
            if let Ok(conn) = Connection::open(db_path) {
                let _ = conn.busy_timeout(Duration::from_millis(2_000));
                let tmp_str = tmp.to_string_lossy().into_owned();
                if conn.execute("VACUUM INTO ?1", params![tmp_str]).is_ok() {
                    let _ = std::fs::rename(&tmp, &target);
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
        prune_old_backups(&backup_dir, 5);
    }

    // --- Settings ---

    pub fn load_settings(&self) -> AppSettings {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM browser_settings WHERE key = 'app_settings'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let mut settings: AppSettings = raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if let Some(hex_str) = settings.ai_api_key.strip_prefix("dpapi:") {
            let decrypted = hex::decode(hex_str)
                .ok()
                .and_then(|bytes| crate::dpapi::unprotect(&bytes))
                .and_then(|plain| String::from_utf8(plain).ok());
            settings.ai_api_key = decrypted.unwrap_or_default();
        }
        settings
    }

    /// 前回同期したブックマークと保存した再生リスト。起動直後や通信できないときに使う。
    pub fn load_library(&self) -> crate::bookmarks::Library {
        let raw: Option<String> = self
            .conn
            .query_row("SELECT value FROM browser_settings WHERE key = 'library'", [], |r| r.get(0))
            .optional()
            .unwrap_or(None);
        raw.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save_library(&self, library: &crate::bookmarks::Library) -> Result<(), DbError> {
        let json = serde_json::to_string(library).unwrap_or_else(|_| "{}".to_string());
        self.conn.execute(
            "INSERT INTO browser_settings (key, value) VALUES ('library', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    pub fn save_settings(&mut self, settings: &AppSettings) -> Result<(), DbError> {
        let mut to_store = settings.clone();
        if !to_store.ai_api_key.is_empty() && !to_store.ai_api_key.starts_with("dpapi:") {
            let enc = crate::dpapi::protect(to_store.ai_api_key.as_bytes()).ok_or_else(|| {
                DbError::Encryption("DPAPI による API キーの暗号化に失敗しました".to_string())
            })?;
            to_store.ai_api_key = format!("dpapi:{}", hex::encode(enc));
        }
        let json = serde_json::to_string(&to_store).unwrap_or_else(|_| "{}".to_string());
        self.conn.execute(
            "INSERT INTO browser_settings (key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    // --- Watch History (idempotent upsert + resume position) ---

    pub fn record_watch_start(
        &mut self,
        video: &VideoSummary,
        source_context: &str,
    ) -> Result<(), DbError> {
        if video.video_id.is_empty() {
            return Ok(());
        }
        let now = Local::now().to_rfc3339();
        let ctx = if source_context.is_empty() {
            &video.source_context
        } else {
            source_context
        };

        // 明示削除された墓石があれば、ユーザーによる明示再視聴なので墓石を解除する
        self.conn.execute(
            "DELETE FROM deleted_history WHERE video_id = ?1",
            params![video.video_id],
        )?;

        self.conn.execute(
            "INSERT INTO watch_history (
                video_id, title, channel, channel_id, channel_url,
                duration_secs, duration, thumbnail_url,
                watched_at, last_position_secs, watch_count, completed,
                source_context, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 1, 0, ?10, ?9)
             ON CONFLICT(video_id) DO UPDATE SET
                title = CASE WHEN excluded.title != '' THEN excluded.title ELSE watch_history.title END,
                channel = CASE WHEN excluded.channel != '' THEN excluded.channel ELSE watch_history.channel END,
                channel_id = CASE WHEN excluded.channel_id != '' THEN excluded.channel_id ELSE watch_history.channel_id END,
                channel_url = CASE WHEN excluded.channel_url != '' THEN excluded.channel_url ELSE watch_history.channel_url END,
                duration_secs = CASE WHEN excluded.duration_secs > 0 THEN excluded.duration_secs ELSE watch_history.duration_secs END,
                duration = CASE WHEN excluded.duration != '' THEN excluded.duration ELSE watch_history.duration END,
                thumbnail_url = CASE WHEN excluded.thumbnail_url != '' THEN excluded.thumbnail_url ELSE watch_history.thumbnail_url END,
                watched_at = excluded.watched_at,
                watch_count = watch_history.watch_count + 1,
                source_context = CASE WHEN excluded.source_context != '' THEN excluded.source_context ELSE watch_history.source_context END,
                updated_at = excluded.updated_at",
            params![
                video.video_id,
                video.title,
                video.channel,
                video.channel_id,
                video.channel_url,
                video.duration_secs as i64,
                video.duration,
                video.thumbnail_url,
                now,
                ctx,
            ],
        )?;
        Ok(())
    }

    pub fn update_watch_progress(
        &self,
        video_id: &str,
        position_secs: u64,
        duration_secs: u64,
    ) -> Result<(), DbError> {
        if video_id.is_empty() {
            return Ok(());
        }
        let completed = if duration_secs >= 10 && position_secs + 10 >= duration_secs {
            1i64
        } else {
            0i64
        };
        let now = Local::now().to_rfc3339();
        self.conn.execute(
            "UPDATE watch_history
             SET last_position_secs = ?2,
                 duration_secs = CASE WHEN ?3 > 0 THEN ?3 ELSE duration_secs END,
                 completed = MAX(completed, ?4),
                 updated_at = ?5
             WHERE video_id = ?1",
            params![video_id, position_secs as i64, duration_secs as i64, completed, now],
        )?;
        Ok(())
    }

    pub fn get_resume_position(&self, video_id: &str) -> Option<u64> {
        // 「見終わった」の印は一度付くと残るので、続きの判定には使わず、今の位置だけで決める。
        let row: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT last_position_secs, duration_secs FROM watch_history WHERE video_id = ?1",
                params![video_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()?;
        let (pos, dur) = row?;
        if pos <= 3 {
            return None;
        }
        if dur > 0 && pos + 10 >= dur {
            return None;
        }
        Some(pos as u64)
    }

    pub fn query_history(
        &self,
        search: &str,
        only_incomplete: bool,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, DbError> {
        let trimmed = search.trim();
        let is_empty = if trimmed.is_empty() { 1i64 } else { 0i64 };
        let pattern = format!("%{}%", escape_like(trimmed));
        let incomplete_flag = if only_incomplete { 1i64 } else { 0i64 };
        let mut stmt = self.conn.prepare(
            r"SELECT video_id, title, channel, channel_id, channel_url,
                    duration_secs, duration, thumbnail_url,
                    watched_at, last_position_secs, watch_count, completed,
                    source_context, updated_at
             FROM watch_history
             WHERE (?1 = 1 OR title LIKE ?2 ESCAPE '\' OR channel LIKE ?2 ESCAPE '\')
               AND (?3 = 0 OR completed = 0)
             ORDER BY watched_at DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![is_empty, pattern, incomplete_flag, limit as i64],
            |r| {
            Ok(HistoryEntry {
                video_id: r.get(0)?,
                title: r.get(1)?,
                channel: r.get(2)?,
                channel_id: r.get(3)?,
                channel_url: r.get(4)?,
                duration_secs: r.get::<_, i64>(5)?.max(0) as u64,
                duration: r.get(6)?,
                thumbnail_url: r.get(7)?,
                watched_at: r.get(8)?,
                last_position_secs: r.get::<_, i64>(9)?.max(0) as u64,
                watch_count: r.get::<_, i64>(10)?.max(1) as u32,
                completed: r.get::<_, i64>(11)? != 0,
                source_context: r.get(12)?,
                updated_at: r.get(13)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn delete_history_item(&mut self, video_id: &str) -> Result<(), DbError> {
        let now = Local::now().to_rfc3339();
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM watch_history WHERE video_id = ?1",
            params![video_id],
        )?;
        tx.execute(
            "INSERT INTO deleted_history (video_id, deleted_at) VALUES (?1, ?2)
             ON CONFLICT(video_id) DO UPDATE SET deleted_at = excluded.deleted_at",
            params![video_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn clear_history(&mut self) -> Result<(), DbError> {
        self.conn.execute("DELETE FROM watch_history", [])?;
        Ok(())
    }

    // --- Watch Later local cache ---

    pub fn upsert_watch_later(&mut self, video: &VideoSummary, synced: bool) -> Result<(), DbError> {
        let now = Local::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO watch_later (
                video_id, playlist_item_id, title, channel, channel_id,
                duration_secs, duration, thumbnail_url, position, added_at, synced
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                COALESCE((SELECT MAX(position) + 1 FROM watch_later), 0), ?9, ?10)
             ON CONFLICT(video_id) DO UPDATE SET
                title = CASE WHEN excluded.title != '' THEN excluded.title ELSE watch_later.title END,
                channel = CASE WHEN excluded.channel != '' THEN excluded.channel ELSE watch_later.channel END,
                channel_id = CASE WHEN excluded.channel_id != '' THEN excluded.channel_id ELSE watch_later.channel_id END,
                duration_secs = CASE WHEN excluded.duration_secs > 0 THEN excluded.duration_secs ELSE watch_later.duration_secs END,
                duration = CASE WHEN excluded.duration != '' THEN excluded.duration ELSE watch_later.duration END,
                thumbnail_url = CASE WHEN excluded.thumbnail_url != '' THEN excluded.thumbnail_url ELSE watch_later.thumbnail_url END,
                synced = MAX(watch_later.synced, excluded.synced)",
            params![
                video.video_id,
                video.playlist_item_id,
                video.title,
                video.channel,
                video.channel_id,
                video.duration_secs as i64,
                video.duration,
                video.thumbnail_url,
                now,
                if synced { 1i64 } else { 0i64 },
            ],
        )?;
        Ok(())
    }

    pub fn remove_watch_later(&mut self, video_id: &str) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM watch_later WHERE video_id = ?1", params![video_id])?;
        Ok(())
    }

    pub fn replace_watch_later_from_remote(&mut self, items: &[VideoSummary]) -> Result<(), DbError> {
        let now = Local::now().to_rfc3339();
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM watch_later WHERE synced = 1", [])?;
        for (idx, v) in items.iter().enumerate() {
            tx.execute(
                "INSERT INTO watch_later (
                    video_id, playlist_item_id, title, channel, channel_id,
                    duration_secs, duration, thumbnail_url, position, added_at, synced
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1)
                 ON CONFLICT(video_id) DO UPDATE SET
                    playlist_item_id = excluded.playlist_item_id,
                    title = excluded.title,
                    channel = excluded.channel,
                    channel_id = excluded.channel_id,
                    duration_secs = excluded.duration_secs,
                    duration = excluded.duration,
                    thumbnail_url = excluded.thumbnail_url,
                    position = excluded.position,
                    synced = 1",
                params![
                    v.video_id,
                    v.playlist_item_id,
                    v.title,
                    v.channel,
                    v.channel_id,
                    v.duration_secs as i64,
                    v.duration,
                    v.thumbnail_url,
                    idx as i64,
                    now,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_watch_later(&self, search: &str) -> Result<Vec<VideoSummary>, DbError> {
        let trimmed = search.trim();
        let is_empty = if trimmed.is_empty() { 1i64 } else { 0i64 };
        let pattern = format!("%{}%", escape_like(trimmed));
        let mut stmt = self.conn.prepare(
            r"SELECT video_id, playlist_item_id, title, channel, channel_id,
                    duration_secs, duration, thumbnail_url
             FROM watch_later
             WHERE (?1 = 1 OR title LIKE ?2 ESCAPE '\' OR channel LIKE ?2 ESCAPE '\')
             ORDER BY position ASC, added_at DESC",
        )?;
        let rows = stmt.query_map(params![is_empty, pattern], |r| {
            let cid: String = r.get(4)?;
            let channel_url = if cid.is_empty() {
                String::new()
            } else {
                format!("https://www.youtube.com/channel/{cid}")
            };
            Ok(VideoSummary {
                video_id: r.get(0)?,
                playlist_item_id: r.get(1)?,
                title: r.get(2)?,
                channel: r.get(3)?,
                channel_id: cid,
                channel_url,
                duration_secs: r.get::<_, i64>(5)?.max(0) as u64,
                duration: r.get(6)?,
                thumbnail_url: r.get(7)?,
                ..Default::default()
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn is_in_watch_later(&self, video_id: &str) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM watch_later WHERE video_id = ?1",
                params![video_id],
                |_| Ok(true),
            )
            .optional()
            .unwrap_or(None)
            .unwrap_or(false)
    }

    // --- Subscriptions cache ---

    pub fn replace_subscriptions(&mut self, channels: &[ChannelSummary]) -> Result<(), DbError> {
        let now = Local::now().to_rfc3339();
        let tx = self.conn.transaction()?;
        // 既存のピン留め情報を引き継ぐ
        for ch in channels {
            if ch.channel_id.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO subscriptions (channel_id, title, handle, avatar_url, is_live, pinned, last_checked_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)
                 ON CONFLICT(channel_id) DO UPDATE SET
                    title = excluded.title,
                    handle = CASE WHEN excluded.handle != '' THEN excluded.handle ELSE subscriptions.handle END,
                    avatar_url = CASE WHEN excluded.avatar_url != '' THEN excluded.avatar_url ELSE subscriptions.avatar_url END,
                    is_live = excluded.is_live,
                    last_checked_at = excluded.last_checked_at",
                params![
                    ch.channel_id,
                    ch.title,
                    ch.handle,
                    ch.avatar_url,
                    if ch.is_live { 1i64 } else { 0i64 },
                    now,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_subscriptions(&self) -> Result<Vec<ChannelSummary>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT channel_id, title, handle, avatar_url, is_live, pinned, category
             FROM subscriptions
             ORDER BY pinned DESC,
                      CASE WHEN category = '' THEN 1 ELSE 0 END ASC,
                      category COLLATE NOCASE ASC,
                      is_live DESC,
                      title COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ChannelSummary {
                channel_id: r.get(0)?,
                title: r.get(1)?,
                handle: r.get(2)?,
                avatar_url: r.get(3)?,
                is_live: r.get::<_, i64>(4)? != 0,
                pinned: r.get::<_, i64>(5)? != 0,
                subscriber_count_text: String::new(),
                category: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for ch in rows {
            out.push(ch?);
        }
        Ok(out)
    }

    pub fn update_channel_categories(&mut self, assignments: &[(String, String)]) -> Result<usize, DbError> {
        if assignments.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut updated = 0usize;
        for (channel_id, category) in assignments {
            let cat = category.trim();
            let count = tx.execute(
                "UPDATE subscriptions SET category = ?1 WHERE channel_id = ?2",
                params![cat, channel_id],
            )?;
            updated += count;
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn set_channel_category(&mut self, channel_id: &str, category: &str) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE subscriptions SET category = ?1 WHERE channel_id = ?2",
            params![category.trim(), channel_id],
        )?;
        Ok(())
    }

    pub fn clear_channel_categories(&mut self) -> Result<(), DbError> {
        self.conn.execute("UPDATE subscriptions SET category = ''", [])?;
        Ok(())
    }

    /// 登録を解除したチャンネルを一覧から外す。
    pub fn remove_subscription(&self, channel_id: &str) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM subscriptions WHERE channel_id = ?1", params![channel_id])?;
        Ok(())
    }

    pub fn toggle_subscription_pin(&self, channel_id: &str) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE subscriptions SET pinned = CASE WHEN pinned = 0 THEN 1 ELSE 0 END WHERE channel_id = ?1",
            params![channel_id],
        )?;
        Ok(())
    }

    // --- Video Notes ---

    pub fn add_video_note(&self, video_id: &str, timestamp_secs: u64, note: &str) -> Result<(), DbError> {
        let now = Local::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO video_notes (video_id, timestamp_secs, note, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![video_id, timestamp_secs as i64, note, now],
        )?;
        Ok(())
    }

    pub fn list_video_notes(&self, video_id: &str) -> Result<Vec<VideoNote>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, video_id, timestamp_secs, note, created_at
             FROM video_notes
             WHERE video_id = ?1
             ORDER BY timestamp_secs ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![video_id], |r| {
            Ok(VideoNote {
                id: r.get(0)?,
                video_id: r.get(1)?,
                timestamp_secs: r.get::<_, i64>(2)?.max(0) as u64,
                note: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for n in rows {
            out.push(n?);
        }
        Ok(out)
    }

    pub fn delete_video_note(&self, id: i64) -> Result<(), DbError> {
        self.conn.execute("DELETE FROM video_notes WHERE id = ?1", params![id])?;
        Ok(())
    }

    // --- Search History ---

    pub fn record_search_query(&self, query: &str) -> Result<(), DbError> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(());
        }
        let now = Local::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO search_history (query, used_at) VALUES (?1, ?2)
             ON CONFLICT(query) DO UPDATE SET used_at = excluded.used_at",
            params![q, now],
        )?;
        Ok(())
    }

    pub fn list_recent_searches(&self, prefix: &str, limit: usize) -> Vec<String> {
        let pattern = format!("{}%", escape_like(prefix.trim()));
        let Ok(mut stmt) = self.conn.prepare(
            r"SELECT query FROM search_history WHERE query LIKE ?1 ESCAPE '\' ORDER BY used_at DESC LIMIT ?2",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![pattern, limit as i64], |r| r.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    // --- Youtube_MediaPlayer Transfer Queue (shared bridge table) ---

    pub fn enqueue_for_mediaplayer(
        &mut self,
        video: &VideoSummary,
        target_playlist_id: &str,
    ) -> Result<i64, DbError> {
        let now = Local::now().to_rfc3339();
        // 既に同じ pending 項目があれば重複追加しない（冪等性）
        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM player_transfer_queue
                 WHERE video_id = ?1 AND target_playlist_id = ?2 AND status = 'pending'",
                params![video.video_id, target_playlist_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
        self.conn.execute(
            "INSERT INTO player_transfer_queue (
                video_id, title, channel, channel_id, duration_secs, duration,
                thumbnail_url, target_playlist_id, status, created_at, imported_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9, '')",
            params![
                video.video_id,
                video.title,
                video.channel,
                video.channel_id,
                video.duration_secs as i64,
                video.duration,
                video.thumbnail_url,
                target_playlist_id,
                now,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// 一時保存の一覧（追加順）。表は以前の「MPへ送る」と共通で、同じ動画は1件にまとめる。
    pub fn list_temp(&self) -> Result<Vec<VideoSummary>, DbError> {
        let mut seen = HashSet::new();
        Ok(self
            .list_pending_transfers()?
            .into_iter()
            .filter(|t| seen.insert(t.video_id.clone()))
            .map(|t| VideoSummary {
                thumbnail_url: if t.thumbnail_url.is_empty() {
                    format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", t.video_id)
                } else {
                    t.thumbnail_url
                },
                video_id: t.video_id,
                title: t.title,
                channel: t.channel,
                channel_id: t.channel_id,
                duration_secs: t.duration_secs,
                duration: t.duration,
                source_context: "temp".to_string(),
                ..Default::default()
            })
            .collect())
    }

    /// 一時保存から外す。video_id が None なら空にする。
    pub fn remove_temp(&mut self, video_id: Option<&str>) -> Result<(), DbError> {
        self.conn.execute(
            "DELETE FROM player_transfer_queue
             WHERE status = 'pending' AND (?1 IS NULL OR video_id = ?1)",
            params![video_id],
        )?;
        Ok(())
    }

    pub fn list_pending_transfers(&self) -> Result<Vec<PlayerTransferItem>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, video_id, title, channel, channel_id, duration_secs, duration,
                    thumbnail_url, target_playlist_id, status, created_at
             FROM player_transfer_queue
             WHERE status = 'pending'
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PlayerTransferItem {
                id: r.get(0)?,
                video_id: r.get(1)?,
                title: r.get(2)?,
                channel: r.get(3)?,
                channel_id: r.get(4)?,
                duration_secs: r.get::<_, i64>(5)?.max(0) as u64,
                duration: r.get(6)?,
                thumbnail_url: r.get(7)?,
                target_playlist_id: r.get(8)?,
                status: r.get(9)?,
                created_at: r.get(10)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn watch_later_ids(&self) -> HashSet<String> {
        let Ok(mut stmt) = self.conn.prepare("SELECT video_id FROM watch_later") else {
            return HashSet::new();
        };
        let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
            return HashSet::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn annotate_progress(&self, videos: &mut [VideoSummary]) {
        if videos.is_empty() {
            return;
        }
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT last_position_secs, duration_secs, completed FROM watch_history WHERE video_id = ?1",
        ) else {
            return;
        };
        for v in videos.iter_mut() {
            if v.video_id.is_empty() {
                continue;
            }
            if let Ok(Some((pos, dur, completed))) = stmt
                .query_row(params![v.video_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?.max(0) as u64,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)? != 0,
                    ))
                })
                .optional()
            {
                if completed {
                    v.progress_ratio = 1.0;
                } else if dur > 0 {
                    v.progress_ratio = (pos as f32 / dur as f32).clamp(0.0, 1.0);
                } else if v.duration_secs > 0 {
                    v.progress_ratio = (pos as f32 / v.duration_secs as f32).clamp(0.0, 1.0);
                }
            }
        }
    }
}

fn init_schema(conn: &Connection) -> Result<(), DbError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS browser_settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS watch_history (
            video_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            channel TEXT NOT NULL,
            channel_id TEXT NOT NULL,
            channel_url TEXT NOT NULL,
            duration_secs INTEGER NOT NULL DEFAULT 0,
            duration TEXT NOT NULL DEFAULT '',
            thumbnail_url TEXT NOT NULL DEFAULT '',
            watched_at TEXT NOT NULL,
            last_position_secs INTEGER NOT NULL DEFAULT 0,
            watch_count INTEGER NOT NULL DEFAULT 1,
            completed INTEGER NOT NULL DEFAULT 0,
            source_context TEXT NOT NULL DEFAULT '',
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_watch_history_watched_at ON watch_history(watched_at DESC);

        CREATE TABLE IF NOT EXISTS deleted_history (
            video_id TEXT PRIMARY KEY,
            deleted_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS watch_later (
            video_id TEXT PRIMARY KEY,
            playlist_item_id TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL,
            channel TEXT NOT NULL,
            channel_id TEXT NOT NULL DEFAULT '',
            duration_secs INTEGER NOT NULL DEFAULT 0,
            duration TEXT NOT NULL DEFAULT '',
            thumbnail_url TEXT NOT NULL DEFAULT '',
            position INTEGER NOT NULL DEFAULT 0,
            added_at TEXT NOT NULL,
            synced INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS subscriptions (
            channel_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            handle TEXT NOT NULL DEFAULT '',
            avatar_url TEXT NOT NULL DEFAULT '',
            is_live INTEGER NOT NULL DEFAULT 0,
            pinned INTEGER NOT NULL DEFAULT 0,
            category TEXT NOT NULL DEFAULT '',
            last_checked_at TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS video_notes (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            video_id TEXT NOT NULL,
            timestamp_secs INTEGER NOT NULL DEFAULT 0,
            note TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_video_notes_vid ON video_notes(video_id);

        CREATE TABLE IF NOT EXISTS search_history (
            query TEXT PRIMARY KEY,
            used_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS player_transfer_queue (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            video_id TEXT NOT NULL,
            title TEXT NOT NULL,
            channel TEXT NOT NULL,
            channel_id TEXT NOT NULL DEFAULT '',
            duration_secs INTEGER NOT NULL DEFAULT 0,
            duration TEXT NOT NULL DEFAULT '',
            thumbnail_url TEXT NOT NULL DEFAULT '',
            target_playlist_id TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'pending',
            created_at TEXT NOT NULL,
            imported_at TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_transfer_status ON player_transfer_queue(status, id);
        ",
    )?;

    // 既存 DB 向けマイグレーション: subscriptions.category カラム追加
    let has_category_col = {
        let mut stmt = conn.prepare("PRAGMA table_info(subscriptions)")?;
        let mut rows = stmt.query([])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            if name == "category" {
                found = true;
                break;
            }
        }
        found
    };
    if !has_category_col {
        conn.execute(
            "ALTER TABLE subscriptions ADD COLUMN category TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }

    conn.execute(
        "INSERT INTO schema_meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![SCHEMA_VERSION],
    )?;
    conn.execute(
        "INSERT INTO schema_meta (key, value) VALUES ('app_name', 'YoutubeBrowser')
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [],
    )?;
    Ok(())
}

fn prune_old_backups(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|s| s.starts_with("browser_") && s.ends_with(".db"))
        })
        .collect();
    files.sort();
    while files.len() > keep {
        let oldest = files.remove(0);
        let _ = std::fs::remove_file(oldest);
    }
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn history_upsert_progress_and_resume() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("browser.db");
        let mut db = BrowserDb::open(&db_path).unwrap();

        let v = VideoSummary {
            video_id: "dQw4w9WgXcQ".to_string(),
            title: "Test Video".to_string(),
            channel: "Test Channel".to_string(),
            channel_id: "UC12345".to_string(),
            duration_secs: 200,
            duration: "3:20".to_string(),
            ..Default::default()
        };

        db.record_watch_start(&v, "home").unwrap();
        db.update_watch_progress("dQw4w9WgXcQ", 75, 200).unwrap();
        assert_eq!(db.get_resume_position("dQw4w9WgXcQ"), Some(75));

        db.record_watch_start(&v, "search").unwrap();
        let items = db.query_history("Test", false, 20).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].watch_count, 2);

        // Near completion clears resume
        db.update_watch_progress("dQw4w9WgXcQ", 195, 200).unwrap();
        assert_eq!(db.get_resume_position("dQw4w9WgXcQ"), None);
        // 一度見終えた動画を見直している途中なら、そこから続ける。
        db.update_watch_progress("dQw4w9WgXcQ", 40, 200).unwrap();
        assert_eq!(db.get_resume_position("dQw4w9WgXcQ"), Some(40));
    }

    #[test]
    fn transfer_queue_is_idempotent_while_pending() {
        let dir = TempDir::new().unwrap();
        let mut db = BrowserDb::open(&dir.path().join("browser.db")).unwrap();

        let v = VideoSummary {
            video_id: "abc12345678".to_string(),
            title: "Song".to_string(),
            channel: "Artist".to_string(),
            ..Default::default()
        };
        let id1 = db.enqueue_for_mediaplayer(&v, "PL001").unwrap();
        let id2 = db.enqueue_for_mediaplayer(&v, "PL001").unwrap();
        assert_eq!(id1, id2);
        assert_eq!(db.list_pending_transfers().unwrap().len(), 1);
    }

    #[test]
    fn subscription_categories_survive_refresh() {
        let dir = TempDir::new().unwrap();
        let mut db = BrowserDb::open(&dir.path().join("browser.db")).unwrap();

        let ch = ChannelSummary {
            channel_id: "UCcat123".to_string(),
            title: "Tech Channel".to_string(),
            ..Default::default()
        };
        db.replace_subscriptions(&[ch.clone()]).unwrap();
        db.update_channel_categories(&[("UCcat123".to_string(), "技術".to_string())])
            .unwrap();

        // Re-syncing from guide must preserve assigned category
        db.replace_subscriptions(&[ch]).unwrap();
        let subs = db.list_subscriptions().unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].category, "技術");
    }

    #[test]
    fn like_queries_escape_wildcards() {
        let dir = TempDir::new().unwrap();
        let mut db = BrowserDb::open(&dir.path().join("browser.db")).unwrap();

        let v1 = VideoSummary {
            video_id: "vid100pct".to_string(),
            title: "100% Pure Rust".to_string(),
            channel: "Rust_Dev".to_string(),
            ..Default::default()
        };
        let v2 = VideoSummary {
            video_id: "vidplain".to_string(),
            title: "1000 Pure Cpp".to_string(),
            channel: "RustXDev".to_string(),
            ..Default::default()
        };
        db.record_watch_start(&v1, "test").unwrap();
        db.record_watch_start(&v2, "test").unwrap();
        db.upsert_watch_later(&v1, false).unwrap();
        db.upsert_watch_later(&v2, false).unwrap();
        db.record_search_query("100%_test").unwrap();
        db.record_search_query("100X_test").unwrap();

        let hist = db.query_history("100%", false, 20).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].video_id, "vid100pct");

        let wl = db.list_watch_later("Rust_Dev").unwrap();
        assert_eq!(wl.len(), 1);
        assert_eq!(wl[0].video_id, "vid100pct");

        let recent = db.list_recent_searches("100%", 10);
        assert_eq!(recent, vec!["100%_test".to_string()]);
    }

    #[test]
    fn temp_list_dedupes_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = BrowserDb::open(&dir.path().join("t.db")).unwrap();
        let v = |id: &str| VideoSummary {
            video_id: id.to_string(),
            ..Default::default()
        };
        db.enqueue_for_mediaplayer(&v("a"), "").unwrap();
        db.enqueue_for_mediaplayer(&v("a"), "PL_old").unwrap();
        db.enqueue_for_mediaplayer(&v("b"), "").unwrap();
        let ids = |db: &BrowserDb| db.list_temp().unwrap().into_iter().map(|v| v.video_id).collect::<Vec<_>>();
        assert_eq!(ids(&db), ["a", "b"]);
        db.remove_temp(Some("a")).unwrap();
        assert_eq!(ids(&db), ["b"]);
        db.remove_temp(None).unwrap();
        assert!(ids(&db).is_empty());
    }
}
