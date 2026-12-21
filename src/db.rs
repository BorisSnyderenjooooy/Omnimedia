use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::models::{LocalMusicFolder, MangaResumeInfo, MediaItem, MediaType, SourceManga, TrackerIds, VideoAddon, WatchHistoryEntry};

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let conn = Connection::open(path)?;
        let db = Self { conn };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS media_items (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                creator TEXT NOT NULL DEFAULT 'Unknown',
                description TEXT NOT NULL DEFAULT '',
                media_type TEXT NOT NULL,
                year INTEGER,
                rating REAL,
                source TEXT NOT NULL,
                cover_url TEXT,
                external_url TEXT,
                local_path TEXT,
                tracker_ids_json TEXT NOT NULL,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                added_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS custom_lists (
                name TEXT PRIMARY KEY,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS list_entries (
                list_name TEXT NOT NULL,
                media_id TEXT NOT NULL,
                added_at TEXT NOT NULL,
                PRIMARY KEY (list_name, media_id)
            );

            CREATE TABLE IF NOT EXISTS extension_library (
                id TEXT PRIMARY KEY,
                manga_id INTEGER NOT NULL,
                title TEXT NOT NULL,
                author TEXT NOT NULL,
                description TEXT NOT NULL,
                source TEXT NOT NULL,
                cover_url TEXT,
                added_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS manga_read_chapters (
                chapter_id TEXT PRIMARY KEY,
                manga_id INTEGER NOT NULL,
                chapter_num TEXT NOT NULL,
                last_page INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS video_addons (
                manifest_url TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL,
                added_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS watch_progress (
                media_key TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                episode_label TEXT NOT NULL DEFAULT '',
                stream_url TEXT NOT NULL DEFAULT '',
                position_secs REAL NOT NULL,
                duration_secs REAL NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS manga_resume (
                manga_id INTEGER PRIMARY KEY,
                chapter_id TEXT NOT NULL,
                chapter_num TEXT NOT NULL,
                last_page INTEGER NOT NULL DEFAULT 0,
                scroll_y REAL NOT NULL DEFAULT 0.0,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS media_completion (
                item_key TEXT PRIMARY KEY,
                title_lower TEXT NOT NULL,
                status TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS local_music_folders (
                folder_path TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                added_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS local_music_playlists (
                name TEXT PRIMARY KEY,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS local_music_playlist_tracks (
                playlist_name TEXT NOT NULL,
                file_path TEXT NOT NULL,
                added_at TEXT NOT NULL,
                PRIMARY KEY (playlist_name, file_path)
            );

            CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )?;

        let _ = self.conn.execute("ALTER TABLE media_items ADD COLUMN creator TEXT NOT NULL DEFAULT 'Unknown'", []);
        let _ = self.conn.execute("ALTER TABLE media_items ADD COLUMN description TEXT NOT NULL DEFAULT ''", []);
        let _ = self.conn.execute("ALTER TABLE media_items ADD COLUMN cover_url TEXT", []);
        let _ = self.conn.execute("ALTER TABLE watch_progress ADD COLUMN episode_label TEXT NOT NULL DEFAULT ''", []);
        let _ = self.conn.execute("ALTER TABLE watch_progress ADD COLUMN stream_url TEXT NOT NULL DEFAULT ''", []);
        let _ = self.conn.execute("ALTER TABLE watch_progress ADD COLUMN media_type TEXT NOT NULL DEFAULT 'movie'", []);
        let _ = self.conn.execute("ALTER TABLE watch_progress ADD COLUMN watched INTEGER NOT NULL DEFAULT 0", []);

        for default_list in ["Favorites", "Watchlist", "Playing Now", "Manga to Read"] {
            let _ = self.create_list(default_list);
        }

        if self.get_setting("migrated_v3_lists").is_none() {
            let _ = self.conn.execute(
                "INSERT OR IGNORE INTO list_entries (list_name, media_id, added_at)
                 SELECT 'Favorites', id, added_at FROM media_items WHERE is_favorite = 1",
                [],
            );
            let _ = self.set_setting("migrated_v3_lists", "1");
        }

        let _ = self.conn.execute(
            "ALTER TABLE list_entries ADD COLUMN position INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = self.deduplicate_all_lists();
        if let Ok(lists) = self.get_lists() {
            for lname in lists {
                let _ = self.ensure_list_positions(&lname);
            }
        }
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.conn
            .query_row("SELECT value FROM app_settings WHERE key = ?1", params![key], |r| r.get(0))
            .ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn create_list(&self, name: &str) -> Result<()> {
        let trimmed = name.trim();
        if trimmed.is_empty() { return Ok(()); }
        self.conn.execute(
            "INSERT OR IGNORE INTO custom_lists (name, created_at) VALUES (?1, ?2)",
            params![trimmed, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn delete_list(&self, name: &str) -> Result<()> {
        if name == "Favorites" { return Ok(()); }
        self.conn.execute("DELETE FROM list_entries WHERE list_name = ?1", params![name])?;
        self.conn.execute("DELETE FROM custom_lists WHERE name = ?1", params![name])?;
        Ok(())
    }

    pub fn get_lists(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT name FROM custom_lists ORDER BY created_at ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn upsert_media(&self, item: &MediaItem) -> Result<()> {
        let tracker_json = serde_json::to_string(&item.tracker_ids)?;
        self.conn.execute(
            "INSERT INTO media_items (
                id, title, creator, description, media_type, year, rating, source,
                cover_url, external_url, local_path, tracker_ids_json, is_favorite, added_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                creator = excluded.creator,
                description = excluded.description,
                cover_url = excluded.cover_url,
                external_url = excluded.external_url,
                is_favorite = excluded.is_favorite,
                local_path = excluded.local_path",
            params![
                item.id, item.title, item.creator, item.description, item.media_type.as_str(),
                item.year, item.rating, item.source, item.cover_url, item.external_url,
                item.local_path, tracker_json, item.is_favorite as i32, item.added_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn is_in_list(&self, list_name: &str, media_id: &str, title: &str, media_type: &str) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM list_entries le
                 INNER JOIN media_items m ON m.id = le.media_id
                 WHERE le.list_name = ?1
                   AND (le.media_id = ?2 OR (LOWER(TRIM(m.title)) = LOWER(TRIM(?3)) AND m.media_type = ?4))
                 LIMIT 1",
                params![list_name, media_id, title, media_type],
                |_| Ok(1i32),
            )
            .is_ok()
    }

    pub fn is_in_any_list(&self, media_id: &str, title: &str, media_type: &str) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM list_entries le
                 INNER JOIN media_items m ON m.id = le.media_id
                 WHERE le.media_id = ?1 OR (LOWER(TRIM(m.title)) = LOWER(TRIM(?2)) AND m.media_type = ?3)
                 LIMIT 1",
                params![media_id, title, media_type],
                |_| Ok(1i32),
            )
            .is_ok()
    }

    pub fn get_lists_with_counts(&self) -> Result<Vec<(String, usize)>> {
        let lists = self.get_lists()?;
        let mut out = Vec::with_capacity(lists.len());
        for name in lists {
            let cnt: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM list_entries WHERE list_name = ?1",
                    params![name],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            out.push((name, cnt.max(0) as usize));
        }
        Ok(out)
    }

    pub fn ensure_list_positions(&self, list_name: &str) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT media_id, position FROM list_entries WHERE list_name = ?1 ORDER BY position ASC, added_at ASC",
        )?;
        let rows: Vec<(String, i64)> = stmt
            .query_map(params![list_name], |r| Ok((r.get(0)?, r.get(1)?)))?
            .flatten()
            .collect();
        if rows.is_empty() {
            return Ok(());
        }
        let needs_fix = rows.iter().enumerate().any(|(idx, (_, pos))| *pos != idx as i64);
        if needs_fix {
            for (idx, (mid, _)) in rows.iter().enumerate() {
                let _ = self.conn.execute(
                    "UPDATE list_entries SET position = ?1 WHERE list_name = ?2 AND media_id = ?3",
                    params![idx as i64, list_name, mid],
                );
            }
        }
        Ok(())
    }

    pub fn reorder_list_item(&self, list_name: &str, from_idx: usize, to_idx: usize) -> Result<()> {
        self.ensure_list_positions(list_name)?;
        let mut stmt = self.conn.prepare(
            "SELECT media_id FROM list_entries WHERE list_name = ?1 ORDER BY position ASC, added_at ASC",
        )?;
        let mut ids: Vec<String> = stmt
            .query_map(params![list_name], |r| r.get(0))?
            .flatten()
            .collect();
        if from_idx >= ids.len() || to_idx >= ids.len() || from_idx == to_idx {
            return Ok(());
        }
        let moved = ids.remove(from_idx);
        ids.insert(to_idx, moved);
        for (idx, mid) in ids.iter().enumerate() {
            self.conn.execute(
                "UPDATE list_entries SET position = ?1 WHERE list_name = ?2 AND media_id = ?3",
                params![idx as i64, list_name, mid],
            )?;
        }
        Ok(())
    }

    pub fn remove_matching_from_list(&self, list_name: &str, media_id: &str, title: &str, media_type: &str) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT le.media_id FROM list_entries le
             INNER JOIN media_items m ON m.id = le.media_id
             WHERE le.list_name = ?1
               AND (le.media_id = ?2 OR (LOWER(TRIM(m.title)) = LOWER(TRIM(?3)) AND m.media_type = ?4))",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![list_name, media_id, title, media_type], |r| r.get(0))?
            .flatten()
            .collect();
        for mid in ids {
            let _ = self.remove_from_list(list_name, &mid);
        }
        let _ = self.ensure_list_positions(list_name);
        Ok(())
    }

    pub fn add_to_list(&self, list_name: &str, item: &MediaItem) -> Result<bool> {
        self.create_list(list_name)?;
        if self.is_in_list(list_name, &item.id, &item.title, item.media_type.as_str()) {
            let _ = self.upsert_media(item);
            return Ok(false);
        }
        self.upsert_media(item)?;
        let next_pos: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM list_entries WHERE list_name = ?1",
                params![list_name],
                |r| r.get(0),
            )
            .unwrap_or(0);
        self.conn.execute(
            "INSERT OR IGNORE INTO list_entries (list_name, media_id, added_at, position) VALUES (?1, ?2, ?3, ?4)",
            params![list_name, item.id, Utc::now().to_rfc3339(), next_pos],
        )?;
        Ok(true)
    }

    pub fn deduplicate_all_lists(&self) -> Result<usize> {
        let mut stmt = self.conn.prepare(
            "SELECT le.list_name, le.media_id, LOWER(TRIM(m.title)), m.media_type
             FROM list_entries le
             INNER JOIN media_items m ON m.id = le.media_id
             ORDER BY le.added_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut seen: HashSet<(String, String, String)> = HashSet::new();
        let mut to_remove: Vec<(String, String)> = Vec::new();
        for r in rows.flatten() {
            let key = (r.0.clone(), r.2, r.3);
            if !seen.insert(key) {
                to_remove.push((r.0, r.1));
            }
        }
        let removed = to_remove.len();
        for (lname, mid) in to_remove {
            let _ = self.remove_from_list(&lname, &mid);
        }
        Ok(removed)
    }

    pub fn remove_from_list(&self, list_name: &str, media_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM list_entries WHERE list_name = ?1 AND media_id = ?2",
            params![list_name, media_id],
        )?;
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM list_entries WHERE media_id = ?1", params![media_id], |r| r.get(0))
            .unwrap_or(0);
        if count == 0 {
            let _ = self.conn.execute("UPDATE media_items SET is_favorite = 0 WHERE id = ?1", params![media_id]);
        }
        let _ = self.ensure_list_positions(list_name);
        Ok(())
    }

    pub fn list_items_in(&self, list_name: &str) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.title, m.creator, m.description, m.media_type, m.year, m.rating,
                    m.source, m.cover_url, m.external_url, m.local_path, m.tracker_ids_json,
                    m.is_favorite, m.added_at
             FROM media_items m
             INNER JOIN list_entries le ON m.id = le.media_id
             WHERE le.list_name = ?1
             ORDER BY le.position ASC, le.added_at ASC",
        )?;

        let rows = stmt.query_map(params![list_name], |row| {
            let media_type_str: String = row.get(4)?;
            let tracker_json: String = row.get(11)?;
            let added_str: String = row.get(13)?;
            let is_fav: i32 = row.get(12)?;

            Ok(MediaItem {
                id: row.get(0)?,
                title: row.get(1)?,
                creator: row.get(2)?,
                description: row.get(3)?,
                media_type: MediaType::from_str(&media_type_str),
                year: row.get(5)?,
                rating: row.get(6)?,
                source: row.get(7)?,
                cover_url: row.get(8)?,
                external_url: row.get(9)?,
                local_path: row.get(10)?,
                popularity: 0.0,
                tracker_ids: serde_json::from_str::<TrackerIds>(&tracker_json).unwrap_or_default(),
                is_favorite: is_fav != 0,
                added_at: DateTime::parse_from_rfc3339(&added_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            })
        })?;

        let mut items = Vec::new();
        for r in rows { items.push(r?); }
        Ok(items)
    }

    // --- Manga Extension Library & Chapter Progress (Mihon-style!) ---
    pub fn save_to_ext_library(&self, manga: &SourceManga) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO extension_library (id, manga_id, title, author, description, source, cover_url, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![manga.id, manga.manga_id, manga.title, manga.author, manga.description, manga.source, manga.cover_url, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn remove_from_ext_library(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM extension_library WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn list_ext_library(&self) -> Result<Vec<SourceManga>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, manga_id, title, author, description, source, cover_url FROM extension_library ORDER BY added_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SourceManga {
                id: r.get(0)?,
                manga_id: r.get(1)?,
                title: r.get(2)?,
                author: r.get(3)?,
                description: r.get(4)?,
                source: r.get(5)?,
                cover_url: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn mark_chapter_read(&self, chapter_id: &str, manga_id: i64, chapter_num: &str, last_page: i32) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO manga_read_chapters (chapter_id, manga_id, chapter_num, last_page, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![chapter_id, manga_id, chapter_num, last_page, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn unmark_chapter_read(&self, chapter_id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM manga_read_chapters WHERE chapter_id = ?1", params![chapter_id])?;
        Ok(())
    }

    pub fn unmark_all_chapters_for_manga(&self, manga_id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM manga_read_chapters WHERE manga_id = ?1", params![manga_id])?;
        Ok(())
    }

    pub fn get_read_chapters_for_manga(&self, manga_id: i64) -> HashSet<String> {
        let mut set = HashSet::new();
        if let Ok(mut stmt) = self.conn.prepare("SELECT chapter_id FROM manga_read_chapters WHERE manga_id = ?1") {
            if let Ok(rows) = stmt.query_map(params![manga_id], |r| r.get::<_, String>(0)) {
                for r in rows.flatten() { set.insert(r); }
            }
        }
        set
    }

    // --- Video Addons & Watch Progress ("Remember where I was") ---
    pub fn save_video_addon(&self, addon: &VideoAddon) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO video_addons (manifest_url, name, description, added_at) VALUES (?1, ?2, ?3, ?4)",
            params![addon.manifest_url, addon.name, addon.description, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn remove_video_addon(&self, manifest_url: &str) -> Result<()> {
        self.conn.execute("DELETE FROM video_addons WHERE manifest_url = ?1", params![manifest_url])?;
        Ok(())
    }

    pub fn list_video_addons(&self) -> Result<Vec<VideoAddon>> {
        let mut stmt = self.conn.prepare(
            "SELECT manifest_url, name, description FROM video_addons ORDER BY added_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(VideoAddon {
                manifest_url: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn save_watch_progress(
        &self,
        media_key: &str,
        media_type: &str,
        title: &str,
        episode_label: &str,
        stream_url: &str,
        pos: f64,
        dur: f64,
    ) -> Result<()> {
        if dur <= 1.0 || pos < 2.0 { return Ok(()); }
        let prev_watched: i32 = self
            .conn
            .query_row("SELECT watched FROM watch_progress WHERE media_key = ?1", params![media_key], |r| r.get(0))
            .unwrap_or(0);
        // Mark as Watched if played >= 5 minutes (300s) OR >= 85% of duration
        let is_watched = if prev_watched != 0 || pos >= 300.0 || (pos / dur) >= 0.85 { 1 } else { 0 };
        self.conn.execute(
            "INSERT OR REPLACE INTO watch_progress (media_key, media_type, title, episode_label, stream_url, position_secs, duration_secs, watched, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![media_key, media_type, title, episode_label, stream_url, pos, dur, is_watched, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn set_watch_status_manual(&self, media_key: &str, media_type: &str, title: &str, episode_label: &str, watched: bool) -> Result<()> {
        let existing = self.get_watch_progress(media_key);
        let (pos, dur) = existing.unwrap_or((if watched { 300.0 } else { 0.0 }, 300.0));
        let prev_url: String = self
            .conn
            .query_row("SELECT stream_url FROM watch_progress WHERE media_key = ?1", params![media_key], |r| r.get(0))
            .unwrap_or_default();
        self.conn.execute(
            "INSERT OR REPLACE INTO watch_progress (media_key, media_type, title, episode_label, stream_url, position_secs, duration_secs, watched, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![media_key, media_type, title, episode_label, prev_url, pos, dur, if watched { 1 } else { 0 }, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn is_key_watched(&self, media_key: &str) -> bool {
        self.conn
            .query_row("SELECT watched FROM watch_progress WHERE media_key = ?1", params![media_key], |r| r.get::<_, i32>(0))
            .map(|w| w != 0)
            .unwrap_or(false)
    }

    pub fn get_last_used_stream_url(&self, media_key: &str) -> Option<String> {
        self.conn
            .query_row("SELECT stream_url FROM watch_progress WHERE media_key = ?1", params![media_key], |r| r.get::<_, String>(0))
            .ok()
            .filter(|s| !s.is_empty())
    }

    pub fn get_watch_progress(&self, media_key: &str) -> Option<(f64, f64)> {
        self.conn
            .query_row(
                "SELECT position_secs, duration_secs FROM watch_progress WHERE media_key = ?1",
                params![media_key],
                |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?)),
            )
            .ok()
    }

    /// Computes show-level status: "Watched" ONLY when all episodes are watched,
    /// "Started" if at least 1 episode was started/watched, or "" otherwise.
    pub fn get_series_watch_badge(&self, series_id: &str, total_episodes: usize) -> String {
        let prefix = format!("{}:%", series_id);
        let watched_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM watch_progress WHERE media_key LIKE ?1 AND watched = 1", params![&prefix], |r| r.get(0))
            .unwrap_or(0);
        let started_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM watch_progress WHERE media_key LIKE ?1", params![&prefix], |r| r.get(0))
            .unwrap_or(0);
        if total_episodes > 0 && watched_count >= total_episodes as i64 {
            "✓ Watched".into()
        } else if started_count > 0 {
            format!("▶ Started ({} ep)", started_count)
        } else {
            String::new()
        }
    }

    pub fn list_watch_history(&self) -> Result<Vec<WatchHistoryEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT media_key, media_type, title, episode_label, stream_url, position_secs, duration_secs, watched, updated_at
             FROM watch_progress
             ORDER BY updated_at DESC
             LIMIT 60",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WatchHistoryEntry {
                media_key: r.get(0)?,
                media_type: r.get(1)?,
                title: r.get(2)?,
                episode_label: r.get(3)?,
                stream_url: r.get(4)?,
                position_secs: r.get(5)?,
                duration_secs: r.get(6)?,
                watched: r.get::<_, i32>(7)? != 0,
                updated_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    // --- Manga Exact Chapter + Scroll Resume ---
    pub fn save_manga_resume(&self, manga_id: i64, chapter_id: &str, chapter_num: &str, last_page: i32, scroll_y: f32) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO manga_resume (manga_id, chapter_id, chapter_num, last_page, scroll_y, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![manga_id, chapter_id, chapter_num, last_page, scroll_y, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn get_manga_resume(&self, manga_id: i64) -> Option<MangaResumeInfo> {
        self.conn
            .query_row(
                "SELECT manga_id, chapter_id, chapter_num, last_page, scroll_y FROM manga_resume WHERE manga_id = ?1",
                params![manga_id],
                |r| Ok(MangaResumeInfo {
                    manga_id: r.get(0)?,
                    chapter_id: r.get(1)?,
                    chapter_num: r.get(2)?,
                    last_page: r.get(3)?,
                    scroll_y: r.get(4)?,
                }),
            )
            .ok()
    }

    // --- Universal Media Completion Status (Played / Watched / Heard / Read) ---
    pub fn set_media_completion(&self, item_key: &str, title: &str, status: &str) -> Result<()> {
        if status.is_empty() {
            self.conn.execute("DELETE FROM media_completion WHERE item_key = ?1", params![item_key])?;
        } else {
            self.conn.execute(
                "INSERT OR REPLACE INTO media_completion (item_key, title_lower, status, updated_at) VALUES (?1, ?2, ?3, ?4)",
                params![item_key, title.trim().to_lowercase(), status, Utc::now().to_rfc3339()],
            )?;
        }
        Ok(())
    }

    /// Checks BOTH manual completion (`Played`/`Watched`/`Heard`/`Read`) AND automatic
    /// `watch_progress` (by IMDb ID or title match!) so Unified Search always shows `✓ Watched` / `▶ Started`!
    pub fn resolve_media_status(&self, item: &MediaItem) -> String {
        if let Ok(s) = self.conn.query_row(
            "SELECT status FROM media_completion WHERE item_key = ?1 OR title_lower = ?2 LIMIT 1",
            params![&item.id, item.title.trim().to_lowercase()],
            |r| r.get::<_, String>(0),
        ) {
            return s;
        }
        if let Some(imdb) = &item.tracker_ids.imdb {
            if item.media_type == MediaType::Series {
                let badge = self.get_series_watch_badge(imdb, 0);
                if !badge.is_empty() { return badge; }
            } else if self.is_key_watched(imdb) {
                return "✓ Watched".into();
            } else if self.get_watch_progress(imdb).is_some() {
                return "▶ Started".into();
            }
        }
        // Fallback: check watch_progress by title match
        let like_title = format!("{}%", item.title.trim());
        if let Ok((w, mtype)) = self.conn.query_row(
            "SELECT watched, media_type FROM watch_progress WHERE title LIKE ?1 ORDER BY updated_at DESC LIMIT 1",
            params![like_title],
            |r| Ok((r.get::<_, i32>(0)?, r.get::<_, String>(1)?)),
        ) {
            if mtype == "series" {
                return "▶ Started".into();
            }
            return if w != 0 { "✓ Watched".into() } else { "▶ Started".into() };
        }
        String::new()
    }

    pub fn remove_watch_history(&self, media_key: &str) -> Result<()> {
        self.conn.execute("DELETE FROM watch_progress WHERE media_key = ?1", params![media_key])?;
        Ok(())
    }

    // --- Full App Configuration Backup / Restore Helpers (`.ombackup`) ---
    pub fn list_all_settings(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self.conn.prepare("SELECT key, value FROM app_settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut map = HashMap::new();
        for r in rows {
            let (k, v) = r?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn list_all_media_items(&self) -> Result<Vec<MediaItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, creator, description, media_type, year, rating,
                    source, cover_url, external_url, local_path, tracker_ids_json,
                    is_favorite, added_at
             FROM media_items",
        )?;
        let rows = stmt.query_map([], |row| {
            let media_type_str: String = row.get(4)?;
            let tracker_json: String = row.get(11)?;
            let added_str: String = row.get(13)?;
            let is_fav: i32 = row.get(12)?;
            Ok(MediaItem {
                id: row.get(0)?,
                title: row.get(1)?,
                creator: row.get(2)?,
                description: row.get(3)?,
                media_type: MediaType::from_str(&media_type_str),
                year: row.get(5)?,
                rating: row.get(6)?,
                source: row.get(7)?,
                cover_url: row.get(8)?,
                external_url: row.get(9)?,
                local_path: row.get(10)?,
                popularity: 0.0,
                tracker_ids: serde_json::from_str::<TrackerIds>(&tracker_json).unwrap_or_default(),
                is_favorite: is_fav != 0,
                added_at: DateTime::parse_from_rfc3339(&added_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            })
        })?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn list_all_list_entries(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare("SELECT list_name, media_id FROM list_entries")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn list_all_media_completions(&self) -> Result<Vec<(String, String, String)>> {
        let mut stmt = self.conn.prepare("SELECT item_key, title_lower, status FROM media_completion")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn list_all_read_chapters(&self) -> Result<Vec<(String, i64, String, i32)>> {
        let mut stmt = self.conn.prepare("SELECT chapter_id, manga_id, chapter_num, last_page FROM manga_read_chapters")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn list_all_manga_resumes(&self) -> Result<Vec<MangaResumeInfo>> {
        let mut stmt = self.conn.prepare("SELECT manga_id, chapter_id, chapter_num, last_page, scroll_y FROM manga_resume")?;
        let rows = stmt.query_map([], |r| {
            Ok(MangaResumeInfo {
                manga_id: r.get(0)?,
                chapter_id: r.get(1)?,
                chapter_num: r.get(2)?,
                last_page: r.get(3)?,
                scroll_y: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn restore_list_entry(&self, list_name: &str, media_id: &str) -> Result<()> {
        self.create_list(list_name)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO list_entries (list_name, media_id, added_at) VALUES (?1, ?2, ?3)",
            params![list_name, media_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn restore_watch_entry(&self, e: &WatchHistoryEntry) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO watch_progress (media_key, media_type, title, episode_label, stream_url, position_secs, duration_secs, watched, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                e.media_key, e.media_type, e.title, e.episode_label, e.stream_url,
                e.position_secs, e.duration_secs, if e.watched { 1 } else { 0 }, e.updated_at
            ],
        )?;
        Ok(())
    }

    // --- Local Music Folders (Folder = Playlist) & Custom Local Playlists ---
    pub fn add_local_music_folder(&self, folder_path: &str, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO local_music_folders (folder_path, name, added_at) VALUES (?1, ?2, ?3)",
            params![folder_path, name, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn remove_local_music_folder(&self, folder_path: &str) -> Result<()> {
        self.conn.execute("DELETE FROM local_music_folders WHERE folder_path = ?1", params![folder_path])?;
        Ok(())
    }

    pub fn list_local_music_folders(&self) -> Result<Vec<LocalMusicFolder>> {
        let mut stmt = self.conn.prepare("SELECT folder_path, name FROM local_music_folders ORDER BY name ASC")?;
        let rows = stmt.query_map([], |r| Ok(LocalMusicFolder { folder_path: r.get(0)?, name: r.get(1)? }))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn create_local_music_playlist(&self, name: &str) -> Result<()> {
        let clean = name.trim();
        if clean.is_empty() { return Ok(()); }
        self.conn.execute(
            "INSERT OR IGNORE INTO local_music_playlists (name, created_at) VALUES (?1, ?2)",
            params![clean, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn delete_local_music_playlist(&self, name: &str) -> Result<()> {
        self.conn.execute("DELETE FROM local_music_playlist_tracks WHERE playlist_name = ?1", params![name])?;
        self.conn.execute("DELETE FROM local_music_playlists WHERE name = ?1", params![name])?;
        Ok(())
    }

    pub fn list_local_music_playlists(&self) -> Result<Vec<(String, usize)>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.name, (SELECT COUNT(*) FROM local_music_playlist_tracks t WHERE t.playlist_name = p.name)
             FROM local_music_playlists p ORDER BY p.name ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn add_track_to_local_playlist(&self, playlist_name: &str, file_path: &str) -> Result<()> {
        self.create_local_music_playlist(playlist_name)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO local_music_playlist_tracks (playlist_name, file_path, added_at) VALUES (?1, ?2, ?3)",
            params![playlist_name, file_path, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn remove_track_from_local_playlist(&self, playlist_name: &str, file_path: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM local_music_playlist_tracks WHERE playlist_name = ?1 AND file_path = ?2",
            params![playlist_name, file_path],
        )?;
        Ok(())
    }

    pub fn list_tracks_in_local_playlist(&self, playlist_name: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_path FROM local_music_playlist_tracks WHERE playlist_name = ?1 ORDER BY added_at ASC",
        )?;
        let rows = stmt.query_map(params![playlist_name], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    pub fn list_all_local_playlist_tracks(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare("SELECT playlist_name, file_path FROM local_music_playlist_tracks")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }
}
