use anyhow::{bail, Context, Result};
use reqwest::{Client, Proxy};
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::fs;
use std::hash::{Hash, Hasher};
#[cfg(not(target_os = "android"))]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::process::{Command, Stdio};
use std::sync::RwLock;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::models::{MusicPlaylist, MusicTrack, SpotifyDevice};
use crate::trackers::urlencoding;

pub const SPOTIFY_REDIRECT_URI: &str = "http://127.0.0.1:8888/callback";
const SPOTIFY_SCOPES: &str = "user-library-read playlist-read-private playlist-read-collaborative user-read-playback-state user-modify-playback-state user-read-currently-playing";

#[derive(Debug, Clone)]
pub struct SpotifyTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub display_name: String,
}

pub struct MusicManager {
    client: RwLock<Client>,
    proxy_cfg: RwLock<(bool, String)>,
    audio_cache_dir: PathBuf,
}

impl MusicManager {
    fn build_client(proxy_enabled: bool, proxy_url: &str) -> Result<Client> {
        let mut builder = Client::builder()
            .user_agent("OmniMedia-Linux/1.8.0")
            .timeout(std::time::Duration::from_secs(20));
        if proxy_enabled && !proxy_url.trim().is_empty() {
            builder = builder.proxy(Proxy::all(proxy_url.trim())?);
        } else {
            builder = builder.no_proxy();
        }
        Ok(builder.build()?)
    }

    pub fn new(base_data_dir: &Path) -> Self {
        let audio_cache_dir = base_data_dir.join("cache").join("audio");
        let _ = fs::create_dir_all(&audio_cache_dir);
        let client = Self::build_client(false, "").expect("Failed to build Music HTTP client");
        Self {
            client: RwLock::new(client),
            proxy_cfg: RwLock::new((false, String::new())),
            audio_cache_dir,
        }
    }

    pub fn set_proxy(&self, enabled: bool, url: &str) -> Result<()> {
        let nc = Self::build_client(enabled, url)?;
        *self.client.write().unwrap() = nc;
        *self.proxy_cfg.write().unwrap() = (enabled, url.trim().to_string());
        Ok(())
    }

    fn http(&self) -> Client {
        self.client.read().unwrap().clone()
    }

