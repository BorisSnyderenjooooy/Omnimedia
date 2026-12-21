use anyhow::Result;
use reqwest::{Client, Proxy};
use serde_json::Value;
#[cfg(not(target_os = "android"))]
use std::process::{Command, Stdio};
use std::sync::RwLock;

use crate::models::{MediaItem, MediaType};

pub struct TrackerAggregator {
    client: RwLock<Client>,
    tmdb_api_key: Option<String>,
}

impl TrackerAggregator {
    fn build_client(proxy_enabled: bool, proxy_url: &str) -> Result<Client> {
        let mut builder = Client::builder()
            .user_agent("OmniMedia-Linux/1.5.0 (https://github.com/omnimedia)")
            .timeout(std::time::Duration::from_secs(5));
        if proxy_enabled && !proxy_url.trim().is_empty() {
            builder = builder.proxy(Proxy::all(proxy_url.trim())?);
        } else {
            builder = builder.no_proxy();
        }
        Ok(builder.build()?)
    }

    pub fn new() -> Self {
        let client = Self::build_client(false, "").expect("Failed to build HTTP client");
        Self {
            client: RwLock::new(client),
            tmdb_api_key: std::env::var("TMDB_API_KEY").ok(),
        }
    }

    pub fn set_proxy(&self, enabled: bool, url: &str) -> Result<()> {
        let new_client = Self::build_client(enabled, url)?;
        *self.client.write().unwrap() = new_client;
        Ok(())
    }

    fn http(&self) -> Client {
        self.client.read().unwrap().clone()
    }

    pub async fn fetch_image_bytes(&self, url: &str) -> Option<Vec<u8>> {
        let resp = self.http().get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.bytes().await.ok().map(|b| b.to_vec())
    }

