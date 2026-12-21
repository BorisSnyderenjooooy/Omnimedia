use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum MediaType {
    Film,
    Series,
    Anime,
    Game,
    Music,
    Photo,
}

impl MediaType {
    pub fn as_str(&self) -> &'static str {
        match self {
            MediaType::Film => "Film",
            MediaType::Series => "Series",
            MediaType::Anime => "Anime",
            MediaType::Game => "Game",
            MediaType::Music => "Music",
            MediaType::Photo => "Photo",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "Film" => MediaType::Film,
            "Series" => MediaType::Series,
            "Anime" => MediaType::Anime,
            "Game" => MediaType::Game,
            "Music" => MediaType::Music,
            _ => MediaType::Photo,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TrackerIds {
    pub imdb: Option<String>,
    pub tmdb: Option<u64>,
    pub anilist: Option<u64>,
    pub steam: Option<u64>,
    pub tvmaze: Option<u64>,
    pub deezer: Option<u64>,
    pub musicbrainz: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub creator: String,
    #[serde(default)]
    pub description: String,
    pub media_type: MediaType,
    pub year: Option<i32>,
    pub rating: Option<f32>,
    pub source: String,
    pub cover_url: Option<String>,
    pub external_url: Option<String>,
    pub local_path: Option<String>,
    #[serde(default)]
    pub popularity: f32,
    #[serde(default)]
    pub tracker_ids: TrackerIds,
    pub is_favorite: bool,
    pub added_at: DateTime<Utc>,
}

impl MediaItem {
    pub fn new(title: String, media_type: MediaType, source: String) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            title,
            creator: "Unknown".into(),
            description: "No description available.".into(),
            media_type,
            year: None,
            rating: None,
            source,
            cover_url: None,
            external_url: None,
            local_path: None,
            popularity: 0.0,
            tracker_ids: TrackerIds::default(),
            is_favorite: false,
            added_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
    pub items: Vec<MediaItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoExtensionEntry {
    pub name: String,
    pub pkg: String,
    pub apk: String,
    pub lang: String,
    pub code: i64,
    pub version: String,
    pub nsfw: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceManga {
    pub id: String,
    pub title: String,
    pub author: String,
    pub description: String,
    pub source: String,
    pub cover_url: Option<String>,
    pub manga_id: i64,
}

#[derive(Debug, Clone)]
pub struct SourceChapter {
    pub id: String,
    pub title: String,
    pub chapter_num: String,
    pub lang: String,
    pub manga_id: i64,
    pub chapter_index: i64,
    pub page_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoAddon {
    pub manifest_url: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct VideoCatalogItem {
    pub id: String,
    pub media_type: String,
    pub title: String,
    pub year: String,
    pub description: String,
    pub poster_url: Option<String>,
    pub addon_name: String,
}

#[derive(Debug, Clone)]
pub struct VideoEpisode {
    pub id: String, // e.g. "tt0409360:1:1"
    pub season: i32,
    pub episode: i32,
    pub title: String,
    pub overview: String,
    pub released: String,
}

#[derive(Debug, Clone)]
pub struct VideoStreamOption {
    pub addon_name: String,
    pub header: String,
    pub filename: String,
    pub details: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchHistoryEntry {
    pub media_key: String,
    pub media_type: String, // "movie", "series", "local"
    pub title: String,
    pub episode_label: String,
    pub stream_url: String,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub watched: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MangaResumeInfo {
    pub manga_id: i64,
    pub chapter_id: String,
    pub chapter_num: String,
    pub last_page: i32,
    pub scroll_y: f32,
}

#[derive(Debug, Clone)]
pub struct MusicTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_str: String,
    pub quality_badge: String, // e.g. "FLAC Lossless", "Hi-Res Lossless", "Spotify Connect", "AAC / Preview"
    pub provider: String,      // "Spotify", "Apple Music", "Local"
    pub uri_or_path: String,   // spotify:track:..., local file path, or Apple URL
    pub preview_url: Option<String>,
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MusicPlaylist {
    pub id: String,
    pub name: String,
    pub track_count: String,
    pub provider: String,
}

#[derive(Debug, Clone)]
pub struct SpotifyDevice {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalMusicFolder {
    pub folder_path: String,
    pub name: String,
}