    /// Downloads the audio track via `yt-dlp` directly into OmniMedia's local audio cache,
    /// eliminating YouTube HTTP 403 errors from expired/client-bound `-g` URLs and enabling
    /// instant scrubbing & 0ms replay in OmniMedia's single `libmpv` player!
    pub async fn fetch_web_audio_file(
        &self,
        artist: &str,
        title: &str,
        quality: &str,
    ) -> Result<String> {
        let artist_s = artist.trim().to_string();
        let title_s = title.trim().to_string();
        let quality_s = quality.to_string();
        let cache_dir = self.audio_cache_dir.clone();
        let (_px_on, _px_url) = self.proxy_cfg.read().unwrap().clone();

        tokio::task::spawn_blocking(move || {
            let _ = fs::create_dir_all(&cache_dir);

            let q_tag = match quality_s.as_str() {
                "High (320k)" => "320",
                "Normal (160k)" => "160",
                "Low (96k)" => "96",
                _ => "max",
            };
            let _fmt = match quality_s.as_str() {
                "High (320k)" => "bestaudio[abr<=320]/bestaudio/best",
                "Normal (160k)" => "bestaudio[abr<=160]/bestaudio/best",
                "Low (96k)" => "bestaudio[abr<=96]/bestaudio/best",
                _ => "bestaudio/best",
            };

            let mut hasher = DefaultHasher::new();
            artist_s.to_lowercase().hash(&mut hasher);
            title_s.to_lowercase().hash(&mut hasher);
            let stem = format!("{:016x}_{}", hasher.finish(), q_tag);

            // Instant cache hit (0ms playback on replay!)
            if let Some(existing) = find_cached_audio(&cache_dir, &stem) {
                return Ok(existing.to_string_lossy().to_string());
            }

            prune_audio_cache(&cache_dir, 200 * 1024 * 1024);

            #[cfg(target_os = "android")]
            {
                let res = crate::android_bridge::resolve_and_cache_web_audio(
                    &artist_s,
                    &title_s,
                    &quality_s,
                    &cache_dir.to_string_lossy(),
                    &stem,
                );
                if let Some(path) = res.strip_prefix("OK:") {
                    if !path.is_empty() {
                        return Ok(path.to_string());
                    }
                }
                let msg = res.strip_prefix("ERR:").unwrap_or(&res);
                bail!("On-device audio fetch failed: {}", msg);
            }

            #[cfg(not(target_os = "android"))]
            {
            let query = format!("ytsearch1:{} - {} audio", artist_s, title_s);
            let out_tmpl = cache_dir.join(format!("{}.%(ext)s", stem));

            // Attempt 1: default yt-dlp client; Attempt 2: web_safari/ios fallback if 403/SABR hits
            let client_attempts: &[Option<&str>] = &[
                None,
                Some("youtube:player_client=web_safari,ios"),
                Some("youtube:player_client=android_vr"),
            ];

            let mut last_err = String::new();
            for extra_client in client_attempts {
                let mut cmd = Command::new("yt-dlp");
                cmd.arg("-f")
                    .arg(_fmt)
                    .arg("--no-playlist")
                    .arg("--no-part")
                    .arg("--force-overwrites")
                    .arg("--no-warnings")
                    .arg("--print")
                    .arg("after_move:filepath")
                    .arg("-o")
                    .arg(&out_tmpl);
                if let Some(ec) = extra_client {
                    cmd.arg("--extractor-args").arg(ec);
                }
                if _px_on && !_px_url.is_empty() {
                    cmd.arg("--proxy").arg(&_px_url);
                }
                cmd.arg(&query);

                let output = cmd.output().context("yt-dlp not found (run: sudo pacman -S yt-dlp)")?;
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    if let Some(line) = stdout.lines().rev().find(|l| !l.trim().is_empty()) {
                        let p = PathBuf::from(line.trim());
                        if p.is_file() && p.metadata().map(|m| m.len() > 4096).unwrap_or(false) {
                            return Ok(p.to_string_lossy().to_string());
                        }
                    }
                    if let Some(found) = find_cached_audio(&cache_dir, &stem) {
                        return Ok(found.to_string_lossy().to_string());
                    }
                } else {
                    last_err = String::from_utf8_lossy(&output.stderr).trim().to_string();
                }
            }

            bail!("Web audio fetch failed for '{} - {}': {}", artist_s, title_s, last_err)
            }
        })
        .await
        .context("Web stream worker thread panicked")?
    }

    // =========================================================================
    // SPOTIFY: OAuth2 PKCE + 2026 Web API (`/items`, `search limit<=10`)
    // =========================================================================
    pub async fn spotify_pkce_login(&self, client_id: &str) -> Result<SpotifyTokens> {
        let cid = client_id.trim();
        if cid.is_empty() {
            bail!("Enter your Spotify App Client ID (from developer.spotify.com) first, or paste an Access Token.");
        }

        let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let challenge = base64url_encode(&sha256(verifier.as_bytes()));
        let state = Uuid::new_v4().simple().to_string();

        let listener = TcpListener::bind("127.0.0.1:8888")
            .await
            .context("Port 8888 is busy — close any app using 127.0.0.1:8888 and retry")?;

        let auth_url = format!(
            "https://accounts.spotify.com/authorize?response_type=code&client_id={}&scope={}&redirect_uri={}&state={}&code_challenge_method=S256&code_challenge={}",
            urlencoding(cid),
            urlencoding(SPOTIFY_SCOPES),
            urlencoding(SPOTIFY_REDIRECT_URI),
            urlencoding(&state),
            urlencoding(&challenge),
        );

        #[cfg(target_os = "android")]
        crate::android_bridge::open_url(&auth_url);
        #[cfg(not(target_os = "android"))]
        {
            let _ = Command::new("xdg-open")
                .arg(&auth_url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }

        let (mut socket, _) = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            listener.accept(),
        )
        .await
        .context("Timed out waiting for Spotify browser login (2 min)")??;

        let mut buf = vec![0u8; 4096];
        let n = socket.read(&mut buf).await.unwrap_or(0);
        let req_str = String::from_utf8_lossy(&buf[..n]);
        let first_line = req_str.lines().next().unwrap_or("");
        let path_part = first_line.split_whitespace().nth(1).unwrap_or("");

        let code = extract_query_param(path_part, "code");
        let err = extract_query_param(path_part, "error");

        let html_body = if code.is_some() {
            "<html><body style='font-family:sans-serif;background:#0d1017;color:#f8fafc;text-align:center;padding:60px;'><h2>✓ OmniMedia Connected to Spotify!</h2><p>You can close this tab and return to OmniMedia.</p></body></html>"
        } else {
            "<html><body style='font-family:sans-serif;background:#0d1017;color:#f87171;text-align:center;padding:60px;'><h2>Spotify Login Cancelled</h2><p>Return to OmniMedia to try again.</p></body></html>"
        };
        let http_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            html_body.len(),
            html_body
        );
        let _ = socket.write_all(http_resp.as_bytes()).await;
        let _ = socket.shutdown().await;

        if let Some(e) = err {
            bail!("Spotify authorization declined: {}", e);
        }
        let auth_code = code.context("No authorization code returned by Spotify")?;

        let resp = self
            .http()
            .post("https://accounts.spotify.com/api/token")
            .form(&[
                ("client_id", cid),
                ("grant_type", "authorization_code"),
                ("code", auth_code.as_str()),
                ("redirect_uri", SPOTIFY_REDIRECT_URI),
                ("code_verifier", verifier.as_str()),
            ])
            .send()
            .await
            .context("Failed reaching Spotify token endpoint")?;

        if !resp.status().is_success() {
            let txt = resp.text().await.unwrap_or_default();
            bail!("Spotify token exchange failed: {}", txt);
        }
        let val: Value = resp.json().await?;
        let access_token = val["access_token"].as_str().context("Missing access_token")?.to_string();
        let refresh_token = val["refresh_token"].as_str().unwrap_or_default().to_string();
        let display_name = self.spotify_me_name(&access_token).await.unwrap_or_else(|_| "Spotify User".into());

        Ok(SpotifyTokens { access_token, refresh_token, display_name })
    }

    pub async fn spotify_refresh_token(&self, client_id: &str, refresh_token: &str) -> Result<SpotifyTokens> {
        let resp = self
            .http()
            .post("https://accounts.spotify.com/api/token")
            .form(&[
                ("client_id", client_id.trim()),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token.trim()),
            ])
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Spotify token refresh failed (HTTP {})", resp.status());
        }
        let val: Value = resp.json().await?;
        let access_token = val["access_token"].as_str().context("Missing access_token")?.to_string();
        let new_refresh = val["refresh_token"].as_str().unwrap_or(refresh_token).to_string();
        let display_name = self.spotify_me_name(&access_token).await.unwrap_or_else(|_| "Spotify User".into());
        Ok(SpotifyTokens { access_token, refresh_token: new_refresh, display_name })
    }

    pub async fn spotify_me_name(&self, access_token: &str) -> Result<String> {
        let resp = self
            .http()
            .get("https://api.spotify.com/v1/me")
            .bearer_auth(access_token)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Spotify auth check failed (HTTP {})", resp.status());
        }
        let val: Value = resp.json().await?;
        Ok(val["display_name"]
            .as_str()
            .or_else(|| val["id"].as_str())
            .unwrap_or("Spotify User")
            .to_string())
    }

    pub async fn spotify_liked_songs(&self, access_token: &str) -> Result<Vec<MusicTrack>> {
        let mut out = Vec::new();
        for offset in [0, 50] {
            let url = format!("https://api.spotify.com/v1/me/tracks?limit=50&offset={}", offset);
            let resp = self.http().get(&url).bearer_auth(access_token).send().await?;
            if !resp.status().is_success() {
                if offset == 0 {
                    bail!("Spotify Liked Songs failed (HTTP {}) — reconnect Spotify", resp.status());
                }
                break;
            }
            let val: Value = resp.json().await?;
            let Some(arr) = val["items"].as_array() else { break; };
            if arr.is_empty() { break; }
            for entry in arr {
                let obj = if entry["item"].is_object() { &entry["item"] } else { &entry["track"] };
                if let Some(t) = parse_spotify_track(obj) {
                    out.push(t);
                }
            }
            if arr.len() < 50 { break; }
        }
        Ok(out)
    }

    pub async fn spotify_playlists(&self, access_token: &str) -> Result<Vec<MusicPlaylist>> {
        let resp = self
            .http()
            .get("https://api.spotify.com/v1/me/playlists?limit=50")
            .bearer_auth(access_token)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Spotify Playlists failed (HTTP {})", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut out = vec![MusicPlaylist {
            id: "__liked__".into(),
            name: "♥ Liked Songs".into(),
            track_count: "Your Library".into(),
            provider: "Spotify".into(),
        }];
        if let Some(arr) = val["items"].as_array() {
            for p in arr {
                let id = p["id"].as_str().unwrap_or_default().to_string();
                if id.is_empty() { continue; }
                let name = p["name"].as_str().unwrap_or("Playlist").to_string();
                let count = p["items"]["total"]
                    .as_u64()
                    .or_else(|| p["tracks"]["total"].as_u64());
                let count_str = match count {
                    Some(c) => format!("{} tracks", c),
                    None => "Spotify Playlist".into(),
                };
                out.push(MusicPlaylist {
                    id,
                    name,
                    track_count: count_str,
                    provider: "Spotify".into(),
                });
            }
        }
        Ok(out)
    }

    pub async fn spotify_playlist_tracks(&self, access_token: &str, playlist_id: &str) -> Result<Vec<MusicTrack>> {
        if playlist_id == "__liked__" {
            return self.spotify_liked_songs(access_token).await;
        }
        let pid = urlencoding(playlist_id);
        let candidates = [
            format!("https://api.spotify.com/v1/playlists/{}/items?limit=100", pid),
            format!("https://api.spotify.com/v1/playlists/{}", pid),
            format!("https://api.spotify.com/v1/playlists/{}/tracks?limit=100", pid),
        ];

        let mut last_status = None;
        for url in &candidates {
            let resp = self.http().get(url).bearer_auth(access_token).send().await?;
            let status = resp.status();
            if status.is_success() {
                let val: Value = resp.json().await?;
                let arr_opt = val["items"]
                    .as_array()
                    .or_else(|| val["items"]["items"].as_array())
                    .or_else(|| val["tracks"]["items"].as_array());
                if let Some(arr) = arr_opt {
                    let mut out = Vec::new();
                    for entry in arr {
                        let obj = if entry["item"].is_object() {
                            &entry["item"]
                        } else if entry["track"].is_object() {
                            &entry["track"]
                        } else {
                            entry
                        };
                        if let Some(t) = parse_spotify_track(obj) {
                            out.push(t);
                        }
                    }
                    return Ok(out);
                }
            }
            last_status = Some(status);
        }

        if last_status == Some(reqwest::StatusCode::FORBIDDEN) {
            bail!("Spotify blocked this playlist (403) — Spotify's 2026 Dev Mode only exposes tracks for playlists you own or collaborate on");
        }
        bail!("Could not load playlist tracks (HTTP {:?})", last_status)
    }

    /// Fixed for Spotify's Feb 2026 API cap (`limit <= 10`)! Fetches 2 pages (20 tracks) cleanly!
    pub async fn spotify_search(&self, access_token: &str, query: &str) -> Result<Vec<MusicTrack>> {
        let q = query.trim();
        if q.is_empty() { return Ok(Vec::new()); }
        let enc_q = urlencoding(q);
        let mut out = Vec::new();

        for offset in [0, 10] {
            let url = format!(
                "https://api.spotify.com/v1/search?q={}&type=track&limit=10&offset={}",
                enc_q, offset
            );
            let resp = self.http().get(&url).bearer_auth(access_token).send().await?;
            if !resp.status().is_success() {
                if offset == 0 {
                    let st = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    bail!("Spotify search failed (HTTP {}): {}", st, body);
                }
                break;
            }
            let val: Value = resp.json().await?;
            let Some(arr) = val["tracks"]["items"].as_array() else { break; };
            for item in arr {
                if let Some(t) = parse_spotify_track(item) {
                    out.push(t);
                }
            }
            if arr.len() < 10 { break; }
        }
        Ok(out)
    }

    pub async fn spotify_devices(&self, access_token: &str) -> Result<Vec<SpotifyDevice>> {
        let resp = self
            .http()
            .get("https://api.spotify.com/v1/me/player/devices")
            .bearer_auth(access_token)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Failed fetching Spotify Connect devices (HTTP {})", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(arr) = val["devices"].as_array() {
            for d in arr {
                let id = d["id"].as_str().unwrap_or_default().to_string();
                if id.is_empty() { continue; }
                out.push(SpotifyDevice {
                    id,
                    name: d["name"].as_str().unwrap_or("Connect Device").to_string(),
                    device_type: d["type"].as_str().unwrap_or("Speaker").to_string(),
                    is_active: d["is_active"].as_bool().unwrap_or(false),
                });
            }
        }
        Ok(out)
    }

    pub async fn spotify_play_on_device(&self, access_token: &str, track_uri: &str, device_id: Option<&str>) -> Result<()> {
        let mut url = "https://api.spotify.com/v1/me/player/play".to_string();
        if let Some(did) = device_id.filter(|d| !d.is_empty()) {
            url.push_str(&format!("?device_id={}", urlencoding(did)));
        }
        let resp = self
            .http()
            .put(&url)
            .bearer_auth(access_token)
            .json(&json!({ "uris": [track_uri] }))
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("Spotify Connect play failed (HTTP {}): {}", status, body);
        }
        Ok(())
    }

    // =========================================================================
    // APPLE MUSIC: Official MusicKit API
    // =========================================================================
    pub async fn apple_library_songs(&self, dev_token: &str, user_token: &str) -> Result<Vec<MusicTrack>> {
        let resp = self
            .http()
            .get("https://api.music.apple.com/v1/me/library/songs?limit=100")
            .bearer_auth(dev_token.trim())
            .header("Music-User-Token", user_token.trim())
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Apple Music Library failed (HTTP {}) — check Developer Token & Media-User-Token", resp.status());
        }
        let val: Value = resp.json().await?;
        Ok(parse_apple_tracks(&val["data"]))
    }

    pub async fn apple_library_playlists(&self, dev_token: &str, user_token: &str) -> Result<Vec<MusicPlaylist>> {
        let resp = self
            .http()
            .get("https://api.music.apple.com/v1/me/library/playlists?limit=50")
            .bearer_auth(dev_token.trim())
            .header("Music-User-Token", user_token.trim())
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Apple Music Playlists failed (HTTP {})", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(arr) = val["data"].as_array() {
            for p in arr {
                let id = p["id"].as_str().unwrap_or_default().to_string();
                if id.is_empty() { continue; }
                let name = p["attributes"]["name"].as_str().unwrap_or("Playlist").to_string();
                out.push(MusicPlaylist {
                    id,
                    name,
                    track_count: "Apple Library".into(),
                    provider: "Apple Music".into(),
                });
            }
        }
        Ok(out)
    }

    pub async fn apple_playlist_tracks(&self, dev_token: &str, user_token: &str, playlist_id: &str) -> Result<Vec<MusicTrack>> {
        let url = format!("https://api.music.apple.com/v1/me/library/playlists/{}/tracks?limit=100", urlencoding(playlist_id));
        let resp = self
            .http()
            .get(&url)
            .bearer_auth(dev_token.trim())
            .header("Music-User-Token", user_token.trim())
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Apple Music Playlist tracks failed (HTTP {})", resp.status());
        }
        let val: Value = resp.json().await?;
        Ok(parse_apple_tracks(&val["data"]))
    }

    pub async fn apple_search(&self, dev_token: &str, user_token: &str, storefront: &str, query: &str) -> Result<Vec<MusicTrack>> {
        let sf = if storefront.trim().is_empty() { "de" } else { storefront.trim() };
        let url = format!(
            "https://api.music.apple.com/v1/catalog/{}/search?types=songs&limit=25&term={}",
            urlencoding(sf),
            urlencoding(query.trim())
        );
        let mut req = self.http().get(&url).bearer_auth(dev_token.trim());
        if !user_token.trim().is_empty() {
            req = req.header("Music-User-Token", user_token.trim());
        }
        let resp = req.send().await?;
        if !resp.status().is_success() {
            bail!("Apple Music Search failed (HTTP {})", resp.status());
        }
        let val: Value = resp.json().await?;
        Ok(parse_apple_tracks(&val["results"]["songs"]["data"]))
    }

    // =========================================================================
    // LOCAL MUSIC FOLDERS & PLAYLISTS
    // =========================================================================
    pub fn track_from_local_path(p: &Path) -> Option<MusicTrack> {
        let ext = p.extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase())?;
        let fmt_badge = match ext.as_str() {
            "flac" => "FLAC",
            "wav" => "WAV",
            "aiff" | "aif" => "AIFF",
            "alac" => "ALAC",
            "wv" => "WavPack",
            "opus" => "Opus",
            "ogg" => "Ogg",
            "m4a" | "aac" => "M4A / AAC",
            "mp3" => "MP3",
            "webm" => "WEBM",
            _ => return None,
        };
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Track").to_string();
        let folder = p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()).unwrap_or("Local").to_string();
        let path_s = p.to_string_lossy().to_string();
        Some(MusicTrack {
            id: path_s.clone(),
            title: stem,
            artist: folder.clone(),
            album: folder,
            duration_str: "Native".into(),
            quality_badge: fmt_badge.into(),
            provider: "Local".into(),
            uri_or_path: path_s,
            preview_url: None,
            cover_url: None,
        })
    }


    // =========================================================================
    // SONG DOWNLOADER (Smart Cache Rename/Move -> Downloads + Duplicate Check!)
    // =========================================================================
    pub fn default_download_dir() -> PathBuf {
        #[cfg(target_os = "android")]
        {
            return crate::android_bridge::downloads_dir();
        }
        #[cfg(not(target_os = "android"))]
        {
            dirs::download_dir()
                .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
                .unwrap_or_else(|| PathBuf::from("."))
                .join("OmniMedia Music")
        }
    }

    pub fn sanitized_song_stem(artist: &str, title: &str) -> String {
        let raw = if artist.trim().is_empty() {
            title.trim().to_string()
        } else {
            format!("{} - {}", artist.trim(), title.trim())
        };
        let cleaned: String = raw
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\n' | '\r' | '\t' => ' ',
                _ => c,
            })
            .collect();
        let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        let trimmed = collapsed.trim_matches(['.', ' ']);
        if trimmed.is_empty() {
            "OmniMedia Track".to_string()
        } else {
            trimmed.chars().take(160).collect()
        }
    }

    pub fn collect_downloaded_stems(download_dir: &Path) -> HashSet<String> {
        let mut stems = HashSet::new();
        let Ok(entries) = fs::read_dir(download_dir) else { return stems; };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() { continue; }
            if let Some(ext) = p.extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase()) {
                if matches!(ext.as_str(), "webm" | "m4a" | "opus" | "ogg" | "mp3" | "flac" | "wav" | "aac" | "alac" | "aiff") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        stems.insert(stem.to_lowercase());
                    }
                }
            }
        }
        stems
    }

    pub fn find_downloaded_track(download_dir: &Path, artist: &str, title: &str) -> Option<PathBuf> {
        let target_stem = Self::sanitized_song_stem(artist, title).to_lowercase();
        let Ok(entries) = fs::read_dir(download_dir) else { return None; };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() { continue; }
            if let Some(ext) = p.extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase()) {
                if matches!(ext.as_str(), "webm" | "m4a" | "opus" | "ogg" | "mp3" | "flac" | "wav" | "aac" | "alac" | "aiff") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        if stem.to_lowercase() == target_stem {
                            return Some(p);
                        }
                    }
                }
            }
        }
        None
    }

    /// Saves a song permanently into `download_dir` named `<Artist> - <Title>.<ext>`:
    /// 1. If already downloaded, returns immediately (no duplicates!).
    /// 2. If already in OmniMedia's audio cache, renames/moves it instantly (0ms, zero re-download!).
    /// 3. Otherwise fetches via `yt-dlp` and moves/renames it into `download_dir`!
    pub fn find_cached_web_audio(&self, artist: &str, title: &str) -> Option<PathBuf> {
        let mut hasher = DefaultHasher::new();
        artist.trim().to_lowercase().hash(&mut hasher);
        title.trim().to_lowercase().hash(&mut hasher);
        let base_hash = format!("{:016x}", hasher.finish());
        for q_tag in ["max", "320", "160", "96"] {
            let stem = format!("{}_{}", base_hash, q_tag);
            if let Some(found) = find_cached_audio(&self.audio_cache_dir, &stem) {
                return Some(found);
            }
        }
        None
    }

    pub async fn download_web_song(
        &self,
        download_dir: &Path,
        artist: &str,
        title: &str,
        quality: &str,
    ) -> Result<(PathBuf, bool)> {
        fs::create_dir_all(download_dir)?;

        if let Some(existing) = Self::find_downloaded_track(download_dir, artist, title) {
            return Ok((existing, true));
        }

        let mut hasher = DefaultHasher::new();
        artist.trim().to_lowercase().hash(&mut hasher);
        title.trim().to_lowercase().hash(&mut hasher);
        let base_hash = format!("{:016x}", hasher.finish());

        let mut cached_opt: Option<PathBuf> = None;
        for q_tag in ["max", "320", "160", "96"] {
            let stem = format!("{}_{}", base_hash, q_tag);
            if let Some(found) = find_cached_audio(&self.audio_cache_dir, &stem) {
                cached_opt = Some(found);
                break;
            }
        }

        let src_path = match cached_opt {
            Some(p) => p,
            None => PathBuf::from(self.fetch_web_audio_file(artist, title, quality).await?),
        };

        let ext = src_path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("webm");
        let clean_stem = Self::sanitized_song_stem(artist, title);
        let dest_path = download_dir.join(format!("{}.{}", clean_stem, ext));

        if fs::rename(&src_path, &dest_path).is_err() {
            fs::copy(&src_path, &dest_path)
                .with_context(|| format!("Failed saving song to {}", dest_path.display()))?;
            let _ = fs::remove_file(&src_path);
        }

        Ok((dest_path, false))
    }

    pub fn scan_downloaded_dir(dir: &Path) -> Vec<MusicTrack> {
        let Ok(entries) = fs::read_dir(dir) else { return Vec::new(); };
        let mut items: Vec<(std::time::SystemTime, MusicTrack)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() { continue; }
            let Some(ext) = p.extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase()) else { continue; };
            let badge = match ext.as_str() {
                "webm" => "WEBM",
                "opus" => "Opus",
                "m4a" | "aac" => "M4A",
                "ogg" => "Ogg",
                "flac" => "FLAC",
                "wav" => "WAV",
                "mp3" => "MP3",
                "alac" => "ALAC",
                "aiff" => "AIFF",
                _ => continue,
            };
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Track").to_string();
            let (artist, title) = if let Some((a, t)) = stem.split_once(" - ") {
                (a.trim().to_string(), t.trim().to_string())
            } else {
                ("Downloaded".to_string(), stem)
            };
            let mtime = p.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            let path_s = p.to_string_lossy().to_string();
            items.push((
                mtime,
                MusicTrack {
                    id: path_s.clone(),
                    title,
                    artist,
                    album: "Downloaded".into(),
                    duration_str: "Offline".into(),
                    quality_badge: badge.into(),
                    provider: "Downloaded".into(),
                    uri_or_path: path_s,
                    preview_url: None,
                    cover_url: None,
                },
            ));
        }
        items.sort_by(|a, b| b.0.cmp(&a.0));
        items.into_iter().map(|(_, t)| t).collect()
    }

    pub fn scan_local_music_dir(root: &Path) -> Vec<MusicTrack> {
        let mut tracks = Vec::new();
        fn walk(dir: &Path, out: &mut Vec<MusicTrack>, depth: usize) {
            if depth > 4 || out.len() >= 2000 { return; }
            let Ok(entries) = fs::read_dir(dir) else { return; };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(&p, out, depth + 1);
                } else if let Some(t) = MusicManager::track_from_local_path(&p) {
                    out.push(t);
                }
            }
        }
        walk(root, &mut tracks, 0);
        tracks.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        tracks
    }
}

