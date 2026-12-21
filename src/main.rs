mod backup;
mod db;
mod extensions;
mod music;
mod models;
mod player;
mod playlist_format;
mod sidecar;
mod trackers;

use anyhow::Result;
use chrono::Utc;
use image::imageops::FilterType;
use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

use crate::db::Database;
use crate::extensions::{ExtensionManager, LiveSource};
use crate::models::{MediaItem, MediaType, MusicTrack, Playlist, RepoExtensionEntry, SourceChapter, SourceManga, SpotifyDevice, VideoCatalogItem, VideoEpisode, VideoStreamOption};
use crate::music::{copy_to_clipboard, MusicManager, SPOTIFY_REDIRECT_URI};
use crate::player::{is_image_file, MediaPlayer, OpenGlMpvRenderer};
use crate::sidecar::SidecarManager;
use crate::trackers::{open_official_target, TrackerAggregator};

slint::include_modules!();

/// Compiled directly into the release binary from `build.rs` (zero runtime dependency on Downloads!).
const EMBEDDED_APP_ICON: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app_icon.png"));

const VIDEO_MIMES: &[&str] = &[
    "video/mp4", "video/x-matroska", "video/webm", "video/x-msvideo",
    "video/quicktime", "video/mpeg", "video/ogg", "video/mp2t", "video/x-flv",
];
const AUDIO_MIMES: &[&str] = &[
    "audio/mpeg", "audio/flac", "audio/x-flac", "audio/ogg", "audio/opus",
    "audio/wav", "audio/x-wav", "audio/mp4", "audio/aac", "audio/x-m4a", "audio/x-aiff",
];
const IMAGE_MIMES: &[&str] = &[
    "image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp",
];

fn install_linux_desktop_assets() -> Result<PathBuf> {
    let data_home = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    let icon_dir = data_home.join("icons").join("hicolor").join("256x256").join("apps");
    let apps_dir = data_home.join("applications");
    std::fs::create_dir_all(&icon_dir)?;
    std::fs::create_dir_all(&apps_dir)?;

    let icon_path = icon_dir.join("omnimedia.png");
    std::fs::write(&icon_path, EMBEDDED_APP_ICON)?;

    let mut all_mimes: Vec<&str> = Vec::new();
    all_mimes.extend_from_slice(VIDEO_MIMES);
    all_mimes.extend_from_slice(AUDIO_MIMES);
    all_mimes.extend_from_slice(IMAGE_MIMES);
    let mime_line = format!("{};", all_mimes.join(";"));

    let exe_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("omnimedia"));
    let desktop_path = apps_dir.join("omnimedia.desktop");
    let desktop_content = format!(
        "[Desktop Entry]\nType=Application\nName=OmniMedia\nGenericName=Universal Media Player\nComment=Lightweight Universal Media Player, Stremio Addons, Manga Reader & Music Hub\nExec=\"{}\" %U\nIcon={}\nTerminal=false\nCategories=AudioVideo;Audio;Video;Player;Graphics;Viewer;\nMimeType={}\nStartupWMClass=omnimedia\n",
        exe_path.display(),
        icon_path.display(),
        mime_line
    );
    std::fs::write(&desktop_path, desktop_content)?;

    // Quietly refresh KDE Dolphin / XDG desktop databases so "Open With -> OmniMedia" appears immediately!
    let _ = std::process::Command::new("update-desktop-database")
        .arg(&apps_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let _ = std::process::Command::new("kbuildsycoca6")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    Ok(desktop_path)
}

fn register_default_media_handler(category: &str) -> Result<String> {
    let _ = install_linux_desktop_assets();
    let mimes: Vec<&str> = match category {
        "video" => VIDEO_MIMES.to_vec(),
        "audio" => AUDIO_MIMES.to_vec(),
        "image" => IMAGE_MIMES.to_vec(),
        _ => {
            let mut all = VIDEO_MIMES.to_vec();
            all.extend_from_slice(AUDIO_MIMES);
            all.extend_from_slice(IMAGE_MIMES);
            all
        }
    };
    let mut cmd = std::process::Command::new("xdg-mime");
    cmd.arg("default").arg("omnimedia.desktop");
    for m in &mimes {
        cmd.arg(m);
    }
    let status = cmd.status()?;
    if status.success() {
        Ok(format!("Set OmniMedia as default {} player in XDG/Dolphin!", category))
    } else {
        anyhow::bail!("xdg-mime exited with {}", status)
    }
}