    pub async fn search_all(&self, query: &str, category: &str) -> Result<Vec<MediaItem>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(vec![]);
        }

        let want_games = category == "All" || category == "Games";
        let want_filmtv = category == "All" || category == "Film/TV";
        let want_anime = category == "All" || category == "Anime";
        let want_music = category == "All" || category == "Music";

        let cap = std::time::Duration::from_secs(4);
        let (games, movies, tv, anime, music, tmdb) = tokio::join!(
            async { if want_games { tokio::time::timeout(cap, self.search_steam_games(q)).await.ok().and_then(|r| r.ok()).unwrap_or_default() } else { vec![] } },
            async { if want_filmtv { tokio::time::timeout(cap, self.search_itunes_movies(q)).await.ok().and_then(|r| r.ok()).unwrap_or_default() } else { vec![] } },
            async { if want_filmtv { tokio::time::timeout(cap, self.search_tvmaze(q)).await.ok().and_then(|r| r.ok()).unwrap_or_default() } else { vec![] } },
            async { if want_anime { tokio::time::timeout(cap, self.search_anilist(q)).await.ok().and_then(|r| r.ok()).unwrap_or_default() } else { vec![] } },
            async { if want_music { tokio::time::timeout(cap, self.search_deezer(q)).await.ok().and_then(|r| r.ok()).unwrap_or_default() } else { vec![] } },
            async { if want_filmtv { tokio::time::timeout(cap, self.search_tmdb(q)).await.ok().and_then(|r| r.ok()).unwrap_or_default() } else { vec![] } },
        );

        let mut results = Vec::new();
        results.extend(games);
        results.extend(movies);
        results.extend(tv);
        results.extend(anime);
        results.extend(music);
        results.extend(tmdb);

        results.sort_by(|a, b| {
            let sa = relevance_score(q, a);
            let sb = relevance_score(q, b);
            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
        });

        Ok(results)
    }

    pub async fn search_steam_games(&self, query: &str) -> Result<Vec<MediaItem>> {
        let url = format!(
            "https://store.steampowered.com/api/storesearch/?term={}&l=english&cc=US",
            urlencoding(query)
        );
        let resp: Value = self.http().get(&url).send().await?.json().await?;
        let mut items = Vec::new();
        let Some(arr) = resp["items"].as_array() else { return Ok(items); };

        for (idx, g) in arr.iter().take(6).enumerate() {
            let app_id = g["id"].as_u64().unwrap_or(0);
            let title = g["name"].as_str().unwrap_or("Unknown Game").to_string();
            let mut item = MediaItem::new(title, MediaType::Game, "Steam".into());
            item.id = format!("steam:{}", app_id);
            item.tracker_ids.steam = Some(app_id);
            item.external_url = Some(format!("https://store.steampowered.com/app/{}", app_id));
            item.cover_url = Some(format!(
                "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{}/header.jpg",
                app_id
            ));
            if let Some(meta) = g["metascore"].as_str().and_then(|s| s.parse::<f32>().ok()) {
                item.rating = Some(meta / 10.0);
            }
            item.popularity = (100.0 - (idx as f32 * 10.0)).max(10.0);
            items.push(item);
        }

        Ok(items)
    }

    pub async fn fetch_steam_details(&self, app_id: u64) -> Option<(String, String, Option<i32>, Option<f32>)> {
        let detail_url = format!("https://store.steampowered.com/api/appdetails?appids={}&l=english", app_id);
        let client = self.http();
        let fut = async {
            let resp: Value = client.get(&detail_url).send().await.ok()?.json().await.ok()?;
            let data = &resp[app_id.to_string()]["data"];
            if data.is_null() { return None; }
            let dev = data["developers"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()).unwrap_or("Unknown Studio").to_string();
            let desc = strip_html(data["short_description"].as_str().unwrap_or(""));
            let year = data["release_date"]["date"].as_str().and_then(|d| d.split_whitespace().last()).and_then(|y| y.parse::<i32>().ok());
            let meta = data["metacritic"]["score"].as_f64().map(|m| (m / 10.0) as f32);
            Some((dev, desc, year, meta))
        };
        tokio::time::timeout(std::time::Duration::from_millis(2500), fut).await.ok().flatten()
    }

    pub async fn search_itunes_movies(&self, query: &str) -> Result<Vec<MediaItem>> {
        let url = format!("https://itunes.apple.com/search?term={}&media=movie&limit=6", urlencoding(query));
        let resp: Value = self.http().get(&url).send().await?.json().await?;
        let mut items = Vec::new();
        if let Some(arr) = resp["results"].as_array() {
            for (idx, m) in arr.iter().enumerate() {
                let title = m["trackName"].as_str().unwrap_or("Unknown Movie").to_string();
                let mut item = MediaItem::new(title.clone(), MediaType::Film, "iTunes Films".into());
                if let Some(tid) = m["trackId"].as_u64() { item.id = format!("itunes:{}", tid); } else { item.id = format!("itunes:{}", title.to_lowercase()); }
                item.creator = m["artistName"].as_str().unwrap_or("Unknown Director").to_string();
                let desc = m["longDescription"].as_str().or_else(|| m["shortDescription"].as_str()).unwrap_or("No synopsis available.");
                item.description = strip_html(desc);
                item.year = m["releaseDate"].as_str().and_then(|d| d.get(0..4)).and_then(|y| y.parse().ok());
                item.cover_url = m["artworkUrl100"].as_str().map(|u| u.replace("100x100bb", "400x400bb"));
                item.external_url = m["trackViewUrl"].as_str().map(String::from);
                item.popularity = (80.0 - (idx as f32 * 8.0)).max(10.0);
                items.push(item);
            }
        }
        Ok(items)
    }

    pub async fn search_tvmaze(&self, query: &str) -> Result<Vec<MediaItem>> {
        let url = format!("https://api.tvmaze.com/search/shows?q={}", urlencoding(query));
        let resp: Value = self.http().get(&url).send().await?.json().await?;
        let mut items = Vec::new();
        if let Some(arr) = resp.as_array() {
            for entry in arr.iter().take(6) {
                let show = &entry["show"];
                let title = show["name"].as_str().unwrap_or("Unknown Show").to_string();
                let mut item = MediaItem::new(title, MediaType::Series, "TVMaze/IMDb".into());
                item.creator = show["network"]["name"].as_str().or_else(|| show["webChannel"]["name"].as_str()).unwrap_or("TV Series").to_string();
                item.description = strip_html(show["summary"].as_str().unwrap_or("No summary available."));
                item.year = show["premiered"].as_str().and_then(|d| d.get(0..4)).and_then(|y| y.parse().ok());
                item.rating = show["rating"]["average"].as_f64().map(|r| r as f32);
                item.cover_url = show["image"]["medium"].as_str().map(String::from);
                item.tracker_ids.tvmaze = show["id"].as_u64();
                if let Some(tid) = item.tracker_ids.tvmaze { item.id = format!("tvmaze:{}", tid); }
                item.tracker_ids.imdb = show["externals"]["imdb"].as_str().map(String::from);
                item.external_url = item
                    .tracker_ids
                    .imdb
                    .as_ref()
                    .map(|id| format!("https://www.imdb.com/title/{}/", id))
                    .or_else(|| show["url"].as_str().map(String::from));
                item.popularity = (entry["score"].as_f64().unwrap_or(0.5) as f32) * 100.0;
                items.push(item);
            }
        }
        Ok(items)
    }

    pub async fn search_anilist(&self, query: &str) -> Result<Vec<MediaItem>> {
        let gql = serde_json::json!({
            "query": "query ($search: String) { Page(perPage: 8) { media(search: $search, type: ANIME, sort: [SEARCH_MATCH, POPULARITY_DESC]) { id title { romaji english } seasonYear averageScore popularity description(asHtml: false) coverImage { large } studios(isMain: true) { nodes { name } } siteUrl } } }",
            "variables": { "search": query }
        });
        let resp: Value = self.http().post("https://graphql.anilist.co").json(&gql).send().await?.json().await?;
        let mut items = Vec::new();
        if let Some(arr) = resp["data"]["Page"]["media"].as_array() {
            for m in arr {
                let title = m["title"]["english"].as_str().or_else(|| m["title"]["romaji"].as_str()).unwrap_or("Unknown Anime").to_string();
                let mut item = MediaItem::new(title, MediaType::Anime, "AniList".into());
                item.creator = m["studios"]["nodes"].as_array().and_then(|n| n.first()).and_then(|s| s["name"].as_str()).unwrap_or("Anime Studio").to_string();
                item.description = strip_html(m["description"].as_str().unwrap_or("No synopsis available."));
                item.year = m["seasonYear"].as_i64().map(|y| y as i32);
                item.rating = m["averageScore"].as_f64().map(|s| (s / 10.0) as f32);
                item.cover_url = m["coverImage"]["large"].as_str().map(String::from);
                item.external_url = m["siteUrl"].as_str().map(String::from);
                item.tracker_ids.anilist = m["id"].as_u64();
                if let Some(aid) = item.tracker_ids.anilist { item.id = format!("anilist:{}", aid); }
                item.popularity = ((m["popularity"].as_f64().unwrap_or(0.0) as f32) / 5000.0).min(100.0);
                items.push(item);
            }
        }
        Ok(items)
    }

    pub async fn search_deezer(&self, query: &str) -> Result<Vec<MediaItem>> {
        let url = format!("https://api.deezer.com/search?q={}&limit=6", urlencoding(query));
        let resp: Value = self.http().get(&url).send().await?.json().await?;
        let mut items = Vec::new();
        if let Some(arr) = resp["data"].as_array() {
            for t in arr {
                let title = t["title"].as_str().unwrap_or("Unknown Track").to_string();
                let artist = t["artist"]["name"].as_str().unwrap_or("Unknown Artist");
                let album = t["album"]["title"].as_str().unwrap_or("Single");
                let duration = t["duration"].as_u64().unwrap_or(0);
                let mut item = MediaItem::new(title, MediaType::Music, "Deezer".into());
                item.creator = format!("Artist: {}", artist);
                item.description = format!("Album: {} • Track length: {}:{:02}", album, duration / 60, duration % 60);
                item.cover_url = t["album"]["cover_medium"].as_str().map(String::from);
                item.external_url = t["link"].as_str().map(String::from);
                item.tracker_ids.deezer = t["id"].as_u64();
                if let Some(did) = item.tracker_ids.deezer { item.id = format!("deezer:{}", did); }
                item.popularity = ((t["rank"].as_f64().unwrap_or(0.0) as f32) / 15000.0).min(80.0);
                items.push(item);
            }
        }
        Ok(items)
    }

    pub async fn search_tmdb(&self, query: &str) -> Result<Vec<MediaItem>> {
        let Some(key) = &self.tmdb_api_key else { return Ok(vec![]); };
        let url = format!("https://api.themoviedb.org/3/search/multi?api_key={}&query={}", key, urlencoding(query));
        let resp: Value = self.http().get(&url).send().await?.json().await?;
        let mut items = Vec::new();
        if let Some(arr) = resp["results"].as_array() {
            for r in arr.iter().take(6) {
                let mtype = match r["media_type"].as_str() {
                    Some("movie") => MediaType::Film,
                    Some("tv") => MediaType::Series,
                    _ => continue,
                };
                let title = r["title"].as_str().or_else(|| r["name"].as_str()).unwrap_or("Unknown").to_string();
                let mut item = MediaItem::new(title, mtype, "TMDB".into());
                item.description = r["overview"].as_str().unwrap_or("No overview.").to_string();
                item.rating = r["vote_average"].as_f64().map(|v| v as f32);
                item.cover_url = r["poster_path"].as_str().map(|p| format!("https://image.tmdb.org/t/p/w342{}", p));
                item.tracker_ids.tmdb = r["id"].as_u64();
                if let Some(tid) = item.tracker_ids.tmdb { item.id = format!("tmdb:{}:{}", item.media_type.as_str(), tid); }
                item.external_url = r["id"].as_u64().map(|id| format!("https://www.themoviedb.org/movie/{}", id));
                item.popularity = (r["popularity"].as_f64().unwrap_or(0.0) as f32).min(100.0);
                items.push(item);
            }
        }
        Ok(items)
    }
}