fn find_cached_audio(dir: &Path, stem: &str) -> Option<PathBuf> {
    let prefix = format!("{}.", stem);
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.starts_with(&prefix) && !name.ends_with(".part") && !name.ends_with(".ytdl") {
                if p.metadata().map(|m| m.len() > 4096).unwrap_or(false) {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn prune_audio_cache(dir: &Path, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else { return; };
    let mut items: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for e in entries.flatten() {
        let p = e.path();
        if let Ok(meta) = p.metadata() {
            if meta.is_file() {
                let sz = meta.len();
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                total += sz;
                items.push((p, sz, mtime));
            }
        }
    }
    if total <= max_bytes { return; }
    items.sort_by_key(|(_, _, t)| *t);
    for (p, sz, _) in items {
        if total <= max_bytes / 2 { break; }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(sz);
        }
    }
}

pub fn copy_to_clipboard(text: &str) -> bool {
    #[cfg(target_os = "android")]
    {
        return crate::android_bridge::copy_to_clipboard(text);
    }
    #[cfg(not(target_os = "android"))]
    {
    let tools: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    for (bin, args) in tools {
        if let Ok(mut child) = Command::new(bin)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().map(|s| s.success()).unwrap_or(false) {
                return true;
            }
        }
    }
    false
    }
}

fn parse_spotify_track(t: &Value) -> Option<MusicTrack> {
    let id = t["id"].as_str()?.to_string();
    let title = t["name"].as_str().unwrap_or("Unknown").to_string();
    let artist = t["artists"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|a| a["name"].as_str()).collect::<Vec<_>>().join(", "))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown Artist".into());
    let album = t["album"]["name"].as_str().unwrap_or("Album").to_string();
    let dur_ms = t["duration_ms"].as_u64().unwrap_or(0);
    let uri = t["uri"].as_str().map(String::from).unwrap_or_else(|| format!("spotify:track:{}", id));
    let preview = t["preview_url"].as_str().map(String::from);
    let cover = t["album"]["images"].as_array().and_then(|imgs| imgs.iter().min_by_key(|i| (i["width"].as_i64().unwrap_or(300) - 240).abs()).or_else(|| imgs.first())).and_then(|i| i["url"].as_str()).map(String::from);
    Some(MusicTrack {
        id,
        title,
        artist,
        album,
        duration_str: format_ms(dur_ms),
        quality_badge: "Spotify".into(),
        provider: "Spotify".into(),
        uri_or_path: uri,
        preview_url: preview,
        cover_url: cover,
    })
}

