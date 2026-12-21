use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use crate::db::Database;
use crate::models::{LocalMusicFolder, MangaResumeInfo, MediaItem, SourceManga, VideoAddon, WatchHistoryEntry};

const BACKUP_MAGIC: &[u8; 5] = b"OMBK\x01";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullAppBackup {
    pub format_version: u32,
    pub app_version: String,
    pub exported_at: String,
    pub settings: HashMap<String, String>,
    pub custom_lists: Vec<String>,
    pub media_items: Vec<MediaItem>,
    pub list_entries: Vec<(String, String)>,
    pub media_completions: Vec<(String, String, String)>,
    pub extension_library: Vec<SourceManga>,
    pub manga_read_chapters: Vec<(String, i64, String, i32)>,
    pub manga_resumes: Vec<MangaResumeInfo>,
    pub video_addons: Vec<VideoAddon>,
    pub watch_history: Vec<WatchHistoryEntry>,
    pub suwayomi_repos: Vec<String>,
    pub suwayomi_installed_pkgs: Vec<String>,
    #[serde(default)]
    pub local_music_folders: Vec<LocalMusicFolder>,
    #[serde(default)]
    pub local_music_playlists: Vec<String>,
    #[serde(default)]
    pub local_music_playlist_tracks: Vec<(String, String)>,
}

pub fn build_backup_snapshot(
    db: &Database,
    suwayomi_repos: Vec<String>,
    suwayomi_installed_pkgs: Vec<String>,
) -> Result<FullAppBackup> {
    Ok(FullAppBackup {
        format_version: 1,
        app_version: "1.7.0".into(),
        exported_at: Utc::now().to_rfc3339(),
        settings: db.list_all_settings()?,
        custom_lists: db.get_lists()?,
        media_items: db.list_all_media_items()?,
        list_entries: db.list_all_list_entries()?,
        media_completions: db.list_all_media_completions()?,
        extension_library: db.list_ext_library()?,
        manga_read_chapters: db.list_all_read_chapters()?,
        manga_resumes: db.list_all_manga_resumes()?,
        video_addons: db.list_video_addons()?,
        watch_history: db.list_watch_history()?,
        suwayomi_repos,
        suwayomi_installed_pkgs,
        local_music_folders: db.list_local_music_folders().unwrap_or_default(),
        local_music_playlists: db.list_local_music_playlists().unwrap_or_default().into_iter().map(|(n, _)| n).collect(),
        local_music_playlist_tracks: db.list_all_local_playlist_tracks().unwrap_or_default(),
    })
}

pub fn export_ombackup<P: AsRef<Path>>(path: P, backup: &FullAppBackup) -> Result<()> {
    let json_bytes = serde_json::to_vec_pretty(backup)?;
    let compressed = zstd::encode_all(json_bytes.as_slice(), 6)?;
    let mut file = File::create(path).context("Failed to create .ombackup file")?;
    file.write_all(BACKUP_MAGIC)?;
    file.write_all(&compressed)?;
    file.flush()?;
    Ok(())
}

pub fn import_ombackup<P: AsRef<Path>>(path: P) -> Result<FullAppBackup> {
    let mut file = File::open(path).context("Failed to open .ombackup file")?;
    let mut header = [0u8; 5];
    file.read_exact(&mut header)?;
    if &header != BACKUP_MAGIC {
        bail!("Invalid .ombackup file (magic header mismatch)");
    }
    let mut compressed = Vec::new();
    file.read_to_end(&mut compressed)?;
    let json_bytes = zstd::decode_all(compressed.as_slice())
        .context("Failed to decompress .ombackup payload")?;
    let backup: FullAppBackup =
        serde_json::from_slice(&json_bytes).context("Corrupted .ombackup JSON")?;
    Ok(backup)
}

pub fn apply_backup_to_db(db: &Database, backup: &FullAppBackup) -> Result<()> {
    for (k, v) in &backup.settings {
        let _ = db.set_setting(k, v);
    }
    for list_name in &backup.custom_lists {
        let _ = db.create_list(list_name);
    }
    for item in &backup.media_items {
        let _ = db.upsert_media(item);
    }
    for (list_name, media_id) in &backup.list_entries {
        let _ = db.restore_list_entry(list_name, media_id);
    }
    for (item_key, title_lower, status) in &backup.media_completions {
        let _ = db.set_media_completion(item_key, title_lower, status);
    }
    for manga in &backup.extension_library {
        let _ = db.save_to_ext_library(manga);
    }
    for (ch_id, mid, cnum, page) in &backup.manga_read_chapters {
        let _ = db.mark_chapter_read(ch_id, *mid, cnum, *page);
    }
    for res in &backup.manga_resumes {
        let _ = db.save_manga_resume(res.manga_id, &res.chapter_id, &res.chapter_num, res.last_page, res.scroll_y);
    }
    for addon in &backup.video_addons {
        let _ = db.save_video_addon(addon);
    }
    for w in &backup.watch_history {
        let _ = db.restore_watch_entry(w);
    }
    for f in &backup.local_music_folders {
        let _ = db.add_local_music_folder(&f.folder_path, &f.name);
    }
    for p in &backup.local_music_playlists {
        let _ = db.create_local_music_playlist(p);
    }
    for (pl, fp) in &backup.local_music_playlist_tracks {
        let _ = db.add_track_to_local_playlist(pl, fp);
    }
    Ok(())
}