fn decode_cli_media_arg(raw: &str) -> String {
    let stripped = raw.strip_prefix("file://").unwrap_or(raw);
    let bytes = stripped.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Ok(hex_s), ) = (std::str::from_utf8(&bytes[i+1..i+3]), ) {
                if let Ok(b) = u8::from_str_radix(hex_s, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn render_chapters_to_ui(ui: &MainWindow, chs: &[SourceChapter], db: &Database) {
    let ascending = ui.get_chapters_ascending();
    let unread_only = ui.get_chapters_unread_only();
    let mid = chs.first().map(|c| c.manga_id).unwrap_or(0);
    let read_set = db.get_read_chapters_for_manga(mid);

    let iter: Box<dyn Iterator<Item = &SourceChapter>> = if ascending {
        Box::new(chs.iter().rev())
    } else {
        Box::new(chs.iter())
    };

    let ui_chs: Vec<UiChapter> = iter
        .filter(|c| !unread_only || !read_set.contains(&c.id))
        .map(|c| UiChapter {
            id: c.id.clone().into(),
            title: c.title.clone().into(),
            chapter_num: c.chapter_num.clone().into(),
            lang: c.lang.clone().into(),
            is_read: read_set.contains(&c.id),
        })
        .collect();
    ui.set_source_chapters(ModelRc::new(VecModel::from(ui_chs)));
}

fn bytes_to_slint_image(bytes: &[u8], max_w: u32, max_h: u32) -> Option<Image> {
    let img = image::load_from_memory(bytes).ok()?;
    let rgba = img.thumbnail(max_w, max_h).to_rgba8();
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
    Some(Image::from_rgba8(buffer))
}

/// Scales manga/manhwa pages by WIDTH only (never squashes tall vertical manhwa strips!),
/// and returns both the Slint Image and its exact `height / width` aspect ratio.
fn bytes_to_reader_image(bytes: &[u8], max_w: u32) -> Option<(Image, f32)> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width().max(1), img.height().max(1));
    let aspect = h as f32 / w as f32;
    let resized = if w > max_w {
        let new_h = ((max_w as f32 * aspect) as u32).clamp(1, 16000);
        img.resize(max_w, new_h, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
    Some((Image::from_rgba8(buffer), aspect))
}

fn status_verb_for(mtype: &MediaType) -> &'static str {
    match mtype {
        MediaType::Game => "Played",
        MediaType::Music => "Heard",
        MediaType::Photo => "Read",
        _ => "Watched",
    }
}

fn to_ui_item(item: &MediaItem, cover: Option<Image>, user_status: String) -> UiMediaItem {
    let has_cover = cover.is_some();
    UiMediaItem {
        id: item.id.clone().into(),
        title: item.title.clone().into(),
        creator: item.creator.clone().into(),
        description: item.description.clone().into(),
        media_type: item.media_type.as_str().into(),
        year: item.year.map(|y| y.to_string()).unwrap_or_else(|| "—".into()).into(),
        rating: item.rating.map(|r| format!("{:.1}", r)).unwrap_or_else(|| "—".into()).into(),
        source: item.source.clone().into(),
        external_url: item.external_url.clone().unwrap_or_default().into(),
        cover: cover.unwrap_or_default(),
        has_cover,
        is_favorite: item.is_favorite,
        user_status: user_status.into(),
        status_verb: status_verb_for(&item.media_type).into(),
    }
}

fn refresh_watch_history_ui(ui: &MainWindow, db: &Database) {
    let entries = db.list_watch_history().unwrap_or_default();
    let ui_list: Vec<UiWatchHistory> = entries.into_iter().filter(|e| e.media_type != "local" && e.stream_url.starts_with("http") && !e.episode_label.starts_with("Web (") && e.episode_label != "Preview" && e.episode_label != "Offline Download").collect::<Vec<_>>()
        .into_iter()
        .map(|e| {
            let ratio = if e.duration_secs > 1.0 {
                (e.position_secs / e.duration_secs).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            let left_mins = ((e.duration_secs - e.position_secs).max(0.0) / 60.0).ceil() as i32;
            let time_text = format!(
                "{} / {} ({} min left)",
                format_time(e.position_secs),
                format_time(e.duration_secs),
                left_mins
            );
            UiWatchHistory {
                media_key: e.media_key.into(),
                media_type: e.media_type.into(),
                title: e.title.into(),
                episode_label: e.episode_label.into(),
                stream_url: e.stream_url.into(),
                time_text: time_text.into(),
                progress_ratio: ratio,
                is_watched: e.watched,
            }
        })
        .collect();
    ui.set_watch_history(ModelRc::new(VecModel::from(ui_list)));
}

fn format_time(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

fn set_ui_theme(ui: &MainWindow, theme: &str) {
    ui.set_current_theme(SharedString::from(theme));
    if theme != "Nordic Light" { ui.invoke_apply_color_scheme(false); }
    match theme {
        "Sakura Pink" => {
            ui.set_bg_main(Color::from_rgb_u8(20, 13, 19));
            ui.set_bg_sidebar(Color::from_rgb_u8(30, 19, 28));
            ui.set_bg_card(Color::from_rgb_u8(38, 24, 36));
            ui.set_border_card(Color::from_rgb_u8(74, 42, 68));
            ui.set_accent_color(Color::from_rgb_u8(244, 114, 182));
            ui.set_text_primary(Color::from_rgb_u8(253, 242, 248));
            ui.set_text_muted(Color::from_rgb_u8(196, 155, 180));
        }
        "Emerald Dark" => {
            ui.set_bg_main(Color::from_rgb_u8(10, 18, 15));
            ui.set_bg_sidebar(Color::from_rgb_u8(15, 26, 22));
            ui.set_bg_card(Color::from_rgb_u8(20, 34, 28));
            ui.set_border_card(Color::from_rgb_u8(36, 62, 52));
            ui.set_accent_color(Color::from_rgb_u8(52, 211, 153));
            ui.set_text_primary(Color::from_rgb_u8(236, 253, 245));
            ui.set_text_muted(Color::from_rgb_u8(148, 184, 168));
        }
        "Amber OLED" => {
            ui.set_bg_main(Color::from_rgb_u8(4, 4, 5));
            ui.set_bg_sidebar(Color::from_rgb_u8(12, 12, 14));
            ui.set_bg_card(Color::from_rgb_u8(18, 18, 22));
            ui.set_border_card(Color::from_rgb_u8(48, 40, 26));
            ui.set_accent_color(Color::from_rgb_u8(251, 191, 36));
            ui.set_text_primary(Color::from_rgb_u8(250, 250, 249));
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
            return;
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

fn sync_live_runtime_state(
    ui_weak: slint::Weak<MainWindow>,
    ext_mgr: Arc<ExtensionManager>,
    rt: Arc<tokio::runtime::Runtime>,
    live_sources_cache: Arc<Mutex<Vec<LiveSource>>>,
    installed_pkgs_cache: Arc<Mutex<HashSet<String>>>,
) {
    rt.spawn(async move {
        let sources = ext_mgr.list_live_sources().await.unwrap_or_default();
        let installed = ext_mgr.list_installed_from_runtime().await.unwrap_or_default();
        *live_sources_cache.lock().unwrap() = sources.clone();
        *installed_pkgs_cache.lock().unwrap() = installed.iter().map(|e| e.pkg.clone()).collect();

        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let mut names: Vec<SharedString> = sources.iter().map(|s| SharedString::from(s.display_name.clone())).collect();
                if names.is_empty() {
                    names.push(SharedString::from("(Install a Manga extension first)"));
                }
                let current = ui.get_selected_ext_name().to_string();
                let first = names[0].clone();
                ui.set_installed_ext_names(ModelRc::new(VecModel::from(names.clone())));
                if !names.iter().any(|n| n.as_str() == current) {
                    ui.set_selected_ext_name(first);
                }

                let ui_exts: Vec<UiExtension> = installed
                    .into_iter()
                    .map(|e| UiExtension {
                        pkg: e.pkg.into(),
                        name: e.name.into(),
                        lang: e.lang.into(),
                        version: e.version.into(),
                        installed: true,
                        apk_url: e.apk.into(),
                    })
                    .collect();
                ui.set_installed_extensions(ModelRc::new(VecModel::from(ui_exts)));
            }
        });
    });
}

fn refresh_ext_library(
    ui_weak: slint::Weak<MainWindow>,
    db: Arc<Mutex<Database>>,
    ext_mgr: Arc<ExtensionManager>,
    rt: Arc<tokio::runtime::Runtime>,
    ext_lib_cache: Arc<Mutex<Vec<SourceManga>>>,
) {
    let items = db.lock().unwrap().list_ext_library().unwrap_or_default();
    let covers: Vec<(String, String)> = items
        .iter()
        .filter_map(|m| m.cover_url.as_ref().map(|u| (m.id.clone(), u.clone())))
        .collect();
    *ext_lib_cache.lock().unwrap() = items.clone();

    if let Some(ui) = ui_weak.upgrade() {
        let ui_items: Vec<UiSourceEntry> = {
            let guard = db.lock().unwrap();
            items.iter().map(|m| {
                let badge = guard.get_manga_resume(m.manga_id)
                    .map(|r| format!("▶ Resume Ch. {}", r.chapter_num))
                    .unwrap_or_default();
                UiSourceEntry {
                    id: m.id.clone().into(),
                    title: m.title.clone().into(),
                    author: m.author.clone().into(),
                    description: m.description.clone().into(),
                    source: m.source.clone().into(),
                    cover: Image::default(),
                    has_cover: false,
                    status_badge: badge.into(),
                }
            }).collect()
        };
        ui.set_ext_library_items(ModelRc::new(VecModel::from(ui_items)));
    }

    for (id, url) in covers {
        let ext_c = ext_mgr.clone();
        let ui_c = ui_weak.clone();
        rt.spawn(async move {
            if let Some(bytes) = ext_c.fetch_image_bytes(&url).await {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_c.upgrade() {
                        if let Some(img) = bytes_to_slint_image(&bytes, 180, 260) {
                            let model = ui.get_ext_library_items();
                            for row in 0..model.row_count() {
                                if let Some(mut item) = model.row_data(row) {
                                    if item.id.as_str() == id {
                                        item.cover = img;
                                        item.has_cover = true;
                                        model.set_row_data(row, item);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
    }
}

fn refresh_video_addons_ui(ui: &MainWindow, db: &Database) {
    let addons = db.list_video_addons().unwrap_or_default();
    let ui_addons: Vec<UiVideoAddon> = addons
        .into_iter()
        .map(|a| UiVideoAddon {
            manifest_url: a.manifest_url.into(),
            name: a.name.into(),
            description: a.description.into(),
        })
        .collect();
    ui.set_installed_video_addons(ModelRc::new(VecModel::from(ui_addons)));
}

fn load_library_list(
    ui_weak: slint::Weak<MainWindow>,
    db: Arc<Mutex<Database>>,
    trackers: Arc<TrackerAggregator>,
    rt: Arc<tokio::runtime::Runtime>,
    cover_cache: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    lib_cache: Arc<Mutex<Vec<MediaItem>>>,
    list_name: String,
) {
    let items = db.lock().unwrap().list_items_in(&list_name).unwrap_or_default();
    let cover_urls: Vec<(String, String)> = items
        .iter()
        .filter_map(|i| i.cover_url.as_ref().map(|u| (i.id.clone(), u.clone())))
        .collect();
    *lib_cache.lock().unwrap() = items.clone();

    if let Some(ui) = ui_weak.upgrade() {
        if ui.get_has_selected_lib() {
            let sel_id = ui.get_selected_lib_item().id.to_string();
            if !items.iter().any(|i| i.id == sel_id) {
                ui.set_has_selected_lib(false);
            }
        }
        let ui_items: Vec<UiMediaItem> = items
            .iter()
            .map(|i| {
                let img = cover_cache.lock().unwrap().get(&i.id).and_then(|b| bytes_to_slint_image(b, 200, 280));
                to_ui_item(i, img, db.lock().unwrap().resolve_media_status(i))
            })
            .collect();
        ui.set_library_items(ModelRc::new(VecModel::from(ui_items)));
    }

    for (id, url) in cover_urls {
        if cover_cache.lock().unwrap().contains_key(&id) { continue; }
        let trackers_c = trackers.clone();
        let ui_weak_c = ui_weak.clone();
        let cover_cache_c = cover_cache.clone();
        rt.spawn(async move {
            if let Some(bytes) = trackers_c.fetch_image_bytes(&url).await {
                cover_cache_c.lock().unwrap().insert(id.clone(), bytes.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak_c.upgrade() {
                        if let Some(img) = bytes_to_slint_image(&bytes, 200, 280) {
                            let model = ui.get_library_items();
                            for row in 0..model.row_count() {
                                if let Some(mut item) = model.row_data(row) {
                                    if item.id.as_str() == id {
                                        item.cover = img.clone();
                                        item.has_cover = true;
                                        model.set_row_data(row, item.clone());
                                        if ui.get_has_selected_lib() && ui.get_selected_lib_item().id.as_str() == id {
                                            ui.set_selected_lib_item(item);
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let data_dir = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("omnimedia");
    std::fs::create_dir_all(&data_dir)?;

    let db = Arc::new(Mutex::new(Database::open(data_dir.join("library.db"))?));
    let initial_suwayomi = db
        .lock()
        .unwrap()
        .get_setting("suwayomi_url")
        .or_else(|| std::env::var("SUWAYOMI_SIDECAR_URL").ok())
        .unwrap_or_else(|| "http://127.0.0.1:4567".into());

    let trackers = Arc::new(TrackerAggregator::new());
    let music_mgr = Arc::new(MusicManager::new(&data_dir));
    let ext_mgr = Arc::new(ExtensionManager::new(&data_dir, initial_suwayomi.clone())?);
    let rt = Arc::new(tokio::runtime::Runtime::new()?);

    // Generation tokens prevent ghost/stale cached images across the entire app!
    let search_gen = Arc::new(AtomicU64::new(0));
    let source_search_gen = Arc::new(AtomicU64::new(0));
    let reader_gen = Arc::new(AtomicU64::new(0));
    let video_search_gen = Arc::new(AtomicU64::new(0));
    let video_stream_gen = Arc::new(AtomicU64::new(0));
    let active_show_title: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));

    let last_search_cache: Arc<Mutex<Vec<MediaItem>>> = Arc::new(Mutex::new(Vec::new()));
    let lib_cache: Arc<Mutex<Vec<MediaItem>>> = Arc::new(Mutex::new(Vec::new()));
    let cover_bytes_cache: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let repo_cache: Arc<Mutex<Vec<RepoExtensionEntry>>> = Arc::new(Mutex::new(Vec::new()));
    let installed_pkgs_cache: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let live_sources_cache: Arc<Mutex<Vec<LiveSource>>> = Arc::new(Mutex::new(Vec::new()));
    let source_manga_cache: Arc<Mutex<Vec<SourceManga>>> = Arc::new(Mutex::new(Vec::new()));
    let ext_lib_cache: Arc<Mutex<Vec<SourceManga>>> = Arc::new(Mutex::new(Vec::new()));
    let source_chapter_cache: Arc<Mutex<Vec<SourceChapter>>> = Arc::new(Mutex::new(Vec::new()));
    let active_chapter_id: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let active_manga_meta: Arc<Mutex<Option<(i64, String, String)>>> = Arc::new(Mutex::new(None)); // (manga_id, chapter_id, chapter_num)
    let pending_reader_resume: Arc<Mutex<Option<(i32, f32)>>> = Arc::new(Mutex::new(None)); // (last_page, scroll_y)
    let reader_pages: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let video_results_cache: Arc<Mutex<Vec<VideoCatalogItem>>> = Arc::new(Mutex::new(Vec::new()));
    let video_episodes_cache: Arc<Mutex<Vec<VideoEpisode>>> = Arc::new(Mutex::new(Vec::new()));
    let video_streams_cache: Arc<Mutex<Vec<VideoStreamOption>>> = Arc::new(Mutex::new(Vec::new()));
    let music_tracks_cache: Arc<Mutex<Vec<MusicTrack>>> = Arc::new(Mutex::new(Vec::new()));
    let spotify_devices_cache: Arc<Mutex<Vec<SpotifyDevice>>> = Arc::new(Mutex::new(Vec::new()));
    let active_music_index: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
    let music_queue_active = Arc::new(AtomicBool::new(false));
    let music_play_gen = Arc::new(AtomicU64::new(0));
    let music_dl_dir_val = db.lock().unwrap().get_setting("music_download_dir").filter(|s| !s.trim().is_empty()).map(PathBuf::from).unwrap_or_else(MusicManager::default_download_dir);
    let music_download_dir: Arc<Mutex<PathBuf>> = Arc::new(Mutex::new(music_dl_dir_val));
    let prev_tab: Arc<Mutex<i32>> = Arc::new(Mutex::new(0));

    let sidecar = Arc::new(SidecarManager::new(&data_dir)?);
    // CRITICAL for KDE Plasma / Wayland: write desktop file + icon and bind `app_id = "omnimedia"`
    // before window creation so KWin shows the embedded OmniMedia icon in the titlebar instead of the yellow W!
    let _ = install_linux_desktop_assets();
    let _ = slint::set_xdg_app_id("omnimedia");

    let ui = MainWindow::new()?;
    ui.set_suwayomi_url(SharedString::from(initial_suwayomi.clone()));
    ui.set_music_download_dir(SharedString::from(music_download_dir.lock().unwrap().to_string_lossy().to_string()));

    if let Some(icon_img) = bytes_to_slint_image(EMBEDDED_APP_ICON, 256, 256) {
        ui.set_app_icon(icon_img);
    }

    let saved_max_h: i32 = db
        .lock()
        .unwrap()
        .get_setting("max_video_height")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let saved_proxy_on = db
        .lock()
        .unwrap()
        .get_setting("proxy_enabled")
        .map(|v| v == "1")
        .unwrap_or(false);
    let saved_proxy_url = db
        .lock()
        .unwrap()
        .get_setting("proxy_url")
        .unwrap_or_default();

    ui.set_max_video_height(saved_max_h);
    ui.set_proxy_enabled(saved_proxy_on);
    ui.set_proxy_url(SharedString::from(saved_proxy_url.clone()));
    ui.set_cache_size_text(SharedString::from(format!("{:.1} MB", ext_mgr.page_cache_size_mb())));

    if saved_proxy_on && !saved_proxy_url.trim().is_empty() {
        let _ = trackers.set_proxy(true, &saved_proxy_url);
        let _ = ext_mgr.set_proxy(true, &saved_proxy_url);
        let _ = music_mgr.set_proxy(true, &saved_proxy_url);
    }

    let player: Arc<Option<MediaPlayer>> = Arc::new(MediaPlayer::new().ok());
    if let Some(p) = player.as_ref() {
        if saved_max_h > 0 {
            p.set_max_video_height(saved_max_h);
        }
        if saved_proxy_on && !saved_proxy_url.trim().is_empty() {
            p.set_proxy(true, &saved_proxy_url);
        }
        let mut gl_renderer = OpenGlMpvRenderer::new(p.mpv_handle, p.has_active_video.clone(), p.max_video_height.clone());
        let ui_weak_gl = ui.as_weak();
        let _ = ui.window().set_rendering_notifier(move |state, graphics_api| {
            let ui_w_tex = ui_weak_gl.clone();
            let ui_w_wake = ui_weak_gl.clone();
            gl_renderer.handle_rendering_state(
                state,
                graphics_api,
                move |img| {
                    if let Some(ui) = ui_w_tex.upgrade() {
                        ui.set_video_frame(img);
                        ui.set_has_video_frame(true);
                    }
                },
                move || {
                    let ui_w = ui_w_wake.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_w.upgrade() {
                            ui.window().request_redraw();
                        }
                    });
                },
            );
        });
    }

    // Auto-start headless Suwayomi runtime
    {
        let sidecar_bg = sidecar.clone();
        let ui_weak = ui.as_weak();
        let suw_url = initial_suwayomi.clone();
        let ext_mgr_boot = ext_mgr.clone();
        let rt_boot = rt.clone();
        let lsc_boot = live_sources_cache.clone();
        let ipk_boot = installed_pkgs_cache.clone();
        let db_boot = db.clone();
        let elc_boot = ext_lib_cache.clone();
        let saved_proxy_url_boot = saved_proxy_url.clone();
        rt.spawn(async move {
            let ui_w = ui_weak.clone();
            let res = sidecar_bg
                .ensure_started(&suw_url, move |msg| {
                    let ui_w2 = ui_w.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_w2.upgrade() {
                            ui.set_status_message(SharedString::from(msg));
                        }
                    });
                })
                .await;
            if res.is_ok() {
                if saved_proxy_on {
                    ext_mgr_boot.sync_suwayomi_proxy(true, &saved_proxy_url_boot).await;
                }
                sync_live_runtime_state(ui_weak.clone(), ext_mgr_boot.clone(), rt_boot.clone(), lsc_boot, ipk_boot);
                let ui_w3 = ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    refresh_ext_library(ui_w3, db_boot, ext_mgr_boot, rt_boot, elc_boot);
                });
            }
        });
    }

    if let Some(saved_theme) = db.lock().unwrap().get_setting("theme") {
        set_ui_theme(&ui, &saved_theme);
    }
    if let Ok(lists) = db.lock().unwrap().get_lists() {
        let shared: Vec<SharedString> = lists.into_iter().map(SharedString::from).collect();
        ui.set_custom_lists(ModelRc::new(VecModel::from(shared)));
    }
    refresh_video_addons_ui(&ui, &db.lock().unwrap());
    refresh_watch_history_ui(&ui, &db.lock().unwrap());
    {
        let guard = db.lock().unwrap();
        if let Some(cid) = guard.get_setting("spotify_client_id") { ui.set_spotify_client_id(SharedString::from(cid)); }
        if let Some(tok) = guard.get_setting("spotify_access_token") {
            if !tok.is_empty() {
                ui.set_spotify_connected(true);
                let name = guard.get_setting("spotify_user").unwrap_or_else(|| "Spotify Connected ✓".into());
                ui.set_spotify_user_label(SharedString::from(name));
            }
        }
        if let Some(dev) = guard.get_setting("apple_dev_token") { ui.set_apple_dev_token(SharedString::from(dev)); }
        if let Some(usr) = guard.get_setting("apple_user_token") {
            if !usr.is_empty() {
                ui.set_apple_user_token(SharedString::from(usr));
                ui.set_apple_connected(true);
            }
        }
        if let Some(sf) = guard.get_setting("apple_storefront") { ui.set_apple_storefront(SharedString::from(sf)); }
        if let Some(wq) = guard.get_setting("web_audio_quality") {
            if !wq.is_empty() { ui.set_selected_web_audio_quality(SharedString::from(wq)); }
        }
    }
    load_library_list(ui.as_weak(), db.clone(), trackers.clone(), rt.clone(), cover_bytes_cache.clone(), lib_cache.clone(), "Favorites".into());

    // Background playback progress poller (buffering %, tracks, & auto-save watch progress)
    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        let db_poll = db.clone();
        let mq_active_poll = music_queue_active.clone();
        std::thread::spawn(move || {
            let mut tick_count: u64 = 0;
            let mut last_audio_tracks = Vec::new();
            let mut last_sub_tracks = Vec::new();
            let mut was_eof = false;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(400));
                tick_count += 1;
                if let Some(p) = player.as_ref() {
                    let st = p.status();
                    let audio_changed = st.audio_tracks != last_audio_tracks;
                    let sub_changed = st.sub_tracks != last_sub_tracks;
                    if audio_changed { last_audio_tracks = st.audio_tracks.clone(); }
                    if sub_changed { last_sub_tracks = st.sub_tracks.clone(); }

                    let mut saved_hist = false;
                    if tick_count % 10 == 0 && st.is_playing && st.duration > 10.0 && p.has_active_video.load(Ordering::Relaxed) && !mq_active_poll.load(Ordering::Relaxed) {
                        if let Some(meta) = p.current_meta().filter(|m| m.path.starts_with("http") && m.episode_label != "Local Video") {
                            if let Ok(g) = db_poll.try_lock() {
                                let mtype = if meta.episode_label == "Local Video" { "local" } else if meta.media_key.contains(':') { "series" } else { "movie" };
                                let _ = g.save_watch_progress(&meta.media_key, mtype, &meta.title, &meta.episode_label, &meta.path, st.position, st.duration);
                                saved_hist = true;
                            }
                        }
                    }
                    let auto_next_music = st.eof_reached && !was_eof && mq_active_poll.load(Ordering::Relaxed);
                    was_eof = st.eof_reached;
                    let ui_weak = ui_weak.clone();
                    let db_ui = db_poll.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_is_playing(st.is_playing);
                            ui.set_is_muted(st.is_muted);
                            if st.speed > 0.1 { ui.set_playback_speed(st.speed as f32); }
                            ui.set_is_buffering(st.is_buffering);
                            ui.set_buffer_percent(st.buffer_percent);
                            ui.set_resolution_badge(SharedString::from(st.resolution_badge));
                            ui.set_audio_codec_badge(SharedString::from(st.audio_info));
                            if auto_next_music {
                                ui.invoke_music_next_track();
                            }
                            if saved_hist {
                                if let Ok(g) = db_ui.try_lock() {
                                    refresh_watch_history_ui(&ui, &g);
                                }
                            }
                            if audio_changed {
                                ui.set_active_audio_track(SharedString::from(st.active_audio_label));
                                let ui_audio: Vec<UiTrackOption> = st.audio_tracks.into_iter().map(|t| UiTrackOption {
                                    id: t.id as i32,
                                    label: t.label.into(),
                                    selected: t.selected,
                                }).collect();
                                ui.set_audio_tracks(ModelRc::new(VecModel::from(ui_audio)));
                            }
                            if sub_changed {
                                ui.set_active_sub_track(SharedString::from(st.active_sub_label));
                                let ui_subs: Vec<UiTrackOption> = st.sub_tracks.into_iter().map(|t| UiTrackOption {
                                    id: t.id as i32,
                                    label: t.label.into(),
                                    selected: t.selected,
                                }).collect();
                                ui.set_sub_tracks(ModelRc::new(VecModel::from(ui_subs)));
                            }
                            if st.duration > 0.0 {
                                ui.set_playback_duration(st.duration as f32);
                                ui.set_playback_pos(st.position as f32);
                                ui.set_time_display(SharedString::from(format!("{} / {}", format_time(st.position), format_time(st.duration))));
                            }
                            if let Some(t) = st.title { ui.set_current_media_title(SharedString::from(t)); }
                        }
                    });
                }
            }
        });
    }

    // 1. Unified Search (with generation guard — zero ghost images!)
    {
        let ui_weak = ui.as_weak();
        let trackers = trackers.clone();
        let rt = rt.clone();
        let cache = last_search_cache.clone();
        let cover_cache = cover_bytes_cache.clone();
        let s_gen = search_gen.clone();
        let db_s = db.clone();

        ui.on_trigger_search(move |query, category| {
            let my_gen = s_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let s_gen_c = s_gen.clone(); let db_s = db_s.clone();
            let ui_weak = ui_weak.clone();
            let trackers = trackers.clone();
            let cache = cache.clone();
            let cover_cache = cover_cache.clone();
            let rt_inner = rt.clone();
            let q = query.to_string();
            let cat = category.to_string();

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_has_selected_search(false);
                ui.set_search_results(ModelRc::new(VecModel::from(Vec::<UiMediaItem>::new())));
                ui.set_status_message(SharedString::from(format!("Searching '{}'...", q)));
            }

            rt.spawn(async move {
                let res = trackers.search_all(&q, &cat).await;
                if s_gen_c.load(Ordering::SeqCst) != my_gen { return; }

                let cover_urls: Vec<(String, String)> = match &res {
                    Ok(items) => items.iter().filter_map(|i| i.cover_url.as_ref().map(|u| (i.id.clone(), u.clone()))).collect(),
                    Err(_) => vec![],
                };
                let ui_weak_list = ui_weak.clone();
                let cache_c = cache.clone();
                let db_search = db_s.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak_list.upgrade() {
                        match res {
                            Ok(items) => {
                                let count = items.len();
                                let ui_items: Vec<UiMediaItem> = { let g = db_search.lock().unwrap(); items.iter().map(|i| to_ui_item(i, None, g.resolve_media_status(i))).collect() };
                                *cache_c.lock().unwrap() = items;
                                ui.set_search_results(ModelRc::new(VecModel::from(ui_items)));
                                ui.set_status_message(SharedString::from(format!("Found {} ranked results", count)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Search error: {}", e))),
                        }
                    }
                });

                for (id, url) in cover_urls {
                    let trackers_c = trackers.clone();
                    let ui_weak_c = ui_weak.clone();
                    let cover_cache_c = cover_cache.clone();
                    let sg = s_gen_c.clone();
                    rt_inner.spawn(async move {
                        if sg.load(Ordering::SeqCst) != my_gen { return; }
                        if let Some(bytes) = trackers_c.fetch_image_bytes(&url).await {
                            if sg.load(Ordering::SeqCst) != my_gen { return; }
                            cover_cache_c.lock().unwrap().insert(id.clone(), bytes.clone());
                            let _ = slint::invoke_from_event_loop(move || {
                                if sg.load(Ordering::SeqCst) != my_gen { return; }
                                if let Some(ui) = ui_weak_c.upgrade() {
                                    if let Some(img) = bytes_to_slint_image(&bytes, 240, 340) {
                                        let model = ui.get_search_results();
                                        for row in 0..model.row_count() {
                                            if let Some(mut item) = model.row_data(row) {
                                                if item.id.as_str() == id {
                                                    item.cover = img.clone();
                                                    item.has_cover = true;
                                                    model.set_row_data(row, item.clone());
                                                    if ui.get_has_selected_search() && ui.get_selected_search_item().id.as_str() == id {
                                                        ui.set_selected_search_item(item);
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                        }
                    });
                }
            });
        });
    }

    // 2. Open Official Page / Steam App
    {
        let ui_weak = ui.as_weak();
        let search_cache = last_search_cache.clone();
        let lib_cache = lib_cache.clone();
        ui.on_open_official_page(move |item_id| {
            let id_s = item_id.to_string();
            let item = search_cache.lock().unwrap().iter().find(|i| i.id == id_s).cloned()
                .or_else(|| lib_cache.lock().unwrap().iter().find(|i| i.id == id_s).cloned());
            if let Some(it) = item {
                let msg = open_official_target(&it);
                if let Some(ui) = ui_weak.upgrade() { ui.set_status_message(SharedString::from(msg)); }
            }
        });
    }

    // 3. Select Search / Library Item
    {
        let ui_weak = ui.as_weak();
        let cache = last_search_cache.clone();
        let cover_cache = cover_bytes_cache.clone();
        ui.on_select_search_item(move |id| {
            let id_str = id.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(item) = cache.lock().unwrap().iter().find(|i| i.id == id_str) {
                    let cover = cover_cache.lock().unwrap().get(&id_str).and_then(|b| bytes_to_slint_image(b, 400, 520));
                    ui.set_selected_search_item(to_ui_item(item, cover, String::new()));
                    ui.set_has_selected_search(true);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let cache = lib_cache.clone();
        let cover_cache = cover_bytes_cache.clone();
        ui.on_select_lib_item(move |id| {
            let id_str = id.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(item) = cache.lock().unwrap().iter().find(|i| i.id == id_str) {
                    let cover = cover_cache.lock().unwrap().get(&id_str).and_then(|b| bytes_to_slint_image(b, 400, 520));
                    ui.set_selected_lib_item(to_ui_item(item, cover, String::new()));
                    ui.set_has_selected_lib(true);
                }
            }
        });
    }

    // 4. Custom Lists
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let trackers = trackers.clone();
        let rt = rt.clone();
        let search_cache = last_search_cache.clone();
        let cover_cache = cover_bytes_cache.clone();
        let lib_cache = lib_cache.clone();

        ui.on_save_to_list(move |item_id, list_name| {
            let id_str = item_id.to_string();
            let list_str = list_name.to_string();
            let found = search_cache.lock().unwrap().iter().find(|i| i.id == id_str).cloned();
            if let Some(mut item) = found {
                item.is_favorite = true;
                let _ = db.lock().unwrap().add_to_list(&list_str, &item);
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_message(SharedString::from(format!("Saved '{}' to '{}'", item.title, list_str)));
                    if ui.get_active_library_list().as_str() == list_str {
                        load_library_list(ui_weak.clone(), db.clone(), trackers.clone(), rt.clone(), cover_cache.clone(), lib_cache.clone(), list_str);
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_create_list(move |name| {
            let trimmed = name.trim().to_string();
            if trimmed.is_empty() { return; }
            let _ = db.lock().unwrap().create_list(&trimmed);
            if let Some(ui) = ui_weak.upgrade() {
                if let Ok(lists) = db.lock().unwrap().get_lists() {
                    ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                }
                ui.set_new_list_name(SharedString::from(""));
                ui.set_status_message(SharedString::from(format!("Created list '{}'", trimmed)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let trackers = trackers.clone();
        let rt = rt.clone();
        let cover_cache = cover_bytes_cache.clone();
        let lib_cache = lib_cache.clone();
        ui.on_delete_list(move |list_name| {
            let name_s = list_name.to_string();
            if name_s == "Favorites" { return; }
            let _ = db.lock().unwrap().delete_list(&name_s);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_has_selected_lib(false);
                if let Ok(lists) = db.lock().unwrap().get_lists() {
                    ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                }
                ui.set_active_library_list(SharedString::from("Favorites"));
                if ui.get_target_save_list().as_str() == name_s { ui.set_target_save_list(SharedString::from("Favorites")); }
                load_library_list(ui_weak.clone(), db.clone(), trackers.clone(), rt.clone(), cover_cache.clone(), lib_cache.clone(), "Favorites".into());
                ui.set_status_message(SharedString::from(format!("Deleted list '{}'", name_s)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let trackers = trackers.clone();
        let rt = rt.clone();
        let cover_cache = cover_bytes_cache.clone();
        let lib_cache = lib_cache.clone();
        ui.on_select_library_list(move |list_name| {
            if let Some(ui) = ui_weak.upgrade() { ui.set_has_selected_lib(false); }
            load_library_list(ui_weak.clone(), db.clone(), trackers.clone(), rt.clone(), cover_cache.clone(), lib_cache.clone(), list_name.to_string());
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let trackers = trackers.clone();
        let rt = rt.clone();
        let cover_cache = cover_bytes_cache.clone();
        let lib_cache = lib_cache.clone();
        ui.on_remove_from_list(move |item_id, list_name| {
            let _ = db.lock().unwrap().remove_from_list(list_name.as_str(), item_id.as_str());
            if let Some(ui) = ui_weak.upgrade() {
                if ui.get_has_selected_lib() && ui.get_selected_lib_item().id.as_str() == item_id.as_str() {
                    ui.set_has_selected_lib(false);
                }
            }
            load_library_list(ui_weak.clone(), db.clone(), trackers.clone(), rt.clone(), cover_cache.clone(), lib_cache.clone(), list_name.to_string());
        });
    }

    // Export / Import .ompl
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_export_playlist(move || {
            let list_name = ui_weak.upgrade().map(|u| u.get_active_library_list().to_string()).unwrap_or_else(|| "Favorites".into());
            if let Some(path) = rfd::FileDialog::new()
                .set_file_name(format!("{}.ompl", list_name.to_lowercase().replace(' ', "_")))
                .add_filter("OmniMedia Playlist", &["ompl"])
                .save_file()
            {
                if let Some(ui) = ui_weak.upgrade() {
                    let items = db.lock().unwrap().list_items_in(&list_name).unwrap_or_default();
                    let playlist = Playlist { id: Uuid::new_v4().to_string(), name: list_name, description: Some("Exported from OmniMedia v0.7".into()), created_at: Utc::now(), items };
                    match playlist_format::export_ompl(&path, &playlist) {
                        Ok(_) => ui.set_status_message(SharedString::from(format!("Exported .ompl to {}", path.display()))),
                        Err(e) => ui.set_status_message(SharedString::from(format!("Export failed: {}", e))),
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let trackers = trackers.clone();
        let rt = rt.clone();
        let cover_cache = cover_bytes_cache.clone();
        let lib_cache = lib_cache.clone();
        ui.on_import_playlist(move || {
            if let Some(path) = rfd::FileDialog::new().add_filter("OmniMedia Playlist", &["ompl"]).pick_file() {
                if let Some(ui) = ui_weak.upgrade() {
                    match playlist_format::import_ompl(&path) {
                        Ok(playlist) => {
                            {
                                let guard = db.lock().unwrap();
                                let _ = guard.create_list(&playlist.name);
                                for item in &playlist.items { let _ = guard.add_to_list(&playlist.name, item); }
                                if let Ok(lists) = guard.get_lists() {
                                    ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                                }
                            }
                            ui.set_has_selected_lib(false);
                            ui.set_active_library_list(SharedString::from(playlist.name.clone()));
                            load_library_list(ui_weak.clone(), db.clone(), trackers.clone(), rt.clone(), cover_cache.clone(), lib_cache.clone(), playlist.name);
                            ui.set_status_message(SharedString::from(format!("Imported {} items", playlist.items.len())));
                        }
                        Err(e) => ui.set_status_message(SharedString::from(format!("Import failed: {}", e))),
                    }
                }
            }
        });
    }

    // 5. In-Window Universal Player
    {
        let ui_weak = ui.as_weak();
        ui.on_browse_media_file(move || {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("All Media", &["mp4", "mkv", "webm", "avi", "mov", "flac", "mp3", "wav", "ogg", "opus", "m4a", "png", "jpg", "jpeg", "webp", "gif"])
                .pick_file()
            {
                if let Some(ui) = ui_weak.upgrade() {
                    let s = path.to_string_lossy().to_string();
                    ui.set_current_media_path(SharedString::from(s.clone()));
                    ui.invoke_play_media(SharedString::from(s));
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        let db_play = db.clone();
        ui.on_play_media(move |path| {
            let path_str = path.to_string();
            if path_str.trim().is_empty() { return; }
            if let Some(ui) = ui_weak.upgrade() {
                if is_image_file(&path_str) {
                    if let Ok(bytes) = std::fs::read(&path_str) {
                        if let Some(img) = bytes_to_slint_image(&bytes, 1920, 1080) {
                            if let Some(p) = player.as_ref() { p.stop(); }
                            ui.set_video_frame(img);
                            ui.set_has_video_frame(true);
                            ui.set_is_playing(false);
                            ui.set_status_message(SharedString::from(format!("Viewing photo: {}", path_str)));
                            return;
                        }
                    }
                }
                ui.set_has_video_frame(false);
                ui.set_video_frame(Image::default());
                ui.set_is_buffering(true);
                ui.set_buffer_percent(0);
                ui.set_show_player_hud(true);
                if let Some(p) = player.as_ref() {
                    let start_pos = db_play.lock().unwrap().get_watch_progress(&path_str)
                        .map(|(pos, dur)| if pos + 15.0 < dur { pos } else { 0.0 })
                        .unwrap_or(0.0);
                    let fname = std::path::Path::new(&path_str).file_name().and_then(|n| n.to_str()).unwrap_or(&path_str).to_string();
                    p.play(&path_str, path_str.clone(), fname, "Local Video".into(), start_pos, Vec::new());
                    ui.set_has_next_episode(false);
                    ui.set_is_playing(true);
                    ui.set_current_media_title(SharedString::from(path_str.clone()));
                    ui.set_status_message(SharedString::from(format!("Loading: {}", path_str)));
                } else {
                    ui.set_status_message(SharedString::from("libmpv failed to initialize — ensure `mpv` is installed"));
                }
            }
        });
    }

    { let player = player.clone(); ui.on_popout_native_mpv(move || { if let Some(p) = player.as_ref() { p.popout_native_mpv(); } }); }
    { let player = player.clone(); ui.on_toggle_pause(move || { if let Some(p) = player.as_ref() { p.toggle_pause(); } }); }
    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        ui.on_stop_media(move || {
            if let Some(ui) = ui_weak.upgrade() {
                if let Some(p) = player.as_ref() { p.stop(); }
                ui.set_has_video_frame(false);
                ui.set_video_frame(Image::default());
                ui.set_is_playing(false);
                ui.set_is_buffering(false);
                ui.set_track_drawer_mode(0);
                ui.set_playback_pos(0.0);
                ui.set_time_display(SharedString::from("00:00 / 00:00"));
                ui.set_current_media_title(SharedString::from("Stopped"));
            }
        });
    }
    { let player = player.clone(); ui.on_seek_media(move |pos| { if let Some(p) = player.as_ref() { p.seek_absolute(pos as f64); } }); }
    { let player = player.clone(); ui.on_seek_relative(move |delta| { if let Some(p) = player.as_ref() { p.seek_relative(delta as f64); } }); }
    { let player = player.clone(); ui.on_set_volume(move |vol| { if let Some(p) = player.as_ref() { p.set_volume(vol as f64); } }); }
    { let player = player.clone(); ui.on_select_audio_track(move |id| { if let Some(p) = player.as_ref() { p.set_audio_track(id as i64); } }); }
    { let player = player.clone(); ui.on_select_sub_track(move |id| { if let Some(p) = player.as_ref() { p.set_sub_track(id as i64); } }); }
    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        ui.on_cycle_playback_speed(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let cur = ui.get_playback_speed();
                let next = if (cur - 1.0).abs() < 0.05 { 1.25 }
                    else if (cur - 1.25).abs() < 0.05 { 1.5 }
                    else if (cur - 1.5).abs() < 0.05 { 2.0 }
                    else if (cur - 2.0).abs() < 0.05 { 0.75 }
                    else { 1.0 };
                ui.set_playback_speed(next as f32);
                if let Some(p) = player.as_ref() { p.set_speed(next); }
                ui.set_status_message(SharedString::from(format!("Playback speed: {:.2}x", next)));
            }
        });
    }
    { let player = player.clone(); ui.on_toggle_mute(move || { if let Some(p) = player.as_ref() { p.toggle_mute(); } }); }
    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        let ep_cache = video_episodes_cache.clone();
        ui.on_play_next_episode(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let cur_ep_id = ui.get_active_episode_id().to_string();
                let eps = ep_cache.lock().unwrap().clone();
                if let Some(pos) = eps.iter().position(|e| e.id == cur_ep_id) {
                    if let Some(next_ep) = eps.get(pos + 1) {
                        if let Some(p) = player.as_ref() { p.stop(); }
                        if ui.get_is_fullscreen() {
                            ui.set_is_fullscreen(false);
                            ui.window().set_fullscreen(false);
                        }
                        let next_lbl = format!("S{:02}E{:02} • {}", next_ep.season, next_ep.episode, next_ep.title);
                        ui.set_active_tab(3);
                        ui.set_movies_subtab(0);
                        ui.invoke_select_video_episode(SharedString::from(next_ep.id.clone()), SharedString::from(next_lbl));
                        return;
                    }
                }
                ui.set_status_message(SharedString::from("No next episode found in this series"));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        let prev_tab = prev_tab.clone();
        ui.on_player_go_back(move || {
            if let Some(ui) = ui_weak.upgrade() {
                if ui.get_is_fullscreen() {
                    ui.set_is_fullscreen(false);
                    ui.window().set_fullscreen(false);
                }
                if let Some(p) = player.as_ref() { p.stop(); }
                ui.set_has_video_frame(false);
                ui.set_video_frame(Image::default());
                ui.set_is_playing(false);
                ui.set_is_buffering(false);
                ui.set_track_drawer_mode(0);
                let back_to = *prev_tab.lock().unwrap();
                ui.set_active_tab(if back_to == 2 { 3 } else { back_to });
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_fullscreen(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let next = !ui.get_is_fullscreen();
                ui.set_is_fullscreen(next);
                ui.window().set_fullscreen(next);
            }
        });
    }

    // 6. Manga Extensions, Ext. Library & Fast Prioritized Manhwa Reader
    {
        let ui_weak = ui.as_weak();
        ui.on_find_in_sources(move |title| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_tab(6);
                ui.set_manga_subtab(0);
                ui.set_reader_open(false);
                ui.set_source_search_query(title.clone());
                let ext = ui.get_selected_ext_name();
                ui.invoke_search_sources(title, ext);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let lsc = live_sources_cache.clone();
        let ipk = installed_pkgs_cache.clone();
        ui.on_refresh_sources(move || {
            sync_live_runtime_state(ui_weak.clone(), ext_mgr.clone(), rt.clone(), lsc.clone(), ipk.clone());
            if let Some(ui) = ui_weak.upgrade() { ui.set_status_message(SharedString::from("Refreshed live sources from built-in APK runtime")); }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let lsc = live_sources_cache.clone();
        ui.on_browse_installed_ext(move |ext_name| {
            let clean = ext_name.to_lowercase();
            let matched_display = lsc.lock().unwrap().iter()
                .find(|s| s.name.to_lowercase().contains(&clean) || clean.contains(&s.name.to_lowercase()))
                .map(|s| s.display_name.clone())
                .unwrap_or_else(|| ext_name.to_string());
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_selected_ext_name(SharedString::from(matched_display.clone()));
                ui.set_manga_subtab(0);
                ui.set_reader_open(false);
                ui.set_status_message(SharedString::from(format!("Active source set to '{}'", matched_display)));
            }
        });
    }

    // Extension Search (with generation token + immediate clear — zero ghost covers!)
    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let manga_cache = source_manga_cache.clone();
        let lsc = live_sources_cache.clone();
        let src_gen = source_search_gen.clone();

        ui.on_search_sources(move |query, ext_name| {
            let my_gen = src_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let src_gen_c = src_gen.clone();
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let rt_inner = rt.clone();
            let manga_cache = manga_cache.clone();
            let q = query.to_string();
            let ext_s = ext_name.to_string();
            let chosen_source = lsc.lock().unwrap().iter()
                .find(|s| s.display_name == ext_s || s.name.eq_ignore_ascii_case(&ext_s))
                .cloned();

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_source_results(ModelRc::new(VecModel::from(Vec::<UiSourceEntry>::new())));
                ui.set_active_manga_title(SharedString::from(""));
                ui.set_source_chapters(ModelRc::new(VecModel::from(Vec::<UiChapter>::new())));
                if chosen_source.is_none() {
                    ui.set_status_message(SharedString::from("No live manga source selected — install one from Manga Repos first, then click ↻"));
                    return;
                }
                ui.set_status_message(SharedString::from(format!("Searching '{}' inside {}...", q, ext_s)));
            }
            let Some(src) = chosen_source else { return; };

            rt.spawn(async move {
                let res = ext_mgr.search_live_source(&src, &q).await;
                if src_gen_c.load(Ordering::SeqCst) != my_gen { return; }

                let covers: Vec<(String, String)> = match &res {
                    Ok(items) => items.iter().filter_map(|m| m.cover_url.as_ref().map(|u| (m.id.clone(), u.clone()))).collect(),
                    Err(_) => vec![],
                };
                let ui_w = ui_weak.clone();
                let mc = manga_cache.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(items) => {
                                let ui_items: Vec<UiSourceEntry> = items.iter().map(|m| UiSourceEntry {
                                    id: m.id.clone().into(),
                                    title: m.title.clone().into(),
                                    author: m.author.clone().into(),
                                    description: m.description.clone().into(),
                                    source: m.source.clone().into(),
                                    cover: Image::default(),
                                    has_cover: false,
                                    status_badge: "".into(),
                                }).collect();
                                *mc.lock().unwrap() = items;
                                ui.set_status_message(SharedString::from(format!("Found {} results in {}", ui_items.len(), ext_s)));
                                ui.set_source_results(ModelRc::new(VecModel::from(ui_items)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });

                // Load cover thumbnails concurrently with generation guard
                for (id, url) in covers {
                    let ext_c = ext_mgr.clone();
                    let ui_c = ui_weak.clone();
                    let sg = src_gen_c.clone();
                    rt_inner.spawn(async move {
                        if sg.load(Ordering::SeqCst) != my_gen { return; }
                        if let Some(bytes) = ext_c.fetch_image_bytes(&url).await {
                            if sg.load(Ordering::SeqCst) != my_gen { return; }
                            let _ = slint::invoke_from_event_loop(move || {
                                if sg.load(Ordering::SeqCst) != my_gen { return; }
                                if let Some(ui) = ui_c.upgrade() {
                                    if let Some(img) = bytes_to_slint_image(&bytes, 180, 260) {
                                        let model = ui.get_source_results();
                                        for row in 0..model.row_count() {
                                            if let Some(mut item) = model.row_data(row) {
                                                if item.id.as_str() == id {
                                                    item.cover = img;
                                                    item.has_cover = true;
                                                    model.set_row_data(row, item);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                        }
                    });
                }
            });
        });
    }

    // Save / Remove Extension Library
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let manga_cache = source_manga_cache.clone();
        let ext_lib_cache = ext_lib_cache.clone();
        ui.on_save_to_ext_library(move |id| {
            let found = manga_cache.lock().unwrap().iter().find(|m| m.id == id.as_str()).cloned();
            if let Some(m) = found {
                let _ = db.lock().unwrap().save_to_ext_library(&m);
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_message(SharedString::from(format!("Saved '{}' to My Ext. Library!", m.title)));
                }
                refresh_ext_library(ui_weak.clone(), db.clone(), ext_mgr.clone(), rt.clone(), ext_lib_cache.clone());
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let ext_lib_cache = ext_lib_cache.clone();
        ui.on_remove_from_ext_library(move |id| {
            let _ = db.lock().unwrap().remove_from_ext_library(id.as_str());
            refresh_ext_library(ui_weak.clone(), db.clone(), ext_mgr.clone(), rt.clone(), ext_lib_cache.clone());
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from("Removed from My Ext. Library"));
            }
        });
    }

    // Load Chapters (works from BOTH Search results AND My Ext. Library!)
    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let db_ch = db.clone();
        let rt = rt.clone();
        let manga_cache = source_manga_cache.clone();
        let ext_lib_cache = ext_lib_cache.clone();
        let ch_cache = source_chapter_cache.clone();

        ui.on_load_chapters(move |manga_id, title| {
            let db_ch2 = db_ch.clone();
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let ch_cache = ch_cache.clone();
            let mid_opt = manga_cache.lock().unwrap().iter().find(|m| m.id == manga_id.as_str()).map(|m| m.manga_id)
                .or_else(|| ext_lib_cache.lock().unwrap().iter().find(|m| m.id == manga_id.as_str()).map(|m| m.manga_id));
            let Some(mid) = mid_opt else { return; };

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_manga_title(title);
                ui.set_source_chapters(ModelRc::new(VecModel::from(Vec::<UiChapter>::new())));
                ui.set_status_message(SharedString::from("Loading chapters..."));
            }
            rt.spawn(async move {
                let res = ext_mgr.fetch_chapters(mid).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(chs) => {
                                let count = chs.len();
                                render_chapters_to_ui(&ui, &chs, &db_ch2.lock().unwrap());
                                *ch_cache.lock().unwrap() = chs;
                                ui.set_status_message(SharedString::from(format!("Loaded {} chapters", count)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Chapter error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    // Close Reader (saves exact page + scroll position, cancels in-flight downloads & clears ghost images!)
    {
        let ui_weak = ui.as_weak();
        let r_gen = reader_gen.clone();
        let db_cr = db.clone();
        let ext_mgr_cr = ext_mgr.clone();
        let rt_cr = rt.clone();
        let elc_cr = ext_lib_cache.clone();
        let meta_cr = active_manga_meta.clone();
        ui.on_close_reader(move || {
            r_gen.fetch_add(1, Ordering::SeqCst);
            if let Some(ui) = ui_weak.upgrade() {
                if let Some((mid, cid, cnum)) = meta_cr.lock().unwrap().clone() {
                    let cur_page = ui.get_reader_page_index();
                    let cur_scroll = ui.get_reader_scroll_y();
                    let _ = db_cr.lock().unwrap().save_manga_resume(mid, &cid, &cnum, cur_page, cur_scroll);
                    refresh_ext_library(ui_weak.clone(), db_cr.clone(), ext_mgr_cr.clone(), rt_cr.clone(), elc_cr.clone());
                }
                if ui.get_is_fullscreen() {
                    ui.set_is_fullscreen(false);
                    ui.window().set_fullscreen(false);
                }
                ui.set_reader_open(false);
                ui.set_reader_page_image(Image::default());
                ui.set_reader_strip_pages(ModelRc::new(VecModel::from(Vec::<UiReaderPage>::new())));
            }
        });
    }

    let load_single_page = {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let pages_arc = reader_pages.clone();
        let r_gen = reader_gen.clone();
        move |idx: usize| {
            let cur_gen = r_gen.load(Ordering::SeqCst);
            let url_opt = pages_arc.lock().unwrap().get(idx).cloned();
            if let Some(url) = url_opt {
                let ui_w = ui_weak.clone();
                let ext_c = ext_mgr.clone();
                let rg = r_gen.clone();
                rt.spawn(async move {
                    if let Some(bytes) = ext_c.fetch_image_bytes(&url).await {
                        if rg.load(Ordering::SeqCst) != cur_gen { return; }
                        let _ = slint::invoke_from_event_loop(move || {
                            if rg.load(Ordering::SeqCst) != cur_gen { return; }
                            if let Some(ui) = ui_w.upgrade() {
                                if let Some((img, _)) = bytes_to_reader_image(&bytes, 1400) {
                                    ui.set_reader_page_image(img);
                                    ui.set_reader_page_index(idx as i32);
                                }
                            }
                        });
                    }
                });
            }
        }
    };

    // Open Chapter — Prioritized Bounded Worker Pool (3 workers in strict order 0,1,2... -> instant page 1!)
    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let db_open = db.clone();
        let rt = rt.clone();
        let ch_cache = source_chapter_cache.clone();
        let active_ch_open = active_chapter_id.clone();
        let meta_open = active_manga_meta.clone();
        let pending_resume_open = pending_reader_resume.clone();
        let elc_open = ext_lib_cache.clone();
        let pages_arc = reader_pages.clone();
        let r_gen = reader_gen.clone();

        ui.on_open_chapter(move |chapter_id| {
            let my_gen = r_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let r_gen_c = r_gen.clone();
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let pages_arc = pages_arc.clone();
            let rt_inner = rt.clone();
            let ch_opt = ch_cache.lock().unwrap().iter().find(|c| c.id == chapter_id.as_str()).cloned();
            let Some(chapter) = ch_opt else { return; };

            let resume_target = pending_resume_open.lock().unwrap().take();
            let (target_page, target_scroll_y) = resume_target.unwrap_or((0, 0.0));

            let _ = db_open.lock().unwrap().mark_chapter_read(&chapter.id, chapter.manga_id, &chapter.chapter_num, target_page);
            let _ = db_open.lock().unwrap().save_manga_resume(chapter.manga_id, &chapter.id, &chapter.chapter_num, target_page, target_scroll_y);
            *active_ch_open.lock().unwrap() = chapter.id.clone();
            *meta_open.lock().unwrap() = Some((chapter.manga_id, chapter.id.clone(), chapter.chapter_num.clone()));

            if let Some(ui) = ui_weak.upgrade() {
                // Immediately mark this chapter as Read (✓) in the visible chapter list!
                let ch_model = ui.get_source_chapters();
                for row in 0..ch_model.row_count() {
                    if let Some(mut item) = ch_model.row_data(row) {
                        if item.id.as_str() == chapter.id {
                            item.is_read = true;
                            ch_model.set_row_data(row, item);
                            break;
                        }
                    }
                }
                ui.set_reader_scroll_y(target_scroll_y);
                ui.set_reader_page_image(Image::default());
                ui.set_reader_strip_pages(ModelRc::new(VecModel::from(Vec::<UiReaderPage>::new())));
                ui.set_status_message(SharedString::from("Fetching chapter page list..."));
            }
            refresh_ext_library(ui_weak.clone(), db_open.clone(), ext_mgr.clone(), rt_inner.clone(), elc_open.clone());

            rt.spawn(async move {
                if let Ok(pages) = ext_mgr.fetch_chapter_pages(&chapter).await {
                    if r_gen_c.load(Ordering::SeqCst) != my_gen { return; }
                    let total = pages.len();
                    *pages_arc.lock().unwrap() = pages.clone();

                    let ui_w = ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_w.upgrade() {
                            let placeholders: Vec<UiReaderPage> = (0..total)
                                .map(|i| UiReaderPage { index: i as i32, loaded: false, aspect_ratio: 1.4, img: Image::default() })
                                .collect();
                            ui.set_reader_strip_pages(ModelRc::new(VecModel::from(placeholders)));
                            ui.set_reader_page_total(total as i32);
                            ui.set_reader_page_index(target_page.clamp(0, (total as i32).saturating_sub(1)));
                            ui.set_reader_scroll_y(target_scroll_y);
                            ui.set_reader_open(true);
                            ui.set_status_message(SharedString::from(format!("Streaming {} pages in order (fast mode)...", total)));
                        }
                    });

                    // 3 ordered workers: always downloads page 0, 1, 2 first so you start reading in <1s!
                    let pages_shared = Arc::new(pages);
                    let cursor = Arc::new(AtomicUsize::new(0));
                    for _ in 0..6 {
                        let p_list = pages_shared.clone();
                        let cur = cursor.clone();
                        let ext_c = ext_mgr.clone();
                        let ui_c = ui_weak.clone();
                        let rg = r_gen_c.clone();
                        rt_inner.spawn(async move {
                            loop {
                                if rg.load(Ordering::SeqCst) != my_gen { break; }
                                let idx = cur.fetch_add(1, Ordering::SeqCst);
                                if idx >= p_list.len() { break; }
                                let url = &p_list[idx];
                                if let Some(bytes) = ext_c.fetch_image_bytes_cached(url).await {
                                    if rg.load(Ordering::SeqCst) != my_gen { break; }
                                    let ui_c2 = ui_c.clone();
                                    let rg2 = rg.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if rg2.load(Ordering::SeqCst) != my_gen { return; }
                                        if let Some(ui) = ui_c2.upgrade() {
                                            if let Some((img, aspect)) = bytes_to_reader_image(&bytes, 1080) {
                                                let model = ui.get_reader_strip_pages();
                                                if idx < model.row_count() {
                                                    model.set_row_data(
                                                        idx,
                                                        UiReaderPage { index: idx as i32, loaded: true, aspect_ratio: aspect, img: img.clone() },
                                                    );
                                                }
                                                if idx == (target_page.max(0) as usize) {
                                                    ui.set_reader_page_image(img);
                                                    if target_scroll_y < -1.0 { ui.set_reader_scroll_y(target_scroll_y); }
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
        });
    }

    {
        let ui_weak = ui.as_weak();
        let load_page = load_single_page.clone();
        let db_pg = db.clone();
        let meta_pg = active_manga_meta.clone();
        ui.on_reader_prev_page(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let cur = ui.get_reader_page_index();
                if cur > 0 {
                    let next = cur - 1;
                    load_page(next as usize);
                    if let Some((mid, cid, cnum)) = meta_pg.lock().unwrap().clone() {
                        let _ = db_pg.lock().unwrap().save_manga_resume(mid, &cid, &cnum, next, ui.get_reader_scroll_y());
                    }
                }
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let load_page = load_single_page.clone();
        let db_pg = db.clone();
        let meta_pg = active_manga_meta.clone();
        ui.on_reader_next_page(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let cur = ui.get_reader_page_index();
                let total = ui.get_reader_page_total();
                if cur + 1 < total {
                    let next = cur + 1;
                    load_page(next as usize);
                    if let Some((mid, cid, cnum)) = meta_pg.lock().unwrap().clone() {
                        let _ = db_pg.lock().unwrap().save_manga_resume(mid, &cid, &cnum, next, ui.get_reader_scroll_y());
                    }
                }
            }
        });
    }

    // 7. Video Addons (Stremio Protocol)
    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let db = db.clone();
        let rt = rt.clone();
        ui.on_add_video_addon(move |url| {
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let db = db.clone();
            let u = url.to_string();
            if let Some(ui) = ui_weak.upgrade() { ui.set_status_message(SharedString::from("Installing Video Addon manifest...")); }
            rt.spawn(async move {
                let res = ext_mgr.install_video_addon(&u).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(addon) => {
                                let guard = db.lock().unwrap();
                                let _ = guard.save_video_addon(&addon);
                                refresh_video_addons_ui(&ui, &guard);
                                ui.set_status_message(SharedString::from(format!("Added Video Addon: {}", addon.name)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Addon error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_remove_video_addon(move |url| {
            let guard = db.lock().unwrap();
            let _ = guard.remove_video_addon(url.as_str());
            if let Some(ui) = ui_weak.upgrade() {
                refresh_video_addons_ui(&ui, &guard);
                ui.set_status_message(SharedString::from("Removed Video Addon"));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let db_vs = db.clone();
        let v_cache = video_results_cache.clone();
        let v_gen = video_search_gen.clone();

        ui.on_search_video_addons(move |query| {
            let my_gen = v_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let v_gen_c = v_gen.clone(); let db_vs = db_vs.clone();
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let rt_inner = rt.clone();
            let v_cache = v_cache.clone();
            let q = query.to_string();

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_video_search_results(ModelRc::new(VecModel::from(Vec::<UiSourceEntry>::new())));
                ui.set_video_seasons(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
                ui.set_video_episodes(ModelRc::new(VecModel::from(Vec::<UiVideoEpisode>::new())));
                ui.set_video_streams(ModelRc::new(VecModel::from(Vec::<UiVideoStream>::new())));
                ui.set_active_video_title(SharedString::from(""));
                ui.set_status_message(SharedString::from(format!("Searching Cinemeta for '{}'...", q)));
            }

            rt.spawn(async move {
                let res = ext_mgr.search_video_addons(&q).await;
                if v_gen_c.load(Ordering::SeqCst) != my_gen { return; }
                let covers: Vec<(String, String)> = match &res {
                    Ok(items) => items.iter().filter_map(|v| v.poster_url.as_ref().map(|u| (v.id.clone(), u.clone()))).collect(),
                    Err(_) => vec![],
                };
                let ui_w = ui_weak.clone();
                let vc = v_cache.clone();
                let db_vsearch = db_vs.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(items) => {
                                let ui_items: Vec<UiSourceEntry> = {
                                    let g = db_vsearch.lock().unwrap();
                                    items.iter().map(|v| {
                                        let badge = if v.media_type == "series" {
                                            g.get_series_watch_badge(&v.id, 0)
                                        } else if g.is_key_watched(&v.id) {
                                            "✓ Watched".into()
                                        } else if g.get_watch_progress(&v.id).is_some() {
                                            "▶ Started".into()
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
                                    }).collect()
                                };
                                *vc.lock().unwrap() = items;
                                ui.set_status_message(SharedString::from(format!("Found {} video titles", ui_items.len())));
                                ui.set_video_search_results(ModelRc::new(VecModel::from(ui_items)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Video search error: {}", e))),
                        }
                    }
                });
                for (id, url) in covers {
                    let ext_c = ext_mgr.clone();
                    let ui_c = ui_weak.clone();
                    let vg = v_gen_c.clone();
                    rt_inner.spawn(async move {
                        if vg.load(Ordering::SeqCst) != my_gen { return; }
                        if let Some(bytes) = ext_c.fetch_image_bytes(&url).await {
                            if vg.load(Ordering::SeqCst) != my_gen { return; }
                            let _ = slint::invoke_from_event_loop(move || {
                                if vg.load(Ordering::SeqCst) != my_gen { return; }
                                if let Some(ui) = ui_c.upgrade() {
                                    if let Some(img) = bytes_to_slint_image(&bytes, 160, 240) {
                                        let model = ui.get_video_search_results();
                                        for row in 0..model.row_count() {
                                            if let Some(mut item) = model.row_data(row) {
                                                if item.id.as_str() == id {
                                                    item.cover = img;
                                                    item.has_cover = true;
                                                    model.set_row_data(row, item);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                        }
                    });
                }
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let db = db.clone();
        let rt = rt.clone();
        let v_cache = video_results_cache.clone();
        let st_gen = video_stream_gen.clone();
        let show_title_arc = active_show_title.clone();
        let ep_cache_load = video_episodes_cache.clone();
        let st_cache_load = video_streams_cache.clone();
        ui.on_load_video_streams(move |id, title| {
            let my_gen = st_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let st_gen_c = st_gen.clone();
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let db_ep = db.clone();
            let addons = db.lock().unwrap().list_video_addons().unwrap_or_default();
            let mtype = v_cache.lock().unwrap().iter().find(|v| v.id == id.as_str()).map(|v| v.media_type.clone()).unwrap_or_else(|| "movie".into());
            let id_s = id.to_string();
            *show_title_arc.lock().unwrap() = title.to_string();

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_video_title(title);
                ui.set_active_video_media_type(SharedString::from(mtype.clone()));
                ui.set_active_episode_id(SharedString::from(id_s.clone()));
                ui.set_active_episode_label(SharedString::from(if mtype == "movie" { "Movie" } else { "" }));
                ui.set_video_seasons(ModelRc::new(VecModel::from(Vec::<SharedString>::new())));
                ui.set_video_episodes(ModelRc::new(VecModel::from(Vec::<UiVideoEpisode>::new())));
                ui.set_video_streams(ModelRc::new(VecModel::from(Vec::<UiVideoStream>::new())));
            }
            let _ = (&my_gen, &st_gen_c);

            if mtype == "series" {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_message(SharedString::from("Loading seasons & episodes..."));
                }
                let ep_cache_c = ep_cache_load.clone();
                rt.spawn(async move {
                    let res = ext_mgr.fetch_series_episodes(&id_s).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            match res {
                                Ok(eps) => {
                                    let total = eps.len();
                                    let mut seasons: Vec<i32> = eps.iter().map(|e| e.season).collect();
                                    seasons.sort();
                                    seasons.dedup();
                                    let first_season = seasons.iter().copied().find(|&s| s >= 1).or_else(|| seasons.first().copied()).unwrap_or(1);
                                    let season_labels: Vec<SharedString> = seasons.iter().map(|s| {
                                        if *s == 0 { SharedString::from("Specials") } else { SharedString::from(format!("Season {}", s)) }
                                    }).collect();
                                    let first_label = if first_season == 0 { "Specials".into() } else { format!("Season {}", first_season) };

                                    let guard = db_ep.lock().unwrap();
                                    let ui_eps: Vec<UiVideoEpisode> = eps.iter().filter(|e| e.season == first_season).map(|e| {
                                        let prog = guard.get_watch_progress(&e.id).map(|(p, d)| {
                                            let left = ((d - p).max(0.0) / 60.0).ceil() as i32;
                                            format!("Resume ({} min left)", left)
                                        }).unwrap_or_default();
                                        UiVideoEpisode {
                                            is_watched: guard.is_key_watched(&e.id),
                                            id: e.id.clone().into(),
                                            label: format!("S{:02}E{:02} • {}", e.season, e.episode, e.title).into(),
                                            released: e.released.clone().into(),
                                            progress_text: prog.into(),
                                        }
                                    }).collect();

                                    *ep_cache_c.lock().unwrap() = eps;
                                    ui.set_video_seasons(ModelRc::new(VecModel::from(season_labels)));
                                    ui.set_selected_video_season(SharedString::from(first_label));
                                    ui.set_video_episodes(ModelRc::new(VecModel::from(ui_eps)));
                                    ui.set_status_message(SharedString::from(format!("Loaded {} episodes across {} seasons", total, seasons.len())));
                                }
                                Err(e) => ui.set_status_message(SharedString::from(format!("Episode error: {}", e))),
                            }
                        }
                    });
                });
            } else {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_message(SharedString::from("Resolving movie streams from installed Video Addons..."));
                }
                let st_cache_c = st_cache_load.clone();
                rt.spawn(async move {
                    let res = ext_mgr.resolve_video_streams(&addons, "movie", &id_s).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            match res {
                                Ok(streams) => {
                                    let count = streams.len();
                                    let last_url = db_ep.lock().unwrap().get_last_used_stream_url(&id_s);
                                    let ui_s: Vec<UiVideoStream> = streams.iter().map(|s| UiVideoStream {
                                        is_last_used: last_url.as_deref() == Some(s.url.as_str()),
                                        header: s.header.clone().into(),
                                        filename: s.filename.clone().into(),
                                        details: s.details.clone().into(),
                                        url: s.url.clone().into(),
                                    }).collect();
                                    *st_cache_c.lock().unwrap() = streams;
                                    ui.set_video_streams(ModelRc::new(VecModel::from(ui_s)));
                                    ui.set_status_message(SharedString::from(format!("Found {} playable streams", count)));
                                }
                                Err(e) => ui.set_status_message(SharedString::from(format!("Stream error: {}", e))),
                            }
                        }
                    });
                });
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let ep_cache = video_episodes_cache.clone();
        ui.on_select_video_season(move |season_label| {
            let s_str = season_label.to_string();
            let target_season: i32 = if s_str == "Specials" {
                0
            } else {
                s_str.trim_start_matches("Season ").parse().unwrap_or(1)
            };
            let eps = ep_cache.lock().unwrap().clone();
            let guard = db.lock().unwrap();
            let ui_eps: Vec<UiVideoEpisode> = eps.iter().filter(|e| e.season == target_season).map(|e| {
                let prog = guard.get_watch_progress(&e.id).map(|(p, d)| {
                    let left = ((d - p).max(0.0) / 60.0).ceil() as i32;
                    format!("Resume ({} min left)", left)
                }).unwrap_or_default();
                UiVideoEpisode {
                    is_watched: guard.is_key_watched(&e.id),
                    id: e.id.clone().into(),
                    label: format!("S{:02}E{:02} • {}", e.season, e.episode, e.title).into(),
                    released: e.released.clone().into(),
                    progress_text: prog.into(),
                }
            }).collect();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_video_episodes(ModelRc::new(VecModel::from(ui_eps)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let db = db.clone();
        let rt = rt.clone();
        let st_gen = video_stream_gen.clone();
        let show_title_arc = active_show_title.clone();
        let st_cache_ep = video_streams_cache.clone();
        ui.on_select_video_episode(move |ep_id, ep_label| {
            let my_gen = st_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let st_gen_c = st_gen.clone();
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let addons = db.lock().unwrap().list_video_addons().unwrap_or_default();
            let st_cache_ep2 = st_cache_ep.clone();
            let db_ep_st = db.clone();
            let ep_s = ep_id.to_string();
            let ep_lbl_s = ep_label.to_string();
            let base_show = show_title_arc.lock().unwrap().clone();
            let full_title = if base_show.is_empty() { ep_lbl_s.clone() } else { format!("{} — {}", base_show, ep_lbl_s) };

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_video_title(SharedString::from(full_title));
                ui.set_active_episode_id(SharedString::from(ep_s.clone()));
                ui.set_active_episode_label(SharedString::from(ep_lbl_s.clone()));
                ui.set_video_streams(ModelRc::new(VecModel::from(Vec::<UiVideoStream>::new())));
                ui.set_status_message(SharedString::from(format!("Resolving streams for {}...", ep_lbl_s)));
            }
            rt.spawn(async move {
                let res = ext_mgr.resolve_video_streams(&addons, "series", &ep_s).await;
                if st_gen_c.load(Ordering::SeqCst) != my_gen { return; }
                let _ = slint::invoke_from_event_loop(move || {
                    if st_gen_c.load(Ordering::SeqCst) != my_gen { return; }
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(streams) => {
                                let count = streams.len();
                                let last_url = db_ep_st.lock().unwrap().get_last_used_stream_url(&ep_s);
                                let ui_s: Vec<UiVideoStream> = streams.iter().map(|s| UiVideoStream {
                                    is_last_used: last_url.as_deref() == Some(s.url.as_str()),
                                    header: s.header.clone().into(),
                                    filename: s.filename.clone().into(),
                                    details: s.details.clone().into(),
                                    url: s.url.clone().into(),
                                }).collect();
                                *st_cache_ep2.lock().unwrap() = streams;
                                ui.set_video_streams(ModelRc::new(VecModel::from(ui_s)));
                                ui.set_status_message(SharedString::from(format!("Found {} streams for {}", count, ep_lbl_s)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Stream error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        let db = db.clone();
        let prev_tab = prev_tab.clone();
        let st_cache = video_streams_cache.clone();
        let ep_cache_play = video_episodes_cache.clone();
        let music_queue_active_vid = music_queue_active.clone();
        let ext_mgr_sub = ext_mgr.clone();
        let rt_sub = rt.clone();
        ui.on_play_video_stream(move |url, title| {
            if let Some(ui) = ui_weak.upgrade() {
                *prev_tab.lock().unwrap() = ui.get_active_tab();
                let media_key = ui.get_active_episode_id().to_string();
                let media_type = ui.get_active_video_media_type().to_string();
                let start_pos = db.lock().unwrap().get_watch_progress(&media_key).map(|(p, d)| if p + 15.0 < d { p } else { 0.0 }).unwrap_or(0.0);

                let http_headers = st_cache
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|s| s.url == url.as_str())
                    .map(|s| s.headers.clone())
                    .unwrap_or_default();

                ui.set_active_tab(2);
                ui.set_current_media_path(url.clone());
                ui.set_current_media_title(title.clone());
                ui.set_has_video_frame(false);
                ui.set_video_frame(Image::default());

                ui.set_is_buffering(true);
                ui.set_buffer_percent(0);
                ui.set_show_player_hud(true);
                if let Some(p) = player.as_ref() {
                    let has_next = { let g = ep_cache_play.lock().unwrap(); g.iter().position(|e| e.id == media_key).map(|pos| pos + 1 < g.len()).unwrap_or(false) };
                    music_queue_active_vid.store(false, Ordering::SeqCst);
                    ui.set_has_next_episode(has_next);
                    let ep_lbl = ui.get_active_episode_label().to_string();
                    p.play(url.as_str(), media_key.clone(), title.to_string(), ep_lbl, start_pos, http_headers);
                    ui.set_is_playing(true);
                    let msg = if start_pos > 1.0 {
                        format!("Resuming '{}' at {}", title, format_time(start_pos))
                    } else {
                        format!("Loading stream '{}'...", title)
                    };
                    ui.set_status_message(SharedString::from(msg));

                    // Auto-fetch synced English/German external subtitles via OpenSubtitles v3!
                    let p_sub = player.clone();
                    let em_sub = ext_mgr_sub.clone();
                    rt_sub.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let subs = em_sub.fetch_external_subtitles(&media_type, &media_key).await;
                        if let Some(pl) = p_sub.as_ref() {
                            for (surl, stitle, slang) in subs {
                                pl.add_external_sub(&surl, &stitle, &slang);
                            }
                        }
                    });
                }
            }
        });
    }

    // 8. Manga Repos (All 1,700+ extensions loaded with zero artificial cap!)
    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let repo_cache = repo_cache.clone();
        let ipk = installed_pkgs_cache.clone();
        ui.on_fetch_repo(move |url| {
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let repo_cache = repo_cache.clone();
            let ipk = ipk.clone();
            let url_str = url.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from("Fetching full extension catalog via built-in runtime..."));
            }
            rt.spawn(async move {
                let res = ext_mgr.register_and_fetch_repo(&url_str).await;
                let installed_set: HashSet<String> = ext_mgr.list_installed_from_runtime().await.unwrap_or_default().into_iter().map(|e| e.pkg).collect();
                *ipk.lock().unwrap() = installed_set.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(entries) => {
                                let total = entries.len();
                                let ui_exts: Vec<UiExtension> = entries.iter().map(|e| UiExtension {
                                    installed: installed_set.contains(&e.pkg),
                                    apk_url: e.apk.clone().into(),
                                    pkg: e.pkg.clone().into(),
                                    name: e.name.clone().into(),
                                    lang: e.lang.clone().into(),
                                    version: e.version.clone().into(),
                                }).collect();
                                *repo_cache.lock().unwrap() = entries;
                                ui.set_status_message(SharedString::from(format!("Loaded all {} extensions!", total)));
                                ui.set_available_extensions(ModelRc::new(VecModel::from(ui_exts)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Repo error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let repo_cache = repo_cache.clone();
        let ipk = installed_pkgs_cache.clone();
        ui.on_filter_repo(move |filter_text| {
            let q = filter_text.to_lowercase();
            let entries = repo_cache.lock().unwrap().clone();
            let installed_set = ipk.lock().unwrap().clone();
            let filtered: Vec<UiExtension> = entries
                .iter()
                .filter(|e| q.is_empty() || e.name.to_lowercase().contains(&q) || e.lang.to_lowercase().contains(&q) || e.pkg.to_lowercase().contains(&q))
                .map(|e| UiExtension {
                    installed: installed_set.contains(&e.pkg),
                    apk_url: e.apk.clone().into(),
                    pkg: e.pkg.clone().into(),
                    name: e.name.clone().into(),
                    lang: e.lang.clone().into(),
                    version: e.version.clone().into(),
                })
                .collect();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_available_extensions(ModelRc::new(VecModel::from(filtered)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let lsc = live_sources_cache.clone();
        let ipk = installed_pkgs_cache.clone();
        ui.on_install_extension(move |pkg, name, _v, _l, _a| {
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let rt_sync = rt.clone();
            let lsc = lsc.clone();
            let ipk = ipk.clone();
            let pkg_s = pkg.to_string();
            let name_s = name.to_string();

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from(format!("Installing '{}'...", name_s)));
            }
            rt.spawn(async move {
                let res = ext_mgr.install_extension_via_runtime(&pkg_s).await;
                if res.is_ok() {
                    sync_live_runtime_state(ui_weak.clone(), ext_mgr.clone(), rt_sync, lsc, ipk);
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(_) => {
                                let model = ui.get_available_extensions();
                                for row in 0..model.row_count() {
                                    if let Some(mut item) = model.row_data(row) {
                                        if item.pkg.as_str() == pkg_s {
                                            item.installed = true;
                                            model.set_row_data(row, item);
                                            break;
                                        }
                                    }
                                }
                                ui.set_status_message(SharedString::from(format!("Installed '{}' — ready in Manga Browse & Reader!", name_s)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Install failed: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let lsc = live_sources_cache.clone();
        let ipk = installed_pkgs_cache.clone();
        ui.on_uninstall_extension(move |pkg| {
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let rt_sync = rt.clone();
            let lsc = lsc.clone();
            let ipk = ipk.clone();
            let pkg_s = pkg.to_string();
            rt.spawn(async move {
                let _ = ext_mgr.uninstall_extension_via_runtime(&pkg_s).await;
                sync_live_runtime_state(ui_weak.clone(), ext_mgr, rt_sync, lsc, ipk);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_status_message(SharedString::from(format!("Uninstalled {}", pkg_s)));
                    }
                });
            });
        });
    }

    // Continue Watching: Stremio-style Open Episode & Show LAST USED Stream!
    {
        let ui_weak = ui.as_weak();
        let player = player.clone();
        let db = db.clone();
        let prev_tab = prev_tab.clone();
        ui.on_open_history_entry(move |media_key, media_type, title, ep_label| {
            if let Some(ui) = ui_weak.upgrade() {
                let key_s = media_key.to_string();
                let mtype_s = media_type.to_string();
                let title_s = title.to_string();
                let ep_s = ep_label.to_string();

                if mtype_s == "local" {
                    *prev_tab.lock().unwrap() = 3;
                    let start_pos = db.lock().unwrap().get_watch_progress(&key_s)
                        .map(|(p, d)| if p + 15.0 < d { p } else { 0.0 })
                        .unwrap_or(0.0);
                    ui.set_active_tab(2);
                    ui.set_current_media_path(SharedString::from(key_s.clone()));
                    ui.set_current_media_title(SharedString::from(title_s.clone()));
                    ui.set_is_buffering(true);
                    if let Some(p) = player.as_ref() {
                        p.play(&key_s, key_s.clone(), title_s, ep_s, start_pos, Vec::new());
                        ui.set_is_playing(true);
                    }
                } else if mtype_s == "series" {
                    // Jump straight to Video Addons -> that exact Episode with LAST USED stream highlighted!
                    ui.set_active_tab(3);
                    ui.set_movies_subtab(0);
                    ui.set_active_video_title(SharedString::from(title_s));
                    ui.set_active_video_media_type(SharedString::from("series"));
                    ui.invoke_select_video_episode(SharedString::from(key_s), SharedString::from(ep_s));
                } else {
                    ui.set_active_tab(3);
                    ui.set_movies_subtab(0);
                    ui.invoke_load_video_streams(SharedString::from(key_s), SharedString::from(title_s));
                }
            }
        });
    }

    // Mark Episode Watched toggle
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_toggle_episode_watched(move |ep_id, ep_label| {
            let id_s = ep_id.to_string();
            let lbl_s = ep_label.to_string();
            let guard = db.lock().unwrap();
            let next = !guard.is_key_watched(&id_s);
            let show = ui_weak.upgrade().map(|u| u.get_active_video_title().to_string()).unwrap_or_default();
            let _ = guard.set_watch_status_manual(&id_s, "series", &show, &lbl_s, next);
            if let Some(ui) = ui_weak.upgrade() {
                let model = ui.get_video_episodes();
                for row in 0..model.row_count() {
                    if let Some(mut item) = model.row_data(row) {
                        if item.id.as_str() == id_s {
                            item.is_watched = next;
                            model.set_row_data(row, item);
                            break;
                        }
                    }
                }
                refresh_watch_history_ui(&ui, &guard);
                ui.set_status_message(SharedString::from(if next { format!("Marked {} as Watched ✓", lbl_s) } else { format!("Unmarked {}", lbl_s) }));
            }
        });
    }

    // Mark Library / Search item as Played / Watched / Heard / Read
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let lib_cache = lib_cache.clone();
        let search_cache = last_search_cache.clone();
        ui.on_toggle_media_completion(move |item_id, verb| {
            let id_s = item_id.to_string();
            let verb_s = verb.to_string();
            let title = lib_cache.lock().unwrap().iter().find(|i| i.id == id_s).map(|i| i.title.clone())
                .or_else(|| search_cache.lock().unwrap().iter().find(|i| i.id == id_s).map(|i| i.title.clone()))
                .unwrap_or_default();
            let target_badge = format!("✓ {}", verb_s);
            let guard = db.lock().unwrap();
            if let Some(ui) = ui_weak.upgrade() {
                let model = ui.get_library_items();
                let mut new_status = target_badge.clone();
                for row in 0..model.row_count() {
                    if let Some(mut item) = model.row_data(row) {
                        if item.id.as_str() == id_s {
                            new_status = if item.user_status.as_str() == target_badge { String::new() } else { target_badge.clone() };
                            item.user_status = SharedString::from(new_status.clone());
                            model.set_row_data(row, item);
                            break;
                        }
                    }
                }
                let _ = guard.set_media_completion(&id_s, &title, &new_status);
                ui.set_status_message(SharedString::from(if new_status.is_empty() {
                    format!("Cleared status for '{}'", title)
                } else {
                    format!("Marked '{}' as {}", title, new_status)
                }));
            }
        });
    }

    // Manga Prev Chapter + Mihon-style Chapter Sort / Unread Filter / Mark All Read
    {
        let ui_weak = ui.as_weak();
        let ch_cache = source_chapter_cache.clone();
        let active_ch = active_chapter_id.clone();
        ui.on_reader_prev_chapter(move || {
            let cur_id = active_ch.lock().unwrap().clone();
            let chs = ch_cache.lock().unwrap().clone();
            if let Some(pos) = chs.iter().position(|c| c.id == cur_id) {
                if let Some(prev_ch) = chs.get(pos + 1) {
                    let prev_id = prev_ch.id.clone();
                    let prev_num = prev_ch.chapter_num.clone();
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_status_message(SharedString::from(format!("Opening previous Chapter {}...", prev_num)));
                        ui.invoke_open_chapter(SharedString::from(prev_id));
                    }
                    return;
                }
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from("Already on the first available chapter!"));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ch_cache = source_chapter_cache.clone();
        let db = db.clone();
        ui.on_toggle_chapter_sort(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_chapters_ascending(!ui.get_chapters_ascending());
                let chs = ch_cache.lock().unwrap().clone();
                render_chapters_to_ui(&ui, &chs, &db.lock().unwrap());
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ch_cache = source_chapter_cache.clone();
        let db = db.clone();
        ui.on_toggle_chapter_unread_filter(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_chapters_unread_only(!ui.get_chapters_unread_only());
                let chs = ch_cache.lock().unwrap().clone();
                render_chapters_to_ui(&ui, &chs, &db.lock().unwrap());
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ch_cache = source_chapter_cache.clone();
        let db = db.clone();
        ui.on_mark_all_chapters_read(move || {
            let chs = ch_cache.lock().unwrap().clone();
            if chs.is_empty() { return; }
            let guard = db.lock().unwrap();
            for c in &chs {
                let _ = guard.mark_chapter_read(&c.id, c.manga_id, &c.chapter_num, 0);
            }
            if let Some(ui) = ui_weak.upgrade() {
                render_chapters_to_ui(&ui, &chs, &guard);
                ui.set_status_message(SharedString::from(format!("Marked all {} chapters as Read ✓", chs.len())));
            }
        });
    }

    // Manga Auto-Next Chapter (finds the next chapter in ascending order and opens it immediately!)
    {
        let ui_weak = ui.as_weak();
        let ch_cache = source_chapter_cache.clone();
        let active_ch = active_chapter_id.clone();
        ui.on_reader_next_chapter(move || {
            let cur_id = active_ch.lock().unwrap().clone();
            let chs = ch_cache.lock().unwrap().clone();
            // Suwayomi returns chapters newest-first (descending), so index - 1 is the next chapter!
            if let Some(pos) = chs.iter().position(|c| c.id == cur_id) {
                let next_opt = if pos > 0 { chs.get(pos - 1) } else { None };
                if let Some(next_ch) = next_opt {
                    let next_id = next_ch.id.clone();
                    let next_num = next_ch.chapter_num.clone();
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_status_message(SharedString::from(format!("Advancing to Chapter {}...", next_num)));
                        ui.invoke_open_chapter(SharedString::from(next_id));
                    }
                    return;
                }
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from("You've reached the latest available chapter!"));
            }
        });
    }

    // Resume Manga from My Ext. Library directly to exact last chapter!
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        let ext_lib_cache = ext_lib_cache.clone();
        let ch_cache = source_chapter_cache.clone();
        let pending_res = pending_reader_resume.clone();
        ui.on_resume_ext_manga(move |manga_id_str, title| {
            let mid_opt = ext_lib_cache.lock().unwrap().iter().find(|m| m.id == manga_id_str.as_str()).map(|m| m.manga_id);
            let Some(mid) = mid_opt else { return; };
            let resume_opt = db.lock().unwrap().get_manga_resume(mid);
            if let Some(ref r) = resume_opt {
                *pending_res.lock().unwrap() = Some((r.last_page, r.scroll_y));
            }
            let ui_weak = ui_weak.clone();
            let ext_mgr = ext_mgr.clone();
            let ch_cache = ch_cache.clone();
            let title_s = title.to_string();

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_tab(6);
                ui.set_manga_subtab(0);
                ui.set_active_manga_title(SharedString::from(title_s));
                ui.set_status_message(SharedString::from("Resuming your last chapter..."));
            }
            rt.spawn(async move {
                if let Ok(chs) = ext_mgr.fetch_chapters(mid).await {
                    let target_ch_id = resume_opt
                        .as_ref()
                        .map(|r| r.chapter_id.clone())
                        .or_else(|| chs.last().map(|c| c.id.clone()));
                    *ch_cache.lock().unwrap() = chs;
                    if let Some(cid) = target_ch_id {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.invoke_open_chapter(SharedString::from(cid));
                            }
                        });
                    }
                }
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_remove_history_item(move |media_key| {
            let guard = db.lock().unwrap();
            let _ = guard.remove_watch_history(media_key.as_str());
            if let Some(ui) = ui_weak.upgrade() {
                refresh_watch_history_ui(&ui, &guard);
                ui.set_status_message(SharedString::from("Removed from Continue Watching"));
            }
        });
    }

    // 9. Settings
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_apply_theme(move |theme| {
            let t = theme.to_string();
            let _ = db.lock().unwrap().set_setting("theme", &t);
            if let Some(ui) = ui_weak.upgrade() {
                set_ui_theme(&ui, &t);
                ui.set_status_message(SharedString::from(format!("Theme switched to {}", t)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let ext_mgr = ext_mgr.clone();
        ui.on_save_suwayomi_url(move |url| {
            let u = url.trim().to_string();
            let _ = db.lock().unwrap().set_setting("suwayomi_url", &u);
            ext_mgr.set_suwayomi_url(u.clone());
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from(format!("APK Runtime URL saved: {}", u)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let player = player.clone();
        ui.on_set_max_video_height(move |max_h| {
            let _ = db.lock().unwrap().set_setting("max_video_height", &max_h.to_string());
            if let Some(p) = player.as_ref() {
                p.set_max_video_height(max_h);
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_max_video_height(max_h);
                let label = if max_h == 0 {
                    "Stream quality set to Native (Unlimited 4K/8K)".to_string()
                } else {
                    format!("Stream quality capped at {}p (GPU downscale + lower RAM cache active)", max_h)
                };
                ui.set_status_message(SharedString::from(label));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let trackers = trackers.clone();
        let ext_mgr = ext_mgr.clone();
        let music_mgr_px = music_mgr.clone();
        let player = player.clone();
        let rt = rt.clone();
        ui.on_save_proxy_settings(move |enabled, url| {
            let url_s = url.trim().to_string();
            let active = enabled && !url_s.is_empty();
            let _ = db.lock().unwrap().set_setting("proxy_enabled", if active { "1" } else { "0" });
            let _ = db.lock().unwrap().set_setting("proxy_url", &url_s);

            let t_res = trackers.set_proxy(active, &url_s);
            let e_res = ext_mgr.set_proxy(active, &url_s);
            let _ = music_mgr_px.set_proxy(active, &url_s);
            if let Some(p) = player.as_ref() {
                p.set_proxy(active, &url_s);
            }

            let ext_bg = ext_mgr.clone();
            let url_bg = url_s.clone();
            rt.spawn(async move {
                ext_bg.sync_suwayomi_proxy(active, &url_bg).await;
            });

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_proxy_enabled(active);
                match (t_res, e_res) {
                    (Ok(_), Ok(_)) => {
                        let msg = if active {
                            format!("Proxy ENABLED: {} (applied to Search, Addons, Player & Suwayomi)", url_s)
                        } else if enabled && url_s.is_empty() {
                            "Proxy OFF — enter a proxy URL (e.g. http://host:port or socks5h://host:port) first".into()
                        } else {
                            "Proxy DISABLED (Direct connection active)".into()
                        };
                        ui.set_status_message(SharedString::from(msg));
                    }
                    (Err(e), _) | (_, Err(e)) => {
                        ui.set_proxy_enabled(false);
                        ui.set_status_message(SharedString::from(format!("Invalid proxy URL: {}", e)));
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ext_mgr = ext_mgr.clone();
        ui.on_clear_page_cache(move || {
            let removed = ext_mgr.clear_page_cache().unwrap_or(0);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_cache_size_text(SharedString::from(format!("{:.1} MB", ext_mgr.page_cache_size_mb())));
                ui.set_status_message(SharedString::from(format!("Cleared {} cached manga pages", removed)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_install_desktop_entry(move || {
            if let Some(ui) = ui_weak.upgrade() {
                match install_linux_desktop_assets() {
                    Ok(path) => ui.set_status_message(SharedString::from(format!("Installed desktop shortcut & Wayland icon: {}", path.display()))),
                    Err(e) => ui.set_status_message(SharedString::from(format!("Desktop install failed: {}", e))),
                }
            }
        });
    }


    // =========================================================
    // v1.6: Default Media Player Registration (Dolphin / XDG)
    // =========================================================
    {
        let ui_weak = ui.as_weak();
        ui.on_set_default_media_handler(move |cat| {
            if let Some(ui) = ui_weak.upgrade() {
                match register_default_media_handler(cat.as_str()) {
                    Ok(msg) => ui.set_status_message(SharedString::from(msg)),
                    Err(e) => ui.set_status_message(SharedString::from(format!("Failed setting default handler: {}", e))),
                }
            }
        });
    }

    // =========================================================
    // v1.6: Full App Configuration Backup & Restore (.ombackup)
    // =========================================================
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let ext_mgr = ext_mgr.clone();
        let rt = rt.clone();
        ui.on_export_full_backup(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_file_name("omnimedia_full_backup.ombackup")
                .add_filter("OmniMedia Full Backup", &["ombackup"])
                .save_file()
            else { return; };

            let ui_weak = ui_weak.clone();
            let db = db.clone();
            let ext_mgr = ext_mgr.clone();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from("Exporting full OmniMedia backup (.ombackup)..."));
            }
            rt.spawn(async move {
                let repos = ext_mgr.list_suwayomi_repos().await;
                let installed_pkgs: Vec<String> = ext_mgr
                    .list_installed_from_runtime()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|e| e.pkg)
                    .collect();
                let res = {
                    let guard = db.lock().unwrap();
                    backup::build_backup_snapshot(&guard, repos, installed_pkgs)
                        .and_then(|snap| backup::export_ombackup(&path, &snap).map(|_| snap))
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        match res {
                            Ok(snap) => ui.set_status_message(SharedString::from(format!(
                                "Exported full backup ({} lists, {} video addons, {} manga exts) to {}",
                                snap.custom_lists.len(),
                                snap.video_addons.len(),
                                snap.suwayomi_installed_pkgs.len(),
                                path.display()
                            ))),
                            Err(e) => ui.set_status_message(SharedString::from(format!("Backup export failed: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let ext_mgr = ext_mgr.clone();
        let trackers = trackers.clone();
        let music_mgr = music_mgr.clone();
        let player = player.clone();
        let rt = rt.clone();
        let lsc = live_sources_cache.clone();
        let ipk = installed_pkgs_cache.clone();
        let elc = ext_lib_cache.clone();
        let cover_cache = cover_bytes_cache.clone();
        let lib_cache = lib_cache.clone();

        ui.on_import_full_backup(move || {
            let Some(path) = rfd::FileDialog::new()
                .add_filter("OmniMedia Full Backup", &["ombackup"])
                .pick_file()
            else { return; };

            let snap = match backup::import_ombackup(&path) {
                Ok(s) => s,
                Err(e) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_status_message(SharedString::from(format!("Backup restore failed: {}", e)));
                    }
                    return;
                }
            };

            {
                let guard = db.lock().unwrap();
                let _ = backup::apply_backup_to_db(&guard, &snap);
                if let Some(ui) = ui_weak.upgrade() {
                    if let Some(t) = guard.get_setting("theme") { set_ui_theme(&ui, &t); }
                    if let Some(mh) = guard.get_setting("max_video_height").and_then(|s| s.parse::<i32>().ok()) {
                        ui.set_max_video_height(mh);
                        if let Some(p) = player.as_ref() { p.set_max_video_height(mh); }
                    }
                    let px_on = guard.get_setting("proxy_enabled").map(|v| v == "1").unwrap_or(false);
                    let px_url = guard.get_setting("proxy_url").unwrap_or_default();
                    ui.set_proxy_enabled(px_on);
                    ui.set_proxy_url(SharedString::from(px_url.clone()));
                    let _ = trackers.set_proxy(px_on, &px_url);
                    let _ = ext_mgr.set_proxy(px_on, &px_url);
                    let _ = music_mgr.set_proxy(px_on, &px_url);
                    if let Some(p) = player.as_ref() { p.set_proxy(px_on, &px_url); }

                    if let Some(cid) = guard.get_setting("spotify_client_id") { ui.set_spotify_client_id(SharedString::from(cid)); }
                    if guard.get_setting("spotify_access_token").map(|t| !t.is_empty()).unwrap_or(false) {
                        ui.set_spotify_connected(true);
                        ui.set_spotify_user_label(SharedString::from(guard.get_setting("spotify_user").unwrap_or_else(|| "Spotify Restored ✓".into())));
                    }
                    if let Some(dev) = guard.get_setting("apple_dev_token") { ui.set_apple_dev_token(SharedString::from(dev)); }
                    if let Some(usr) = guard.get_setting("apple_user_token") {
                        ui.set_apple_user_token(SharedString::from(usr.clone()));
                        ui.set_apple_connected(!usr.is_empty());
                    }
                    if let Ok(lists) = guard.get_lists() {
                        ui.set_custom_lists(ModelRc::new(VecModel::from(lists.into_iter().map(SharedString::from).collect::<Vec<_>>())));
                    }
                    refresh_video_addons_ui(&ui, &guard);
                    refresh_watch_history_ui(&ui, &guard);
                    ui.set_status_message(SharedString::from("Restored database & settings — reinstalling backed-up manga repos/extensions..."));
                }
            }

            load_library_list(ui_weak.clone(), db.clone(), trackers.clone(), rt.clone(), cover_cache.clone(), lib_cache.clone(), "Favorites".into());
            refresh_ext_library(ui_weak.clone(), db.clone(), ext_mgr.clone(), rt.clone(), elc.clone());

            // Re-register backed-up Suwayomi repos & reinstall backed-up manga extensions automatically!
            let ui_bg = ui_weak.clone();
            let ext_bg = ext_mgr.clone();
            let rt_sync = rt.clone();
            let lsc_bg = lsc.clone();
            let ipk_bg = ipk.clone();
            let repos = snap.suwayomi_repos;
            let pkgs = snap.suwayomi_installed_pkgs;
            rt.spawn(async move {
                for r in &repos {
                    let _ = ext_bg.register_and_fetch_repo(r).await;
                }
                for pkg in &pkgs {
                    let _ = ext_bg.install_extension_via_runtime(pkg).await;
                }
                sync_live_runtime_state(ui_bg.clone(), ext_bg, rt_sync, lsc_bg, ipk_bg);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_bg.upgrade() {
                        ui.set_status_message(SharedString::from(format!(
                            "Full restore complete! Re-synced {} manga repos & {} extensions.",
                            repos.len(),
                            pkgs.len()
                        )));
                    }
                });
            });
        });
    }

    // =========================================================
    // v1.7: UNIFIED MUSIC HUB (Spotify 2026 API • Apple Music • Local Music)
    // All playback uses OmniMedia's SINGLE existing `libmpv` player!
    // =========================================================
    fn set_music_tracks_ui(ui: &MainWindow, tracks: &[MusicTrack], view_name: &str) {
        let dl_dir_s = ui.get_music_download_dir().to_string();
        let dl_stems = MusicManager::collect_downloaded_stems(std::path::Path::new(&dl_dir_s));
        let ui_t: Vec<UiMusicTrack> = tracks
            .iter()
            .map(|t| {
                let is_dl = if t.provider == "Downloaded" {
                    true
                } else if t.provider == "Spotify" || t.provider == "Apple Music" {
                    let stem = MusicManager::sanitized_song_stem(&t.artist, &t.title).to_lowercase();
                    dl_stems.contains(&stem)
                } else {
                    false
                };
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
                }
            })
            .collect();
        ui.set_music_active_view(SharedString::from(view_name));
        ui.set_music_tracks(ModelRc::new(VecModel::from(ui_t)));
    }

    fn refresh_local_music_sidebar_ui(ui: &MainWindow, db: &Database) {
        let folders = db.list_local_music_folders().unwrap_or_default();
        let playlists = db.list_local_music_playlists().unwrap_or_default();
        let mut items: Vec<UiMusicPlaylist> = Vec::new();
        for f in &folders {
            items.push(UiMusicPlaylist {
                id: f.folder_path.clone().into(),
                name: f.name.clone().into(),
                track_count: "Folder Playlist".into(),
                kind: "folder".into(),
            });
        }
        let mut pl_names: Vec<SharedString> = Vec::new();
        for (pname, cnt) in &playlists {
            pl_names.push(SharedString::from(pname.clone()));
            items.push(UiMusicPlaylist {
                id: pname.clone().into(),
                name: pname.clone().into(),
                track_count: format!("{} tracks", cnt).into(),
                kind: "local_playlist".into(),
            });
        }
        if pl_names.is_empty() {
            pl_names.push(SharedString::from("(Create a Local Playlist first)"));
        }
        let cur_target = ui.get_target_local_playlist().to_string();
        if !pl_names.iter().any(|n| n.as_str() == cur_target) {
            ui.set_target_local_playlist(pl_names[0].clone());
        }
        ui.set_local_playlist_names(ModelRc::new(VecModel::from(pl_names)));
        ui.set_music_playlists(ModelRc::new(VecModel::from(items)));
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_copy_redirect_uri(move || {
            let copied = copy_to_clipboard(SPOTIFY_REDIRECT_URI);
            if let Some(ui) = ui_weak.upgrade() {
                if copied {
                    ui.set_status_message(SharedString::from(format!("Copied Redirect URI to clipboard: {}", SPOTIFY_REDIRECT_URI)));
                } else {
                    ui.set_status_message(SharedString::from(format!("Select & Ctrl+C Redirect URI: {}", SPOTIFY_REDIRECT_URI)));
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_set_web_audio_quality(move |q| {
            let qs = q.to_string();
            let _ = db.lock().unwrap().set_setting("web_audio_quality", &qs);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from(format!("Web streaming quality set to: {} (local files always play native)", qs)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let mt_cache = music_tracks_cache.clone();
        ui.on_switch_music_subtab(move |tab_idx| {
            if let Some(ui) = ui_weak.upgrade() {
                // Immediately clear tracks from the previous tab so Spotify songs NEVER leak into Local/Apple!
                ui.set_music_search_query(SharedString::from(""));
                ui.set_music_tracks(ModelRc::new(VecModel::from(Vec::<UiMusicTrack>::new())));
                mt_cache.lock().unwrap().clear();

                if tab_idx == 2 {
                    let first_entry: Option<(String, String, String)> = {
                        let guard = db.lock().unwrap();
                        refresh_local_music_sidebar_ui(&ui, &guard);
                        if let Some(f) = guard.list_local_music_folders().unwrap_or_default().into_iter().next() {
                            Some((f.folder_path, f.name, "folder".into()))
                        } else if let Some((pname, _)) = guard.list_local_music_playlists().unwrap_or_default().into_iter().next() {
                            Some((pname.clone(), pname, "local_playlist".into()))
                        } else {
                            None
                        }
                    };
                    ui.set_music_active_view(SharedString::from("Local Music"));
                    if let Some((id, name, kind)) = first_entry {
                        ui.invoke_open_music_playlist(SharedString::from(id), SharedString::from(name), SharedString::from(kind));
                    }
                } else if tab_idx == 3 {
                    ui.invoke_refresh_downloaded_music();
                } else if tab_idx == 0 && ui.get_spotify_connected() {
                    ui.invoke_spotify_load_library();
                } else if tab_idx == 1 && ui.get_apple_connected() {
                    ui.invoke_apple_load_library();
                } else {
                    ui.set_music_playlists(ModelRc::new(VecModel::from(Vec::<UiMusicPlaylist>::new())));
                    ui.set_music_active_view(SharedString::from(if tab_idx == 0 { "Spotify" } else { "Apple Music" }));
                }
            }
        });
    }

    // Spotify OAuth2 PKCE Login (DEADLOCK-FREE!)
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        ui.on_spotify_pkce_login(move |client_id| {
            let cid = client_id.trim().to_string();
            {
                let _ = db.lock().unwrap().set_setting("spotify_client_id", &cid);
            }
            let ui_w = ui_weak.clone();
            let db_c = db.clone();
            let mm = music_mgr.clone();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from("Opening browser for Spotify PKCE login (listening on 127.0.0.1:8888)..."));
            }
            rt.spawn(async move {
                let res = mm.spotify_pkce_login(&cid).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(tok) => {
                                {
                                    let g = db_c.lock().unwrap();
                                    let _ = g.set_setting("spotify_access_token", &tok.access_token);
                                    let _ = g.set_setting("spotify_refresh_token", &tok.refresh_token);
                                    let _ = g.set_setting("spotify_user", &tok.display_name);
                                }
                                ui.set_spotify_connected(true);
                                ui.set_spotify_user_label(SharedString::from(format!("{} ✓", tok.display_name)));
                                ui.set_status_message(SharedString::from(format!("Logged into Spotify as {}!", tok.display_name)));
                                ui.invoke_spotify_load_library();
                                ui.invoke_spotify_refresh_devices();
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Spotify login error: {}", e))),
                        }
                    }
                });
            });
        });
    }

    // Spotify Token Login (DEADLOCK-FREE!)
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        ui.on_spotify_token_login(move |token| {
            let tok = token.trim().to_string();
            if tok.is_empty() { return; }
            let ui_w = ui_weak.clone();
            let db_c = db.clone();
            let mm = music_mgr.clone();
            rt.spawn(async move {
                let res = mm.spotify_me_name(&tok).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(name) => {
                                {
                                    let g = db_c.lock().unwrap();
                                    let _ = g.set_setting("spotify_access_token", &tok);
                                    let _ = g.set_setting("spotify_user", &name);
                                }
                                ui.set_spotify_connected(true);
                                ui.set_spotify_user_label(SharedString::from(format!("{} ✓", name)));
                                ui.set_spotify_token_input(SharedString::from(""));
                                ui.invoke_spotify_load_library();
                                ui.invoke_spotify_refresh_devices();
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Invalid Spotify token: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_spotify_logout(move || {
            {
                let g = db.lock().unwrap();
                let _ = g.set_setting("spotify_access_token", "");
                let _ = g.set_setting("spotify_refresh_token", "");
                let _ = g.set_setting("spotify_user", "");
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_spotify_connected(false);
                ui.set_spotify_user_label(SharedString::from("Not logged in"));
                ui.set_music_playlists(ModelRc::new(VecModel::from(Vec::<UiMusicPlaylist>::new())));
                ui.set_music_tracks(ModelRc::new(VecModel::from(Vec::<UiMusicTrack>::new())));
                ui.set_status_message(SharedString::from("Logged out of Spotify"));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        let mt_cache = music_tracks_cache.clone();
        ui.on_spotify_load_library(move || {
            let (mut tok, rtok, cid) = {
                let g = db.lock().unwrap();
                (
                    g.get_setting("spotify_access_token").unwrap_or_default(),
                    g.get_setting("spotify_refresh_token").unwrap_or_default(),
                    g.get_setting("spotify_client_id").unwrap_or_default(),
                )
            };
            if tok.is_empty() { return; }
            let ui_w = ui_weak.clone();
            let db_c = db.clone();
            let mm = music_mgr.clone();
            let mtc = mt_cache.clone();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from("Loading Spotify Liked Songs & Playlists..."));
            }
            rt.spawn(async move {
                let mut liked = mm.spotify_liked_songs(&tok).await;
                if liked.is_err() && !rtok.is_empty() && !cid.is_empty() {
                    if let Ok(refreshed) = mm.spotify_refresh_token(&cid, &rtok).await {
                        tok = refreshed.access_token.clone();
                        {
                            let g = db_c.lock().unwrap();
                            let _ = g.set_setting("spotify_access_token", &refreshed.access_token);
                            let _ = g.set_setting("spotify_refresh_token", &refreshed.refresh_token);
                        }
                        liked = mm.spotify_liked_songs(&tok).await;
                    }
                }
                let playlists = mm.spotify_playlists(&tok).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        if ui.get_music_subtab() != 0 { return; }
                        let ui_pl: Vec<UiMusicPlaylist> = playlists.into_iter().map(|p| UiMusicPlaylist {
                            id: p.id.into(),
                            name: p.name.into(),
                            track_count: p.track_count.into(),
                            kind: "spotify".into(),
                        }).collect();
                        ui.set_music_playlists(ModelRc::new(VecModel::from(ui_pl)));
                        match liked {
                            Ok(tracks) => {
                                let cnt = tracks.len();
                                set_music_tracks_ui(&ui, &tracks, "Spotify Liked Songs");
                                *mtc.lock().unwrap() = tracks;
                                ui.set_status_message(SharedString::from(format!("Loaded {} Spotify liked tracks", cnt)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        let dev_cache = spotify_devices_cache.clone();
        ui.on_spotify_refresh_devices(move || {
            let tok = db.lock().unwrap().get_setting("spotify_access_token").unwrap_or_default();
            if tok.is_empty() { return; }
            let ui_w = ui_weak.clone();
            let mm = music_mgr.clone();
            let dc = dev_cache.clone();
            rt.spawn(async move {
                let devs = mm.spotify_devices(&tok).await.unwrap_or_default();
                *dc.lock().unwrap() = devs.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        let mut names: Vec<SharedString> = vec![SharedString::from("🌐 In-App Web Stream (No App Needed)")];
                        for d in &devs {
                            names.push(SharedString::from(format!("🔊 {} ({})", d.name, d.device_type)));
                        }
                        let cur = ui.get_selected_spotify_device().to_string();
                        ui.set_spotify_device_names(ModelRc::new(VecModel::from(names.clone())));
                        if !names.iter().any(|n| n.as_str() == cur) {
                            ui.set_selected_spotify_device(names[0].clone());
                        }
                        ui.set_status_message(SharedString::from(format!("In-App Web Stream ready + {} Spotify Connect device(s)", devs.len())));
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        let mt_cache = music_tracks_cache.clone();
        ui.on_spotify_search(move |query| {
            let q = query.trim().to_string();
            if q.is_empty() {
                if let Some(ui) = ui_weak.upgrade() { ui.invoke_spotify_load_library(); }
                return;
            }
            let (mut tok, rtok, cid) = {
                let g = db.lock().unwrap();
                (
                    g.get_setting("spotify_access_token").unwrap_or_default(),
                    g.get_setting("spotify_refresh_token").unwrap_or_default(),
                    g.get_setting("spotify_client_id").unwrap_or_default(),
                )
            };
            if tok.is_empty() {
                if let Some(ui) = ui_weak.upgrade() { ui.set_status_message(SharedString::from("Log into Spotify first to search")); }
                return;
            }
            let ui_w = ui_weak.clone();
            let db_c = db.clone();
            let mm = music_mgr.clone();
            let mtc = mt_cache.clone();
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(format!("Searching Spotify for '{}'...", q)));
            }
            rt.spawn(async move {
                let mut res = mm.spotify_search(&tok, &q).await;
                if res.is_err() && !rtok.is_empty() && !cid.is_empty() {
                    if let Ok(refreshed) = mm.spotify_refresh_token(&cid, &rtok).await {
                        tok = refreshed.access_token.clone();
                        {
                            let g = db_c.lock().unwrap();
                            let _ = g.set_setting("spotify_access_token", &refreshed.access_token);
                            let _ = g.set_setting("spotify_refresh_token", &refreshed.refresh_token);
                        }
                        res = mm.spotify_search(&tok, &q).await;
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        if ui.get_music_subtab() != 0 { return; }
                        match res {
                            Ok(tracks) => {
                                let cnt = tracks.len();
                                set_music_tracks_ui(&ui, &tracks, &format!("Spotify Search: '{}'", q));
                                *mtc.lock().unwrap() = tracks;
                                ui.set_status_message(SharedString::from(format!("Found {} Spotify tracks for '{}'", cnt, q)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });
            });
        });
    }

    // Apple Music Callbacks (DEADLOCK-FREE!)
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_apple_connect(move |dev, usr, sf| {
            let dev_s = dev.trim().to_string();
            let usr_s = usr.trim().to_string();
            let sf_s = if sf.trim().is_empty() { "de".to_string() } else { sf.trim().to_string() };
            if dev_s.is_empty() {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_message(SharedString::from("Enter your Apple Music Developer Token (JWT) first"));
                }
                return;
            }
            {
                let g = db.lock().unwrap();
                let _ = g.set_setting("apple_dev_token", &dev_s);
                let _ = g.set_setting("apple_user_token", &usr_s);
                let _ = g.set_setting("apple_storefront", &sf_s);
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_apple_connected(true);
                ui.set_status_message(SharedString::from("Apple Music tokens saved — loading library..."));
                ui.invoke_apple_load_library();
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_apple_logout(move || {
            {
                let g = db.lock().unwrap();
                let _ = g.set_setting("apple_dev_token", "");
                let _ = g.set_setting("apple_user_token", "");
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_apple_connected(false);
                ui.set_apple_dev_token(SharedString::from(""));
                ui.set_apple_user_token(SharedString::from(""));
                ui.set_music_playlists(ModelRc::new(VecModel::from(Vec::<UiMusicPlaylist>::new())));
                ui.set_music_tracks(ModelRc::new(VecModel::from(Vec::<UiMusicTrack>::new())));
                ui.set_status_message(SharedString::from("Logged out of Apple Music"));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        let mt_cache = music_tracks_cache.clone();
        ui.on_apple_load_library(move || {
            let (dev, usr) = {
                let g = db.lock().unwrap();
                (
                    g.get_setting("apple_dev_token").unwrap_or_default(),
                    g.get_setting("apple_user_token").unwrap_or_default(),
                )
            };
            if dev.is_empty() || usr.is_empty() {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_message(SharedString::from("Apple Library requires both Developer Token & Media-User-Token"));
                }
                return;
            }
            let ui_w = ui_weak.clone();
            let mm = music_mgr.clone();
            let mtc = mt_cache.clone();
            rt.spawn(async move {
                let songs = mm.apple_library_songs(&dev, &usr).await;
                let pls = mm.apple_library_playlists(&dev, &usr).await.unwrap_or_default();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        let ui_pl: Vec<UiMusicPlaylist> = pls.into_iter().map(|p| UiMusicPlaylist {
                            id: p.id.into(),
                            name: p.name.into(),
                            track_count: p.track_count.into(),
                            kind: "apple".into(),
                        }).collect();
                        ui.set_music_playlists(ModelRc::new(VecModel::from(ui_pl)));
                        match songs {
                            Ok(tracks) => {
                                let cnt = tracks.len();
                                set_music_tracks_ui(&ui, &tracks, "Apple Music Library");
                                *mtc.lock().unwrap() = tracks;
                                ui.set_status_message(SharedString::from(format!("Loaded {} Apple Music library tracks", cnt)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        let mt_cache = music_tracks_cache.clone();
        ui.on_apple_search(move |query| {
            let (dev, usr, sf) = {
                let g = db.lock().unwrap();
                (
                    g.get_setting("apple_dev_token").unwrap_or_default(),
                    g.get_setting("apple_user_token").unwrap_or_default(),
                    g.get_setting("apple_storefront").unwrap_or_else(|| "de".into()),
                )
            };
            if dev.is_empty() {
                if let Some(ui) = ui_weak.upgrade() { ui.set_status_message(SharedString::from("Connect your Apple Music Developer Token first")); }
                return;
            }
            let q = query.to_string();
            let ui_w = ui_weak.clone();
            let mm = music_mgr.clone();
            let mtc = mt_cache.clone();
            rt.spawn(async move {
                let res = mm.apple_search(&dev, &usr, &sf, &q).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(tracks) => {
                                let cnt = tracks.len();
                                set_music_tracks_ui(&ui, &tracks, &format!("Apple Music: '{}'", q));
                                *mtc.lock().unwrap() = tracks;
                                ui.set_status_message(SharedString::from(format!("Found {} Apple Music tracks", cnt)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        ui.on_apple_open_web(move || {
            let _ = std::process::Command::new("xdg-open")
                .arg("https://music.apple.com")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        });
    }

    // Local Music Folders (Folder = Playlist) & Custom Local Playlists
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let mt_cache = music_tracks_cache.clone();
        ui.on_add_local_music_folder(move || {
            let Some(folder) = rfd::FileDialog::new().pick_folder() else { return; };
            let path_s = folder.to_string_lossy().to_string();
            let name = folder.file_name().and_then(|n| n.to_str()).unwrap_or("Music Folder").to_string();
            let tracks = MusicManager::scan_local_music_dir(&folder);
            let cnt = tracks.len();
            if let Some(ui) = ui_weak.upgrade() {
                let guard = db.lock().unwrap();
                let _ = guard.add_local_music_folder(&path_s, &name);
                refresh_local_music_sidebar_ui(&ui, &guard);
                set_music_tracks_ui(&ui, &tracks, &format!("📁 {}", name));
                ui.set_status_message(SharedString::from(format!("Added folder '{}' ({} native audio tracks)", name, cnt)));
            }
            *mt_cache.lock().unwrap() = tracks;
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_create_local_music_playlist(move |name| {
            let clean = name.trim().to_string();
            if clean.is_empty() { return; }
            if let Some(ui) = ui_weak.upgrade() {
                let guard = db.lock().unwrap();
                let _ = guard.create_local_music_playlist(&clean);
                refresh_local_music_sidebar_ui(&ui, &guard);
                ui.set_target_local_playlist(SharedString::from(clean.clone()));
                ui.set_new_local_playlist_name(SharedString::from(""));
                ui.set_status_message(SharedString::from(format!("Created local playlist '{}'", clean)));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_remove_local_music_item(move |id, kind| {
            let id_s = id.to_string();
            let kind_s = kind.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                let guard = db.lock().unwrap();
                if kind_s == "folder" {
                    let _ = guard.remove_local_music_folder(&id_s);
                } else {
                    let _ = guard.delete_local_music_playlist(&id_s);
                }
                refresh_local_music_sidebar_ui(&ui, &guard);
                ui.set_status_message(SharedString::from("Removed from Local Music"));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        ui.on_add_track_to_local_playlist(move |file_path, playlist_name| {
            let pl = playlist_name.trim().to_string();
            if pl.is_empty() || pl.starts_with("(Create") {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_message(SharedString::from("Create a custom local playlist first using '+ Create Playlist'"));
                }
                return;
            }
            if let Some(ui) = ui_weak.upgrade() {
                let guard = db.lock().unwrap();
                let _ = guard.add_track_to_local_playlist(&pl, file_path.as_str());
                refresh_local_music_sidebar_ui(&ui, &guard);
                ui.set_status_message(SharedString::from(format!("Added track to '{}'", pl)));
            }
        });
    }

    // Open ANY Playlist or Local Folder (Spotify 2026 `/items`, Apple Music, Folder, Custom Local Playlist)
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        let mt_cache = music_tracks_cache.clone();
        ui.on_open_music_playlist(move |pl_id, pl_name, kind| {
            let pid = pl_id.to_string();
            let pname = pl_name.to_string();
            let kind_s = kind.to_string();

            if kind_s == "folder" {
                let tracks = MusicManager::scan_local_music_dir(std::path::Path::new(&pid));
                let cnt = tracks.len();
                if let Some(ui) = ui_weak.upgrade() {
                    set_music_tracks_ui(&ui, &tracks, &format!("📁 {}", pname));
                    ui.set_status_message(SharedString::from(format!("Opened folder '{}' ({} tracks)", pname, cnt)));
                }
                *mt_cache.lock().unwrap() = tracks;
                return;
            }
            if kind_s == "local_playlist" {
                let paths = db.lock().unwrap().list_tracks_in_local_playlist(&pid).unwrap_or_default();
                let tracks: Vec<MusicTrack> = paths
                    .iter()
                    .filter_map(|p| MusicManager::track_from_local_path(std::path::Path::new(p)))
                    .collect();
                let cnt = tracks.len();
                if let Some(ui) = ui_weak.upgrade() {
                    set_music_tracks_ui(&ui, &tracks, &format!("🎵 {}", pname));
                    ui.set_status_message(SharedString::from(format!("Opened local playlist '{}' ({} tracks)", pname, cnt)));
                }
                *mt_cache.lock().unwrap() = tracks;
                return;
            }

            let ui_w = ui_weak.clone();
            let mm = music_mgr.clone();
            let mtc = mt_cache.clone();
            let (sp_tok, am_dev, am_usr) = {
                let g = db.lock().unwrap();
                (
                    g.get_setting("spotify_access_token").unwrap_or_default(),
                    g.get_setting("apple_dev_token").unwrap_or_default(),
                    g.get_setting("apple_user_token").unwrap_or_default(),
                )
            };
            if let Some(ui) = ui_w.upgrade() {
                ui.set_status_message(SharedString::from(format!("Loading '{}'...", pname)));
            }
            rt.spawn(async move {
                let res = if kind_s == "spotify" {
                    mm.spotify_playlist_tracks(&sp_tok, &pid).await
                } else {
                    mm.apple_playlist_tracks(&am_dev, &am_usr, &pid).await
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok(tracks) => {
                                let cnt = tracks.len();
                                set_music_tracks_ui(&ui, &tracks, &pname);
                                *mtc.lock().unwrap() = tracks;
                                ui.set_status_message(SharedString::from(format!("Loaded {} tracks from '{}'", cnt, pname)));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                        }
                    }
                });
            });
        });
    }

    // Play Music Track using OmniMedia's SINGLE unified `libmpv` player (or optional Spotify Connect)!
    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let music_mgr = music_mgr.clone();
        let player = player.clone();
        let rt = rt.clone();
        let mt_cache = music_tracks_cache.clone();
        let dev_cache = spotify_devices_cache.clone();
        let active_idx = active_music_index.clone();
        let mq_active = music_queue_active.clone();
        let mp_gen = music_play_gen.clone();
        let dl_dir_play = music_download_dir.clone();

        ui.on_play_music_track(move |track_id, provider| {
            let my_gen = mp_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let mp_gen_c = mp_gen.clone();

            let (idx_opt, tr_opt) = {
                let guard = mt_cache.lock().unwrap();
                let pos = guard.iter().position(|t| t.id == track_id.as_str());
                (pos, pos.and_then(|i| guard.get(i).cloned()))
            };
            let Some(track) = tr_opt else { return; };
            *active_idx.lock().unwrap() = idx_opt;
            mq_active.store(true, Ordering::SeqCst);

            let display_title = format!("{} — {}", track.artist, track.title);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_music_track_id(SharedString::from(track.id.clone()));
            }

            if provider.as_str() == "Local" || provider.as_str() == "Downloaded" {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_current_media_path(SharedString::from(track.uri_or_path.clone()));
                    ui.set_current_media_title(SharedString::from(display_title.clone()));
                    ui.set_has_video_frame(false);
                    ui.set_video_frame(Image::default());
                    if let Some(p) = player.as_ref() {
                        p.play_audio(&track.uri_or_path, track.uri_or_path.clone(), display_title, track.quality_badge.clone());
                        ui.set_is_playing(true);
                        ui.set_status_message(SharedString::from(format!("Playing native {} in OmniMedia Player: {}", track.quality_badge, track.title)));
                    }
                }
                return;
            }

            if provider.as_str() == "Spotify" {
                let selected_dev_label = ui_weak.upgrade().map(|u| u.get_selected_spotify_device().to_string()).unwrap_or_default();
                let chosen_dev_id = dev_cache.lock().unwrap().iter()
                    .find(|d| format!("🔊 {} ({})", d.name, d.device_type) == selected_dev_label)
                    .map(|d| d.id.clone());

                if let Some(did) = chosen_dev_id {
                    mq_active.store(false, Ordering::SeqCst);
                    let tok = db.lock().unwrap().get_setting("spotify_access_token").unwrap_or_default();
                    let mm = music_mgr.clone();
                    let ui_w = ui_weak.clone();
                    let uri = track.uri_or_path.clone();
                    let tname = track.title.clone();
                    rt.spawn(async move {
                        let res = mm.spotify_play_on_device(&tok, &uri, Some(&did)).await;
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_w.upgrade() {
                                match res {
                                    Ok(_) => ui.set_status_message(SharedString::from(format!("Playing '{}' on {}", tname, selected_dev_label))),
                                    Err(e) => ui.set_status_message(SharedString::from(format!("{}", e))),
                                }
                            }
                        });
                    });
                    return;
                }
            }

            // Instant Offline Hit: if this song is already in the user's Downloads folder, play it directly with 0 network!
            let dl_dir_now = dl_dir_play.lock().unwrap().clone();
            if let Some(dl_file) = MusicManager::find_downloaded_track(&dl_dir_now, &track.artist, &track.title) {
                let dl_path_s = dl_file.to_string_lossy().to_string();
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_current_media_path(SharedString::from(dl_path_s.clone()));
                    ui.set_current_media_title(SharedString::from(display_title.clone()));
                    ui.set_has_video_frame(false);
                    ui.set_video_frame(Image::default());
                    if let Some(p) = player.as_ref() {
                        p.play_audio(&dl_path_s, track.id.clone(), display_title, "Offline Download".into());
                        ui.set_is_playing(true);
                    }
                    ui.set_status_message(SharedString::from(format!("Playing downloaded file (offline): {}", track.title)));
                }
                return;
            }

            // IN-APP WEB AUDIO STREAMING (downloads audio track cleanly via yt-dlp -> libmpv, ZERO HTTP 403s!)
            let quality = ui_weak
                .upgrade()
                .map(|u| u.get_selected_web_audio_quality().to_string())
                .unwrap_or_else(|| "Lossless / Max".into());
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_current_media_title(SharedString::from(display_title.clone()));
                ui.set_status_message(SharedString::from(format!("Buffering '{}' ({})...", track.title, quality)));
            }

            let mm = music_mgr.clone();
            let p_arc = player.clone();
            let ui_w = ui_weak.clone();
            let artist = track.artist.clone();
            let title = track.title.clone();
            let key = track.id.clone();
            let prev_fallback = track.preview_url.clone();

            rt.spawn(async move {
                let resolved = mm.fetch_web_audio_file(&artist, &title, &quality).await;
                if mp_gen_c.load(Ordering::SeqCst) != my_gen { return; }
                let _ = slint::invoke_from_event_loop(move || {
                    if mp_gen_c.load(Ordering::SeqCst) != my_gen { return; }
                    if let Some(ui) = ui_w.upgrade() {
                        match resolved {
                            Ok(local_audio_path) => {
                                ui.set_current_media_path(SharedString::from(local_audio_path.clone()));
                                ui.set_has_video_frame(false);
                                ui.set_video_frame(Image::default());
                                if let Some(p) = p_arc.as_ref() {
                                    p.play_audio(&local_audio_path, key, display_title, format!("Web ({})", quality));
                                    ui.set_is_playing(true);
                                }
                                ui.set_status_message(SharedString::from(format!("Playing '{}' ({}) in OmniMedia Player", title, quality)));
                            }
                            Err(e) => {
                                if let Some(purl) = prev_fallback {
                                    if let Some(p) = p_arc.as_ref() {
                                        p.play_audio(&purl, key, display_title, "Preview".into());
                                        ui.set_is_playing(true);
                                    }
                                    ui.set_status_message(SharedString::from(format!("Web fetch error (playing preview): {}", e)));
                                } else {
                                    ui.set_is_playing(false);
                                    ui.set_status_message(SharedString::from(format!("{}", e)));
                                }
                            }
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let mt_cache = music_tracks_cache.clone();
        let active_idx = active_music_index.clone();
        ui.on_music_prev_track(move || {
            let next_tr = {
                let guard = mt_cache.lock().unwrap();
                let cur = active_idx.lock().unwrap().unwrap_or(0);
                if cur > 0 { guard.get(cur - 1).cloned() } else { guard.last().cloned() }
            };
            if let (Some(ui), Some(tr)) = (ui_weak.upgrade(), next_tr) {
                ui.invoke_play_music_track(SharedString::from(tr.id), SharedString::from(tr.provider));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let mt_cache = music_tracks_cache.clone();
        let active_idx = active_music_index.clone();
        ui.on_music_next_track(move || {
            let next_tr = {
                let guard = mt_cache.lock().unwrap();
                let cur = active_idx.lock().unwrap().unwrap_or(0);
                guard.get(cur + 1).cloned().or_else(|| guard.first().cloned())
            };
            if let (Some(ui), Some(tr)) = (ui_weak.upgrade(), next_tr) {
                ui.invoke_play_music_track(SharedString::from(tr.id), SharedString::from(tr.provider));
            }
        });
    }

    // Instant live filter for Local Music tracks
    {
        let ui_weak = ui.as_weak();
        let mt_cache = music_tracks_cache.clone();
        ui.on_filter_local_music(move |query| {
            let q = query.trim().to_lowercase();
            let all = mt_cache.lock().unwrap().clone();
            let filtered: Vec<MusicTrack> = if q.is_empty() {
                all
            } else {
                all.into_iter()
                    .filter(|t| t.title.to_lowercase().contains(&q) || t.artist.to_lowercase().contains(&q) || t.album.to_lowercase().contains(&q))
                    .collect()
            };
            if let Some(ui) = ui_weak.upgrade() {
                let ui_t: Vec<UiMusicTrack> = filtered.into_iter().map(|t| {
                    let is_dl = t.provider == "Downloaded";
                    UiMusicTrack {
                        id: t.id.into(),
                        title: t.title.into(),
                        artist: t.artist.into(),
                        album: t.album.into(),
                        duration_str: t.duration_str.into(),
                        quality_badge: t.quality_badge.into(),
                        provider: t.provider.into(),
                        uri_or_path: t.uri_or_path.into(),
                        is_downloaded: is_dl,
                    }
                }).collect();
                ui.set_music_tracks(ModelRc::new(VecModel::from(ui_t)));
            }
        });
    }

    // =========================================================
    // v1.9: Song Downloading (Cache -> Rename & Move to Downloads) & Downloaded Tab
    // =========================================================
    {
        let ui_weak = ui.as_weak();
        let music_mgr = music_mgr.clone();
        let rt = rt.clone();
        let mt_cache = music_tracks_cache.clone();
        let dl_dir_arc = music_download_dir.clone();
        ui.on_download_music_track(move |track_id| {
            let tr_opt = mt_cache.lock().unwrap().iter().find(|t| t.id == track_id.as_str()).cloned();
            let Some(track) = tr_opt else { return; };
            let dl_dir = dl_dir_arc.lock().unwrap().clone();
            let quality = ui_weak
                .upgrade()
                .map(|u| u.get_selected_web_audio_quality().to_string())
                .unwrap_or_else(|| "Lossless / Max".into());

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_message(SharedString::from(format!("Saving '{}' to {}...", track.title, dl_dir.display())));
            }

            let mm = music_mgr.clone();
            let ui_w = ui_weak.clone();
            let tid = track.id.clone();
            let artist = track.artist.clone();
            let title = track.title.clone();
            rt.spawn(async move {
                let res = mm.download_web_song(&dl_dir, &artist, &title, &quality).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_w.upgrade() {
                        match res {
                            Ok((saved_path, already_existed)) => {
                                let model = ui.get_music_tracks();
                                for row in 0..model.row_count() {
                                    if let Some(mut item) = model.row_data(row) {
                                        if item.id.as_str() == tid {
                                            item.is_downloaded = true;
                                            model.set_row_data(row, item);
                                            break;
                                        }
                                    }
                                }
                                let fname = saved_path.file_name().and_then(|n| n.to_str()).unwrap_or("song");
                                let msg = if already_existed {
                                    format!("Already downloaded: {}", fname)
                                } else {
                                    format!("Downloaded ✓ → {}", saved_path.display())
                                };
                                ui.set_status_message(SharedString::from(msg));
                            }
                            Err(e) => ui.set_status_message(SharedString::from(format!("Download failed: {}", e))),
                        }
                    }
                });
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let mt_cache = music_tracks_cache.clone();
        let dl_dir_arc = music_download_dir.clone();
        ui.on_refresh_downloaded_music(move || {
            let dl_dir = dl_dir_arc.lock().unwrap().clone();
            let _ = std::fs::create_dir_all(&dl_dir);
            let tracks = MusicManager::scan_downloaded_dir(&dl_dir);
            let cnt = tracks.len();
            if let Some(ui) = ui_weak.upgrade() {
                set_music_tracks_ui(&ui, &tracks, "⬇ Downloaded Songs");
                ui.set_status_message(SharedString::from(format!("{} downloaded song(s) in {}", cnt, dl_dir.display())));
            }
            *mt_cache.lock().unwrap() = tracks;
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_delete_downloaded_track(move |file_path| {
            let p = std::path::PathBuf::from(file_path.as_str());
            let res = std::fs::remove_file(&p);
            if let Some(ui) = ui_weak.upgrade() {
                match res {
                    Ok(_) => {
                        ui.invoke_refresh_downloaded_music();
                        ui.set_status_message(SharedString::from(format!("Deleted downloaded file: {}", p.display())));
                    }
                    Err(e) => ui.set_status_message(SharedString::from(format!("Delete failed: {}", e))),
                }
            }
        });
    }

    {
        let dl_dir_arc = music_download_dir.clone();
        ui.on_open_music_download_folder(move || {
            let dl_dir = dl_dir_arc.lock().unwrap().clone();
            let _ = std::fs::create_dir_all(&dl_dir);
            let _ = std::process::Command::new("xdg-open")
                .arg(&dl_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        });
    }

    {
        let ui_weak = ui.as_weak();
        let db = db.clone();
        let dl_dir_arc = music_download_dir.clone();
        ui.on_change_music_download_folder(move || {
            let Some(folder) = rfd::FileDialog::new().pick_folder() else { return; };
            let path_s = folder.to_string_lossy().to_string();
            *dl_dir_arc.lock().unwrap() = folder;
            let _ = db.lock().unwrap().set_setting("music_download_dir", &path_s);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_music_download_dir(SharedString::from(path_s.clone()));
                ui.invoke_refresh_downloaded_music();
                ui.set_status_message(SharedString::from(format!("Download folder changed to {}", path_s)));
            }
        });
    }

    // Auto-load Spotify (or Apple Music) library automatically on startup — no clicking needed!
    if ui.get_spotify_connected() {
        ui.invoke_spotify_load_library();
        ui.invoke_spotify_refresh_devices();
    } else if ui.get_apple_connected() {
        ui.set_music_subtab(1);
        ui.invoke_apple_load_library();
    }

    // =========================================================
    // v1.6: Open media file passed from Dolphin / CLI (`omnimedia %U`)!
    // =========================================================
    if let Some(raw_arg) = std::env::args().skip(1).find(|a| !a.starts_with('-')) {
        let media_path = decode_cli_media_arg(&raw_arg);
        if !media_path.is_empty() {
            ui.set_active_tab(2);
            ui.set_current_media_path(SharedString::from(media_path.clone()));
            ui.invoke_play_media(SharedString::from(media_path));
        }
    }

    // Save exact manga reader scroll & page position if the app is closed while reading!
    {
        let ui_weak = ui.as_weak();
        let db_exit = db.clone();
        let meta_exit = active_manga_meta.clone();
        ui.window().on_close_requested(move || {
            if let Some(ui) = ui_weak.upgrade() {
                if ui.get_reader_open() {
                    if let Some((mid, cid, cnum)) = meta_exit.lock().unwrap().clone() {
                        let _ = db_exit.lock().unwrap().save_manga_resume(
                            mid,
                            &cid,
                            &cnum,
                            ui.get_reader_page_index(),
                            ui.get_reader_scroll_y(),
                        );
                    }
                }
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    ui.run()?;
    Ok(())
}