fn parse_apple_tracks(data: &Value) -> Vec<MusicTrack> {
    let mut out = Vec::new();
    let Some(arr) = data.as_array() else { return out; };
    for item in arr {
        let id = item["id"].as_str().unwrap_or_default().to_string();
        if id.is_empty() { continue; }
        let attr = &item["attributes"];
        let title = attr["name"].as_str().unwrap_or("Unknown").to_string();
        let artist = attr["artistName"].as_str().unwrap_or("Unknown Artist").to_string();
        let album = attr["albumName"].as_str().unwrap_or("Album").to_string();
        let dur_ms = attr["durationInMillis"].as_u64().unwrap_or(0);
        let traits = attr["audioTraits"].as_array();
        let quality = if let Some(tr) = traits {
            let strs: Vec<&str> = tr.iter().filter_map(|v| v.as_str()).collect();
            if strs.contains(&"hi-res-lossless") { "Hi-Res Lossless" }
            else if strs.contains(&"lossless") { "Lossless" }
            else if strs.contains(&"atmos") { "Dolby Atmos" }
            else { "Apple Music" }
        } else {
            "Apple Music"
        };
        let preview = attr["previews"].as_array().and_then(|p| p.first()).and_then(|p| p["url"].as_str()).map(String::from);
        let url = attr["url"].as_str().map(String::from).unwrap_or_else(|| format!("https://music.apple.com/song/{}", id));
        let cover = attr["artwork"]["url"].as_str().map(|u| u.replace("{w}", "200").replace("{h}", "200"));
        out.push(MusicTrack {
            id,
            title,
            artist,
            album,
            duration_str: format_ms(dur_ms),
            quality_badge: quality.into(),
            provider: "Apple Music".into(),
            uri_or_path: url,
            preview_url: preview,
            cover_url: cover,
        });
    }
    out
}

fn format_ms(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn extract_query_param(path: &str, key: &str) -> Option<String> {
    let query = path.split('?').nth(1)?;
    for pair in query.split('&') {
        let mut it = pair.splitn(2, '=');
        if it.next() == Some(key) {
            return it.next().map(|v| v.to_string());
        }
    }
    None
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 { msg.push(0); }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4*i], chunk[4*i+1], chunk[4*i+2], chunk[4*i+3]]);
        }
        for i in 16..64 {
            let s0 = w[i-15].rotate_right(7) ^ w[i-15].rotate_right(18) ^ (w[i-15] >> 3);
            let s1 = w[i-2].rotate_right(17) ^ w[i-2].rotate_right(19) ^ (w[i-2] >> 10);
            w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, val) in h.iter().enumerate() {
        out[4*i..4*i+4].copy_from_slice(&val.to_be_bytes());
    }
    out
}

fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4 + 2) / 3);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 { out.push(TABLE[((n >> 6) & 63) as usize] as char); }
        if chunk.len() > 2 { out.push(TABLE[(n & 63) as usize] as char); }
    }
    out
}