/// Opens the official desktop app (e.g. Steam `steam://store/<id>`) if installed on Linux,
/// otherwise falls back seamlessly to the official website in the default browser.
pub fn open_official_target(item: &MediaItem) -> String {
    let url = item
        .external_url
        .clone()
        .or_else(|| item.tracker_ids.steam.map(|id| format!("https://store.steampowered.com/app/{}", id)))
        .or_else(|| item.tracker_ids.imdb.as_ref().map(|id| format!("https://www.imdb.com/title/{}/", id)))
        .unwrap_or_else(|| format!("https://duckduckgo.com/?q={}", urlencoding(&item.title)));

    #[cfg(target_os = "android")]
    {
        crate::android_bridge::open_url(&url);
        return format!("Opened {}", url);
    }

    #[cfg(not(target_os = "android"))]
    {
        if let Some(app_id) = item.tracker_ids.steam {
            let steam_installed = Command::new("which")
                .arg("steam")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);

            if steam_installed {
                let uri = format!("steam://store/{}", app_id);
                let _ = Command::new("xdg-open").arg(&uri).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
                return format!("Opening Steam App ({})", uri);
            }
        }
        let _ = Command::new("xdg-open").arg(&url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        format!("Opened {}", url)
    }
}

pub fn relevance_score(query: &str, item: &MediaItem) -> f32 {
    let q = query.to_lowercase();
    let t = item.title.to_lowercase();
    let c = item.creator.to_lowercase();
    let mut score = 0.0f32;
    if t == q { score += 120.0; }
    else if t.starts_with(&q) { score += 75.0; }
    else if t.contains(&q) { score += 50.0; }
    else if c.contains(&q) { score += 65.0; }

    let q_tokens: Vec<&str> = q.split_whitespace().collect();
    if !q_tokens.is_empty() {
        let matched = q_tokens.iter().filter(|tok| t.contains(**tok) || c.contains(**tok)).count();
        score += 30.0 * (matched as f32 / q_tokens.len() as f32);
    }
    let extra_len = (t.len() as f32 - q.len() as f32).max(0.0);
    score -= (extra_len * 0.4).min(24.0);
    score += item.popularity * 0.25;
    if let Some(r) = item.rating { score += r * 1.8; }
    if matches!(item.media_type, MediaType::Game | MediaType::Film | MediaType::Series | MediaType::Anime) {
        score += 8.0;
    }
    score
}

fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&#039;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn urlencoding(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "%20".to_string(),
            _ => format!("%{:02X}", b),
        })
        .collect()
}
