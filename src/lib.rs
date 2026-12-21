pub mod backup;
pub mod db;
pub mod extensions;
pub mod models;
pub mod music;
pub mod playlist_format;
pub mod trackers;

#[cfg(target_os = "android")]
pub mod android_bridge;

#[cfg(target_os = "android")]
slint::include_modules!();

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    android_bridge::init(&app);
    slint::android::init(app).expect("Failed to initialize Slint Android backend");
    let _ = run_mobile_app();
}

#[cfg(target_os = "android")]
fn run_mobile_app() -> anyhow::Result<()> {
    use crate::android_bridge::SafEvent;
    use crate::db::Database;
    use crate::extensions::ExtensionManager;
    use crate::models::{
        MediaItem, MediaType, MusicTrack, Playlist, RepoExtensionEntry, SourceChapter, SourceManga,
        SpotifyDevice, VideoCatalogItem, VideoEpisode, VideoStreamOption,
    };
    use crate::music::{copy_to_clipboard, MusicManager, SPOTIFY_REDIRECT_URI};
    use crate::trackers::{open_official_target, TrackerAggregator};
    use image::imageops::FilterType;
    use serde_json::{json, Value};
    use slint::{
        Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString,
        VecModel,
    };
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    let data_dir = android_bridge::internal_data_dir();
    std::fs::create_dir_all(&data_dir)?;

    let db = Arc::new(Mutex::new(Database::open(data_dir.join("library.db"))?));
    let trackers = Arc::new(TrackerAggregator::new());
    let music_mgr = Arc::new(MusicManager::new(&data_dir));
    let ext_mgr = Arc::new(ExtensionManager::new(&data_dir, String::new())?);
    let rt = Arc::new(tokio::runtime::Runtime::new()?);

    let ui = MobileWindow::new()?;
    let (top_dp, bot_dp) = android_bridge::get_safe_area_insets();
    ui.set_safe_top_inset(top_dp);
    ui.set_safe_bottom_inset(bot_dp);
    ui.set_cache_size_text(SharedString::from(format!("{:.1} MB", ext_mgr.page_cache_size_mb())));

    fn bytes_to_slint_image(bytes: &[u8], max_w: u32, max_h: u32) -> Option<Image> {
        let dyn_img = image::load_from_memory(bytes).ok()?;
        let rgba = dyn_img.resize(max_w, max_h, FilterType::Triangle).to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
        buf.make_mut_bytes().copy_from_slice(&rgba.into_raw());
        Some(Image::from_rgba8(buf))
    }

    fn apply_mobile_theme(ui: &MobileWindow, theme: &str) {
        ui.set_current_theme(SharedString::from(theme));
        if theme != "Nordic Light" {
            ui.invoke_apply_color_scheme(false);
        }
        match theme {
            "Sakura Pink" => {
                ui.set_bg_main(Color::from_rgb_u8(20, 12, 18));
                ui.set_bg_sidebar(Color::from_rgb_u8(30, 18, 27));
                ui.set_bg_card(Color::from_rgb_u8(38, 22, 34));
                ui.set_border_card(Color::from_rgb_u8(68, 36, 58));
                ui.set_accent_color(Color::from_rgb_u8(244, 114, 182));
                ui.set_text_primary(Color::from_rgb_u8(253, 242, 248));
                ui.set_text_muted(Color::from_rgb_u8(219, 179, 200));
            }
            "Emerald Dark" => {
                ui.set_bg_main(Color::from_rgb_u8(10, 18, 16));
                ui.set_bg_sidebar(Color::from_rgb_u8(15, 27, 24));
                ui.set_bg_card(Color::from_rgb_u8(20, 35, 31));
                ui.set_border_card(Color::from_rgb_u8(32, 60, 52));
                ui.set_accent_color(Color::from_rgb_u8(52, 211, 153));
                ui.set_text_primary(Color::from_rgb_u8(236, 253, 245));
                ui.set_text_muted(Color::from_rgb_u8(156, 196, 182));
            }
            "Amber OLED" => {
                ui.set_bg_main(Color::from_rgb_u8(0, 0, 0));
                ui.set_bg_sidebar(Color::from_rgb_u8(12, 12, 12));
                ui.set_bg_card(Color::from_rgb_u8(18, 18, 18));
                ui.set_border_card(Color::from_rgb_u8(46, 38, 24));
                ui.set_accent_color(Color::from_rgb_u8(251, 191, 36));
                ui.set_text_primary(Color::from_rgb_u8(255, 251, 235));
                ui.set_text_muted(Color::from_rgb_u8(168, 162, 158));
            }
            "Nordic Light" => {
                ui.invoke_apply_color_scheme(true);
                ui.set_bg_main(Color::from_rgb_u8(238, 242, 246));
                ui.set_bg_sidebar(Color::from_rgb_u8(226, 232, 240));
                ui.set_bg_card(Color::from_rgb_u8(255, 255, 255));
                ui.set_border_card(Color::from_rgb_u8(190, 203, 219));
                ui.set_accent_color(Color::from_rgb_u8(29, 78, 216));
                ui.set_text_primary(Color::from_rgb_u8(15, 23, 42));
                ui.set_text_muted(Color::from_rgb_u8(71, 85, 105));
            }
            _ => {
                ui.set_bg_main(Color::from_rgb_u8(13, 16, 23));
                ui.set_bg_sidebar(Color::from_rgb_u8(20, 24, 34));
                ui.set_bg_card(Color::from_rgb_u8(23, 28, 40));
                ui.set_border_card(Color::from_rgb_u8(36, 43, 61));
                ui.set_accent_color(Color::from_rgb_u8(96, 165, 250));
                ui.set_text_primary(Color::from_rgb_u8(248, 250, 252));
                ui.set_text_muted(Color::from_rgb_u8(148, 163, 184));
            }
        }
    }

    fn format_secs(secs: f64) -> String {
        let total = secs.max(0.0) as u64;
        format!("{:02}:{:02}", total / 60, total % 60)
    }

    fn refresh_addons(ui: &MobileWindow, db: &Database) {
        let list: Vec<UiVideoAddon> = db
            .list_video_addons()
            .unwrap_or_default()
            .into_iter()
            .map(|a| UiVideoAddon {
                id: a.manifest_url.clone().into(),
                name: a.name.into(),
                manifest_url: a.manifest_url.into(),
            })
            .collect();
        ui.set_installed_video_addons(ModelRc::new(VecModel::from(list)));
    }

    fn refresh_history(ui: &MobileWindow, db: &Database) {
        let entries = db.list_watch_history().unwrap_or_default();
        let list: Vec<UiWatchHistory> = entries
            .into_iter()
            .filter(|e| {
                e.media_type != "local"
                    && e.stream_url.starts_with("http")
                    && !e.episode_label.starts_with("Web (")
                    && e.episode_label != "Preview"
                    && e.episode_label != "Offline Download"
            })
            .map(|e| {
                let ratio = if e.duration_secs > 1.0 {
                    (e.position_secs / e.duration_secs).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                UiWatchHistory {
                    media_key: e.media_key.into(),
                    media_type: e.media_type.into(),
                    title: e.title.into(),
                    episode_label: e.episode_label.into(),
                    stream_url: e.stream_url.into(),
                    time_text: format!("{} / {}", format_secs(e.position_secs), format_secs(e.duration_secs)).into(),
                    progress_ratio: ratio,
                    is_watched: e.watched,
                }
            })
            .collect();
        if let Some(first) = list.first() {
            ui.set_last_video_title(first.title.clone());
            ui.set_last_video_url(first.stream_url.clone());
        }
        ui.set_watch_history(ModelRc::new(VecModel::from(list)));
    }

    fn refresh_visible_video_badges(ui: &MobileWindow, db: &Database) {
        let ep_model = ui.get_video_episodes();
        for r in 0..ep_model.row_count() {
            if let Some(mut ep) = ep_model.row_data(r) {
                let w = db.is_key_watched(ep.id.as_str());
                let prog = db
                    .get_watch_progress(ep.id.as_str())
                    .map(|(p, d)| format!("Resume ({}m left)", ((d - p).max(0.0) / 60.0).ceil() as i32))
                    .unwrap_or_default();
                if ep.is_watched != w || ep.progress_text.as_str() != prog {
                    ep.is_watched = w;
                    ep.progress_text = prog.into();
                    ep_model.set_row_data(r, ep);
                }
            }
        }
        let vr_model = ui.get_video_search_results();
        for r in 0..vr_model.row_count() {
            if let Some(mut v) = vr_model.row_data(r) {
                let badge = if v.author.as_str() == "series" {
                    db.get_series_watch_badge(v.id.as_str(), 0)
                } else if db.is_key_watched(v.id.as_str()) {
                    "Watched".into()
                } else if db.get_watch_progress(v.id.as_str()).is_some() {
                    "Started".into()
                } else {
                    String::new()
                };
                if v.status_badge.as_str() != badge {
                    v.status_badge = badge.into();
                    vr_model.set_row_data(r, v);
                }
            }
        }
    }

    fn render_filtered_video_streams(
        ui: &MobileWindow,
        streams: &[VideoStreamOption],
        last_used_url: Option<&str>,
    ) {
        // Always show ALL streams (including 4K multi-language MKVs!) in their original order.
        // The resolution cap is applied inside LibVLC (low-end fast decode + larger buffer + downscaled output)!
        let ui_s: Vec<UiVideoStream> = streams
            .iter()
            .map(|s| UiVideoStream {
                is_last_used: last_used_url == Some(s.url.as_str()),
                header: s.header.clone().into(),
                filename: s.filename.clone().into(),
                details: s.details.clone().into(),
                url: s.url.clone().into(),
            })
            .collect();
        ui.set_video_streams(ModelRc::new(VecModel::from(ui_s)));
    }

    fn refresh_manga_lib(ui: &MobileWindow, db: &Database) {
        let items = db.list_ext_library().unwrap_or_default();
        let list: Vec<UiSourceEntry> = items
            .into_iter()
            .map(|m| {
                let badge = db
                    .get_manga_resume(m.manga_id)
                    .map(|r| format!("Resume Ch. {}", r.chapter_num))
                    .unwrap_or_default();
                UiSourceEntry {
                    id: m.id.into(),
                    title: m.title.into(),
                    author: m.author.into(),
                    description: m.description.into(),
                    source: m.source.into(),
                    cover: Image::default(),
                    has_cover: false,
                    status_badge: badge.into(),
                }
            })
            .collect();
        ui.set_ext_library_items(ModelRc::new(VecModel::from(list)));
    }

    fn render_chapters(ui: &MobileWindow, chs: &[SourceChapter], db: &Database) {
        let asc = ui.get_chapters_ascending();
        let unread = ui.get_chapters_unread_only();
        let mid = chs.first().map(|c| c.manga_id).unwrap_or(0);
        let read_set = db.get_read_chapters_for_manga(mid);
        let iter: Box<dyn Iterator<Item = &SourceChapter>> = if asc {
            Box::new(chs.iter().rev())
        } else {
            Box::new(chs.iter())
        };
        let out: Vec<UiChapter> = iter
            .filter(|c| !unread || !read_set.contains(&c.id))
            .map(|c| UiChapter {
                id: c.id.clone().into(),
                title: c.title.clone().into(),
                chapter_num: c.chapter_num.clone().into(),
                is_read: read_set.contains(&c.id),
            })
            .collect();
        let all_read = !chs.is_empty() && chs.iter().all(|c| read_set.contains(&c.id));
        ui.set_all_chapters_read(all_read);
        ui.set_source_chapters(ModelRc::new(VecModel::from(out)));
    }

    #[derive(Clone)]
    struct LoadedApkSource {
        key: String,
        pkg: String,
        name: String,
    }

    fn strip_pin_prefix(s: &str) -> &str {
        s.strip_prefix("[PIN] ").unwrap_or(s)
    }

    fn load_pinned_sources(db: &Database) -> Vec<String> {
        db.get_setting("pinned_manga_sources")
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default()
    }

    fn save_pinned_sources(db: &Database, pinned: &[String]) {
        if let Ok(s) = serde_json::to_string(pinned) {
            let _ = db.set_setting("pinned_manga_sources", &s);
        }
    }

    fn refresh_installed_apks(
        ui: &MobileWindow,
        db: &Database,
        installed_pkgs: &Arc<Mutex<HashSet<String>>>,
        loaded_sources: &Arc<Mutex<Vec<LoadedApkSource>>>,
    ) {
        let pinned_list = load_pinned_sources(db);
        let pinned_set: HashSet<String> = pinned_list.iter().cloned().collect();

        let raw = android_bridge::list_installed_manga_extensions_json();
        let srcs_raw = android_bridge::list_loaded_manga_sources_json();

        let mut src_vec = Vec::new();
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&srcs_raw) {
            for item in arr {
                let key = item["key"].as_str().unwrap_or_default().to_string();
                let pkg = item["pkg"].as_str().unwrap_or_default().to_string();
                let name = item["name"].as_str().unwrap_or_default().to_string();
                if !key.is_empty() && !name.is_empty() {
                    src_vec.push(LoadedApkSource { key, pkg, name });
                }
            }
        }

        // Build Installed APKs list with pinned APKs sorted to the top!
        let mut pkgs = HashSet::new();
        let mut out_apks = Vec::new();
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) {
            for item in arr {
                let pkg = item["pkg"].as_str().unwrap_or_default().to_string();
                if pkg.is_empty() { continue; }
                pkgs.insert(pkg.clone());
                let loaded_n = item["loadedSources"].as_i64().unwrap_or(0);
                let base_name = item["name"].as_str().unwrap_or(&pkg).to_string();
                let label = if loaded_n > 0 { format!("{} [Active]", base_name) } else { base_name };
                let is_pkg_pinned = src_vec.iter().any(|s| s.pkg == pkg && pinned_set.contains(&s.name))
                    || pinned_set.contains(&pkg);
                out_apks.push(UiExtension {
                    name: label.into(),
                    pkg: pkg.into(),
                    version: item["version"].as_str().unwrap_or("1.0").into(),
                    lang: item["lang"].as_str().unwrap_or("en").into(),
                    apk_url: "".into(),
                    installed: true,
                    pinned: is_pkg_pinned,
                });
            }
        }
        out_apks.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        *installed_pkgs.lock().unwrap() = pkgs;
        ui.set_installed_extensions(ModelRc::new(VecModel::from(out_apks)));

        // Build Browse Source Dropdown with Pinned Sources at the VERY TOP!
        let mut all_source_names: Vec<String> = src_vec.iter().map(|s| s.name.clone()).collect();
        all_source_names.push("MangaDex (Built-in EN)".into());
        all_source_names.push("MangaDex (Built-in DE)".into());
        all_source_names.push("MangaDex (Built-in All)".into());

        let mut pinned_names: Vec<SharedString> = Vec::new();
        let mut other_names: Vec<SharedString> = Vec::new();
        for name in all_source_names {
            if pinned_set.contains(&name) {
                pinned_names.push(SharedString::from(format!("[PIN] {}", name)));
            } else {
                other_names.push(SharedString::from(name));
            }
        }
        let mut names = pinned_names;
        names.extend(other_names);
        *loaded_sources.lock().unwrap() = src_vec;

        let cur_clean = strip_pin_prefix(ui.get_selected_manga_source().as_str()).to_string();
        let matched_cur = names.iter().find(|n| strip_pin_prefix(n.as_str()) == cur_clean).cloned();
        let chosen = if !pinned_list.is_empty() && cur_clean.starts_with("MangaDex") && !pinned_set.contains(&cur_clean) {
            names[0].clone()
        } else {
            matched_cur.unwrap_or_else(|| names[0].clone())
        };
        let chosen_pinned = chosen.as_str().starts_with("[PIN] ");
        ui.set_manga_source_names(ModelRc::new(VecModel::from(names)));
        ui.set_selected_manga_source(chosen);
        ui.set_is_selected_source_pinned(chosen_pinned);
    }

    fn refresh_local_music_sidebar(ui: &MobileWindow, db: &Database) {
        let folders = db.list_local_music_folders().unwrap_or_default();
        let playlists = db.list_local_music_playlists().unwrap_or_default();
        let mut ui_pls = Vec::new();
        for f in folders {
            ui_pls.push(UiMusicPlaylist {
                id: f.folder_path.into(),
                name: f.name.into(),
                track_count: "Folder".into(),
                kind: "folder".into(),
            });
        }
        let mut names = Vec::new();
        for (name, cnt) in playlists {
            names.push(SharedString::from(name.clone()));
            ui_pls.push(UiMusicPlaylist {
                id: name.clone().into(),
                name: name.into(),
                track_count: format!("{} tracks", cnt).into(),
                kind: "local_playlist".into(),
            });
        }
        if names.is_empty() {
            names.push(SharedString::from("(Create Playlist first)"));
        }
        let cur = ui.get_target_local_playlist().to_string();
        if !names.iter().any(|n| n.as_str() == cur) {
            ui.set_target_local_playlist(names[0].clone());
        }
        ui.set_local_playlist_names(ModelRc::new(VecModel::from(names)));
        ui.set_music_playlists(ModelRc::new(VecModel::from(ui_pls)));
    }

    fn set_tracks_ui_covers(
        ui: &MobileWindow,
        tracks: &[MusicTrack],
        view: &str,
        cover_cache: &Arc<Mutex<HashMap<String, Vec<u8>>>>,
        ext_mgr: &Arc<ExtensionManager>,
        rt: &Arc<tokio::runtime::Runtime>,
        cover_gen: &Arc<AtomicU64>,
    ) {
        let my_gen = cover_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let dl_stems = MusicManager::collect_downloaded_stems(&android_bridge::downloads_dir());
        let cov_guard = cover_cache.lock().unwrap();

        // Deduplicate cover URLs while preserving exact top-to-bottom display order!
        let mut unique_urls: Vec<String> = Vec::new();
        let mut url_to_tids: HashMap<String, Vec<String>> = HashMap::new();

        let out: Vec<UiMusicTrack> = tracks
            .iter()
            .map(|t| {
                let is_dl = t.provider == "Downloaded"
                    || dl_stems.contains(&MusicManager::sanitized_song_stem(&t.artist, &t.title).to_lowercase());
                let cached_img = t
                    .cover_url
                    .as_ref()
                    .and_then(|u| cov_guard.get(u))
                    .and_then(|b| bytes_to_slint_image(b, 120, 120));
                let has_cover = cached_img.is_some();
                if !has_cover {
                    if let Some(u) = t.cover_url.as_ref().filter(|u| u.starts_with("http")) {
                        let entry = url_to_tids.entry(u.clone()).or_insert_with(|| {
                            unique_urls.push(u.clone());
                            Vec::new()
                        });
                        entry.push(t.id.clone());
                    }
                }
                UiMusicTrack {
                    id: t.id.clone().into(),
                    title: t.title.clone().into(),
                    artist: t.artist.clone().into(),
                    album: t.album.clone().into(),
                    duration_str: t.duration_str.clone().into(),
                    quality_badge: t.quality_badge.clone().into(),
                    provider: t.provider.clone().into(),
                    uri_or_path: t.uri_or_path.clone().into(),
                    is_downloaded: is_dl,
                    cover: cached_img.unwrap_or_default(),
                    has_cover,
                }
            })
            .collect();
        drop(cov_guard);

        ui.set_music_active_view(SharedString::from(view));
        ui.set_music_tracks(ModelRc::new(VecModel::from(out)));

        if unique_urls.is_empty() {
            return;
        }

        // Bounded 10-worker ordered pool: loads ALL covers (no 45-track limit!), decodes off UI thread!
        let queue: Arc<Vec<(String, Vec<String>)>> = Arc::new(
            unique_urls
                .into_iter()
                .filter_map(|u| url_to_tids.remove(&u).map(|tids| (u, tids)))
                .collect(),
        );
        let cursor = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ui_w = ui.as_weak();

        for _ in 0..10 {
            let q_c = queue.clone();
            let cur_c = cursor.clone();
            let ext_c = ext_mgr.clone();
            let cov_c = cover_cache.clone();
            let ui_c = ui_w.clone();
            let cg = cover_gen.clone();
            rt.spawn(async move {
                loop {
                    if cg.load(Ordering::SeqCst) != my_gen { break; }
                    let idx = cur_c.fetch_add(1, Ordering::SeqCst);
                    if idx >= q_c.len() { break; }
                    let (curl, tids) = &q_c[idx];
                    let Some(bytes) = ext_c.fetch_image_bytes_cached(curl).await else { continue; };
                    if cg.load(Ordering::SeqCst) != my_gen { break; }
                    {
                        let mut g = cov_c.lock().unwrap();
                        if g.len() > 800 { g.clear(); }
                        g.insert(curl.clone(), bytes.clone());
                    }
                    // Decode & resize off the UI main thread -> buttery-smooth 60 FPS scrolling!
                    let dec = tokio::task::spawn_blocking(move || -> Option<(u32, u32, Vec<u8>)> {
                        let img = image::load_from_memory(&bytes).ok()?;
                        let rgba = img.resize(120, 120, FilterType::Triangle).to_rgba8();
                        let (w, h) = rgba.dimensions();
                        Some((w, h, rgba.into_raw()))
                    }).await.ok().flatten();

                    if let Some((w, h, raw)) = dec {
                        let tid_set: HashSet<String> = tids.iter().cloned().collect();
                        let ui_u = ui_c.clone();
                        let cg_u = cg.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if cg_u.load(Ordering::SeqCst) != my_gen { return; }
                            if let Some(ui) = ui_u.upgrade() {
                                let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                                buf.make_mut_bytes().copy_from_slice(&raw);
                                let img = Image::from_rgba8(buf);
                                let m = ui.get_music_tracks();
                                for r in 0..m.row_count() {
                                    if let Some(mut it) = m.row_data(r) {
                                        if tid_set.contains(it.id.as_str()) {
                                            it.cover = img.clone();
                                            it.has_cover = true;
                                            m.set_row_data(r, it);
                                        }
                                    }
                                }
                                let active_id = ui.get_active_music_track_id();
                                if tid_set.contains(active_id.as_str()) {
                                    ui.set_current_audio_cover(img);
                                    ui.set_has_current_audio_cover(true);
                                }
                            }
                        });
                    }
                }
            });
        }
    }

    fn set_tracks_ui(ui: &MobileWindow, tracks: &[MusicTrack], view: &str) {
        let dl_stems = MusicManager::collect_downloaded_stems(&android_bridge::downloads_dir());
        let out: Vec<UiMusicTrack> = tracks
            .iter()
            .map(|t| {
                let is_dl = t.provider == "Downloaded"
                    || dl_stems.contains(&MusicManager::sanitized_song_stem(&t.artist, &t.title).to_lowercase());
                UiMusicTrack {
                    id: t.id.clone().into(),
                    title: t.title.clone().into(),
                    artist: t.artist.clone().into(),
                    album: t.album.clone().into(),
                    duration_str: t.duration_str.clone().into(),
                    quality_badge: t.quality_badge.clone().into(),
                    provider: t.provider.clone().into(),
                    uri_or_path: t.uri_or_path.clone().into(),
                    is_downloaded: is_dl,
                    cover: Image::default(),
                    has_cover: false,
                }
            })
            .collect();
        ui.set_music_active_view(SharedString::from(view));
        ui.set_music_tracks(ModelRc::new(VecModel::from(out)));
    }

    fn to_mobile_media(item: &MediaItem, status: String, is_saved: bool, cover: Option<Image>) -> UiMediaItem {
        let verb = match item.media_type {
            MediaType::Game => "Played",
            MediaType::Music => "Heard",
            MediaType::Photo => "Read",
            _ => "Watched",
        };
        let has_cover = cover.is_some();
        UiMediaItem {
            id: item.id.clone().into(),
            title: item.title.clone().into(),
            creator: item.creator.clone().into(),
            description: item.description.clone().into(),
            media_type: item.media_type.as_str().into(),
            year: item.year.map(|y| y.to_string()).unwrap_or_else(|| "-".into()).into(),
            rating: item.rating.map(|r| format!("{:.1}", r)).unwrap_or_else(|| "-".into()).into(),
            source: item.source.clone().into(),
            external_url: item.external_url.clone().unwrap_or_default().into(),
            cover: cover.unwrap_or_default(),
            has_cover,
            user_status: status.into(),
            status_verb: verb.into(),
            is_saved,
            rank: 0,
        }
    }

    // Shared caches
    let video_results: Arc<Mutex<Vec<VideoCatalogItem>>> = Arc::new(Mutex::new(Vec::new()));
    let video_episodes: Arc<Mutex<Vec<VideoEpisode>>> = Arc::new(Mutex::new(Vec::new()));
    let video_streams: Arc<Mutex<Vec<VideoStreamOption>>> = Arc::new(Mutex::new(Vec::new()));
    let manga_results: Arc<Mutex<Vec<SourceManga>>> = Arc::new(Mutex::new(Vec::new()));
    let manga_chapters: Arc<Mutex<Vec<SourceChapter>>> = Arc::new(Mutex::new(Vec::new()));
    let active_ch_id: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let active_manga_meta: Arc<Mutex<Option<(i64, String, String)>>> = Arc::new(Mutex::new(None));
    let reader_gen = Arc::new(AtomicU64::new(0));
    #[derive(Clone)]
    struct PageEntry {
        index: usize,
        source_key: Option<String>,
        page_url: String,
        image_url: String,
    }
    let chapter_pages_cache: Arc<Mutex<HashMap<String, Vec<PageEntry>>>> = Arc::new(Mutex::new(HashMap::new()));
    let active_reader_pages: Arc<Mutex<Vec<PageEntry>>> = Arc::new(Mutex::new(Vec::new()));
    let installed_pkgs: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let loaded_sources: Arc<Mutex<Vec<LoadedApkSource>>> = Arc::new(Mutex::new(Vec::new()));
    let repo_entries: Arc<Mutex<(String, Vec<RepoExtensionEntry>)>> = Arc::new(Mutex::new((String::new(), Vec::new())));
    let music_tracks: Arc<Mutex<Vec<MusicTrack>>> = Arc::new(Mutex::new(Vec::new()));
    let spotify_devices: Arc<Mutex<Vec<SpotifyDevice>>> = Arc::new(Mutex::new(Vec::new()));
    let active_music_idx: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
    let audio_queue_active = Arc::new(AtomicBool::new(false));
    let music_play_gen = Arc::new(AtomicU64::new(0));
    let music_cover_cache: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let music_cover_gen = Arc::new(AtomicU64::new(0));
    let video_cover_gen = Arc::new(AtomicU64::new(0));
    let manga_cover_gen = Arc::new(AtomicU64::new(0));
    let list_cover_gen = Arc::new(AtomicU64::new(0));
    let last_submit_ms = Arc::new(AtomicU64::new(0));
    fn now_epoch_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
    let search_cache: Arc<Mutex<Vec<MediaItem>>> = Arc::new(Mutex::new(Vec::new()));
    let library_cache: Arc<Mutex<Vec<MediaItem>>> = Arc::new(Mutex::new(Vec::new()));
    let media_cover_cache: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let search_gen = Arc::new(AtomicU64::new(0));
    let discover_query_cache: Arc<Mutex<HashMap<(String, String), Vec<MediaItem>>>> = Arc::new(Mutex::new(HashMap::new()));
    let discover_recs_cache: Arc<Mutex<HashMap<String, Vec<MediaItem>>>> = Arc::new(Mutex::new(HashMap::new()));

    // Boot saved settings
    {
        let g = db.lock().unwrap();
        let theme = g.get_setting("theme").unwrap_or_else(|| "Midnight Blue".into());
        apply_mobile_theme(&ui, &theme);
        let mh: i32 = g.get_setting("max_video_height").and_then(|s| s.parse().ok()).unwrap_or(0);
        ui.set_max_video_height(mh);
        let rmode: i32 = g.get_setting("reader_mode").and_then(|s| s.parse().ok()).unwrap_or(0).clamp(0, 2);
        ui.set_reader_mode(rmode);
        let px_on = g.get_setting("proxy_enabled").map(|v| v == "1").unwrap_or(false);
        let px_url = g.get_setting("proxy_url").unwrap_or_default();
        ui.set_proxy_enabled(px_on);
        ui.set_proxy_url(SharedString::from(px_url.clone()));
        if px_on && !px_url.trim().is_empty() {
            let _ = trackers.set_proxy(true, &px_url);
            let _ = ext_mgr.set_proxy(true, &px_url);
            let _ = music_mgr.set_proxy(true, &px_url);
        }
        if let Some(wq) = g.get_setting("web_audio_quality").filter(|s| !s.is_empty()) {
            ui.set_selected_web_audio_quality(SharedString::from(wq));
        }
        if let Some(lbl) = g.get_setting("apk_tree_label").filter(|s| !s.is_empty()) {
            ui.set_apk_folder_label(SharedString::from(lbl));
        }
        if let Some(lbl) = g.get_setting("music_tree_label").filter(|s| !s.is_empty()) {
            ui.set_music_folder_label(SharedString::from(lbl));
        }
        if let Some(cid) = g.get_setting("spotify_client_id") {
            ui.set_spotify_client_id(SharedString::from(cid));
        }
        if g.get_setting("spotify_access_token").map(|t| !t.is_empty()).unwrap_or(false) {
            ui.set_spotify_connected(true);
            ui.set_spotify_user_label(SharedString::from(g.get_setting("spotify_user").unwrap_or_else(|| "Spotify".into())));
            ui.set_music_mode(0);
        } else {
            ui.set_music_mode(3);
        }
        if let Some(dev) = g.get_setting("apple_dev_token") {
            ui.set_apple_dev_token(SharedString::from(dev));
        }
        if let Some(usr) = g.get_setting("apple_user_token") {
            ui.set_apple_user_token(SharedString::from(usr.clone()));
            ui.set_apple_connected(!usr.is_empty());
        }
        if let Ok(lists) = g.get_lists() {
            ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
        }
        refresh_addons(&ui, &g);
        refresh_history(&ui, &g);
        refresh_manga_lib(&ui, &g);
    }
    refresh_installed_apks(&ui, &db.lock().unwrap(), &installed_pkgs, &loaded_sources);

    // Background 400ms poller: Media3 video progress + AudioEngine mini-bar + Interactive SAF events!
    {
        let ui_w = ui.as_weak();
        let db_poll = db.clone();
        let aqa = audio_queue_active.clone();
        let lsub_poll = last_submit_ms.clone();
        std::thread::spawn(move || {
            let mut was_eof = false;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(400));
                let updates = android_bridge::drain_video_progress_updates();
                let mut hist_dirty = false;
                if !updates.is_empty() {
                    if let Ok(g) = db_poll.lock() {
                        for (k, mt, t, ep, u, pos, dur) in updates {
                            let _ = g.save_watch_progress(&k, &mt, &t, &ep, &u, pos, dur);
                            hist_dirty = true;
                        }
                    }
                }
                let saf_events = android_bridge::drain_saf_events();
                let (playing, pos, dur, eof) = android_bridge::audio_poll_state();
                let auto_next = eof && !was_eof && aqa.load(Ordering::Relaxed);
                was_eof = eof;

                let ui_c = ui_w.clone();
                let db_c = db_poll.clone();
                let lsub_c = lsub_poll.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_c.upgrade() {
                        ui.set_audio_is_playing(playing);
                        ui.set_audio_pos(pos as f32);
                        ui.set_audio_dur(if dur > 1.0 { dur as f32 } else { 100.0 });
                        ui.set_audio_time_display(SharedString::from(format!("{} / {}", format_secs(pos), format_secs(dur))));
                        if hist_dirty {
                            if let Ok(g) = db_c.try_lock() {
                                refresh_history(&ui, &g);
                                refresh_visible_video_badges(&ui, &g);
                            }
                        }
                        if auto_next { ui.invoke_music_next_track(); }

                        for ev in saf_events {
                            match ev {
                                SafEvent::ExportDone { kind, target, ok, msg } => {
                                    if ok {
                                        ui.set_status_message(SharedString::from(format!("Exported {} -> {}", kind, target)));
                                    } else {
                                        ui.set_status_message(SharedString::from(format!("Export error: {}", msg)));
                                    }
                                }
                                SafEvent::ImportReady { kind, temp_path } => {
                                    if kind == "ombackup" {
                                        match crate::backup::import_ombackup(&temp_path) {
                                            Ok(snap) => {
                                                let g = db_c.lock().unwrap();
                                                let _ = crate::backup::apply_backup_to_db(&g, &snap);
                                                if let Some(t) = g.get_setting("theme") { apply_mobile_theme(&ui, &t); }
                                                if let Ok(lists) = g.get_lists() {
                                                    ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                                                }
                                                if g.get_setting("spotify_access_token").map(|t| !t.is_empty()).unwrap_or(false) {
                                                    ui.set_spotify_connected(true);
                                                    ui.set_spotify_user_label(SharedString::from(g.get_setting("spotify_user").unwrap_or_else(|| "Spotify".into())));
                                                }
                                                refresh_addons(&ui, &g);
                                                refresh_history(&ui, &g);
                                                refresh_manga_lib(&ui, &g);
                                                ui.set_status_message(SharedString::from("Restored .ombackup successfully"));
                                            }
                                            Err(e) => ui.set_status_message(SharedString::from(format!("Backup restore error: {}", e))),
                                        }
                                    } else if kind == "ompl" {
                                        match crate::playlist_format::import_ompl(&temp_path) {
                                            Ok(pl) => {
                                                let g = db_c.lock().unwrap();
                                                let _ = g.create_list(&pl.name);
                                                for it in &pl.items { let _ = g.add_to_list(&pl.name, it); }
                                                if let Ok(lists) = g.get_lists() {
                                                    ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                                                }
                                                ui.set_status_message(SharedString::from(format!("Imported '{}' ({} items)", pl.name, pl.items.len())));
                                            }
                                            Err(e) => ui.set_status_message(SharedString::from(format!("Playlist import error: {}", e))),
                                        }
                                    }
                                    let _ = std::fs::remove_file(&temp_path);
                                }
                                SafEvent::FolderPicked { kind, tree_uri, display_label } => {
                                    let g = db_c.lock().unwrap();
                                    if kind == "apk" {
                                        let _ = g.set_setting("apk_tree_uri", &tree_uri);
                                        let _ = g.set_setting("apk_tree_label", &display_label);
                                        ui.set_apk_folder_label(SharedString::from(display_label.clone()));
                                        ui.set_status_message(SharedString::from(format!("APK folder set: {}", display_label)));
                                    } else if kind == "music" {
                                        let _ = g.set_setting("music_tree_uri", &tree_uri);
                                        let _ = g.set_setting("music_tree_label", &display_label);
                                        ui.set_music_folder_label(SharedString::from(display_label.clone()));
                                        ui.set_status_message(SharedString::from(format!("Music download folder set: {}", display_label)));
                                    } else if kind == "local_music_folder" {
                                        let _ = g.add_local_music_folder(&tree_uri, &display_label);
                                        refresh_local_music_sidebar(&ui, &g);
                                        drop(g);
                                        ui.set_status_message(SharedString::from(format!("Added folder playlist: {}", display_label)));
                                        ui.invoke_open_music_playlist(
                                            SharedString::from(tree_uri),
                                            SharedString::from(display_label),
                                            SharedString::from("folder"),
                                        );
                                    }
                                }
                                SafEvent::AudioStarted { uri, title } => {
                                    ui.set_current_audio_title(SharedString::from(title.clone()));
                                    ui.set_current_audio_badge(SharedString::from("LOCAL"));
                                    ui.set_has_current_audio_cover(false);
                                    ui.set_active_music_track_id(SharedString::from(uri));
                                    ui.set_status_message(SharedString::from(format!("Playing local audio: {}", title)));
                                }
                                SafEvent::MediaCommand { cmd } => {
                                    if cmd == "next" { ui.invoke_music_next_track(); }
                                    else if cmd == "prev" { ui.invoke_music_prev_track(); }
                                }
                                SafEvent::ImeSubmit => {
                                    let now = now_epoch_ms();
                                    let prev = lsub_c.load(Ordering::SeqCst);
                                    if now.saturating_sub(prev) >= 700 {
                                        lsub_c.store(now, Ordering::SeqCst);
                                        match ui.get_active_tab() {
                                            0 => {
                                                match ui.get_movies_subtab() {
                                                    0 => {
                                                        let q = ui.get_video_search_query();
                                                        ui.invoke_search_video_addons(q);
                                                    }
                                                    3 => {
                                                        let u = ui.get_video_addon_url_input();
                                                        if !u.trim().is_empty() { ui.invoke_add_video_addon(u); }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            1 => {
                                                if !ui.get_reader_open() {
                                                    match ui.get_manga_subtab() {
                                                        0 => {
                                                            let q = ui.get_manga_search_query();
                                                            let s = ui.get_selected_manga_source();
                                                            ui.invoke_search_manga(q, s);
                                                        }
                                                        4 => {
                                                            let u = ui.get_repo_url_input();
                                                            if !u.trim().is_empty() { ui.invoke_fetch_repo(u); }
                                                        }
                                                        _ => {}
                                                    }
                                                }
                                            }
                                            2 => {
                                                let q = ui.get_music_search_query();
                                                match ui.get_music_subtab() {
                                                    0 => { if !q.trim().is_empty() { ui.invoke_spotify_search(q); } }
                                                    1 => { if !q.trim().is_empty() { ui.invoke_apple_search(q); } }
                                                    _ => { ui.invoke_filter_local_music(q); }
                                                }
                                            }
                                            3 => {
                                                let u = ui.get_direct_stream_url();
                                                if !u.trim().is_empty() { ui.invoke_play_direct_url(u); }
                                            }
                                            4 => {
                                                match ui.get_search_subtab() {
                                                    0 => {
                                                        let q = ui.get_search_query();
                                                        let c = ui.get_search_category();
                                                        ui.invoke_trigger_search(q, c);
                                                    }
                                                    1 => {
                                                        let n = ui.get_new_list_name();
                                                        if !n.trim().is_empty() { ui.invoke_create_list(n); }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                SafEvent::AudioAdded { playlist, items_json } => {
                                    let mut added_cnt = 0usize;
                                    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&items_json) {
                                        let g = db_c.lock().unwrap();
                                        for item in arr {
                                            let u = item["uri"].as_str().unwrap_or_default();
                                            let t = item["title"].as_str().unwrap_or("Local Track");
                                            if !u.is_empty() {
                                                let entry = format!("{}||{}", u, t);
                                                let _ = g.add_track_to_local_playlist(&playlist, &entry);
                                                added_cnt += 1;
                                            }
                                        }
                                        refresh_local_music_sidebar(&ui, &g);
                                    }
                                    ui.set_status_message(SharedString::from(format!("Added {} song(s) to '{}'", added_cnt, playlist)));
                                    ui.invoke_open_music_playlist(
                                        SharedString::from(playlist.clone()),
                                        SharedString::from(playlist),
                                        SharedString::from("local_playlist"),
                                    );
                                }
                            }
                        }
                    }
                });
            }
        });
    }

    // === MOVIES & SHOWS + NATIVE PLAYER HUB CALLBACKS ===
    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        let vc = video_results.clone();
        let vgen = video_cover_gen.clone();
        let lsub = last_submit_ms.clone();
        ui.on_search_video_addons(move |q| {
            lsub.store(now_epoch_ms(), Ordering::SeqCst);
            let qs = q.trim().to_string();
            if !qs.is_empty() {
                android_bridge::hide_soft_keyboard();
            }
            let my_gen = vgen.fetch_add(1, Ordering::SeqCst) + 1;
            let vgen_c = vgen.clone();
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let db_bg = db_c.clone();
            let vc = vc.clone();
            let rt_img = rt_c.clone();

            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(if qs.is_empty() {
                    "Loading popular movies & shows..."
                } else {
                    "Searching movies & shows..."
                }));
            }

            rt_c.spawn(async move {
                let res = ext.search_video_addons(&qs).await;
                if vgen_c.load(Ordering::SeqCst) != my_gen { return; }
                let _ = slint::invoke_from_event_loop(move || {
                    if vgen_c.load(Ordering::SeqCst) != my_gen { return; }
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(items) => {
                                let g = db_bg.lock().unwrap();
                                let mut unique_urls: Vec<String> = Vec::new();
                                let mut url_to_ids: HashMap<String, Vec<String>> = HashMap::new();
                                for v in &items {
                                    if let Some(u) = v.poster_url.as_ref().filter(|u| u.starts_with("http")) {
                                        let entry = url_to_ids.entry(u.clone()).or_insert_with(|| {
                                            unique_urls.push(u.clone());
                                            Vec::new()
                                        });
                                        entry.push(v.id.clone());
                                    }
                                }
                                let out: Vec<UiSourceEntry> = items
                                    .iter()
                                    .map(|v| {
                                        let badge = if v.media_type == "series" {
                                            g.get_series_watch_badge(&v.id, 0)
                                        } else if g.is_key_watched(&v.id) {
                                            "Watched".into()
                                        } else {
                                            String::new()
                                        };
                                        UiSourceEntry {
                                            id: v.id.clone().into(),
                                            title: v.title.clone().into(),
                                            author: v.media_type.clone().into(),
                                            description: v.description.clone().into(),
                                            source: v.addon_name.clone().into(),
                                            cover: Image::default(),
                                            has_cover: false,
                                            status_badge: badge.into(),
                                        }
                                    })
                                    .collect();
                                drop(g);
                                let cnt = out.len();
                                *vc.lock().unwrap() = items;
                                ui.set_video_search_results(ModelRc::new(VecModel::from(out)));
                                ui.set_status_message(SharedString::from(if qs.is_empty() {
                                    format!("Loaded {} popular movies & shows", cnt)
                                } else {
                                    format!("Found {} video results", cnt)
                                }));

                                // Ordered 8-worker pool: loads ALL movie/show posters (zero .take(20) cap!) off UI thread!
                                if !unique_urls.is_empty() {
                                    let queue: Arc<Vec<(String, Vec<String>)>> = Arc::new(
                                        unique_urls
                                            .into_iter()
                                            .filter_map(|u| url_to_ids.remove(&u).map(|ids| (u, ids)))
                                            .collect(),
                                    );
                                    let cursor = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                                    for _ in 0..8 {
                                        let q_c = queue.clone();
                                        let cur_c = cursor.clone();
                                        let ext_i = ext.clone();
                                        let ui_i = ui_w.clone();
                                        let vg = vgen_c.clone();
                                        rt_img.spawn(async move {
                                            loop {
                                                if vg.load(Ordering::SeqCst) != my_gen { break; }
                                                let idx = cur_c.fetch_add(1, Ordering::SeqCst);
                                                if idx >= q_c.len() { break; }
                                                let (purl, vids) = &q_c[idx];
                                                let Some(bytes) = ext_i.fetch_image_bytes_cached(purl).await else { continue; };
                                                if vg.load(Ordering::SeqCst) != my_gen { break; }
                                                let dec = tokio::task::spawn_blocking(move || -> Option<(u32, u32, Vec<u8>)> {
                                                    let img = image::load_from_memory(&bytes).ok()?;
                                                    let rgba = img.resize(160, 240, FilterType::Triangle).to_rgba8();
                                                    let (w, h) = rgba.dimensions();
                                                    Some((w, h, rgba.into_raw()))
                                                }).await.ok().flatten();
                                                if let Some((w, h, raw)) = dec {
                                                    let id_set: HashSet<String> = vids.iter().cloned().collect();
                                                    let ui_u = ui_i.clone();
                                                    let vg_u = vg.clone();
                                                    let _ = slint::invoke_from_event_loop(move || {
                                                        if vg_u.load(Ordering::SeqCst) != my_gen { return; }
                                                        if let Some(ui) = ui_u.upgrade() {
                                                            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                                                            buf.make_mut_bytes().copy_from_slice(&raw);
                                                            let img = Image::from_rgba8(buf);
                                                            let m = ui.get_video_search_results();
                                                            for r in 0..m.row_count() {
                                                                if let Some(mut it) = m.row_data(r) {
                                                                    if id_set.contains(it.id.as_str()) {
                                                                        it.cover = img.clone();
                                                                        it.has_cover = true;
                                                                        m.set_row_data(r, it);
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    });
                                                }
                                            }
                                        });
                                    }
                                }
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Video search error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        ui.on_add_video_addon(move |url| {
            let u = url.trim().to_string();
            if u.is_empty() { return; }
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let db_bg = db_c.clone();
            rt_c.spawn(async move {
                let res = ext.install_video_addon(&u).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(addon) => {
                                let g = db_bg.lock().unwrap();
                                let _ = g.save_video_addon(&addon);
                                refresh_addons(&ui, &g);
                                ui.set_status_message(SharedString::from(format!("Installed addon: {}", addon.name)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Addon error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_remove_video_addon(move |id| {
            let g = db_c.lock().unwrap();
            let _ = g.remove_video_addon(id.as_str());
            if let Some(ui) = ui_w.upgrade() { refresh_addons(&ui, &g); }
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        let vc = video_results.clone();
        let epc = video_episodes.clone();
        let stc = video_streams.clone();
        ui.on_load_video_streams(move |id, title| {
            let id_s = id.to_string();
            let mtype = vc.lock().unwrap().iter().find(|v| v.id == id_s).map(|v| v.media_type.clone()).unwrap_or_else(|| "movie".into());
            let addons = db_c.lock().unwrap().list_video_addons().unwrap_or_default();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_active_video_title(title);
                ui.set_active_video_media_type(SharedString::from(mtype.clone()));
                ui.set_active_episode_id(SharedString::from(id_s.clone()));
                ui.set_active_episode_label(SharedString::from(""));
                ui.set_video_seasons(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
                ui.set_video_episodes(ModelRc::new(VecModel::from(Vec::<UiVideoEpisode>::new())));
                ui.set_video_streams(ModelRc::new(VecModel::from(Vec::<UiVideoStream>::new())));
            }
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let db_bg = db_c.clone();
            let epc = epc.clone();
            let stc = stc.clone();
            if mtype == "series" {
                rt_c.spawn(async move {
                    let res = ext.fetch_series_episodes(&id_s).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_w.upgrade() {
                            if let Ok(eps) = res {
                                let mut seasons: Vec<i32> = eps.iter().map(|e| e.season).collect();
                                seasons.sort();
                                seasons.dedup();
                                let first_s = seasons.iter().copied().find(|&s| s >= 1).unwrap_or(1);
                                let s_labels: Vec<SharedString> = seasons.iter().map(|s| SharedString::from(if *s == 0 { "Specials".into() } else { format!("Season {}", s) })).collect();
                                let g = db_bg.lock().unwrap();
                                let ui_eps: Vec<UiVideoEpisode> = eps.iter().filter(|e| e.season == first_s).map(|e| UiVideoEpisode {
                                    is_watched: g.is_key_watched(&e.id),
                                    id: e.id.clone().into(),
                                    label: format!("S{:02}E{:02} - {}", e.season, e.episode, e.title).into(),
                                    released: e.released.clone().into(),
                                    progress_text: g.get_watch_progress(&e.id).map(|(p, d)| format!("Resume ({}m left)", ((d - p).max(0.0) / 60.0).ceil() as i32)).unwrap_or_default().into(),
                                }).collect();
                                *epc.lock().unwrap() = eps;
                                ui.set_video_seasons(ModelRc::new(VecModel::from(s_labels)));
                                ui.set_selected_video_season(SharedString::from(format!("Season {}", first_s)));
                                ui.set_video_episodes(ModelRc::new(VecModel::from(ui_eps)));
                            }
                        }
                    });
                });
            } else {
                rt_c.spawn(async move {
                    let res = ext.resolve_video_streams(&addons, "movie", &id_s).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_w.upgrade() {
                            if let Ok(streams) = res {
                                let last_u = db_bg.lock().unwrap().get_last_used_stream_url(&id_s);
                                render_filtered_video_streams(&ui, &streams, last_u.as_deref());
                                *stc.lock().unwrap() = streams;
                            }
                        }
                    });
                });
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let epc = video_episodes.clone();
        ui.on_select_video_season(move |s_lbl| {
            let target = if s_lbl.as_str() == "Specials" { 0 } else { s_lbl.as_str().trim_start_matches("Season ").parse().unwrap_or(1) };
            let eps = epc.lock().unwrap().clone();
            let g = db_c.lock().unwrap();
            let out: Vec<UiVideoEpisode> = eps.iter().filter(|e| e.season == target).map(|e| UiVideoEpisode {
                is_watched: g.is_key_watched(&e.id),
                id: e.id.clone().into(),
                label: format!("S{:02}E{:02} - {}", e.season, e.episode, e.title).into(),
                released: e.released.clone().into(),
                progress_text: g.get_watch_progress(&e.id).map(|(p, d)| format!("Resume ({}m left)", ((d - p).max(0.0) / 60.0).ceil() as i32)).unwrap_or_default().into(),
            }).collect();
            if let Some(ui) = ui_w.upgrade() { ui.set_video_episodes(ModelRc::new(VecModel::from(out))); }
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        let stc = video_streams.clone();
        ui.on_select_video_episode(move |ep_id, ep_label| {
            let ep_s = ep_id.to_string();
            let addons = db_c.lock().unwrap().list_video_addons().unwrap_or_default();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_active_episode_id(SharedString::from(ep_s.clone()));
                ui.set_active_episode_label(ep_label);
                ui.set_video_streams(ModelRc::new(VecModel::from(Vec::<UiVideoStream>::new())));
            }
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let db_bg = db_c.clone();
            let stc = stc.clone();
            rt_c.spawn(async move {
                let res = ext.resolve_video_streams(&addons, "series", &ep_s).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        if let Ok(streams) = res {
                            let last_u = db_bg.lock().unwrap().get_last_used_stream_url(&ep_s);
                            render_filtered_video_streams(&ui, &streams, last_u.as_deref());
                            *stc.lock().unwrap() = streams;
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_toggle_episode_watched(move |ep_id, ep_lbl| {
            let g = db_c.lock().unwrap();
            let next = !g.is_key_watched(ep_id.as_str());
            let show = ui_w.upgrade().map(|u| u.get_active_video_title().to_string()).unwrap_or_default();
            let _ = g.set_watch_status_manual(ep_id.as_str(), "series", &show, ep_lbl.as_str(), next);
            if let Some(ui) = ui_w.upgrade() {
                let m = ui.get_video_episodes();
                for r in 0..m.row_count() {
                    if let Some(mut it) = m.row_data(r) {
                        if it.id == ep_id { it.is_watched = next; m.set_row_data(r, it); break; }
                    }
                }
                refresh_history(&ui, &g);
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let stc = video_streams.clone();
        ui.on_play_video_stream(move |url, title| {
            let url_s = url.to_string();
            let title_s = title.to_string();
            let Some(ui) = ui_w.upgrade() else { return; };
            let key = ui.get_active_episode_id().to_string();
            let mtype = ui.get_active_video_media_type().to_string();
            let ep_lbl = ui.get_active_episode_label().to_string();
            let mh = ui.get_max_video_height();
            let start = {
                let g = db_c.lock().unwrap();
                let s = g.get_watch_progress(&key).map(|(p, _)| p).unwrap_or(0.0);
                if !key.is_empty() && url_s.starts_with("http") {
                    let _ = g.save_watch_progress(&key, &mtype, &title_s, &ep_lbl, &url_s, s.max(5.0), 3600.0);
                    refresh_history(&ui, &g);
                    refresh_visible_video_badges(&ui, &g);
                }
                s
            };
            ui.set_last_video_title(SharedString::from(title_s.clone()));
            ui.set_last_video_url(SharedString::from(url_s.clone()));

            let hdrs_map: serde_json::Map<String, Value> = stc
                .lock()
                .unwrap()
                .iter()
                .find(|s| s.url == url_s)
                .map(|s| s.headers.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect())
                .unwrap_or_default();
            let headers_json = Value::Object(hdrs_map).to_string();
            ui.set_status_message(SharedString::from("Opening FFmpeg Media3 player..."));

            let ext_bg = ext.clone();
            let ui_bg = ui_w.clone();
            rt_c.spawn(async move {
                let subs = if !key.is_empty() { ext_bg.fetch_external_subtitles(&mtype, &key).await } else { Vec::new() };
                let subs_arr: Vec<Value> = subs.into_iter().map(|(surl, label, lang)| json!({ "url": surl, "label": label, "lang": lang })).collect();
                let subs_json = Value::Array(subs_arr).to_string();
                android_bridge::open_video_player(&url_s, &title_s, &key, &mtype, &ep_lbl, start, mh, &headers_json, &subs_json);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_bg.upgrade() {
                        ui.set_status_message(SharedString::from(format!("Playing '{}' in Native Media3 Player", title_s)));
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        ui.on_open_local_media_file(move || {
            let mh = ui_w.upgrade().map(|u| u.get_max_video_height()).unwrap_or(0);
            android_bridge::pick_local_media_file(mh);
        });
    }

    {
        let ui_w = ui.as_weak();
        ui.on_play_direct_url(move |url| {
            let u = url.trim().to_string();
            if u.is_empty() { return; }
            let mh = ui_w.upgrade().map(|x| x.get_max_video_height()).unwrap_or(0);
            android_bridge::open_video_player(&u, "Direct Stream", "", "movie", "", 0.0, mh, "{}", "[]");
            if let Some(ui) = ui_w.upgrade() {
                ui.set_last_video_title(SharedString::from("Direct Stream"));
                ui.set_last_video_url(SharedString::from(u));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        ui.on_open_history_entry(move |key, mtype, title, ep_lbl| {
            if let Some(ui) = ui_w.upgrade() {
                if mtype.as_str() == "series" {
                    ui.set_active_video_title(title);
                    ui.set_active_video_media_type(SharedString::from("series"));
                    ui.invoke_select_video_episode(key, ep_lbl);
                } else {
                    ui.invoke_load_video_streams(key, title);
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_remove_history_item(move |key| {
            let g = db_c.lock().unwrap();
            let _ = g.remove_watch_history(key.as_str());
            if let Some(ui) = ui_w.upgrade() { refresh_history(&ui, &g); }
        });
    }

    // === MANGA BROWSE, SEARCH, CHAPTERS, TOUCH READER, INSTALLED APKS & INDEX.PB REPOS ===
    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let mrc = manga_results.clone();
        let lsc = loaded_sources.clone();
        let mgen = manga_cover_gen.clone();
        let lsub = last_submit_ms.clone();
        ui.on_search_manga(move |q, source_name| {
            lsub.store(now_epoch_ms(), Ordering::SeqCst);
            let qs = q.trim().to_string();
            if !qs.is_empty() {
                android_bridge::hide_soft_keyboard();
            }
            let my_gen = mgen.fetch_add(1, Ordering::SeqCst) + 1;
            let mgen_c = mgen.clone();
            let sname = strip_pin_prefix(source_name.as_str()).to_string();
            let apk_src = lsc.lock().unwrap().iter().find(|s| s.name == sname).cloned();
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let mrc = mrc.clone();
            let rt_img = rt_c.clone();

            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(format!(
                    "{} in {}...",
                    if qs.is_empty() { "Loading popular" } else { "Searching" },
                    sname
                )));
            }

            rt_c.spawn(async move {
                let mut cover_headers: Vec<(String, String)> = Vec::new();
                let res: anyhow::Result<Vec<SourceManga>> = if let Some(src) = apk_src {
                    let key_c = src.key.clone();
                    let qs_c = qs.clone();
                    let raw = tokio::task::spawn_blocking(move || {
                        android_bridge::mihon_search_manga(&key_c, &qs_c, 1)
                    })
                    .await
                    .unwrap_or_else(|_| r#"{"ok":false,"error":"Worker panic"}"#.into());
                    match serde_json::from_str::<Value>(&raw) {
                        Ok(val) if val["ok"].as_bool() == Some(true) => {
                            if let Some(hobj) = val["headers"].as_object() {
                                for (k, v) in hobj {
                                    if let Some(vs) = v.as_str() {
                                        cover_headers.push((k.clone(), vs.to_string()));
                                    }
                                }
                            }
                            let mut out = Vec::new();
                            if let Some(arr) = val["items"].as_array() {
                                for it in arr {
                                    let url = it["url"].as_str().unwrap_or_default().to_string();
                                    let title = it["title"].as_str().unwrap_or("Untitled").to_string();
                                    if url.is_empty() { continue; }
                                    let composite_id = format!("{}||{}", src.key, url);
                                    let cover = it["cover"].as_str().filter(|s| s.starts_with("http")).map(String::from);
                                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                                    std::hash::Hash::hash(&composite_id, &mut hasher);
                                    let mid = (std::hash::Hasher::finish(&hasher) & 0x7FFF_FFFF_FFFF_FFFF) as i64;
                                    out.push(SourceManga {
                                        id: composite_id,
                                        title,
                                        author: it["author"].as_str().unwrap_or(&src.name).to_string(),
                                        description: it["description"].as_str().unwrap_or("").to_string(),
                                        source: src.name.clone(),
                                        cover_url: cover,
                                        manga_id: mid,
                                    });
                                }
                            }
                            Ok(out)
                        }
                        Ok(val) => Err(anyhow::anyhow!("{}", val["error"].as_str().unwrap_or("Extension search failed"))),
                        Err(e) => Err(anyhow::anyhow!("Parse error: {}", e)),
                    }
                } else {
                    let lang = if sname.contains("DE") { "de" } else if sname.contains("All") { "all" } else { "en" };
                    ext.mangadex_search(&qs, lang).await
                };

                if mgen_c.load(Ordering::SeqCst) != my_gen { return; }
                let _ = slint::invoke_from_event_loop(move || {
                    if mgen_c.load(Ordering::SeqCst) != my_gen { return; }
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(items) => {
                                let covers: Vec<(String, String)> = items.iter().filter_map(|m| m.cover_url.clone().map(|u| (m.id.clone(), u))).collect();
                                let out: Vec<UiSourceEntry> = items.iter().map(|m| UiSourceEntry {
                                    id: m.id.clone().into(),
                                    title: m.title.clone().into(),
                                    author: m.author.clone().into(),
                                    description: m.description.clone().into(),
                                    source: m.source.clone().into(),
                                    cover: Image::default(),
                                    has_cover: false,
                                    status_badge: "".into(),
                                }).collect();
                                let cnt = out.len();
                                *mrc.lock().unwrap() = items;
                                ui.set_manga_results(ModelRc::new(VecModel::from(out)));
                                ui.set_status_message(SharedString::from(format!("Found {} manga in {}", cnt, sname)));
                                // Ordered 8-worker pool: loads EVERY manga cover (no 20-item limit!) + off-thread RGBA decode!
                                if !covers.is_empty() {
                                    let queue: Arc<Vec<(String, String)>> = Arc::new(covers);
                                    let cursor = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                                    let hdrs_arc = Arc::new(cover_headers);
                                    for _ in 0..8 {
                                        let q_c = queue.clone();
                                        let cur_c = cursor.clone();
                                        let ext_i = ext.clone();
                                        let ui_i = ui_w.clone();
                                        let hdrs = hdrs_arc.clone();
                                        let mg = mgen_c.clone();
                                        rt_img.spawn(async move {
                                            loop {
                                                if mg.load(Ordering::SeqCst) != my_gen { break; }
                                                let idx = cur_c.fetch_add(1, Ordering::SeqCst);
                                                if idx >= q_c.len() { break; }
                                                let (mid_s, curl) = &q_c[idx];
                                                let bytes_opt = if let Some((skey, _)) = mid_s.split_once("||") {
                                                    if let Some(hit) = ext_i.read_page_cache_key(curl) {
                                                        Some(hit)
                                                    } else {
                                                        let sk = skey.to_string();
                                                        let cu = curl.clone();
                                                        let fetched = tokio::task::spawn_blocking(move || android_bridge::mihon_fetch_cover_image(&sk, &cu))
                                                            .await
                                                            .ok()
                                                            .flatten();
                                                        if let Some(ref b) = fetched {
                                                            ext_i.write_page_cache_key(curl, b);
                                                        }
                                                        fetched
                                                    }
                                                } else {
                                                    ext_i.fetch_image_bytes_with_headers(curl, &hdrs).await
                                                };
                                                let Some(bytes) = bytes_opt else { continue; };
                                                if mg.load(Ordering::SeqCst) != my_gen { break; }
                                                let dec = tokio::task::spawn_blocking(move || -> Option<(u32, u32, Vec<u8>)> {
                                                    let img = image::load_from_memory(&bytes).ok()?;
                                                    let rgba = img.resize(160, 240, FilterType::Triangle).to_rgba8();
                                                    let (w, h) = rgba.dimensions();
                                                    Some((w, h, rgba.into_raw()))
                                                }).await.ok().flatten();
                                                if let Some((w, h, raw)) = dec {
                                                    let target_mid = mid_s.clone();
                                                    let ui_u = ui_i.clone();
                                                    let mg_u = mg.clone();
                                                    let _ = slint::invoke_from_event_loop(move || {
                                                        if mg_u.load(Ordering::SeqCst) != my_gen { return; }
                                                        if let Some(ui) = ui_u.upgrade() {
                                                            let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                                                            buf.make_mut_bytes().copy_from_slice(&raw);
                                                            let img = Image::from_rgba8(buf);
                                                            let m = ui.get_manga_results();
                                                            for r in 0..m.row_count() {
                                                                if let Some(mut it) = m.row_data(r) {
                                                                    if it.id.as_str() == target_mid {
                                                                        it.cover = img;
                                                                        it.has_cover = true;
                                                                        m.set_row_data(r, it);
                                                                        break;
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    });
                                                }
                                            }
                                        });
                                    }
                                }
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Source error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let lsc = loaded_sources.clone();
        ui.on_select_installed_ext(move |pkg| {
            let pkg_s = pkg.to_string();
            let matched = lsc.lock().unwrap().iter().find(|s| s.pkg == pkg_s).map(|s| s.name.clone());
            if let Some(ui) = ui_w.upgrade() {
                if let Some(sname) = matched {
                    let is_p = ui.get_manga_source_names().iter().any(|n| n.as_str() == format!("[PIN] {}", sname));
                    let disp = if is_p { format!("[PIN] {}", sname) } else { sname.clone() };
                    ui.set_selected_manga_source(SharedString::from(disp));
                    ui.set_is_selected_source_pinned(is_p);
                    ui.set_manga_search_query(SharedString::from(""));
                    ui.invoke_search_manga(SharedString::from(""), SharedString::from(sname));
                } else {
                    ui.set_status_message(SharedString::from(format!("APK {} could not be instantiated by host runtime (may require newer Mihon API)", pkg_s)));
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mrc = manga_results.clone();
        ui.on_save_to_ext_library(move |id| {
            if let Some(m) = mrc.lock().unwrap().iter().find(|x| x.id == id.as_str()).cloned() {
                let g = db_c.lock().unwrap();
                let _ = g.save_to_ext_library(&m);
                if let Some(ui) = ui_w.upgrade() {
                    refresh_manga_lib(&ui, &g);
                    ui.set_status_message(SharedString::from(format!("Added '{}' to Manga Library", m.title)));
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_remove_from_ext_library(move |id| {
            let g = db_c.lock().unwrap();
            let _ = g.remove_from_ext_library(id.as_str());
            if let Some(ui) = ui_w.upgrade() { refresh_manga_lib(&ui, &g); }
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        let mrc = manga_results.clone();
        let chc = manga_chapters.clone();
        ui.on_load_chapters(move |id, title| {
            let id_s = id.to_string();
            let title_s = title.to_string();
            let mid = mrc.lock().unwrap().iter().find(|m| m.id == id_s).map(|m| m.manga_id)
                .or_else(|| db_c.lock().unwrap().list_ext_library().unwrap_or_default().into_iter().find(|m| m.id == id_s).map(|m| m.manga_id))
                .unwrap_or(1);
            if let Some(ui) = ui_w.upgrade() {
                ui.set_active_manga_title(SharedString::from(title_s.clone()));
                ui.set_source_chapters(ModelRc::new(VecModel::from(Vec::<UiChapter>::new())));
                ui.set_status_message(SharedString::from("Loading chapters..."));
            }
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let db_bg = db_c.clone();
            let chc = chc.clone();
            rt_c.spawn(async move {
                let res: anyhow::Result<Vec<SourceChapter>> = if let Some((skey, murl)) = id_s.split_once("||") {
                    let skey_s = skey.to_string();
                    let murl_s = murl.to_string();
                    let t_s = title_s.clone();
                    let raw = tokio::task::spawn_blocking(move || {
                        android_bridge::mihon_fetch_chapters(&skey_s, &murl_s, &t_s)
                    })
                    .await
                    .unwrap_or_else(|_| r#"{"ok":false,"error":"Worker panic"}"#.into());
                    match serde_json::from_str::<Value>(&raw) {
                        Ok(val) if val["ok"].as_bool() == Some(true) => {
                            let mut out = Vec::new();
                            if let Some(arr) = val["chapters"].as_array() {
                                for (idx, c) in arr.iter().enumerate() {
                                    let curl = c["url"].as_str().unwrap_or_default();
                                    if curl.is_empty() { continue; }
                                    out.push(SourceChapter {
                                        id: format!("{}||{}", skey, curl),
                                        title: c["name"].as_str().unwrap_or("Chapter").to_string(),
                                        chapter_num: c["num"].as_str().unwrap_or("0").to_string(),
                                        lang: "ext".into(),
                                        manga_id: mid,
                                        chapter_index: (idx + 1) as i64,
                                        page_count: 0,
                                    });
                                }
                            }
                            Ok(out)
                        }
                        Ok(val) => Err(anyhow::anyhow!("{}", val["error"].as_str().unwrap_or("Chapters error"))),
                        Err(e) => Err(anyhow::anyhow!("Parse error: {}", e)),
                    }
                } else {
                    ext.mangadex_chapters(&id_s, mid, "en").await
                };

                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(chs) => {
                                let cnt = chs.len();
                                render_chapters(&ui, &chs, &db_bg.lock().unwrap());
                                *chc.lock().unwrap() = chs;
                                if cnt == 0 {
                                    ui.set_status_message(SharedString::from("0 chapters found on this source - try another installed APK in Browse"));
                                } else {
                                    ui.set_status_message(SharedString::from(format!("Loaded {} chapters", cnt)));
                                }
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Chapters error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let chc = manga_chapters.clone();
        ui.on_toggle_chapter_sort(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_chapters_ascending(!ui.get_chapters_ascending());
                render_chapters(&ui, &chc.lock().unwrap(), &db_c.lock().unwrap());
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let chc = manga_chapters.clone();
        ui.on_toggle_chapter_unread_filter(move || {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_chapters_unread_only(!ui.get_chapters_unread_only());
                render_chapters(&ui, &chc.lock().unwrap(), &db_c.lock().unwrap());
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let chc = manga_chapters.clone();
        ui.on_toggle_chapter_read(move |ch_id| {
            let ch_s = ch_id.to_string();
            let chs = chc.lock().unwrap().clone();
            let Some(ch) = chs.iter().find(|c| c.id == ch_s) else { return; };
            let g = db_c.lock().unwrap();
            let read_set = g.get_read_chapters_for_manga(ch.manga_id);
            let now_read = if read_set.contains(&ch_s) {
                let _ = g.unmark_chapter_read(&ch_s);
                false
            } else {
                let _ = g.mark_chapter_read(&ch.id, ch.manga_id, &ch.chapter_num, 0);
                true
            };
            if let Some(ui) = ui_w.upgrade() {
                render_chapters(&ui, &chs, &g);
                ui.set_status_message(SharedString::from(if now_read {
                    format!("Marked Ch. {} as Read", ch.chapter_num)
                } else {
                    format!("Marked Ch. {} as Unread", ch.chapter_num)
                }));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let chc = manga_chapters.clone();
        ui.on_toggle_all_chapters_read(move || {
            let chs = chc.lock().unwrap().clone();
            let Some(first) = chs.first() else { return; };
            let g = db_c.lock().unwrap();
            let read_set = g.get_read_chapters_for_manga(first.manga_id);
            let currently_all_read = chs.iter().all(|c| read_set.contains(&c.id));
            if currently_all_read {
                let _ = g.unmark_all_chapters_for_manga(first.manga_id);
            } else {
                for c in &chs {
                    let _ = g.mark_chapter_read(&c.id, c.manga_id, &c.chapter_num, 0);
                }
            }
            if let Some(ui) = ui_w.upgrade() {
                render_chapters(&ui, &chs, &g);
                ui.set_status_message(SharedString::from(if currently_all_read {
                    "Marked all chapters as Unread"
                } else {
                    "Marked all chapters as Read"
                }));
            }
        });
    }

    async fn fetch_single_page_bytes(ext: &ExtensionManager, entry: &PageEntry) -> Option<Vec<u8>> {
        let cache_key = match &entry.source_key {
            Some(sk) => format!("mihon:{}:{}:{}", sk, entry.page_url, entry.image_url),
            None => entry.image_url.clone(),
        };
        if let Some(hit) = ext.read_page_cache_key(&cache_key) {
            return Some(hit);
        }
        let fetched = if let Some(sk) = &entry.source_key {
            let sk_c = sk.clone();
            let idx = entry.index as i32;
            let purl = entry.page_url.clone();
            let iurl = entry.image_url.clone();
            tokio::task::spawn_blocking(move || android_bridge::mihon_fetch_page_image(&sk_c, idx, &purl, &iurl))
                .await
                .ok()
                .flatten()
        } else {
            ext.fetch_image_bytes_cached(&entry.image_url).await
        };
        if let Some(ref bytes) = fetched {
            ext.write_page_cache_key(&cache_key, bytes);
        }
        fetched
    }

    fn load_paged_index(
        idx: usize,
        my_gen: u64,
        ui_w: slint::Weak<MobileWindow>,
        ext: Arc<ExtensionManager>,
        rt_c: Arc<tokio::runtime::Runtime>,
        pages_arc: Arc<Mutex<Vec<PageEntry>>>,
        rgen: Arc<AtomicU64>,
    ) {
        let (entry_opt, next_entries) = {
            let g = pages_arc.lock().unwrap();
            let cur = g.get(idx).cloned();
            let nxt: Vec<PageEntry> = [idx + 1, idx + 2].into_iter().filter_map(|i| g.get(i).cloned()).collect();
            (cur, nxt)
        };
        let Some(entry) = entry_opt else { return; };
        if let Some(ui) = ui_w.upgrade() {
            ui.set_reader_page_index(idx as i32);
            ui.set_reader_single_loaded(false);
        }
        let ext_bg = ext.clone();
        let ui_bg = ui_w.clone();
        let rg = rgen.clone();
        let rt_pre = rt_c.clone();
        rt_c.spawn(async move {
            if let Some(bytes) = fetch_single_page_bytes(&ext_bg, &entry).await {
                if rg.load(Ordering::SeqCst) != my_gen { return; }
                let dec = tokio::task::spawn_blocking(move || -> Option<(u32, u32, Vec<u8>)> {
                    let img = image::load_from_memory(&bytes).ok()?;
                    let rgba = img.resize(1280, 2200, FilterType::Triangle).to_rgba8();
                    let (w, h) = rgba.dimensions();
                    Some((w, h, rgba.into_raw()))
                }).await.ok().flatten();
                if let Some((w, h, raw)) = dec {
                    let rg_ui = rg.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if rg_ui.load(Ordering::SeqCst) != my_gen { return; }
                        if let Some(ui) = ui_bg.upgrade() {
                            if ui.get_reader_page_index() as usize == idx {
                                let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                                buf.make_mut_bytes().copy_from_slice(&raw);
                                ui.set_reader_single_img(Image::from_rgba8(buf));
                                ui.set_reader_single_loaded(true);
                            }
                        }
                    });
                }
            }
            // Prefetch next 2 pages silently to disk for instant page turns!
            for ne in next_entries {
                let ext_n = ext_bg.clone();
                let rg_n = rg.clone();
                rt_pre.spawn(async move {
                    if rg_n.load(Ordering::SeqCst) != my_gen { return; }
                    let _ = fetch_single_page_bytes(&ext_n, &ne).await;
                });
            }
        });
    }

    fn spawn_webtoon_strip_workers(
        pages: Vec<PageEntry>,
        my_gen: u64,
        ui_w: slint::Weak<MobileWindow>,
        ext: Arc<ExtensionManager>,
        rt_inner: Arc<tokio::runtime::Runtime>,
        rgen_c: Arc<AtomicU64>,
    ) {
        let pages_arc = Arc::new(pages);
        let next_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        for _ in 0..4 {
            let pages_c = pages_arc.clone();
            let ni = next_idx.clone();
            let ext_p = ext.clone();
            let ui_p = ui_w.clone();
            let rg = rgen_c.clone();
            rt_inner.spawn(async move {
                loop {
                    if rg.load(Ordering::SeqCst) != my_gen { break; }
                    let idx = ni.fetch_add(1, Ordering::SeqCst);
                    if idx >= pages_c.len() { break; }
                    let entry = pages_c[idx].clone();
                    let mut bytes_opt = fetch_single_page_bytes(&ext_p, &entry).await;
                    if bytes_opt.is_none() && rg.load(Ordering::SeqCst) == my_gen {
                        bytes_opt = fetch_single_page_bytes(&ext_p, &entry).await;
                    }
                    if rg.load(Ordering::SeqCst) != my_gen { break; }

                    let tiles_res = match bytes_opt {
                        Some(bytes) => tokio::task::spawn_blocking(move || -> Option<Vec<(u32, u32, f32, Vec<u8>)>> {
                            let dyn_img = image::load_from_memory(&bytes).ok()?;
                            let (ow, oh) = (dyn_img.width().max(1), dyn_img.height().max(1));
                            let max_w: u32 = 960;
                            let (tw, th) = if ow > max_w {
                                let scale = max_w as f32 / ow as f32;
                                (max_w, ((oh as f32 * scale).round() as u32).max(1))
                            } else {
                                (ow, oh)
                            };
                            let resized = if tw != ow || th != oh {
                                dyn_img.resize_exact(tw, th, FilterType::Triangle).to_rgba8()
                            } else {
                                dyn_img.to_rgba8()
                            };
                            let tile_h: u32 = 1600;
                            let mut out = Vec::new();
                            let mut y: u32 = 0;
                            let raw_full = resized.as_raw();
                            let row_bytes = (tw as usize) * 4;
                            while y < th {
                                let slice_h = tile_h.min(th - y);
                                let start = (y as usize) * row_bytes;
                                let end = ((y + slice_h) as usize) * row_bytes;
                                let aspect = slice_h as f32 / tw.max(1) as f32;
                                out.push((tw, slice_h, aspect, raw_full[start..end].to_vec()));
                                y += slice_h;
                            }
                            Some(out)
                        }).await.ok().flatten(),
                        None => None,
                    };

                    if rg.load(Ordering::SeqCst) != my_gen { break; }
                    let ui_p2 = ui_p.clone();
                    let rg2 = rg.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if rg2.load(Ordering::SeqCst) != my_gen { return; }
                        if let Some(ui) = ui_p2.upgrade() {
                            let model = ui.get_reader_strip_pages();
                            // Always locate exact placeholder row on the UI thread -> ZERO race conditions!
                            let mut found_row: Option<usize> = None;
                            for r in 0..model.row_count() {
                                if let Some(pg) = model.row_data(r) {
                                    if pg.index == idx as i32 && !pg.loaded {
                                        found_row = Some(r);
                                        break;
                                    }
                                }
                            }
                            let Some(row_offset) = found_row else { return; };

                            match tiles_res {
                                Some(tiles) if !tiles.is_empty() => {
                                    if tiles.len() == 1 {
                                        let (w, h, asp, raw) = &tiles[0];
                                        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(*w, *h);
                                        buf.make_mut_bytes().copy_from_slice(raw);
                                        model.set_row_data(row_offset, UiReaderPage {
                                            index: idx as i32,
                                            loaded: true,
                                            aspect_ratio: *asp,
                                            img: Image::from_rgba8(buf),
                                        });
                                    } else if let Some(vec_model) = model.as_any().downcast_ref::<VecModel<UiReaderPage>>() {
                                        let (w0, h0, asp0, raw0) = &tiles[0];
                                        let mut b0 = SharedPixelBuffer::<Rgba8Pixel>::new(*w0, *h0);
                                        b0.make_mut_bytes().copy_from_slice(raw0);
                                        vec_model.set_row_data(row_offset, UiReaderPage {
                                            index: idx as i32,
                                            loaded: true,
                                            aspect_ratio: *asp0,
                                            img: Image::from_rgba8(b0),
                                        });
                                        for (t_i, (w, h, asp, raw)) in tiles.iter().enumerate().skip(1) {
                                            let mut b = SharedPixelBuffer::<Rgba8Pixel>::new(*w, *h);
                                            b.make_mut_bytes().copy_from_slice(raw);
                                            vec_model.insert(row_offset + t_i, UiReaderPage {
                                                index: idx as i32,
                                                loaded: true,
                                                aspect_ratio: *asp,
                                                img: Image::from_rgba8(b),
                                            });
                                        }
                                    }
                                }
                                _ => {
                                    // Collapse permanently failed page to 0px height so it never creates a black gap!
                                    model.set_row_data(row_offset, UiReaderPage {
                                        index: idx as i32,
                                        loaded: true,
                                        aspect_ratio: 0.0,
                                        img: Image::default(),
                                    });
                                }
                            }
                        }
                    });
                }
            });
        }
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        let chc = manga_chapters.clone();
        let ach = active_ch_id.clone();
        let meta_arc = active_manga_meta.clone();
        let rgen = reader_gen.clone();
        let pcache = chapter_pages_cache.clone();
        let arpages = active_reader_pages.clone();
        ui.on_open_chapter(move |ch_id| {
            let my_gen = rgen.fetch_add(1, Ordering::SeqCst) + 1;
            let rgen_c = rgen.clone();
            let (ch_opt, next_ch_opt, all_chs) = {
                let g = chc.lock().unwrap();
                let pos = g.iter().position(|c| c.id == ch_id.as_str());
                let cur = pos.and_then(|i| g.get(i).cloned());
                let nxt = pos.and_then(|i| if i > 0 { g.get(i - 1).cloned() } else { None });
                (cur, nxt, g.clone())
            };
            let Some(chapter) = ch_opt else { return; };

            let cur_mode = {
                let g = db_c.lock().unwrap();
                let _ = g.mark_chapter_read(&chapter.id, chapter.manga_id, &chapter.chapter_num, 0);
                let _ = g.save_manga_resume(chapter.manga_id, &chapter.id, &chapter.chapter_num, 0, 0.0);
                let m = if let Some(ui) = ui_w.upgrade() {
                    render_chapters(&ui, &all_chs, &g);
                    refresh_manga_lib(&ui, &g);
                    ui.set_reader_scroll_y(0.0);
                    ui.set_reader_page_index(0);
                    ui.set_reader_page_total(0);
                    ui.set_reader_single_loaded(false);
                    ui.set_reader_strip_pages(ModelRc::new(VecModel::from(Vec::<UiReaderPage>::new())));
                    ui.set_status_message(SharedString::from(format!("Opening Ch. {}...", chapter.chapter_num)));
                    ui.get_reader_mode()
                } else { 0 };
                m
            };
            *ach.lock().unwrap() = chapter.id.clone();
            *meta_arc.lock().unwrap() = Some((chapter.manga_id, chapter.id.clone(), chapter.chapter_num.clone()));

            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let rt_inner = rt_c.clone();
            let pcache_c = pcache.clone();
            let arpages_c = arpages.clone();
            let cid_s = chapter.id.clone();
            let cnum_s = chapter.chapter_num.clone();

            rt_c.spawn(async move {
                async fn resolve_page_list_fast(
                    cid: &str,
                    ext: &ExtensionManager,
                    pcache: &Arc<Mutex<HashMap<String, Vec<PageEntry>>>>,
                ) -> anyhow::Result<Vec<PageEntry>> {
                    if let Some(hit) = pcache.lock().unwrap().get(cid).cloned() {
                        return Ok(hit);
                    }
                    let pages: Vec<PageEntry> = if let Some((skey, curl)) = cid.split_once("||") {
                        let skey_s = skey.to_string();
                        let curl_s = curl.to_string();
                        let raw = tokio::task::spawn_blocking(move || android_bridge::mihon_fetch_pages(&skey_s, &curl_s))
                            .await
                            .unwrap_or_else(|_| r#"{"ok":false,"error":"Worker panic"}"#.into());
                        match serde_json::from_str::<Value>(&raw) {
                            Ok(val) if val["ok"].as_bool() == Some(true) => {
                                val["pages"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .enumerate()
                                            .map(|(i, v)| PageEntry {
                                                index: v["index"].as_u64().map(|n| n as usize).unwrap_or(i),
                                                source_key: Some(skey.to_string()),
                                                page_url: v["pageUrl"].as_str().unwrap_or_default().to_string(),
                                                image_url: v["imageUrl"].as_str().unwrap_or_default().to_string(),
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            }
                            Ok(val) => return Err(anyhow::anyhow!("{}", val["error"].as_str().unwrap_or("Pages error"))),
                            Err(e) => return Err(anyhow::anyhow!("Parse error: {}", e)),
                        }
                    } else {
                        ext.mangadex_chapter_pages(cid)
                            .await?
                            .into_iter()
                            .enumerate()
                            .map(|(i, u)| PageEntry {
                                index: i,
                                source_key: None,
                                page_url: String::new(),
                                image_url: u,
                            })
                            .collect()
                    };
                    if !pages.is_empty() {
                        let mut g = pcache.lock().unwrap();
                        if g.len() > 24 { g.clear(); }
                        g.insert(cid.to_string(), pages.clone());
                    }
                    Ok(pages)
                }

                match resolve_page_list_fast(&cid_s, &ext, &pcache_c).await {
                    Ok(pages) if !pages.is_empty() => {
                        if rgen_c.load(Ordering::SeqCst) != my_gen { return; }
                        let total = pages.len();
                        *arpages_c.lock().unwrap() = pages.clone();

                        let ui_w2 = ui_w.clone();
                        let cnum_disp = cnum_s.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_w2.upgrade() {
                                ui.set_reader_page_total(total as i32);
                                ui.set_reader_page_index(0);
                                if cur_mode == 0 {
                                    let ph: Vec<UiReaderPage> = (0..total)
                                        .map(|i| UiReaderPage { index: i as i32, loaded: false, aspect_ratio: 1.4, img: Image::default() })
                                        .collect();
                                    ui.set_reader_strip_pages(ModelRc::new(VecModel::from(ph)));
                                    ui.set_reader_scroll_y(0.0);
                                }
                                ui.set_reader_open(true);
                                ui.set_status_message(SharedString::from(format!("Ch. {} ({} pages)", cnum_disp, total)));
                            }
                        });

                        if cur_mode == 0 {
                            spawn_webtoon_strip_workers(pages, my_gen, ui_w.clone(), ext.clone(), rt_inner.clone(), rgen_c.clone());
                        } else {
                            load_paged_index(0, my_gen, ui_w.clone(), ext.clone(), rt_inner.clone(), arpages_c.clone(), rgen_c.clone());
                        }

                        // Lightweight Next-Chapter Prefetcher (waits 2s, caches page list + first 3 pages only!)
                        if let Some(next_ch) = next_ch_opt {
                            let ext_pre = ext.clone();
                            let pcache_pre = pcache_c.clone();
                            let rg_pre = rgen_c.clone();
                            rt_inner.spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
                                if rg_pre.load(Ordering::SeqCst) != my_gen { return; }
                                if let Ok(next_pages) = resolve_page_list_fast(&next_ch.id, &ext_pre, &pcache_pre).await {
                                    for np in next_pages.into_iter().take(3) {
                                        if rg_pre.load(Ordering::SeqCst) != my_gen { break; }
                                        let _ = fetch_single_page_bytes(&ext_pre, &np).await;
                                    }
                                }
                            });
                        }
                    }
                    Ok(_) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_w.upgrade() { ui.set_status_message(SharedString::from("Chapter returned 0 pages")); }
                        });
                    }
                    Err(e) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_w.upgrade() { ui.set_status_message(SharedString::from(format!("Pages error: {}", e))); }
                        });
                    }
                }
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let arpages = active_reader_pages.clone();
        let rgen = reader_gen.clone();
        ui.on_cycle_reader_mode(move || {
            let Some(ui) = ui_w.upgrade() else { return; };
            let next_mode = (ui.get_reader_mode() + 1) % 3;
            ui.set_reader_mode(next_mode);
            let _ = db_c.lock().unwrap().set_setting("reader_mode", &next_mode.to_string());
            let label = match next_mode {
                1 => "Reader mode: Manga RTL (tap left for next)",
                2 => "Reader mode: Paged LTR (tap right for next)",
                _ => "Reader mode: Webtoon (vertical scroll)",
            };
            ui.set_status_message(SharedString::from(label));
            let pages = arpages.lock().unwrap().clone();
            if pages.is_empty() { return; }
            let my_gen = rgen.fetch_add(1, Ordering::SeqCst) + 1;
            if next_mode == 0 {
                let ph: Vec<UiReaderPage> = (0..pages.len())
                    .map(|i| UiReaderPage { index: i as i32, loaded: false, aspect_ratio: 1.4, img: Image::default() })
                    .collect();
                ui.set_reader_strip_pages(ModelRc::new(VecModel::from(ph)));
                ui.set_reader_scroll_y(0.0);
                spawn_webtoon_strip_workers(pages, my_gen, ui_w.clone(), ext.clone(), rt_c.clone(), rgen.clone());
            } else {
                let idx = (ui.get_reader_page_index().max(0) as usize).min(pages.len().saturating_sub(1));
                load_paged_index(idx, my_gen, ui_w.clone(), ext.clone(), rt_c.clone(), arpages.clone(), rgen.clone());
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let arpages = active_reader_pages.clone();
        let rgen = reader_gen.clone();
        ui.on_reader_prev_page(move || {
            let Some(ui) = ui_w.upgrade() else { return; };
            let cur = ui.get_reader_page_index();
            if cur > 0 {
                let my_gen = rgen.load(Ordering::SeqCst);
                load_paged_index((cur - 1) as usize, my_gen, ui_w.clone(), ext.clone(), rt_c.clone(), arpages.clone(), rgen.clone());
            } else {
                ui.invoke_reader_prev_chapter();
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let arpages = active_reader_pages.clone();
        let rgen = reader_gen.clone();
        ui.on_reader_next_page(move || {
            let Some(ui) = ui_w.upgrade() else { return; };
            let cur = ui.get_reader_page_index();
            let total = ui.get_reader_page_total();
            if cur + 1 < total {
                let my_gen = rgen.load(Ordering::SeqCst);
                load_paged_index((cur + 1) as usize, my_gen, ui_w.clone(), ext.clone(), rt_c.clone(), arpages.clone(), rgen.clone());
            } else {
                ui.invoke_reader_next_chapter();
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let meta_arc = active_manga_meta.clone();
        let rgen = reader_gen.clone();
        ui.on_close_reader(move || {
            rgen.fetch_add(1, Ordering::SeqCst);
            if let Some(ui) = ui_w.upgrade() {
                if let Some((mid, cid, cnum)) = meta_arc.lock().unwrap().clone() {
                    let g = db_c.lock().unwrap();
                    let _ = g.save_manga_resume(mid, &cid, &cnum, ui.get_reader_page_index(), ui.get_reader_scroll_y());
                    refresh_manga_lib(&ui, &g);
                }
                ui.set_reader_open(false);
                ui.set_reader_single_loaded(false);
                ui.set_reader_strip_pages(ModelRc::new(VecModel::from(Vec::<UiReaderPage>::new())));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let chc = manga_chapters.clone();
        let ach = active_ch_id.clone();
        ui.on_reader_prev_chapter(move || {
            let cur = ach.lock().unwrap().clone();
            let chs = chc.lock().unwrap().clone();
            if let Some(pos) = chs.iter().position(|c| c.id == cur) {
                if let Some(prev) = chs.get(pos + 1) {
                    if let Some(ui) = ui_w.upgrade() { ui.invoke_open_chapter(SharedString::from(prev.id.clone())); }
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let chc = manga_chapters.clone();
        let ach = active_ch_id.clone();
        ui.on_reader_next_chapter(move || {
            let cur = ach.lock().unwrap().clone();
            let chs = chc.lock().unwrap().clone();
            if let Some(pos) = chs.iter().position(|c| c.id == cur) {
                if pos > 0 {
                    if let Some(next) = chs.get(pos - 1) {
                        if let Some(ui) = ui_w.upgrade() { ui.invoke_open_chapter(SharedString::from(next.id.clone())); }
                    }
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let chc = manga_chapters.clone();
        ui.on_resume_ext_manga(move |id, title| {
            let id_s = id.to_string();
            let title_s = title.to_string();
            let mid = db_c.lock().unwrap().list_ext_library().unwrap_or_default().into_iter().find(|m| m.id == id_s).map(|m| m.manga_id).unwrap_or(1);
            let res_opt = db_c.lock().unwrap().get_manga_resume(mid);
            if let Some(ui) = ui_w.upgrade() { ui.set_active_manga_title(SharedString::from(title_s.clone())); }
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let chc = chc.clone();
            rt_c.spawn(async move {
                let chs_res: anyhow::Result<Vec<SourceChapter>> = if let Some((skey, murl)) = id_s.split_once("||") {
                    let skey_s = skey.to_string();
                    let murl_s = murl.to_string();
                    let t_s = title_s.clone();
                    let raw = tokio::task::spawn_blocking(move || android_bridge::mihon_fetch_chapters(&skey_s, &murl_s, &t_s))
                        .await
                        .unwrap_or_default();
                    if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                        let out = val["chapters"].as_array().map(|arr| {
                            arr.iter().enumerate().filter_map(|(idx, c)| {
                                let curl = c["url"].as_str()?;
                                Some(SourceChapter {
                                    id: format!("{}||{}", skey, curl),
                                    title: c["name"].as_str().unwrap_or("Chapter").to_string(),
                                    chapter_num: c["num"].as_str().unwrap_or("0").to_string(),
                                    lang: "ext".into(),
                                    manga_id: mid,
                                    chapter_index: (idx + 1) as i64,
                                    page_count: 0,
                                })
                            }).collect()
                        }).unwrap_or_default();
                        Ok(out)
                    } else { Ok(Vec::new()) }
                } else {
                    ext.mangadex_chapters(&id_s, mid, "en").await
                };
                if let Ok(chs) = chs_res {
                    let cid = res_opt.map(|r| r.chapter_id).or_else(|| chs.last().map(|c| c.id.clone()));
                    *chc.lock().unwrap() = chs;
                    if let Some(c) = cid {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_w.upgrade() { ui.invoke_open_chapter(SharedString::from(c)); }
                        });
                    }
                }
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ipk = installed_pkgs.clone();
        let lsc = loaded_sources.clone();
        ui.on_refresh_installed_extensions(move || {
            if let Some(ui) = ui_w.upgrade() {
                refresh_installed_apks(&ui, &db_c.lock().unwrap(), &ipk, &lsc);
                let apks_n = ipk.lock().unwrap().len();
                let srcs_n = lsc.lock().unwrap().len();
                ui.set_status_message(SharedString::from(format!("Detected {} installed APKs ({} live sources loaded)", apks_n, srcs_n)));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        ui.on_select_manga_source_changed(move |val| {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_is_selected_source_pinned(val.as_str().starts_with("[PIN] "));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ipk = installed_pkgs.clone();
        let lsc = loaded_sources.clone();
        ui.on_toggle_pin_source(move |raw_name| {
            let clean = strip_pin_prefix(raw_name.as_str()).to_string();
            if clean.is_empty() { return; }
            let g = db_c.lock().unwrap();
            let mut pinned = load_pinned_sources(&g);
            let now_pinned = if let Some(pos) = pinned.iter().position(|x| x == &clean) {
                pinned.remove(pos);
                false
            } else {
                pinned.insert(0, clean.clone());
                true
            };
            save_pinned_sources(&g, &pinned);
            if let Some(ui) = ui_w.upgrade() {
                refresh_installed_apks(&ui, &g, &ipk, &lsc);
                let target_lbl = if now_pinned { format!("[PIN] {}", clean) } else { clean.clone() };
                ui.set_selected_manga_source(SharedString::from(target_lbl));
                ui.set_is_selected_source_pinned(now_pinned);
                ui.set_status_message(SharedString::from(if now_pinned {
                    format!("Pinned favorite source: {}", clean)
                } else {
                    format!("Unpinned source: {}", clean)
                }));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ipk = installed_pkgs.clone();
        let lsc = loaded_sources.clone();
        ui.on_toggle_pin_apk(move |pkg| {
            let pkg_s = pkg.to_string();
            let src_name = lsc.lock().unwrap().iter().find(|s| s.pkg == pkg_s).map(|s| s.name.clone()).unwrap_or_else(|| pkg_s.clone());
            let g = db_c.lock().unwrap();
            let mut pinned = load_pinned_sources(&g);
            let now_pinned = if let Some(pos) = pinned.iter().position(|x| x == &src_name || x == &pkg_s) {
                pinned.remove(pos);
                false
            } else {
                pinned.insert(0, src_name.clone());
                true
            };
            save_pinned_sources(&g, &pinned);
            if let Some(ui) = ui_w.upgrade() {
                refresh_installed_apks(&ui, &g, &ipk, &lsc);
                ui.set_status_message(SharedString::from(if now_pinned {
                    format!("Pinned favorite APK: {}", src_name)
                } else {
                    format!("Unpinned APK: {}", src_name)
                }));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let rc = repo_entries.clone();
        let ipk = installed_pkgs.clone();
        ui.on_fetch_repo(move |url| {
            let u = url.trim().to_string();
            let ui_w = ui_w.clone();
            let ext = ext.clone();
            let rc = rc.clone();
            let ipk = ipk.clone();
            if let Some(ui) = ui_w.upgrade() { ui.set_status_message(SharedString::from("Fetching repo catalog (index.pb / index.json)...")); }
            rt_c.spawn(async move {
                let res = ext.fetch_direct_repo_catalog(&u).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok((apk_base, entries)) => {
                                let inst = ipk.lock().unwrap().clone();
                                let cnt = entries.len();
                                let ui_list: Vec<UiExtension> = entries.iter().take(150).map(|e| {
                                    let dl = if e.apk.starts_with("http") { e.apk.clone() } else { format!("{}/{}", apk_base, e.apk) };
                                    UiExtension {
                                        name: e.name.clone().into(),
                                        pkg: e.pkg.clone().into(),
                                        version: e.version.clone().into(),
                                        lang: e.lang.clone().into(),
                                        apk_url: dl.into(),
                                        installed: inst.contains(&e.pkg),
                                        pinned: false,
                                    }
                                }).collect();
                                *rc.lock().unwrap() = (apk_base, entries);
                                ui.set_available_extensions(ModelRc::new(VecModel::from(ui_list)));
                                ui.set_status_message(SharedString::from(format!("Loaded {} extensions from repo!", cnt)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Repo error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let rc = repo_entries.clone();
        let ipk = installed_pkgs.clone();
        ui.on_filter_repo(move |q| {
            let ql = q.trim().to_lowercase();
            let (apk_base, entries) = rc.lock().unwrap().clone();
            let inst = ipk.lock().unwrap().clone();
            let filtered: Vec<UiExtension> = entries
                .iter()
                .filter(|e| ql.is_empty() || e.name.to_lowercase().contains(&ql) || e.pkg.to_lowercase().contains(&ql) || e.lang.to_lowercase().contains(&ql))
                .take(150)
                .map(|e| {
                    let dl = if e.apk.starts_with("http") { e.apk.clone() } else { format!("{}/{}", apk_base, e.apk) };
                    UiExtension {
                        name: e.name.clone().into(),
                        pkg: e.pkg.clone().into(),
                        version: e.version.clone().into(),
                        lang: e.lang.clone().into(),
                        apk_url: dl.into(),
                        installed: inst.contains(&e.pkg),
                        pinned: false,
                    }
                })
                .collect();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_available_extensions(ModelRc::new(VecModel::from(filtered)));
            }
        });
    }

    { ui.on_pick_apk_folder(move || { android_bridge::pick_folder_tree("apk"); }); }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let ddir = data_dir.clone();
        ui.on_install_extension(move |pkg, name, _ver, _lang, apk_url| {
            let url_s = apk_url.to_string();
            let pkg_s = pkg.to_string();
            let name_s = name.to_string();
            let custom_tree = db_c.lock().unwrap().get_setting("apk_tree_uri").unwrap_or_default();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(format!("Downloading {} APK...", name_s)));
            }
            let ext_bg = ext.clone();
            let ui_bg = ui_w.clone();
            let out_apk = ddir.join("apks").join(format!("{}.apk", pkg_s));
            rt_c.spawn(async move {
                let res = ext_bg.download_file_bytes(&url_s).await.and_then(|bytes| {
                    if let Some(p) = out_apk.parent() { std::fs::create_dir_all(p)?; }
                    std::fs::write(&out_apk, bytes)?;
                    Ok(out_apk)
                });
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_bg.upgrade() {
                        match res {
                            Ok(path) => {
                                let path_s = path.to_string_lossy().to_string();
                                let mut saved_note = String::new();
                                if !custom_tree.is_empty() {
                                    let fname = format!("{}.apk", pkg_s);
                                    if android_bridge::copy_file_to_folder_tree(&custom_tree, &path_s, &fname, "application/vnd.android.package-archive") {
                                        saved_note = " (saved to chosen folder)".into();
                                    }
                                }
                                android_bridge::install_apk_file(&path_s);
                                ui.set_status_message(SharedString::from(format!("Installing {}{}", name_s, saved_note)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("APK download failed: {}", e))),
                        }
                    }
                });
            });
        });
    }

    { ui.on_uninstall_extension(move |pkg| { android_bridge::uninstall_package(pkg.as_str()); }); }

    // === MUSIC HUB (ON-DEVICE NEWPIPEEXTRACTOR + SAVE/SAVED + MEDIA3 AUDIO!) ===
    {
        let ui_w = ui.as_weak();
        ui.on_copy_redirect_uri(move || {
            let _ = copy_to_clipboard(SPOTIFY_REDIRECT_URI);
            if let Some(ui) = ui_w.upgrade() { ui.set_status_message(SharedString::from("Copied Spotify Redirect URI")); }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_set_web_audio_quality(move |q| {
            let qs = q.to_string();
            let _ = db_c.lock().unwrap().set_setting("web_audio_quality", &qs);
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(format!("Web stream quality: {} (local always native)", qs)));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mtc = music_tracks.clone();
        ui.on_switch_music_subtab(move |idx| {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_music_search_query(SharedString::from(""));
                ui.set_music_tracks(ModelRc::new(VecModel::from(Vec::<UiMusicTrack>::new())));
                mtc.lock().unwrap().clear();
                ui.set_active_local_playlist_name(SharedString::from(""));
                if idx == 2 {
                    { let g = db_c.lock().unwrap(); refresh_local_music_sidebar(&ui, &g); }
                    ui.invoke_refresh_downloaded_music();
                } else if idx == 3 {
                    let first_item: Option<(String, String, String)> = {
                        let g = db_c.lock().unwrap();
                        refresh_local_music_sidebar(&ui, &g);
                        if let Some(f) = g.list_local_music_folders().unwrap_or_default().into_iter().next() {
                            Some((f.folder_path, f.name, "folder".into()))
                        } else if let Some((pname, _)) = g.list_local_music_playlists().unwrap_or_default().into_iter().next() {
                            Some((pname.clone(), pname, "local_playlist".into()))
                        } else {
                            None
                        }
                    };
                    ui.set_music_active_view(SharedString::from("Local Music"));
                    if let Some((id, name, kind)) = first_item {
                        ui.invoke_open_music_playlist(SharedString::from(id), SharedString::from(name), SharedString::from(kind));
                    }
                } else if idx == 0 {
                    if ui.get_spotify_connected() {
                        ui.set_music_mode(0);
                        ui.invoke_spotify_load_library();
                    } else {
                        ui.set_music_mode(3);
                    }
                } else if idx == 1 {
                    if ui.get_apple_connected() {
                        ui.set_music_mode(0);
                        ui.invoke_apple_load_library();
                    } else {
                        ui.set_music_mode(3);
                    }
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        ui.on_spotify_pkce_login(move |cid| {
            let c = cid.trim().to_string();
            { let _ = db_c.lock().unwrap().set_setting("spotify_client_id", &c); }
            let ui_w = ui_w.clone();
            let db_bg = db_c.clone();
            let mm = mm.clone();
            rt_c.spawn(async move {
                let res = mm.spotify_pkce_login(&c).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(tok) => {
                                {
                                    let g = db_bg.lock().unwrap();
                                    let _ = g.set_setting("spotify_access_token", &tok.access_token);
                                    let _ = g.set_setting("spotify_refresh_token", &tok.refresh_token);
                                    let _ = g.set_setting("spotify_user", &tok.display_name);
                                }
                                ui.set_spotify_connected(true);
                                ui.set_spotify_user_label(SharedString::from(tok.display_name));
                                ui.set_music_mode(0);
                                ui.invoke_spotify_load_library();
                                ui.invoke_spotify_refresh_devices();
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        ui.on_spotify_token_login(move |tok| {
            let t = tok.trim().to_string();
            if t.is_empty() { return; }
            let ui_w = ui_w.clone();
            let db_bg = db_c.clone();
            let mm = mm.clone();
            rt_c.spawn(async move {
                let res = mm.spotify_me_name(&t).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        if let Ok(name) = res {
                            {
                                let g = db_bg.lock().unwrap();
                                let _ = g.set_setting("spotify_access_token", &t);
                                let _ = g.set_setting("spotify_user", &name);
                            }
                            ui.set_spotify_connected(true);
                            ui.set_spotify_user_label(SharedString::from(name));
                            ui.set_music_mode(0);
                            ui.invoke_spotify_load_library();
                            ui.invoke_spotify_refresh_devices();
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_spotify_logout(move || {
            { let g = db_c.lock().unwrap(); let _ = g.set_setting("spotify_access_token", ""); }
            if let Some(ui) = ui_w.upgrade() {
                ui.set_spotify_connected(false);
                ui.set_music_mode(3);
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        let mtc = music_tracks.clone();
        let mcov = music_cover_cache.clone();
        let ext_cov = ext_mgr.clone();
        let mgen = music_cover_gen.clone();
        let rt_cov = rt.clone();
        ui.on_spotify_load_library(move || {
            let (mut tok, rtok, cid) = {
                let g = db_c.lock().unwrap();
                (g.get_setting("spotify_access_token").unwrap_or_default(), g.get_setting("spotify_refresh_token").unwrap_or_default(), g.get_setting("spotify_client_id").unwrap_or_default())
            };
            if tok.is_empty() { return; }
            let ui_w = ui_w.clone();
            let db_bg = db_c.clone();
            let mm = mm.clone();
            let mtc = mtc.clone();
            let mcov = mcov.clone();
            let ext_cov = ext_cov.clone();
            let mgen = mgen.clone();
            let rt_cov = rt_cov.clone();
            rt_c.spawn(async move {
                let mut liked = mm.spotify_liked_songs(&tok).await;
                if liked.is_err() && !rtok.is_empty() && !cid.is_empty() {
                    if let Ok(refreshed) = mm.spotify_refresh_token(&cid, &rtok).await {
                        tok = refreshed.access_token.clone();
                        {
                            let g = db_bg.lock().unwrap();
                            let _ = g.set_setting("spotify_access_token", &refreshed.access_token);
                            let _ = g.set_setting("spotify_refresh_token", &refreshed.refresh_token);
                        }
                        liked = mm.spotify_liked_songs(&tok).await;
                    }
                }
                let pls = mm.spotify_playlists(&tok).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        if ui.get_music_subtab() != 0 { return; }
                        let ui_pl: Vec<UiMusicPlaylist> = pls.into_iter().map(|p| UiMusicPlaylist {
                            id: p.id.into(),
                            name: p.name.replace("♥ ", "").into(),
                            track_count: p.track_count.into(),
                            kind: "spotify".into(),
                        }).collect();
                        ui.set_music_playlists(ModelRc::new(VecModel::from(ui_pl)));
                        if let Ok(tracks) = liked {
                            set_tracks_ui_covers(&ui, &tracks, "Spotify Liked Songs", &mcov, &ext_cov, &rt_cov, &mgen);
                            *mtc.lock().unwrap() = tracks;
                        }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        let dc = spotify_devices.clone();
        ui.on_spotify_refresh_devices(move || {
            let tok = db_c.lock().unwrap().get_setting("spotify_access_token").unwrap_or_default();
            if tok.is_empty() { return; }
            let ui_w = ui_w.clone();
            let mm = mm.clone();
            let dc = dc.clone();
            rt_c.spawn(async move {
                let devs = mm.spotify_devices(&tok).await.unwrap_or_default();
                *dc.lock().unwrap() = devs.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        let mut names = vec![SharedString::from("In-App Web Stream (Media3)")];
                        for d in &devs { names.push(SharedString::from(format!("{} ({})", d.name, d.device_type))); }
                        ui.set_spotify_device_names(ModelRc::new(VecModel::from(names.clone())));
                        ui.set_selected_spotify_device(names[0].clone());
                        ui.set_status_message(SharedString::from(format!("In-App Web Stream ready + {} Connect device(s)", devs.len())));
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        let mtc = music_tracks.clone();
        let mcov = music_cover_cache.clone();
        let ext_cov = ext_mgr.clone();
        let mgen = music_cover_gen.clone();
        let rt_cov = rt.clone();
        let lsub = last_submit_ms.clone();
        ui.on_spotify_search(move |q| {
            lsub.store(now_epoch_ms(), Ordering::SeqCst);
            android_bridge::hide_soft_keyboard();
            let (mut tok, rtok, cid) = {
                let g = db_c.lock().unwrap();
                (g.get_setting("spotify_access_token").unwrap_or_default(), g.get_setting("spotify_refresh_token").unwrap_or_default(), g.get_setting("spotify_client_id").unwrap_or_default())
            };
            if tok.is_empty() { return; }
            let qs = q.to_string();
            let ui_w = ui_w.clone();
            let db_bg = db_c.clone();
            let mm = mm.clone();
            let mtc = mtc.clone();
            let mcov = mcov.clone();
            let ext_cov = ext_cov.clone();
            let mgen = mgen.clone();
            let rt_cov = rt_cov.clone();
            rt_c.spawn(async move {
                let mut res = mm.spotify_search(&tok, &qs).await;
                if res.is_err() && !rtok.is_empty() && !cid.is_empty() {
                    if let Ok(refreshed) = mm.spotify_refresh_token(&cid, &rtok).await {
                        tok = refreshed.access_token.clone();
                        {
                            let g = db_bg.lock().unwrap();
                            let _ = g.set_setting("spotify_access_token", &refreshed.access_token);
                            let _ = g.set_setting("spotify_refresh_token", &refreshed.refresh_token);
                        }
                        res = mm.spotify_search(&tok, &qs).await;
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        if let Ok(tracks) = res { set_tracks_ui_covers(&ui, &tracks, &format!("Search: {}", qs), &mcov, &ext_cov, &rt_cov, &mgen); *mtc.lock().unwrap() = tracks; }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_apple_connect(move |dev, usr, sf| {
            {
                let g = db_c.lock().unwrap();
                let _ = g.set_setting("apple_dev_token", dev.trim());
                let _ = g.set_setting("apple_user_token", usr.trim());
                let _ = g.set_setting("apple_storefront", sf.trim());
            }
            if let Some(ui) = ui_w.upgrade() {
                ui.set_apple_connected(true);
                ui.set_music_mode(0);
                ui.invoke_apple_load_library();
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_apple_logout(move || {
            { let g = db_c.lock().unwrap(); let _ = g.set_setting("apple_dev_token", ""); let _ = g.set_setting("apple_user_token", ""); }
            if let Some(ui) = ui_w.upgrade() { ui.set_apple_connected(false); ui.set_music_mode(3); }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        let mtc = music_tracks.clone();
        let mcov = music_cover_cache.clone();
        let ext_cov = ext_mgr.clone();
        let mgen = music_cover_gen.clone();
        let rt_cov = rt.clone();
        ui.on_apple_load_library(move || {
            let (dev, usr) = { let g = db_c.lock().unwrap(); (g.get_setting("apple_dev_token").unwrap_or_default(), g.get_setting("apple_user_token").unwrap_or_default()) };
            let ui_w = ui_w.clone();
            let mm = mm.clone();
            let mtc = mtc.clone();
            let mcov = mcov.clone();
            let ext_cov = ext_cov.clone();
            let mgen = mgen.clone();
            let rt_cov = rt_cov.clone();
            rt_c.spawn(async move {
                let songs = mm.apple_library_songs(&dev, &usr).await;
                let pls = mm.apple_library_playlists(&dev, &usr).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        let ui_pl: Vec<UiMusicPlaylist> = pls.into_iter().map(|p| UiMusicPlaylist { id: p.id.into(), name: p.name.into(), track_count: p.track_count.into(), kind: "apple".into() }).collect();
                        ui.set_music_playlists(ModelRc::new(VecModel::from(ui_pl)));
                        if let Ok(tracks) = songs { set_tracks_ui_covers(&ui, &tracks, "Apple Library", &mcov, &ext_cov, &rt_cov, &mgen); *mtc.lock().unwrap() = tracks; }
                    }
                });
            });
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        let mtc = music_tracks.clone();
        let mcov = music_cover_cache.clone();
        let ext_cov = ext_mgr.clone();
        let mgen = music_cover_gen.clone();
        let rt_cov = rt.clone();
        let lsub = last_submit_ms.clone();
        ui.on_apple_search(move |q| {
            lsub.store(now_epoch_ms(), Ordering::SeqCst);
            android_bridge::hide_soft_keyboard();
            let (dev, usr, sf) = { let g = db_c.lock().unwrap(); (g.get_setting("apple_dev_token").unwrap_or_default(), g.get_setting("apple_user_token").unwrap_or_default(), g.get_setting("apple_storefront").unwrap_or_else(|| "de".into())) };
            let qs = q.to_string();
            let ui_w = ui_w.clone();
            let mm = mm.clone();
            let mtc = mtc.clone();
            let mcov = mcov.clone();
            let ext_cov = ext_cov.clone();
            let mgen = mgen.clone();
            let rt_cov = rt_cov.clone();
            rt_c.spawn(async move {
                if let Ok(tracks) = mm.apple_search(&dev, &usr, &sf, &qs).await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_w.upgrade() { set_tracks_ui_covers(&ui, &tracks, &qs, &mcov, &ext_cov, &rt_cov, &mgen); *mtc.lock().unwrap() = tracks; }
                    });
                }
            });
        });
    }

    { ui.on_apple_open_web(move || { android_bridge::open_url("https://music.apple.com"); }); }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        let mtc = music_tracks.clone();
        let mcov = music_cover_cache.clone();
        let ext_cov = ext_mgr.clone();
        let mgen = music_cover_gen.clone();
        let rt_cov = rt.clone();
        ui.on_open_music_playlist(move |pid, pname, kind| {
            let pid_s = pid.to_string();
            let pname_s = pname.to_string();
            let kind_s = kind.to_string();

            if kind_s == "folder" {
                let ui_w = ui_w.clone();
                let mtc = mtc.clone();
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_active_local_playlist_name(SharedString::from(""));
                    ui.set_status_message(SharedString::from(format!("Scanning folder '{}'...", pname_s)));
                }
                rt_c.spawn(async move {
                    let uri_c = pid_s.clone();
                    let raw = tokio::task::spawn_blocking(move || android_bridge::list_audio_files_in_tree_json(&uri_c))
                        .await
                        .unwrap_or_else(|_| "[]".into());
                    let mut tracks = Vec::new();
                    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) {
                        for it in arr {
                            let u = it["uri"].as_str().unwrap_or_default().to_string();
                            if u.is_empty() { continue; }
                            tracks.push(MusicTrack {
                                id: u.clone(),
                                title: it["title"].as_str().unwrap_or("Track").to_string(),
                                artist: it["artist"].as_str().unwrap_or(&pname_s).to_string(),
                                album: it["album"].as_str().unwrap_or(&pname_s).to_string(),
                                duration_str: "Native".into(),
                                quality_badge: it["badge"].as_str().unwrap_or("AUDIO").to_string(),
                                provider: "Local".into(),
                                uri_or_path: u,
                                preview_url: None,
                                cover_url: None,
                            });
                        }
                    }
                    tracks.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
                    let cnt = tracks.len();
                    *mtc.lock().unwrap() = tracks.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_w.upgrade() {
                            set_tracks_ui(&ui, &tracks, &format!("[DIR] {}", pname_s));
                            ui.set_status_message(SharedString::from(format!("Loaded {} local tracks from '{}'", cnt, pname_s)));
                        }
                    });
                });
                return;
            }

            if kind_s == "local_playlist" {
                let entries = db_c.lock().unwrap().list_tracks_in_local_playlist(&pid_s).unwrap_or_default();
                let mut tracks = Vec::new();
                for raw_entry in entries {
                    if let Some((u, label)) = raw_entry.split_once("||") {
                        let (artist, title) = if let Some((a, t)) = label.split_once(" - ") {
                            (a.trim().to_string(), t.trim().to_string())
                        } else {
                            (pname_s.clone(), label.trim().to_string())
                        };
                        tracks.push(MusicTrack {
                            id: raw_entry.clone(),
                            title,
                            artist,
                            album: pname_s.clone(),
                            duration_str: "Native".into(),
                            quality_badge: "Local".into(),
                            provider: "Local".into(),
                            uri_or_path: u.to_string(),
                            preview_url: None,
                            cover_url: None,
                        });
                    } else if let Some(mut t) = MusicManager::track_from_local_path(std::path::Path::new(&raw_entry)) {
                        t.provider = "Local".into();
                        tracks.push(t);
                    } else if raw_entry.starts_with("content://") {
                        let name = raw_entry.rsplit('/').next().unwrap_or("Local Track").to_string();
                        tracks.push(MusicTrack {
                            id: raw_entry.clone(),
                            title: name,
                            artist: pname_s.clone(),
                            album: pname_s.clone(),
                            duration_str: "Native".into(),
                            quality_badge: "Local".into(),
                            provider: "Local".into(),
                            uri_or_path: raw_entry,
                            preview_url: None,
                            cover_url: None,
                        });
                    }
                }
                let cnt = tracks.len();
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_active_local_playlist_name(SharedString::from(pname_s.clone()));
                    set_tracks_ui(&ui, &tracks, &format!("[PL] {}", pname_s));
                    ui.set_status_message(SharedString::from(format!("Opened '{}' ({} tracks)", pname_s, cnt)));
                }
                *mtc.lock().unwrap() = tracks;
                return;
            }
            let (tok, dev, usr) = { let g = db_c.lock().unwrap(); (g.get_setting("spotify_access_token").unwrap_or_default(), g.get_setting("apple_dev_token").unwrap_or_default(), g.get_setting("apple_user_token").unwrap_or_default()) };
            let ui_w = ui_w.clone();
            let mm = mm.clone();
            let mtc = mtc.clone();
            let mcov = mcov.clone();
            let ext_cov = ext_cov.clone();
            let mgen = mgen.clone();
            let rt_cov = rt_cov.clone();
            if let Some(ui) = ui_w.upgrade() { ui.set_status_message(SharedString::from(format!("Loading '{}'...", pname_s))); }
            rt_c.spawn(async move {
                let res = if kind_s == "spotify" { mm.spotify_playlist_tracks(&tok, &pid_s).await } else { mm.apple_playlist_tracks(&dev, &usr, &pid_s).await };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(tracks) => {
                                let cnt = tracks.len();
                                set_tracks_ui_covers(&ui, &tracks, &pname_s, &mcov, &ext_cov, &rt_cov, &mgen);
                                *mtc.lock().unwrap() = tracks;
                                ui.set_status_message(SharedString::from(format!("Loaded {} tracks from '{}'", cnt, pname_s)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });
            });
        });
    }

    // Save Song from Cache (or Fetch) -> Downloads + Optional SAF Music Folder!
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let rt_c = rt.clone();
        let mtc = music_tracks.clone();
        ui.on_download_music_track(move |tid| {
            let tr_opt = mtc.lock().unwrap().iter().find(|t| t.id == tid.as_str()).cloned();
            let Some(tr) = tr_opt else { return; };
            let dl_dir = android_bridge::downloads_dir();
            let custom_tree = db_c.lock().unwrap().get_setting("music_tree_uri").unwrap_or_default();
            let quality = ui_w.upgrade().map(|u| u.get_selected_web_audio_quality().to_string()).unwrap_or_else(|| "Lossless / Max".into());
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(format!("Saving '{}'...", tr.title)));
            }
            let mm = mm.clone();
            let ui_bg = ui_w.clone();
            let id_s = tr.id.clone();
            let artist = tr.artist.clone();
            let title = tr.title.clone();
            rt_c.spawn(async move {
                let res = mm.download_web_song(&dl_dir, &artist, &title, &quality).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_bg.upgrade() {
                        match res {
                            Ok((saved_path, existed)) => {
                                if !custom_tree.is_empty() && !existed {
                                    let fname = saved_path.file_name().and_then(|n| n.to_str()).unwrap_or("song.m4a");
                                    let _ = android_bridge::copy_file_to_folder_tree(&custom_tree, &saved_path.to_string_lossy(), fname, "audio/*");
                                }
                                let m = ui.get_music_tracks();
                                for r in 0..m.row_count() {
                                    if let Some(mut it) = m.row_data(r) {
                                        if it.id.as_str() == id_s {
                                            it.is_downloaded = true;
                                            m.set_row_data(r, it);
                                            break;
                                        }
                                    }
                                }
                                ui.set_status_message(SharedString::from(if existed { format!("Already saved: {}", title) } else { format!("Saved '{}' for offline playback", title) }));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Save failed: {}", e))),
                        }
                    }
                });
            });
        });
    }

    { ui.on_pick_music_download_folder(move || { android_bridge::pick_folder_tree("music"); }); }

    {
        let ui_w = ui.as_weak();
        let mtc = music_tracks.clone();
        ui.on_refresh_downloaded_music(move || {
            let tracks = MusicManager::scan_downloaded_dir(&android_bridge::downloads_dir());
            if let Some(ui) = ui_w.upgrade() { set_tracks_ui(&ui, &tracks, "Saved Songs"); }
            *mtc.lock().unwrap() = tracks;
        });
    }

    {
        let ui_w = ui.as_weak();
        ui.on_delete_downloaded_track(move |fp| {
            let _ = std::fs::remove_file(fp.as_str());
            if let Some(ui) = ui_w.upgrade() { ui.invoke_refresh_downloaded_music(); }
        });
    }

    { ui.on_open_local_audio_only(move || { android_bridge::pick_local_audio_only(""); }); }
    { ui.on_add_local_music_folder(move || { android_bridge::pick_folder_tree("local_music_folder"); }); }

    {
        let ui_w = ui.as_weak();
        ui.on_pick_songs_for_playlist(move |pl| {
            let pl_s = pl.trim().to_string();
            if pl_s.is_empty() || pl_s.starts_with("(Create") {
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_status_message(SharedString::from("Create a custom playlist first using '+ Create'"));
                }
                return;
            }
            android_bridge::pick_local_audio_only(&pl_s);
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_create_local_music_playlist(move |name| {
            let clean = name.trim().to_string();
            if clean.is_empty() { return; }
            if let Some(ui) = ui_w.upgrade() {
                {
                    let g = db_c.lock().unwrap();
                    let _ = g.create_local_music_playlist(&clean);
                    refresh_local_music_sidebar(&ui, &g);
                }
                ui.set_target_local_playlist(SharedString::from(clean.clone()));
                ui.set_new_local_playlist_name(SharedString::from(""));
                ui.set_status_message(SharedString::from(format!("Created playlist '{}' - tap '+ Add Songs' or '+ List' on any track", clean)));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_remove_local_music_item(move |id, kind| {
            if let Some(ui) = ui_w.upgrade() {
                let g = db_c.lock().unwrap();
                if kind.as_str() == "folder" {
                    let _ = g.remove_local_music_folder(id.as_str());
                } else {
                    let _ = g.delete_local_music_playlist(id.as_str());
                }
                refresh_local_music_sidebar(&ui, &g);
                ui.set_status_message(SharedString::from("Removed from Local Music"));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_add_track_to_local_playlist(move |fp, pl| {
            let pl_s = pl.trim().to_string();
            if pl_s.is_empty() || pl_s.starts_with("(Create") {
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_status_message(SharedString::from("Create a custom playlist in Local tab first!"));
                }
                return;
            }
            if let Some(ui) = ui_w.upgrade() {
                let g = db_c.lock().unwrap();
                let _ = g.add_track_to_local_playlist(&pl_s, fp.as_str());
                refresh_local_music_sidebar(&ui, &g);
                ui.set_status_message(SharedString::from(format!("Added track to '{}'", pl_s)));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_remove_track_from_local_playlist(move |uri, pl_name| {
            let pl_s = pl_name.to_string();
            let uri_s = uri.to_string();
            {
                let g = db_c.lock().unwrap();
                let entries = g.list_tracks_in_local_playlist(&pl_s).unwrap_or_default();
                for e in entries {
                    let entry_uri = e.split_once("||").map(|(u, _)| u).unwrap_or(&e);
                    if entry_uri == uri_s || e == uri_s {
                        let _ = g.remove_track_from_local_playlist(&pl_s, &e);
                    }
                }
                if let Some(ui) = ui_w.upgrade() {
                    refresh_local_music_sidebar(&ui, &g);
                }
            }
            if let Some(ui) = ui_w.upgrade() {
                ui.invoke_open_music_playlist(
                    SharedString::from(pl_s.clone()),
                    SharedString::from(pl_s),
                    SharedString::from("local_playlist"),
                );
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let mtc = music_tracks.clone();
        let mcov = music_cover_cache.clone();
        let ext_cov = ext_mgr.clone();
        let mgen = music_cover_gen.clone();
        let rt_cov = rt.clone();
        ui.on_filter_local_music(move |q| {
            let ql = q.trim().to_lowercase();
            let all = mtc.lock().unwrap().clone();
            let filtered: Vec<MusicTrack> = if ql.is_empty() { all } else {
                all.into_iter().filter(|t| t.title.to_lowercase().contains(&ql) || t.artist.to_lowercase().contains(&ql)).collect()
            };
            if let Some(ui) = ui_w.upgrade() {
                set_tracks_ui_covers(&ui, &filtered, "Filtered", &mcov, &ext_cov, &rt_cov, &mgen);
            }
        });
    }

    // Play Music Track: Offline (0ms) -> Disk Audio Cache (0ms) -> Fast InnerTube (~250ms) + Background Chunk Cache -> MediaSession Dropdown Bar!
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let mm = music_mgr.clone();
        let ext_cov = ext_mgr.clone();
        let mcov = music_cover_cache.clone();
        let rt_c = rt.clone();
        let mtc = music_tracks.clone();
        let dc = spotify_devices.clone();
        let aidx = active_music_idx.clone();
        let aqa = audio_queue_active.clone();
        let mp_gen = music_play_gen.clone();

        ui.on_play_music_track(move |tid, prov| {
            let my_gen = mp_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let mp_gen_c = mp_gen.clone();

            let (pos_opt, tr_opt) = {
                let g = mtc.lock().unwrap();
                let p = g.iter().position(|t| t.id == tid.as_str());
                (p, p.and_then(|i| g.get(i).cloned()))
            };
            let Some(tr) = tr_opt else { return; };
            *aidx.lock().unwrap() = pos_opt;
            aqa.store(true, Ordering::SeqCst);
            let display_title = format!("{} - {}", tr.artist, tr.title);
            let art_url = tr.cover_url.clone().unwrap_or_default();

            if let Some(ui) = ui_w.upgrade() {
                ui.set_active_music_track_id(SharedString::from(tr.id.clone()));
                ui.set_current_audio_title(SharedString::from(display_title.clone()));
                ui.set_current_audio_badge(SharedString::from(tr.quality_badge.clone()));
                if !art_url.is_empty() {
                    if let Some(img) = mcov.lock().unwrap().get(&art_url).and_then(|b| bytes_to_slint_image(b, 140, 140)) {
                        ui.set_current_audio_cover(img);
                        ui.set_has_current_audio_cover(true);
                    } else {
                        ui.set_has_current_audio_cover(false);
                        let ext_i = ext_cov.clone();
                        let mcov_i = mcov.clone();
                        let ui_i = ui_w.clone();
                        let au = art_url.clone();
                        let expected_id = tr.id.clone();
                        rt_c.spawn(async move {
                            if let Some(bytes) = ext_i.fetch_image_bytes_cached(&au).await {
                                mcov_i.lock().unwrap().insert(au, bytes.clone());
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(ui) = ui_i.upgrade() {
                                        if ui.get_active_music_track_id().as_str() == expected_id {
                                            if let Some(img) = bytes_to_slint_image(&bytes, 140, 140) {
                                                ui.set_current_audio_cover(img);
                                                ui.set_has_current_audio_cover(true);
                                            }
                                        }
                                    }
                                });
                            }
                        });
                    }
                } else {
                    ui.set_has_current_audio_cover(false);
                }
            }

            if prov.as_str() == "Local" || prov.as_str() == "Downloaded" {
                android_bridge::audio_play_meta_full(&tr.uri_or_path, &tr.title, &tr.artist, &tr.album, &art_url);
                return;
            }

            if prov.as_str() == "Spotify" {
                let sel = ui_w.upgrade().map(|u| u.get_selected_spotify_device().to_string()).unwrap_or_default();
                let did = dc.lock().unwrap().iter().find(|d| format!("{} ({})", d.name, d.device_type) == sel).map(|d| d.id.clone());
                if let Some(dev_id) = did {
                    aqa.store(false, Ordering::SeqCst);
                    let tok = db_c.lock().unwrap().get_setting("spotify_access_token").unwrap_or_default();
                    let mm = mm.clone();
                    let ui_w = ui_w.clone();
                    let uri = tr.uri_or_path.clone();
                    rt_c.spawn(async move {
                        let _ = mm.spotify_play_on_device(&tok, &uri, Some(&dev_id)).await;
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_w.upgrade() { ui.set_status_message(SharedString::from(format!("Playing on {}", sel))); }
                        });
                    });
                    return;
                }
            }

            // 1. Offline Saved Hit (0ms!)
            if let Some(dl) = MusicManager::find_downloaded_track(&android_bridge::downloads_dir(), &tr.artist, &tr.title) {
                android_bridge::audio_play_meta_full(&dl.to_string_lossy(), &tr.title, &tr.artist, &tr.album, &art_url);
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_current_audio_badge(SharedString::from("OFFLINE"));
                    ui.set_status_message(SharedString::from(format!("Playing saved song (0ms offline): {}", tr.title)));
                }
                return;
            }

            // 2. Local Audio Cache Hit (0ms replay & instant Save!)
            if let Some(cached) = mm.find_cached_web_audio(&tr.artist, &tr.title) {
                android_bridge::audio_play_meta_full(&cached.to_string_lossy(), &tr.title, &tr.artist, &tr.album, &art_url);
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_current_audio_badge(SharedString::from("CACHED"));
                    ui.set_status_message(SharedString::from(format!("Playing from audio cache (0ms): {}", tr.title)));
                }
                return;
            }

            // 3. FAST InnerTube ANDROID_VR Stream (~250-500ms) + Silent Background 2MB-Chunked Cache (makes Save 0ms!)
            let quality = ui_w.upgrade().map(|u| u.get_selected_web_audio_quality().to_string()).unwrap_or_else(|| "Lossless / Max".into());
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(format!("Streaming '{}' ({})...", tr.title, quality)));
            }
            let ui_bg = ui_w.clone();
            let mm_cache = mm.clone();
            let rt_cache = rt_c.clone();
            let artist = tr.artist.clone();
            let song_title = tr.title.clone();
            let song_album = tr.album.clone();
            let art_c = art_url.clone();
            let prev_fallback = tr.preview_url.clone();

            // Prefetch next track URL after 2.2s so skipping is instant!
            if let Some(cur_pos) = pos_opt {
                let upcoming: Vec<(String, String)> = {
                    let g = mtc.lock().unwrap();
                    [cur_pos + 1, cur_pos + 2]
                        .into_iter()
                        .filter_map(|i| g.get(i))
                        .filter(|t| t.provider == "Spotify" || t.provider == "Apple Music")
                        .map(|t| (t.artist.clone(), t.title.clone()))
                        .collect()
                };
                if !upcoming.is_empty() {
                    let q_pre = quality.clone();
                    let gen_pre = mp_gen.clone();
                    rt_c.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                        for (ua, ut) in upcoming {
                            if gen_pre.load(Ordering::SeqCst) != my_gen { break; }
                            let q_c = q_pre.clone();
                            let _ = tokio::task::spawn_blocking(move || android_bridge::resolve_web_audio_url(&ua, &ut, &q_c)).await;
                        }
                    });
                }
            }

            rt_c.spawn(async move {
                let a = artist.clone();
                let t = song_title.clone();
                let q = quality.clone();
                let res = tokio::task::spawn_blocking(move || android_bridge::resolve_web_audio_url(&a, &t, &q))
                    .await
                    .unwrap_or_else(|_| "ERR:Audio worker failed".into());
                if mp_gen_c.load(Ordering::SeqCst) != my_gen { return; }

                if let Some(payload) = res.strip_prefix("OK:") {
                    let (badge, stream_url) = payload
                        .split_once('|')
                        .map(|(b, u)| (b.to_string(), u.to_string()))
                        .unwrap_or_else(|| ("STREAM".into(), payload.to_string()));

                    // Immediately start MediaSessionService playback (shows Spotify-style dropdown bar!)
                    android_bridge::audio_play_meta_full(&stream_url, &song_title, &artist, &song_album, &art_c);

                    let ui_b = ui_bg.clone();
                    let badge_c = badge.clone();
                    let title_c = song_title.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_b.upgrade() {
                            ui.set_current_audio_badge(SharedString::from(badge_c.clone()));
                            ui.set_status_message(SharedString::from(format!("Playing '{}' ({})", title_c, badge_c)));
                        }
                    });

                    // Silently populate `cache/audio/` in background with 2MB range-chunked download (zero timeouts!)
                    // so replaying or tapping `Save` is INSTANT (0ms)!
                    let a2 = artist.clone();
                    let t2 = song_title.clone();
                    let q2 = quality.clone();
                    rt_cache.spawn(async move {
                        let _ = mm_cache.fetch_web_audio_file(&a2, &t2, &q2).await;
                    });
                } else {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_bg.upgrade() {
                            if let Some(purl) = prev_fallback {
                                android_bridge::audio_play_meta_full(&purl, &song_title, &artist, &song_album, &art_c);
                                ui.set_current_audio_badge(SharedString::from("PREVIEW"));
                                ui.set_status_message(SharedString::from(format!("Playing preview ({})", res)));
                            } else {
                                ui.set_status_message(SharedString::from(format!("Audio error: {}", res)));
                            }
                        }
                    });
                }
            });
        });
    }

    { ui.on_audio_toggle_pause(move || { android_bridge::audio_toggle_pause(); }); }
    { ui.on_audio_seek(move |secs| { android_bridge::audio_seek(secs as f64); }); }

    {
        let ui_w = ui.as_weak();
        let mtc = music_tracks.clone();
        let aidx = active_music_idx.clone();
        ui.on_music_prev_track(move || {
            let tr = { let g = mtc.lock().unwrap(); let c = aidx.lock().unwrap().unwrap_or(0); if c > 0 { g.get(c - 1).cloned() } else { g.last().cloned() } };
            if let (Some(ui), Some(t)) = (ui_w.upgrade(), tr) { ui.invoke_play_music_track(SharedString::from(t.id), SharedString::from(t.provider)); }
        });
    }

    {
        let ui_w = ui.as_weak();
        let mtc = music_tracks.clone();
        let aidx = active_music_idx.clone();
        ui.on_music_next_track(move || {
            let tr = { let g = mtc.lock().unwrap(); let c = aidx.lock().unwrap().unwrap_or(0); g.get(c + 1).cloned().or_else(|| g.first().cloned()) };
            if let (Some(ui), Some(t)) = (ui_w.upgrade(), tr) { ui.invoke_play_music_track(SharedString::from(t.id), SharedString::from(t.provider)); }
        });
    }

    // === UNIFIED SEARCH (TYPO-TOLERANT + CACHED + STREAMING), RECOMMENDATIONS, LIST PICKER & RANKED DRAG-TO-REORDER ===
    fn spawn_discover_covers(
        covers: Vec<(String, String)>,
        my_gen: u64,
        cstart: Arc<Mutex<HashSet<String>>>,
        mcov: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        ext: Arc<ExtensionManager>,
        ui_w: slint::Weak<MobileWindow>,
        sgen: Arc<AtomicU64>,
        rt: &Arc<tokio::runtime::Runtime>,
    ) {
        let pending_covs: Vec<(String, String)> = covers
            .into_iter()
            .filter(|(item_id, _)| {
                !mcov.lock().unwrap().contains_key(item_id)
                    && cstart.lock().unwrap().insert(item_id.clone())
            })
            .collect();
        if pending_covs.is_empty() { return; }
        let q_arc = Arc::new(pending_covs);
        let cur = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..8 {
            let q_c = q_arc.clone();
            let cur_c = cur.clone();
            let ext_i = ext.clone();
            let ui_i = ui_w.clone();
            let mcov_i = mcov.clone();
            let sg_i = sgen.clone();
            rt.spawn(async move {
                loop {
                    if sg_i.load(Ordering::SeqCst) != my_gen { break; }
                    let idx = cur_c.fetch_add(1, Ordering::SeqCst);
                    if idx >= q_c.len() { break; }
                    let (item_id, curl) = &q_c[idx];
                    let Some(bytes) = ext_i.fetch_image_bytes_cached(curl).await else { continue; };
                    if sg_i.load(Ordering::SeqCst) != my_gen { break; }
                    mcov_i.lock().unwrap().insert(item_id.clone(), bytes.clone());
                    let dec = tokio::task::spawn_blocking(move || -> Option<(u32, u32, Vec<u8>)> {
                        let img = image::load_from_memory(&bytes).ok()?;
                        let rgba = img.resize(180, 260, FilterType::Triangle).to_rgba8();
                        let (w, h) = rgba.dimensions();
                        Some((w, h, rgba.into_raw()))
                    }).await.ok().flatten();
                    if let Some((w, h, raw)) = dec {
                        let target_id = item_id.clone();
                        let ui_u = ui_i.clone();
                        let sg_u = sg_i.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if sg_u.load(Ordering::SeqCst) != my_gen { return; }
                            if let Some(ui) = ui_u.upgrade() {
                                let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                                buf.make_mut_bytes().copy_from_slice(&raw);
                                let img = Image::from_rgba8(buf);
                                let m = ui.get_search_results();
                                for r in 0..m.row_count() {
                                    if let Some(mut it) = m.row_data(r) {
                                        if it.id.as_str() == target_id {
                                            it.cover = img.clone();
                                            it.has_cover = true;
                                            m.set_row_data(r, it.clone());
                                            if ui.get_has_selected_item() && ui.get_selected_item().id.as_str() == target_id {
                                                ui.set_selected_item(it);
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            });
        }
    }

    fn refresh_picker_choices_for_item(ui: &MobileWindow, db: &Database, item: &MediaItem) {
        let lists = db.get_lists_with_counts().unwrap_or_default();
        let choices: Vec<UiListChoice> = lists
            .into_iter()
            .map(|(name, cnt)| {
                let contains = db.is_in_list(&name, &item.id, &item.title, item.media_type.as_str());
                UiListChoice {
                    name: name.into(),
                    contains,
                    item_count: cnt as i32,
                }
            })
            .collect();
        ui.set_list_picker_choices(ModelRc::new(VecModel::from(choices)));
    }

    // Load Trending Recommendations (Games, Film/TV, Anime, Music) — 0ms RAM cached & progressive!
    {
        let ui_w = ui.as_weak();
        let trk = trackers.clone();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        let sc = search_cache.clone();
        let mcov = media_cover_cache.clone();
        let sgen = search_gen.clone();
        let rcache = discover_recs_cache.clone();
        ui.on_load_discover_recommendations(move |cat| {
            let cs = cat.to_string();
            let my_gen = sgen.fetch_add(1, Ordering::SeqCst) + 1;
            let sgen_c = sgen.clone();

            if let Some(cached_items) = rcache.lock().unwrap().get(&cs).cloned() {
                *sc.lock().unwrap() = cached_items.clone();
                if let Some(ui) = ui_w.upgrade() {
                    let g = db_c.lock().unwrap();
                    let cov_guard = mcov.lock().unwrap();
                    let covers: Vec<(String, String)> = cached_items
                        .iter()
                        .filter_map(|i| i.cover_url.clone().map(|u| (i.id.clone(), u)))
                        .collect();
                    let out: Vec<UiMediaItem> = cached_items
                        .iter()
                        .map(|i| {
                            let saved = g.is_in_any_list(&i.id, &i.title, i.media_type.as_str());
                            let img = cov_guard.get(&i.id).and_then(|b| bytes_to_slint_image(b, 180, 260));
                            to_mobile_media(i, g.resolve_media_status(i), saved, img)
                        })
                        .collect();
                    drop(cov_guard);
                    drop(g);
                    let cnt = out.len();
                    ui.set_has_selected_item(false);
                    ui.set_search_results(ModelRc::new(VecModel::from(out)));
                    ui.set_status_message(SharedString::from(format!("Recommended ({} - {} picks)", cs, cnt)));
                    let cstart = Arc::new(Mutex::new(HashSet::new()));
                    spawn_discover_covers(covers, my_gen, cstart, mcov.clone(), ext.clone(), ui_w.clone(), sgen_c, &rt_c);
                }
                return;
            }

            sc.lock().unwrap().clear();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_has_selected_item(false);
                ui.set_search_results(ModelRc::new(VecModel::from(Vec::<UiMediaItem>::new())));
                ui.set_status_message(SharedString::from(format!("Loading {} recommendations...", cs)));
            }

            let mut providers: Vec<&'static str> = Vec::new();
            if cs == "All" || cs == "Games" { providers.push("games"); }
            if cs == "All" || cs == "Film/TV" { providers.push("filmtv"); }
            if cs == "All" || cs == "Anime" { providers.push("anime"); }
            if cs == "All" || cs == "Music" { providers.push("music"); }

            let merged: Arc<Mutex<HashMap<&'static str, Vec<MediaItem>>>> = Arc::new(Mutex::new(HashMap::new()));
            let remaining = Arc::new(std::sync::atomic::AtomicUsize::new(providers.len()));
            let covers_started: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

            for prov in providers {
                let trk_p = trk.clone();
                let ext_p = ext.clone();
                let db_p = db_c.clone();
                let sc_p = sc.clone();
                let mcov_p = mcov.clone();
                let rcache_p = rcache.clone();
                let merged_p = merged.clone();
                let rem_p = remaining.clone();
                let cstart_p = covers_started.clone();
                let ui_p = ui_w.clone();
                let sg_p = sgen_c.clone();
                let rt_img = rt_c.clone();
                let cs_p = cs.clone();

                rt_c.spawn(async move {
                    let cap = std::time::Duration::from_millis(3800);
                    let batch = match prov {
                        "games" => tokio::time::timeout(cap, trk_p.trending_steam_games()).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "filmtv" => tokio::time::timeout(cap, trk_p.trending_filmtv()).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "anime" => tokio::time::timeout(cap, trk_p.trending_anime()).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "music" => tokio::time::timeout(cap, trk_p.trending_music()).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    let left = rem_p.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
                    if sg_p.load(Ordering::SeqCst) != my_gen { return; }

                    let snapshot = {
                        let mut mg = merged_p.lock().unwrap();
                        if !batch.is_empty() {
                            mg.insert(prov, batch);
                        }
                        let order = ["games", "filmtv", "anime", "music"];
                        let mut out: Vec<MediaItem> = Vec::new();
                        let max_len = mg.values().map(|v| v.len()).max().unwrap_or(0);
                        for i in 0..max_len {
                            for k in order {
                                if let Some(it) = mg.get(k).and_then(|v| v.get(i)) {
                                    if !out.iter().any(|x| x.id == it.id) {
                                        out.push(it.clone());
                                    }
                                }
                            }
                        }
                        out
                    };

                    if left == 0 && !snapshot.is_empty() {
                        rcache_p.lock().unwrap().insert(cs_p.clone(), snapshot.clone());
                    }

                    if snapshot.is_empty() {
                        if left == 0 {
                            let ui_e = ui_p.clone();
                            let sg_e = sg_p.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if sg_e.load(Ordering::SeqCst) != my_gen { return; }
                                if let Some(ui) = ui_e.upgrade() {
                                    ui.set_status_message(SharedString::from("Could not load recommendations right now"));
                                }
                            });
                        }
                        return;
                    }

                    *sc_p.lock().unwrap() = snapshot.clone();
                    let covers: Vec<(String, String)> = snapshot
                        .iter()
                        .filter_map(|i| i.cover_url.clone().map(|u| (i.id.clone(), u)))
                        .collect();

                    let ui_u = ui_p.clone();
                    let db_u = db_p.clone();
                    let mcov_u = mcov_p.clone();
                    let sg_u = sg_p.clone();
                    let cs_u = cs_p.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if sg_u.load(Ordering::SeqCst) != my_gen { return; }
                        if let Some(ui) = ui_u.upgrade() {
                            let g = db_u.lock().unwrap();
                            let cov_guard = mcov_u.lock().unwrap();
                            let out: Vec<UiMediaItem> = snapshot
                                .iter()
                                .map(|i| {
                                    let saved = g.is_in_any_list(&i.id, &i.title, i.media_type.as_str());
                                    let img = cov_guard.get(&i.id).and_then(|b| bytes_to_slint_image(b, 180, 260));
                                    to_mobile_media(i, g.resolve_media_status(i), saved, img)
                                })
                                .collect();
                            let cnt = out.len();
                            ui.set_search_results(ModelRc::new(VecModel::from(out)));
                            ui.set_status_message(SharedString::from(format!("Recommended ({} - {} picks)", cs_u, cnt)));
                        }
                    });

                    spawn_discover_covers(covers, my_gen, cstart_p, mcov_p, ext_p, ui_p, sg_p, &rt_img);
                });
            }
        });
    }

    // Fast Typo-Tolerant Progressive Search (with 0ms RAM Cache & Zero Hanging Status!)
    {
        let ui_w = ui.as_weak();
        let trk = trackers.clone();
        let ext = ext_mgr.clone();
        let db_c = db.clone();
        let rt_c = rt.clone();
        let sc = search_cache.clone();
        let mcov = media_cover_cache.clone();
        let sgen = search_gen.clone();
        let qcache = discover_query_cache.clone();
        let lsub = last_submit_ms.clone();
        ui.on_trigger_search(move |q, cat| {
            lsub.store(now_epoch_ms(), Ordering::SeqCst);
            let qs = q.trim().to_string();
            let cs = cat.to_string();
            if qs.is_empty() {
                if let Some(ui) = ui_w.upgrade() {
                    ui.invoke_load_discover_recommendations(cat);
                }
                return;
            }
            android_bridge::hide_soft_keyboard();
            let my_gen = sgen.fetch_add(1, Ordering::SeqCst) + 1;
            let sgen_c = sgen.clone();
            let cache_key = (qs.to_lowercase(), cs.clone());

            if let Some(cached_items) = qcache.lock().unwrap().get(&cache_key).cloned() {
                *sc.lock().unwrap() = cached_items.clone();
                if let Some(ui) = ui_w.upgrade() {
                    let g = db_c.lock().unwrap();
                    let cov_guard = mcov.lock().unwrap();
                    let covers: Vec<(String, String)> = cached_items
                        .iter()
                        .filter_map(|i| i.cover_url.clone().map(|u| (i.id.clone(), u)))
                        .collect();
                    let out: Vec<UiMediaItem> = cached_items
                        .iter()
                        .map(|i| {
                            let saved = g.is_in_any_list(&i.id, &i.title, i.media_type.as_str());
                            let img = cov_guard.get(&i.id).and_then(|b| bytes_to_slint_image(b, 180, 260));
                            to_mobile_media(i, g.resolve_media_status(i), saved, img)
                        })
                        .collect();
                    drop(cov_guard);
                    drop(g);
                    let cnt = out.len();
                    ui.set_has_selected_item(false);
                    ui.set_search_results(ModelRc::new(VecModel::from(out)));
                    ui.set_status_message(SharedString::from(format!("Found {} results for '{}'", cnt, qs)));
                    let cstart = Arc::new(Mutex::new(HashSet::new()));
                    spawn_discover_covers(covers, my_gen, cstart, mcov.clone(), ext.clone(), ui_w.clone(), sgen_c, &rt_c);
                }
                return;
            }

            let ui_w = ui_w.clone();
            let trk = trk.clone();
            let ext = ext.clone();
            let db_bg = db_c.clone();
            let sc = sc.clone();
            let mcov = mcov.clone();
            let rt_inner = rt_c.clone();

            sc.lock().unwrap().clear();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_has_selected_item(false);
                ui.set_search_results(ModelRc::new(VecModel::from(Vec::<UiMediaItem>::new())));
                ui.set_status_message(SharedString::from(format!("Searching '{}'...", qs)));
            }

            let want_games = cs == "All" || cs == "Games";
            let want_filmtv = cs == "All" || cs == "Film/TV";
            let want_anime = cs == "All" || cs == "Anime";
            let want_music = cs == "All" || cs == "Music";

            let mut providers: Vec<&'static str> = Vec::new();
            if want_games { providers.push("steam"); }
            if want_filmtv { providers.push("cinemeta"); providers.push("itunes"); providers.push("tvmaze"); providers.push("tmdb"); }
            if want_anime { providers.push("anilist"); }
            if want_music { providers.push("deezer"); }

            let merged: Arc<Mutex<Vec<MediaItem>>> = Arc::new(Mutex::new(Vec::new()));
            let remaining = Arc::new(std::sync::atomic::AtomicUsize::new(providers.len()));
            let covers_started: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

            for prov in providers {
                let trk_p = trk.clone();
                let ext_p = ext.clone();
                let db_p = db_bg.clone();
                let sc_p = sc.clone();
                let mcov_p = mcov.clone();
                let qcache_p = qcache.clone();
                let merged_p = merged.clone();
                let rem_p = remaining.clone();
                let cstart_p = covers_started.clone();
                let ui_p = ui_w.clone();
                let sg_p = sgen_c.clone();
                let rt_img = rt_inner.clone();
                let qs_p = qs.clone();
                let ckey_p = cache_key.clone();

                rt_c.spawn(async move {
                    let cap = std::time::Duration::from_millis(3800);
                    let batch = match prov {
                        "steam" => tokio::time::timeout(cap, trk_p.search_steam_games(&qs_p)).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "cinemeta" => tokio::time::timeout(cap, trk_p.search_cinemeta_filmtv(&qs_p)).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "itunes" => tokio::time::timeout(cap, trk_p.search_itunes_movies(&qs_p)).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "tvmaze" => tokio::time::timeout(cap, trk_p.search_tvmaze(&qs_p)).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "anilist" => tokio::time::timeout(cap, trk_p.search_anilist(&qs_p)).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "deezer" => tokio::time::timeout(cap, trk_p.search_deezer(&qs_p)).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        "tmdb" => tokio::time::timeout(cap, trk_p.search_tmdb(&qs_p)).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    let left = rem_p.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
                    if sg_p.load(Ordering::SeqCst) != my_gen { return; }

                    let snapshot = {
                        let mut mg = merged_p.lock().unwrap();
                        for it in batch {
                            if !mg.iter().any(|x| x.id == it.id || (x.media_type == it.media_type && x.title.eq_ignore_ascii_case(&it.title))) {
                                mg.push(it);
                            }
                        }
                        mg.sort_by(|a, b| {
                            let sa = crate::trackers::relevance_score(&qs_p, a);
                            let sb = crate::trackers::relevance_score(&qs_p, b);
                            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
                        });
                        mg.clone()
                    };

                    if left == 0 && !snapshot.is_empty() {
                        let mut qc = qcache_p.lock().unwrap();
                        if qc.len() > 40 { qc.clear(); }
                        qc.insert(ckey_p, snapshot.clone());
                    }

                    if snapshot.is_empty() {
                        if left == 0 {
                            let ui_e = ui_p.clone();
                            let sg_e = sg_p.clone();
                            let q_e = qs_p.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if sg_e.load(Ordering::SeqCst) != my_gen { return; }
                                if let Some(ui) = ui_e.upgrade() {
                                    ui.set_status_message(SharedString::from(format!("No results found for '{}'", q_e)));
                                }
                            });
                        }
                        return;
                    }

                    *sc_p.lock().unwrap() = snapshot.clone();
                    let covers: Vec<(String, String)> = snapshot
                        .iter()
                        .filter_map(|i| i.cover_url.clone().map(|u| (i.id.clone(), u)))
                        .collect();

                    let ui_u = ui_p.clone();
                    let db_u = db_p.clone();
                    let mcov_u = mcov_p.clone();
                    let sg_u = sg_p.clone();
                    let q_disp = qs_p.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if sg_u.load(Ordering::SeqCst) != my_gen { return; }
                        if let Some(ui) = ui_u.upgrade() {
                            let g = db_u.lock().unwrap();
                            let cov_guard = mcov_u.lock().unwrap();
                            let out: Vec<UiMediaItem> = snapshot
                                .iter()
                                .map(|i| {
                                    let saved = g.is_in_any_list(&i.id, &i.title, i.media_type.as_str());
                                    let img = cov_guard.get(&i.id).and_then(|b| bytes_to_slint_image(b, 180, 260));
                                    to_mobile_media(i, g.resolve_media_status(i), saved, img)
                                })
                                .collect();
                            let cnt = out.len();
                            ui.set_search_results(ModelRc::new(VecModel::from(out)));
                            ui.set_status_message(SharedString::from(format!("Found {} results for '{}'", cnt, q_disp)));
                        }
                    });

                    spawn_discover_covers(covers, my_gen, cstart_p, mcov_p, ext_p, ui_p, sg_p, &rt_img);
                });
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let trk = trackers.clone();
        let rt_c = rt.clone();
        let sc = search_cache.clone();
        let mcov = media_cover_cache.clone();
        ui.on_select_search_item(move |id| {
            let id_s = id.to_string();
            let item_opt = sc.lock().unwrap().iter().find(|i| i.id == id_s).cloned();
            let Some(item) = item_opt else { return; };
            let need_steam_desc = item.tracker_ids.steam.is_some()
                && (item.description.is_empty()
                    || item.description == "No description available."
                    || item.description.starts_with("Trending ")
                    || item.description.starts_with("Featured ")
                    || item.description.starts_with("Popular "));
            let steam_app_id = item.tracker_ids.steam;

            if let Some(ui) = ui_w.upgrade() {
                let g = db_c.lock().unwrap();
                let st = g.resolve_media_status(&item);
                let saved = g.is_in_any_list(&item.id, &item.title, item.media_type.as_str());
                let img = mcov.lock().unwrap().get(&item.id).and_then(|b| bytes_to_slint_image(b, 260, 380));
                ui.set_list_picker_open(false);
                ui.set_selected_item(to_mobile_media(&item, st, saved, img));
                ui.set_has_selected_item(true);
            }

            if need_steam_desc {
                if let Some(app_id) = steam_app_id {
                    let trk_bg = trk.clone();
                    let sc_bg = sc.clone();
                    let ui_bg = ui_w.clone();
                    rt_c.spawn(async move {
                        if let Some((dev, desc, year, meta)) = trk_bg.fetch_steam_details(app_id).await {
                            {
                                let mut g = sc_bg.lock().unwrap();
                                if let Some(it) = g.iter_mut().find(|x| x.id == id_s) {
                                    it.creator = dev.clone();
                                    if !desc.is_empty() { it.description = desc.clone(); }
                                    it.year = year;
                                    if meta.is_some() { it.rating = meta; }
                                }
                            }
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = ui_bg.upgrade() {
                                    if ui.get_has_selected_item() && ui.get_selected_item().id.as_str() == id_s {
                                        let mut sel = ui.get_selected_item();
                                        sel.creator = dev.clone().into();
                                        if !desc.is_empty() { sel.description = desc.clone().into(); }
                                        if let Some(y) = year { sel.year = y.to_string().into(); }
                                        if let Some(r) = meta { sel.rating = format!("{:.1}", r).into(); }
                                        ui.set_selected_item(sel);
                                    }
                                    let m = ui.get_search_results();
                                    for r in 0..m.row_count() {
                                        if let Some(mut it) = m.row_data(r) {
                                            if it.id.as_str() == id_s {
                                                it.creator = dev.into();
                                                if !desc.is_empty() { it.description = desc.into(); }
                                                if let Some(y) = year { it.year = y.to_string().into(); }
                                                if let Some(rtg) = meta { it.rating = format!("{:.1}", rtg).into(); }
                                                m.set_row_data(r, it);
                                                break;
                                            }
                                        }
                                    }
                                }
                            });
                        }
                    });
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let lc = library_cache.clone();
        let mcov = media_cover_cache.clone();
        ui.on_select_lib_item(move |id| {
            if let Some(item) = lc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned() {
                if let Some(ui) = ui_w.upgrade() {
                    let st = db_c.lock().unwrap().resolve_media_status(&item);
                    let img = mcov.lock().unwrap().get(&item.id).and_then(|b| bytes_to_slint_image(b, 260, 380));
                    ui.set_list_picker_open(false);
                    ui.set_selected_item(to_mobile_media(&item, st, true, img));
                    ui.set_has_selected_item(true);
                }
            }
        });
    }

    // Open Add-to-List Picker Modal (asks WHICH list to save into!)
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let sc = search_cache.clone();
        let lc = library_cache.clone();
        ui.on_open_list_picker(move |id| {
            let item = sc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned()
                .or_else(|| lc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned());
            let Some(it) = item else { return; };
            if let Some(ui) = ui_w.upgrade() {
                let g = db_c.lock().unwrap();
                ui.set_list_picker_item_id(SharedString::from(it.id.clone()));
                ui.set_list_picker_item_title(SharedString::from(it.title.clone()));
                ui.set_list_picker_new_name(SharedString::from(""));
                refresh_picker_choices_for_item(&ui, &g, &it);
                ui.set_list_picker_open(true);
            }
        });
    }

    // Toggle item inside a specific chosen list from the Picker Modal!
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let sc = search_cache.clone();
        let lc = library_cache.clone();
        ui.on_toggle_item_in_list(move |id, list| {
            let item = sc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned()
                .or_else(|| lc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned());
            let Some(mut it) = item else { return; };
            let list_s = list.to_string();
            let (was_in, now_any) = {
                let g = db_c.lock().unwrap();
                let already = g.is_in_list(&list_s, &it.id, &it.title, it.media_type.as_str());
                if already {
                    let _ = g.remove_matching_from_list(&list_s, &it.id, &it.title, it.media_type.as_str());
                } else {
                    it.is_favorite = true;
                    let _ = g.add_to_list(&list_s, &it);
                }
                let any = g.is_in_any_list(&it.id, &it.title, it.media_type.as_str());
                if let Some(ui) = ui_w.upgrade() {
                    refresh_picker_choices_for_item(&ui, &g, &it);
                }
                (already, any)
            };
            if let Some(ui) = ui_w.upgrade() {
                let m = ui.get_search_results();
                for r in 0..m.row_count() {
                    if let Some(mut row) = m.row_data(r) {
                        if row.id == id {
                            row.is_saved = now_any;
                            m.set_row_data(r, row);
                            break;
                        }
                    }
                }
                if ui.get_has_selected_item() && ui.get_selected_item().id == id {
                    let mut sel = ui.get_selected_item();
                    sel.is_saved = now_any;
                    ui.set_selected_item(sel);
                }
                if ui.get_active_library_list().as_str() == list_s {
                    ui.invoke_select_library_list(SharedString::from(list_s.clone()));
                }
                ui.set_status_message(SharedString::from(if was_in {
                    format!("Removed '{}' from {}", it.title, list_s)
                } else {
                    format!("Added '{}' to {}", it.title, list_s)
                }));
            }
        });
    }

    // Create a brand-new list & immediately add the picked item to it!
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let sc = search_cache.clone();
        let lc = library_cache.clone();
        ui.on_create_list_and_add(move |name, id| {
            let clean = name.trim().to_string();
            if clean.is_empty() { return; }
            android_bridge::hide_soft_keyboard();
            let item = sc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned()
                .or_else(|| lc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned());
            {
                let g = db_c.lock().unwrap();
                let _ = g.create_list(&clean);
                if let Some(mut it) = item.clone() {
                    it.is_favorite = true;
                    let _ = g.add_to_list(&clean, &it);
                }
                if let Some(ui) = ui_w.upgrade() {
                    if let Ok(lists) = g.get_lists() {
                        ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                    }
                    if let Some(ref it) = item {
                        refresh_picker_choices_for_item(&ui, &g, it);
                    }
                    ui.set_list_picker_new_name(SharedString::from(""));
                }
            }
            if let Some(ui) = ui_w.upgrade() {
                let m = ui.get_search_results();
                for r in 0..m.row_count() {
                    if let Some(mut row) = m.row_data(r) {
                        if row.id == id {
                            row.is_saved = true;
                            m.set_row_data(r, row);
                            break;
                        }
                    }
                }
                if ui.get_has_selected_item() && ui.get_selected_item().id == id {
                    let mut sel = ui.get_selected_item();
                    sel.is_saved = true;
                    ui.set_selected_item(sel);
                }
                ui.set_status_message(SharedString::from(format!("Created '{}' and added item!", clean)));
            }
        });
    }

    // Live Hold-to-Drag Reordering in My Lists (updates VecModel IN-PLACE so TouchArea never drops finger!)
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let lc = library_cache.clone();
        ui.on_drag_list_item_move(move |origin_i, current_i, dy_px| {
            let Some(ui) = ui_w.upgrade() else { return; };
            let m = ui.get_library_items();
            let count = m.row_count();
            if count < 2 || origin_i < 0 || current_i < 0 { return; }
            let delta = (dy_px / 100.0).round() as i32;
            let target_i = (origin_i + delta).clamp(0, (count - 1) as i32);
            if target_i == current_i { return; }

            let from = current_i as usize;
            let to = target_i as usize;
            if from >= count || to >= count { return; }

            {
                let mut g = lc.lock().unwrap();
                if from < g.len() && to < g.len() {
                    let moved = g.remove(from);
                    g.insert(to, moved);
                }
            }

            let mut rows: Vec<UiMediaItem> = (0..count).filter_map(|r| m.row_data(r)).collect();
            if rows.len() == count {
                let moved = rows.remove(from);
                rows.insert(to, moved);
                for (r, mut item) in rows.into_iter().enumerate() {
                    item.rank = (r + 1) as i32;
                    m.set_row_data(r, item);
                }
            }

            ui.set_list_drag_current(target_i);
            ui.set_status_message(SharedString::from(format!("Moved to #{}", target_i + 1)));

            let list_name = ui.get_active_library_list().to_string();
            let _ = db_c.lock().unwrap().reorder_list_item(&list_name, from, to);
        });
    }

    {
        let sc = search_cache.clone();
        let lc = library_cache.clone();
        ui.on_open_official_page(move |id| {
            let item = sc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned()
                .or_else(|| lc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned());
            if let Some(it) = item {
                let _ = open_official_target(&it);
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        ui.on_find_in_movies(move |title| {
            if let Some(ui) = ui_w.upgrade() {
                ui.set_video_search_query(title.clone());
                ui.invoke_search_video_addons(title);
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        ui.on_find_in_manga(move |title| {
            if let Some(ui) = ui_w.upgrade() {
                let src = ui.get_selected_manga_source();
                ui.set_manga_search_query(title.clone());
                ui.invoke_search_manga(title, src);
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let sc = search_cache.clone();
        ui.on_save_to_list(move |id, list| {
            if let Some(mut item) = sc.lock().unwrap().iter().find(|i| i.id == id.as_str()).cloned() {
                item.is_favorite = true;
                let added = db_c.lock().unwrap().add_to_list(list.as_str(), &item).unwrap_or(false);
                if let Some(ui) = ui_w.upgrade() {
                    let m = ui.get_search_results();
                    for r in 0..m.row_count() {
                        if let Some(mut it) = m.row_data(r) {
                            if it.id == id {
                                it.is_saved = true;
                                m.set_row_data(r, it);
                                break;
                            }
                        }
                    }
                    if ui.get_has_selected_item() && ui.get_selected_item().id == id {
                        let mut sel = ui.get_selected_item();
                        sel.is_saved = true;
                        ui.set_selected_item(sel);
                    }
                    ui.invoke_select_library_list(list.clone());
                    ui.set_status_message(SharedString::from(if added {
                        format!("Saved '{}' to {}", item.title, list)
                    } else {
                        format!("Already in {}", list)
                    }));
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_create_list(move |name| {
            let clean = name.trim().to_string();
            if clean.is_empty() { return; }
            android_bridge::hide_soft_keyboard();
            let g = db_c.lock().unwrap();
            let _ = g.create_list(&clean);
            if let Some(ui) = ui_w.upgrade() {
                if let Ok(lists) = g.get_lists() {
                    ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                }
                ui.set_active_library_list(SharedString::from(clean.clone()));
                ui.set_new_list_name(SharedString::from(""));
                drop(g);
                ui.invoke_select_library_list(SharedString::from(clean));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_delete_list(move |name| {
            if name.as_str() == "Favorites" {
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_status_message(SharedString::from("Cannot delete default Favorites list"));
                }
                return;
            }
            let first = {
                let g = db_c.lock().unwrap();
                let _ = g.delete_list(name.as_str());
                if let Some(ui) = ui_w.upgrade() {
                    if let Ok(lists) = g.get_lists() {
                        let f = lists.first().cloned().unwrap_or_else(|| "Favorites".into());
                        ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                        ui.set_active_library_list(SharedString::from(f.clone()));
                        f
                    } else { "Favorites".into() }
                } else { "Favorites".into() }
            };
            if let Some(ui) = ui_w.upgrade() {
                ui.set_has_selected_item(false);
                ui.invoke_select_library_list(SharedString::from(first));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ext = ext_mgr.clone();
        let rt_c = rt.clone();
        let lc = library_cache.clone();
        let mcov = media_cover_cache.clone();
        let lgen = list_cover_gen.clone();
        ui.on_select_library_list(move |list| {
            let my_lgen = lgen.fetch_add(1, Ordering::SeqCst) + 1;
            let lgen_c = lgen.clone();
            let list_s = list.to_string();
            let (items, out, covers) = {
                let g = db_c.lock().unwrap();
                let _ = g.ensure_list_positions(&list_s);
                let items = g.list_items_in(&list_s).unwrap_or_default();
                let cov_guard = mcov.lock().unwrap();
                let covers: Vec<(String, String)> = items
                    .iter()
                    .filter_map(|i| i.cover_url.clone().map(|u| (i.id.clone(), u)))
                    .collect();
                let out: Vec<UiMediaItem> = items
                    .iter()
                    .enumerate()
                    .map(|(idx, i)| {
                        let img = cov_guard.get(&i.id).and_then(|b| bytes_to_slint_image(b, 180, 260));
                        let mut m = to_mobile_media(i, g.resolve_media_status(i), true, img);
                        m.rank = (idx + 1) as i32;
                        m
                    })
                    .collect();
                (items, out, covers)
            };
            *lc.lock().unwrap() = items;
            if let Some(ui) = ui_w.upgrade() {
                ui.set_list_drag_active(false);
                ui.set_list_hold_pending(false);
                ui.set_library_items(ModelRc::new(VecModel::from(out)));
            }

            let pending_lib_covs: Vec<(String, String)> = covers
                .into_iter()
                .filter(|(item_id, _)| !mcov.lock().unwrap().contains_key(item_id))
                .collect();
            if !pending_lib_covs.is_empty() {
                let q_arc = Arc::new(pending_lib_covs);
                let cur = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                for _ in 0..6 {
                    let q_c = q_arc.clone();
                    let cur_c = cur.clone();
                    let ext_i = ext.clone();
                    let ui_i = ui_w.clone();
                    let mcov_i = mcov.clone();
                    let lg = lgen_c.clone();
                    rt_c.spawn(async move {
                        loop {
                            if lg.load(Ordering::SeqCst) != my_lgen { break; }
                            let idx = cur_c.fetch_add(1, Ordering::SeqCst);
                            if idx >= q_c.len() { break; }
                            let (item_id, curl) = &q_c[idx];
                            let Some(bytes) = ext_i.fetch_image_bytes_cached(curl).await else { continue; };
                            if lg.load(Ordering::SeqCst) != my_lgen { break; }
                            mcov_i.lock().unwrap().insert(item_id.clone(), bytes.clone());
                            let dec = tokio::task::spawn_blocking(move || -> Option<(u32, u32, Vec<u8>)> {
                                let img = image::load_from_memory(&bytes).ok()?;
                                let rgba = img.resize(180, 260, FilterType::Triangle).to_rgba8();
                                let (w, h) = rgba.dimensions();
                                Some((w, h, rgba.into_raw()))
                            }).await.ok().flatten();
                            if let Some((w, h, raw)) = dec {
                                let target_id = item_id.clone();
                                let ui_u = ui_i.clone();
                                let lg_u = lg.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if lg_u.load(Ordering::SeqCst) != my_lgen { return; }
                                    if let Some(ui) = ui_u.upgrade() {
                                        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
                                        buf.make_mut_bytes().copy_from_slice(&raw);
                                        let img = Image::from_rgba8(buf);
                                        let m = ui.get_library_items();
                                        for r in 0..m.row_count() {
                                            if let Some(mut it) = m.row_data(r) {
                                                if it.id.as_str() == target_id {
                                                    it.cover = img.clone();
                                                    it.has_cover = true;
                                                    m.set_row_data(r, it.clone());
                                                    if ui.get_has_selected_item() && ui.get_selected_item().id.as_str() == target_id {
                                                        ui.set_selected_item(it);
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                });
                            }
                        }
                    });
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_toggle_media_completion(move |id, verb| {
            let target = format!("Done: {}", verb);
            if let Some(ui) = ui_w.upgrade() {
                let m = ui.get_library_items();
                for r in 0..m.row_count() {
                    if let Some(mut it) = m.row_data(r) {
                        if it.id == id {
                            let next = if it.user_status.as_str() == target { String::new() } else { target.clone() };
                            let _ = db_c.lock().unwrap().set_media_completion(id.as_str(), it.title.as_str(), &next);
                            it.user_status = next.into();
                            m.set_row_data(r, it);
                            break;
                        }
                    }
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_remove_from_list(move |id, list| {
            let _ = db_c.lock().unwrap().remove_from_list(list.as_str(), id.as_str());
            if let Some(ui) = ui_w.upgrade() {
                if ui.get_has_selected_item() && ui.get_selected_item().id == id {
                    let mut sel = ui.get_selected_item();
                    let still_any = db_c.lock().unwrap().is_in_any_list(sel.id.as_str(), sel.title.as_str(), sel.media_type.as_str());
                    sel.is_saved = still_any;
                    ui.set_selected_item(sel);
                    if ui.get_search_subtab() == 1 {
                        ui.set_has_selected_item(false);
                    }
                }
                let m = ui.get_search_results();
                for r in 0..m.row_count() {
                    if let Some(mut it) = m.row_data(r) {
                        if it.id == id {
                            let still_any = db_c.lock().unwrap().is_in_any_list(it.id.as_str(), it.title.as_str(), it.media_type.as_str());
                            it.is_saved = still_any;
                            m.set_row_data(r, it);
                            break;
                        }
                    }
                }
                ui.invoke_select_library_list(list.clone());
                ui.set_status_message(SharedString::from(format!("Removed item from {}", list)));
            }
        });
    }

    // Interactive Android SAF Save As / Open File Pickers for `.ompl`!
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ddir = data_dir.clone();
        ui.on_export_playlist(move || {
            let Some(ui) = ui_w.upgrade() else { return; };
            let list_name = ui.get_active_library_list().to_string();
            let items = db_c.lock().unwrap().list_items_in(&list_name).unwrap_or_default();
            let pl = Playlist {
                id: uuid::Uuid::new_v4().to_string(),
                name: list_name.clone(),
                description: Some("Exported from OmniMedia Android".into()),
                created_at: chrono::Utc::now(),
                items,
            };
            let staged = ddir.join("stage_export.ompl");
            let suggested = format!("{}.ompl", list_name.to_lowercase().replace(' ', "_"));
            match crate::playlist_format::export_ompl(&staged, &pl) {
                Ok(_) => android_bridge::pick_export_file("ompl", &staged.to_string_lossy(), &suggested),
                Err(e) => ui.set_status_message(SharedString::from(format!("Export failed: {}", e))),
            }
        });
    }

    { ui.on_import_playlist(move || { android_bridge::pick_import_file("ompl"); }); }

    // === SETTINGS, CACHE & INTERACTIVE SAF .OMBACKUP ===
    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        ui.on_apply_theme(move |t| {
            let _ = db_c.lock().unwrap().set_setting("theme", t.as_str());
            if let Some(ui) = ui_w.upgrade() { apply_mobile_theme(&ui, t.as_str()); }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let stc = video_streams.clone();
        ui.on_set_max_video_height(move |mh| {
            let _ = db_c.lock().unwrap().set_setting("max_video_height", &mh.to_string());
            if let Some(ui) = ui_w.upgrade() {
                ui.set_max_video_height(mh);
                let cur_streams = stc.lock().unwrap().clone();
                if !cur_streams.is_empty() {
                    let key = ui.get_active_episode_id().to_string();
                    let last_u = db_c.lock().unwrap().get_last_used_stream_url(&key);
                    render_filtered_video_streams(&ui, &cur_streams, last_u.as_deref());
                } else {
                    ui.set_status_message(SharedString::from(if mh == 0 {
                        "Video cap: Native (All resolutions)".into()
                    } else {
                        format!("Low-End Mode ({}p): fast decode + larger buffer + downscaled surface active (4K streams kept visible)", mh)
                    }));
                }
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let trk = trackers.clone();
        let ext = ext_mgr.clone();
        let mm = music_mgr.clone();
        ui.on_save_proxy_settings(move |en, url| {
            let u = url.trim().to_string();
            let active = en && !u.is_empty();
            {
                let g = db_c.lock().unwrap();
                let _ = g.set_setting("proxy_enabled", if active { "1" } else { "0" });
                let _ = g.set_setting("proxy_url", &u);
            }
            let _ = trk.set_proxy(active, &u);
            let _ = ext.set_proxy(active, &u);
            let _ = mm.set_proxy(active, &u);
            if let Some(ui) = ui_w.upgrade() {
                ui.set_proxy_enabled(active);
                ui.set_status_message(SharedString::from(if active { format!("Proxy ON: {}", u) } else { "Proxy OFF (Direct)".into() }));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let ext = ext_mgr.clone();
        ui.on_clear_page_cache(move || {
            let removed = ext.clear_page_cache().unwrap_or(0);
            if let Some(ui) = ui_w.upgrade() {
                ui.set_cache_size_text(SharedString::from(format!("{:.1} MB", ext.page_cache_size_mb())));
                ui.set_status_message(SharedString::from(format!("Cleared {} cached files", removed)));
            }
        });
    }

    {
        let ui_w = ui.as_weak();
        let db_c = db.clone();
        let ddir = data_dir.clone();
        ui.on_export_full_backup(move || {
            let staged = ddir.join("stage_export.ombackup");
            let res = {
                let g = db_c.lock().unwrap();
                crate::backup::build_backup_snapshot(&g, Vec::new(), Vec::new())
                    .and_then(|s| crate::backup::export_ombackup(&staged, &s))
            };
            if let Some(ui) = ui_w.upgrade() {
                match res {
                    Ok(_) => android_bridge::pick_export_file("ombackup", &staged.to_string_lossy(), "omnimedia_full_backup.ombackup"),
                    Err(e) => ui.set_status_message(SharedString::from(format!("Export failed: {}", e))),
                }
            }
        });
    }

    { ui.on_import_full_backup(move || { android_bridge::pick_import_file("ombackup"); }); }

    // Auto-load Spotify & Popular Manga on startup
    if ui.get_spotify_connected() {
        ui.invoke_spotify_load_library();
        ui.invoke_spotify_refresh_devices();
    }
    ui.invoke_search_video_addons(SharedString::from(""));
    let init_src = ui.get_selected_manga_source();
    ui.invoke_search_manga(SharedString::from(""), init_src);
    ui.invoke_select_library_list(SharedString::from("Favorites"));
    ui.invoke_load_discover_recommendations(SharedString::from("All"));

    ui.run()?;
    Ok(())
}
