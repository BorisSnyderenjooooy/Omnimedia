use anyhow::{bail, Context, Result};
use reqwest::{Client, Proxy};
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use crate::models::{
    RepoExtensionEntry, SourceChapter, SourceManga, VideoAddon, VideoCatalogItem, VideoEpisode,
    VideoStreamOption,
};
use crate::trackers::urlencoding;

#[derive(Debug, Clone)]
pub struct LiveSource {
    pub id: String,
    pub name: String,
    pub display_name: String,
}

pub struct ExtensionManager {
    local_client: Client,
    net_client: RwLock<Client>,
    extensions_dir: PathBuf,
    page_cache_dir: PathBuf,
    suwayomi_url: Mutex<String>,
}

impl ExtensionManager {
    fn build_net_client(proxy_enabled: bool, proxy_url: &str) -> Result<Client> {
        let mut builder = Client::builder()
            .user_agent("OmniMedia-Linux/1.5.0")
            .timeout(std::time::Duration::from_secs(45));
        if proxy_enabled && !proxy_url.trim().is_empty() {
            builder = builder.proxy(Proxy::all(proxy_url.trim())?);
        } else {
            builder = builder.no_proxy();
        }
        Ok(builder.build()?)
    }

    pub fn new(base_dir: &Path, initial_suwayomi_url: String) -> Result<Self> {
        let extensions_dir = base_dir.join("extensions");
        let page_cache_dir = base_dir.join("cache").join("pages");
        fs::create_dir_all(&extensions_dir)?;
        fs::create_dir_all(&page_cache_dir)?;

        let local_client = Client::builder()
            .user_agent("OmniMedia-Linux/1.5.0")
            .no_proxy()
            .timeout(std::time::Duration::from_secs(45))
            .build()?;
        let net_client = Self::build_net_client(false, "")?;

        Ok(Self {
            local_client,
            net_client: RwLock::new(net_client),
            extensions_dir,
            page_cache_dir,
            suwayomi_url: Mutex::new(initial_suwayomi_url.trim().trim_end_matches('/').to_string()),
        })
    }

    pub fn set_proxy(&self, enabled: bool, url: &str) -> Result<()> {
        let nc = Self::build_net_client(enabled, url)?;
        *self.net_client.write().unwrap() = nc;
        Ok(())
    }

    fn net(&self) -> Client {
        self.net_client.read().unwrap().clone()
    }

    pub async fn sync_suwayomi_proxy(&self, enabled: bool, url: &str) {
        let mut socks_on = false;
        let mut host = String::new();
        let mut port = String::new();

        if enabled {
            let trimmed = url.trim();
            if let Some(rest) = trimmed
                .strip_prefix("socks5h://")
                .or_else(|| trimmed.strip_prefix("socks5://"))
                .or_else(|| trimmed.strip_prefix("socks://"))
            {
                let host_port = rest.rsplit('@').next().unwrap_or(rest).split('/').next().unwrap_or("");
                if let Some((h, p)) = host_port.rsplit_once(':') {
                    socks_on = true;
                    host = h.trim_matches(['[', ']']).to_string();
                    port = p.to_string();
                }
            }
        }

        let q = r#"
            mutation SetSocks($en: Boolean!, $host: String!, $port: String!) {
                setSettings(input: { settings: { socksProxyEnabled: $en, socksProxyHost: $host, socksProxyPort: $port } }) {
                    settings { socksProxyEnabled }
                }
            }
        "#;
        let _ = self
            .graphql(q, json!({ "en": socks_on, "host": host, "port": port }))
            .await;
    }

    pub fn page_cache_size_mb(&self) -> f64 {
        let mut total: u64 = 0;
        if let Ok(entries) = fs::read_dir(&self.page_cache_dir) {
            for e in entries.flatten() {
                if let Ok(meta) = e.metadata() {
                    total += meta.len();
                }
            }
        }
        total as f64 / (1024.0 * 1024.0)
    }

    pub fn clear_page_cache(&self) -> Result<usize> {
        let mut removed = 0;
        if let Ok(entries) = fs::read_dir(&self.page_cache_dir) {
            for e in entries.flatten() {
                if fs::remove_file(e.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    pub fn set_suwayomi_url(&self, url: String) {
        *self.suwayomi_url.lock().unwrap() = url.trim().trim_end_matches('/').to_string();
    }

    pub fn get_suwayomi_url(&self) -> String {
        self.suwayomi_url.lock().unwrap().clone()
    }

    /// Disk-cached image downloader: previously opened manga pages load in <10ms!
    pub fn read_page_cache_key(&self, key: &str) -> Option<Vec<u8>> {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let cache_file = self.page_cache_dir.join(format!("{:x}.img", hasher.finish()));
        if let Ok(bytes) = fs::read(&cache_file) {
            if bytes.len() > 32 {
                return Some(bytes);
            }
        }
        None
    }

    pub fn write_page_cache_key(&self, key: &str, bytes: &[u8]) {
        if bytes.len() <= 32 { return; }
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let cache_file = self.page_cache_dir.join(format!("{:x}.img", hasher.finish()));
        let _ = fs::write(&cache_file, bytes);
    }

    pub async fn fetch_image_bytes_cached(&self, url: &str) -> Option<Vec<u8>> {
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        let cache_file = self.page_cache_dir.join(format!("{:x}.img", hasher.finish()));
        if let Ok(bytes) = fs::read(&cache_file) {
            if bytes.len() > 32 {
                return Some(bytes);
            }
        }
        let bytes = self.fetch_image_bytes(url).await?;
        let _ = fs::write(&cache_file, &bytes);
        Some(bytes)
    }

    pub async fn fetch_image_bytes_with_headers(&self, url: &str, headers: &[(String, String)]) -> Option<Vec<u8>> {
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        let cache_file = self.page_cache_dir.join(format!("{:x}.img", hasher.finish()));
        if let Ok(bytes) = fs::read(&cache_file) {
            if bytes.len() > 32 {
                return Some(bytes);
            }
        }
        let http = self.net();
        for attempt in 0..2 {
            let mut req = http.get(url);
            for (k, v) in headers {
                if !k.is_empty() && !v.is_empty() {
                    req = req.header(k.as_str(), v.as_str());
                }
            }
            if let Ok(resp) = req.send().await {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        if bytes.len() > 32 {
                            let vec = bytes.to_vec();
                            let _ = fs::write(&cache_file, &vec);
                            return Some(vec);
                        }
                    }
                }
            }
            if attempt == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(180)).await;
            }
        }
        None
    }

    pub async fn fetch_image_bytes(&self, url: &str) -> Option<Vec<u8>> {
        let is_local = url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost");
        let http = if is_local { self.local_client.clone() } else { self.net() };
        for attempt in 0..2 {
            if let Ok(resp) = http.get(url).send().await {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        if bytes.len() > 32 {
                            return Some(bytes.to_vec());
                        }
                    }
                }
            }
            if attempt == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(180)).await;
            }
        }
        None
    }

    async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let base = self.get_suwayomi_url();
        let url = format!("{}/api/graphql", base);
        let resp = self
            .local_client
            .post(&url)
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .context("Could not reach built-in Suwayomi-Server")?;
        if !resp.status().is_success() {
            bail!("Suwayomi GraphQL returned HTTP {}", resp.status());
        }
        let val: Value = resp.json().await?;
        if let Some(errs) = val["errors"].as_array() {
            if let Some(first) = errs.first() {
                bail!("Suwayomi error: {}", first["message"].as_str().unwrap_or("GraphQL error"));
            }
        }
        Ok(val["data"].clone())
    }

    pub async fn list_suwayomi_repos(&self) -> Vec<String> {
        let q = "query { settings { extensionRepos } }";
        let mut repos = Vec::new();
        if let Ok(data) = self.graphql(q, json!({})).await {
            if let Some(arr) = data["settings"]["extensionRepos"].as_array() {
                for r in arr {
                    if let Some(s) = r.as_str() {
                        repos.push(s.to_string());
                    }
                }
            }
        }
        repos
    }


    /// Pure-Rust Mihon 0.20+ / Keiyoushi repo catalog fetcher:
    ///  1. Decodes gzipped/raw Protobuf `index.pb` recursively
    ///  2. Supports Mihon 0.20+ Split Extension Lists: if `index.pb` only holds repo metadata
    ///     with an `extensionListUrl`, automatically follows that URL and decodes the second `.pb`!
    ///  3. Falls back to `repo.json` (`index_v2` / `extensionListUrl`) and `index.json`, and resolves `release-assets.json`!
    pub async fn fetch_direct_repo_catalog(&self, raw_repo_url: &str) -> Result<(String, Vec<RepoExtensionEntry>)> {
        let mut url = normalize_github_raw_url(raw_repo_url.trim());
        if url.is_empty() {
            url = "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.pb".into();
        }
        let mut base_dir = url.rsplit_once('/').map(|(b, _)| b.to_string()).unwrap_or_default();
        let mut apk_base = format!("{}/apk", base_dir.trim_end_matches('/'));

        let mut entries: Vec<RepoExtensionEntry> = Vec::new();
        let mut discovered_links: Vec<String> = Vec::new();
        let mut debug_strs: Vec<String> = Vec::new();

        if let Ok(resp) = self.net().get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(raw_bytes) = resp.bytes().await {
                    let unpacked = maybe_gunzip(&raw_bytes);
                    entries = parse_repo_payload(&unpacked);
                    if entries.is_empty() {
                        extract_candidate_repo_links(&unpacked, &base_dir, &mut discovered_links, &mut debug_strs);
                    }
                }
            }
        }

        // Also inspect sibling `repo.json` if still empty (modern Mihon v2 stores publish `repo.json` -> `index_v2` / `extensionListUrl`)
        if entries.is_empty() {
            let repo_json_url = format!("{}/repo.json", base_dir.trim_end_matches('/'));
            if let Ok(resp) = self.net().get(&repo_json_url).send().await {
                if resp.status().is_success() {
                    if let Ok(raw_bytes) = resp.bytes().await {
                        let unpacked = maybe_gunzip(&raw_bytes);
                        extract_candidate_repo_links(&unpacked, &base_dir, &mut discovered_links, &mut debug_strs);
                    }
                }
            }
        }

        // Follow Mihon 0.20+ Split Extension List URLs (`extensionListUrl`, `extensions.pb`, `index_v2.pb`, etc.)
        if entries.is_empty() {
            // Also add well-known sibling filenames as low-priority fallbacks
            for fallback_name in ["extensions.pb", "index_v2.pb", "index.json"] {
                let cand = format!("{}/{}", base_dir.trim_end_matches('/'), fallback_name);
                if cand != url && !discovered_links.contains(&cand) {
                    discovered_links.push(cand);
                }
            }
            let mut visited = std::collections::HashSet::new();
            visited.insert(url.clone());

            for next_raw in discovered_links {
                let next_url = normalize_github_raw_url(&next_raw);
                if !visited.insert(next_url.clone()) { continue; }
                if let Ok(resp) = self.net().get(&next_url).send().await {
                    if resp.status().is_success() {
                        if let Ok(raw_bytes) = resp.bytes().await {
                            let unpacked = maybe_gunzip(&raw_bytes);
                            let parsed = parse_repo_payload(&unpacked);
                            if !parsed.is_empty() {
                                if let Some((b, _)) = next_url.rsplit_once('/') {
                                    base_dir = b.to_string();
                                    apk_base = format!("{}/apk", base_dir.trim_end_matches('/'));
                                }
                                entries = parsed;
                                break;
                            }
                        }
                    }
                }
            }
        }

        if entries.is_empty() {
            let preview: String = debug_strs.into_iter().take(6).collect::<Vec<_>>().join(" | ");
            bail!("No extensions found in {} (meta: {})", url, preview);
        }

        // Resolve GitHub release APK URLs via `release-assets.json` if present
        let rel_assets_url = format!("{}/release-assets.json", base_dir.trim_end_matches('/'));
        if let Ok(resp) = self.net().get(&rel_assets_url).send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    let mut map = std::collections::HashMap::<String, String>::new();
                    collect_apk_urls_from_json(&val, &mut map);
                    if !map.is_empty() {
                        for e in &mut entries {
                            if !e.apk.starts_with("http") {
                                if let Some(full) = map.get(&e.apk).or_else(|| map.get(&e.pkg)) {
                                    e.apk = full.clone();
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok((apk_base, entries))
    }

    pub async fn download_file_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let resp = self.net().get(url).send().await.context("Download request failed")?;
        if !resp.status().is_success() {
            bail!("Download failed (HTTP {})", resp.status());
        }
        Ok(resp.bytes().await?.to_vec())
    }

    /// Direct on-device MangaDex Search (EN / DE / All) — built-in fallback alongside Mihon APKs!
    pub async fn mangadex_search(&self, query: &str, lang: &str) -> Result<Vec<SourceManga>> {
        let q = query.trim();
        let url = if q.is_empty() {
            "https://api.mangadex.org/manga?limit=25&includes[]=cover_art&includes[]=author&order[followedCount]=desc&contentRating[]=safe&contentRating[]=suggestive".to_string()
        } else {
            format!(
                "https://api.mangadex.org/manga?limit=25&title={}&includes[]=cover_art&includes[]=author&contentRating[]=safe&contentRating[]=suggestive&contentRating[]=erotica",
                urlencoding(q)
            )
        };
        let resp = self.net().get(&url).send().await.context("MangaDex search failed")?;
        if !resp.status().is_success() {
            bail!("MangaDex returned HTTP {}", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(arr) = val["data"].as_array() {
            for item in arr {
                let id = item["id"].as_str().unwrap_or_default().to_string();
                if id.is_empty() { continue; }
                let attr = &item["attributes"];
                let title = attr["title"]["en"]
                    .as_str()
                    .or_else(|| attr["title"]["de"].as_str())
                    .or_else(|| attr["title"].as_object().and_then(|m| m.values().next()).and_then(|v| v.as_str()))
                    .unwrap_or("Untitled")
                    .to_string();
                let desc = attr["description"]["en"]
                    .as_str()
                    .or_else(|| attr["description"]["de"].as_str())
                    .unwrap_or("")
                    .to_string();
                let mut author = "Unknown".to_string();
                let mut cover_url = None;
                if let Some(rels) = item["relationships"].as_array() {
                    for r in rels {
                        let rtype = r["type"].as_str().unwrap_or_default();
                        if rtype == "author" {
                            if let Some(n) = r["attributes"]["name"].as_str() { author = n.to_string(); }
                        } else if rtype == "cover_art" {
                            if let Some(fname) = r["attributes"]["fileName"].as_str() {
                                cover_url = Some(format!("https://uploads.mangadex.org/covers/{}/{}.256.jpg", id, fname));
                            }
                        }
                    }
                }
                let mid = stable_id_hash(&id);
                out.push(SourceManga {
                    id: format!("md:{}", id),
                    title,
                    author,
                    description: desc,
                    source: format!("MangaDex ({})", lang.to_uppercase()),
                    cover_url,
                    manga_id: mid,
                });
            }
        }
        Ok(out)
    }

    pub async fn mangadex_chapters(&self, manga_id_str: &str, manga_num_id: i64, lang: &str) -> Result<Vec<SourceChapter>> {
        let uuid = manga_id_str.strip_prefix("md:").unwrap_or(manga_id_str);
        // Try requested language first; if empty, auto-fallback to ALL languages!
        let langs_to_try: Vec<&str> = if lang == "all" { vec!["all"] } else { vec![lang, "all"] };
        for try_lang in langs_to_try {
            let mut url = format!(
                "https://api.mangadex.org/manga/{}/feed?limit=150&order[chapter]=desc&includeEmptyPages=0&contentRating[]=safe&contentRating[]=suggestive&contentRating[]=erotica",
                urlencoding(uuid)
            );
            if try_lang != "all" {
                url.push_str(&format!("&translatedLanguage[]={}", urlencoding(try_lang)));
            }
            let resp = self.net().get(&url).send().await.context("MangaDex chapters failed")?;
            if !resp.status().is_success() {
                bail!("MangaDex chapters returned HTTP {}", resp.status());
            }
            let val: Value = resp.json().await?;
            let mut out = Vec::new();
            if let Some(arr) = val["data"].as_array() {
                for (idx, item) in arr.iter().enumerate() {
                    let cid = item["id"].as_str().unwrap_or_default().to_string();
                    if cid.is_empty() { continue; }
                    let attr = &item["attributes"];
                    let pages = attr["pages"].as_i64().unwrap_or(0);
                    if pages == 0 { continue; }
                    let ch_num = attr["chapter"].as_str().unwrap_or("0").to_string();
                    let ch_title = attr["title"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or("Chapter").to_string();
                    let tlang = attr["translatedLanguage"].as_str().unwrap_or("en");
                    out.push(SourceChapter {
                        id: format!("mdch:{}", cid),
                        title: format!("{} [{}]", ch_title, tlang.to_uppercase()),
                        chapter_num: ch_num,
                        lang: tlang.to_string(),
                        manga_id: manga_num_id,
                        chapter_index: (idx + 1) as i64,
                        page_count: pages as usize,
                    });
                }
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }
        Ok(Vec::new())
    }

    pub async fn mangadex_chapter_pages(&self, chapter_id_str: &str) -> Result<Vec<String>> {
        let uuid = chapter_id_str.strip_prefix("mdch:").unwrap_or(chapter_id_str);
        let url = format!("https://api.mangadex.org/at-home/server/{}", urlencoding(uuid));
        let resp = self.net().get(&url).send().await.context("MangaDex at-home lookup failed")?;
        if !resp.status().is_success() {
            bail!("MangaDex at-home returned HTTP {}", resp.status());
        }
        let val: Value = resp.json().await?;
        let base_url = val["baseUrl"].as_str().context("Missing baseUrl")?.trim_end_matches('/');
        let hash = val["chapter"]["hash"].as_str().context("Missing chapter hash")?;
        let (mode, list_opt) = if let Some(arr) = val["chapter"]["dataSaver"].as_array().filter(|a| !a.is_empty()) {
            ("data-saver", Some(arr))
        } else {
            ("data", val["chapter"]["data"].as_array())
        };
        let mut urls = Vec::new();
        if let Some(arr) = list_opt {
            for f in arr {
                if let Some(fname) = f.as_str() {
                    urls.push(format!("{}/{}/{}/{}", base_url, mode, hash, fname));
                }
            }
        }
        Ok(urls)
    }

    pub async fn register_and_fetch_repo(&self, repo_url: &str) -> Result<Vec<RepoExtensionEntry>> {
        let clean = repo_url.trim().to_string();
        let existing_q = "query { settings { extensionRepos } }";
        let mut repos: Vec<String> = Vec::new();
        if let Ok(data) = self.graphql(existing_q, json!({})).await {
            if let Some(arr) = data["settings"]["extensionRepos"].as_array() {
                for r in arr {
                    if let Some(s) = r.as_str() { repos.push(s.to_string()); }
                }
            }
        }
        if !clean.is_empty() && !repos.iter().any(|r| r == &clean) {
            repos.push(clean.clone());
            let set_q = r#"
                mutation SetRepos($repos: [String!]!) {
                    setSettings(input: { settings: { extensionRepos: $repos } }) {
                        settings { extensionRepos }
                    }
                }
            "#;
            let _ = self.graphql(set_q, json!({ "repos": repos })).await;
        }

        let fetch_q = r#"
            mutation {
                fetchExtensions(input: {}) {
                    extensions { pkgName name lang versionName versionCode isNsfw isInstalled apkName }
                }
            }
        "#;
        if let Ok(data) = self.graphql(fetch_q, json!({})).await {
            if let Some(arr) = data["fetchExtensions"]["extensions"].as_array() {
                let entries = parse_suwayomi_extension_array(arr);
                if !entries.is_empty() { return Ok(entries); }
            }
        }

        let base = self.get_suwayomi_url();
        let resp = self.local_client.get(format!("{}/api/v1/extension/list", base)).send().await?;
        let val: Value = resp.json().await?;
        Ok(parse_suwayomi_extension_array(val.as_array().context("Expected JSON array")?))
    }

    pub async fn list_installed_from_runtime(&self) -> Result<Vec<RepoExtensionEntry>> {
        let q = r#"
            query {
                extensions(condition: { isInstalled: true }) {
                    nodes { pkgName name lang versionName versionCode isNsfw isInstalled apkName }
                }
            }
        "#;
        if let Ok(data) = self.graphql(q, json!({})).await {
            if let Some(arr) = data["extensions"]["nodes"].as_array() {
                return Ok(parse_suwayomi_extension_array(arr));
            }
        }
        Ok(vec![])
    }

    pub async fn install_extension_via_runtime(&self, pkg_name: &str) -> Result<()> {
        let mut_q = r#"
            mutation InstallExt($id: String!) {
                updateExtension(input: { id: $id, patch: { install: true } }) {
                    extension { pkgName isInstalled }
                }
            }
        "#;
        if let Ok(data) = self.graphql(mut_q, json!({ "id": pkg_name })).await {
            if data["updateExtension"]["extension"]["isInstalled"].as_bool() == Some(true) {
                return Ok(());
            }
        }
        let base = self.get_suwayomi_url();
        let resp = self.local_client.get(format!("{}/api/v1/extension/install/{}", base, urlencoding(pkg_name))).send().await?;
        if !resp.status().is_success() { bail!("Install failed with HTTP {}", resp.status()); }
        Ok(())
    }

    pub async fn uninstall_extension_via_runtime(&self, pkg_name: &str) -> Result<()> {
        let mut_q = r#"
            mutation UninstallExt($id: String!) {
                updateExtension(input: { id: $id, patch: { uninstall: true } }) {
                    extension { pkgName isInstalled }
                }
            }
        "#;
        if self.graphql(mut_q, json!({ "id": pkg_name })).await.is_ok() { return Ok(()); }
        let base = self.get_suwayomi_url();
        let _ = self.local_client.get(format!("{}/api/v1/extension/uninstall/{}", base, urlencoding(pkg_name))).send().await;
        let _ = fs::remove_file(self.extensions_dir.join(format!("{}.apk", pkg_name)));
        Ok(())
    }

    pub async fn list_live_sources(&self) -> Result<Vec<LiveSource>> {
        let base = self.get_suwayomi_url();
        let resp = self.local_client.get(format!("{}/api/v1/source/list", base)).send().await?;
        let val: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(arr) = val.as_array() {
            for s in arr {
                let id = s["id"].as_str().unwrap_or_default().to_string();
                if id == "0" || id.is_empty() { continue; }
                let name = s["name"].as_str().unwrap_or("Unknown").to_string();
                let lang = s["lang"].as_str().unwrap_or("all").to_string();
                let display_name = s["displayName"].as_str().map(String::from).unwrap_or_else(|| format!("{} ({})", name, lang.to_uppercase()));
                out.push(LiveSource { id, name, display_name });
            }
        }
        Ok(out)
    }

    pub async fn search_live_source(&self, source: &LiveSource, query: &str) -> Result<Vec<SourceManga>> {
        let base = self.get_suwayomi_url();
        let search_url = format!("{}/api/v1/source/{}/search?searchTerm={}&pageNum=1", base, source.id, urlencoding(query));
        let resp = self.local_client.get(&search_url).send().await?;
        if !resp.status().is_success() { bail!("Source '{}' returned HTTP {}", source.display_name, resp.status()); }
        let sresp: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(arr) = sresp["mangaList"].as_array() {
            for m in arr {
                let mid = m["id"].as_i64().unwrap_or(0);
                let title = m["title"].as_str().unwrap_or("Unknown").to_string();
                let thumb = match m["thumbnailUrl"].as_str().filter(|t| !t.is_empty()) {
                    Some(t) if t.starts_with("http") => Some(t.to_string()),
                    Some(t) if t.starts_with('/') => Some(format!("{}{}", base, t)),
                    Some(t) => Some(format!("{}/{}", base, t)),
                    None if mid > 0 => Some(format!("{}/api/v1/manga/{}/thumbnail?useCache=true", base, mid)),
                    None => None,
                };
                out.push(SourceManga {
                    id: format!("suw:{}", mid),
                    title,
                    author: m["author"].as_str().filter(|s| !s.is_empty()).unwrap_or("Extension Source").to_string(),
                    description: m["description"].as_str().filter(|s| !s.is_empty()).unwrap_or("Loaded directly from installed extension.").to_string(),
                    source: source.display_name.clone(),
                    cover_url: thumb,
                    manga_id: mid,
                });
            }
        }
        Ok(out)
    }

    pub async fn fetch_chapters(&self, manga_id: i64) -> Result<Vec<SourceChapter>> {
        let base = self.get_suwayomi_url();
        let url = format!("{}/api/v1/manga/{}/chapters?onlineFetch=true", base, manga_id);
        let resp: Value = self.local_client.get(&url).send().await?.json().await?;
        let mut out = Vec::new();
        if let Some(arr) = resp.as_array() {
            for ch in arr {
                let idx = ch["index"].as_i64().unwrap_or(1);
                let page_count = ch["pageCount"].as_u64().unwrap_or(0) as usize;
                let name = ch["name"].as_str().unwrap_or("Chapter").to_string();
                let num = ch["chapterNumber"].as_f64().map(|n| format!("{}", n)).unwrap_or_else(|| idx.to_string());
                out.push(SourceChapter {
                    id: format!("suw:{}:{}", manga_id, idx),
                    title: name,
                    chapter_num: num,
                    lang: "ext".into(),
                    manga_id,
                    chapter_index: idx,
                    page_count,
                });
            }
        }
        Ok(out)
    }

    pub async fn fetch_chapter_pages(&self, chapter: &SourceChapter) -> Result<Vec<String>> {
        let base = self.get_suwayomi_url();
        let mut count = chapter.page_count;
        if count == 0 {
            let info_url = format!("{}/api/v1/manga/{}/chapter/{}", base, chapter.manga_id, chapter.chapter_index);
            if let Ok(resp) = self.local_client.get(&info_url).send().await {
                if let Ok(val) = resp.json::<Value>().await {
                    count = val["pageCount"].as_u64().unwrap_or(0) as usize;
                }
            }
        }
        let mut urls = Vec::with_capacity(count);
        for p in 0..count {
            urls.push(format!("{}/api/v1/manga/{}/chapter/{}/page/{}", base, chapter.manga_id, chapter.chapter_index, p));
        }
        Ok(urls)
    }

    // =========================================================================
    // FULL STREMIO PROTOCOL (Catalog Search + Series Seasons/Episodes + Rich Streams!)
    // =========================================================================
    pub async fn install_video_addon(&self, raw_url: &str) -> Result<VideoAddon> {
        let norm = normalize_stremio_url(raw_url);
        let resp = self.net().get(&norm).send().await.context("Failed to fetch addon manifest.json")?;
        if !resp.status().is_success() { bail!("Video addon returned HTTP {}", resp.status()); }
        let m: Value = resp.json().await.context("Invalid manifest.json")?;
        let name = m["name"].as_str().unwrap_or("Video Addon").to_string();
        let desc = m["description"].as_str().unwrap_or("Stremio-compatible video addon").to_string();
        Ok(VideoAddon { manifest_url: norm, name, description: desc })
    }

    pub async fn search_video_addons(&self, query: &str) -> Result<Vec<VideoCatalogItem>> {
        let q = query.trim();
        let (movie_url, series_url, per_cat_limit) = if q.is_empty() {
            (
                "https://v3-cinemeta.strem.io/catalog/movie/top.json".to_string(),
                "https://v3-cinemeta.strem.io/catalog/series/top.json".to_string(),
                24usize,
            )
        } else {
            (
                format!("https://v3-cinemeta.strem.io/catalog/movie/top/search={}.json", urlencoding(q)),
                format!("https://v3-cinemeta.strem.io/catalog/series/top/search={}.json", urlencoding(q)),
                18usize,
            )
        };

        let (m_res, s_res) = tokio::join!(
            self.net().get(&movie_url).send(),
            self.net().get(&series_url).send(),
        );

        let mut movies = Vec::new();
        let mut series = Vec::new();
        for (res, fallback_type, target) in [
            (m_res, "movie", &mut movies),
            (s_res, "series", &mut series),
        ] {
            if let Ok(resp) = res {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(metas) = val["metas"].as_array() {
                        for item in metas.iter().take(per_cat_limit) {
                            let id = item["id"].as_str().unwrap_or_default().to_string();
                            if id.is_empty() || target.iter().any(|r: &VideoCatalogItem| r.id == id) { continue; }
                            let mtype = item["type"].as_str().unwrap_or(fallback_type).to_string();
                            let title = item["name"].as_str().unwrap_or("Unknown").to_string();
                            let year = item["releaseInfo"].as_str().unwrap_or("").to_string();
                            let desc = item["description"].as_str().unwrap_or("").to_string();
                            let poster = item["poster"].as_str().map(String::from);
                            target.push(VideoCatalogItem {
                                id,
                                media_type: mtype,
                                title,
                                year,
                                description: desc,
                                poster_url: poster,
                                addon_name: if q.is_empty() { "Popular".into() } else { "Cinemeta".into() },
                            });
                        }
                    }
                }
            }
        }

        // Interleave Movies & Series cleanly so Popular & Search show a balanced mix right from row 1!
        let mut results = Vec::with_capacity(movies.len() + series.len());
        let max_len = movies.len().max(series.len());
        let mut m_iter = movies.into_iter();
        let mut s_iter = series.into_iter();
        for _ in 0..max_len {
            if let Some(m) = m_iter.next() {
                if !results.iter().any(|r: &VideoCatalogItem| r.id == m.id) { results.push(m); }
            }
            if let Some(s) = s_iter.next() {
                if !results.iter().any(|r: &VideoCatalogItem| r.id == s.id) { results.push(s); }
            }
        }
        Ok(results)
    }

    /// Fetches full Seasons & Episodes for a TV Series / Anime via Cinemeta `/meta/series/{id}.json`!
    /// This is what makes Torrentio RD & all Stremio addons return streams for TV shows!
    pub async fn fetch_series_episodes(&self, series_id: &str) -> Result<Vec<VideoEpisode>> {
        let url = format!("https://v3-cinemeta.strem.io/meta/series/{}.json", urlencoding(series_id));
        let resp: Value = self.net().get(&url).send().await?.json().await?;
        let mut episodes = Vec::new();
        if let Some(videos) = resp["meta"]["videos"].as_array() {
            for v in videos {
                let id = v["id"].as_str().unwrap_or_default().to_string();
                if id.is_empty() { continue; }
                let season = v["season"].as_i64().unwrap_or(1) as i32;
                let ep = v["episode"].as_i64().or_else(|| v["number"].as_i64()).unwrap_or(1) as i32;
                let title = v["name"].as_str().or_else(|| v["title"].as_str()).unwrap_or("Episode").to_string();
                let overview = v["overview"].as_str().unwrap_or("").to_string();
                let released = v["released"].as_str().and_then(|s| s.get(0..10)).unwrap_or("").to_string();
                episodes.push(VideoEpisode { id, season, episode: ep, title, overview, released });
            }
        }
        episodes.sort_by_key(|e| (e.season, e.episode));
        Ok(episodes)
    }

    /// Concurrently resolves streams from all installed stream-capable Stremio addons,
    /// preserving the exact addon & Torrentio config order (e.g., 4K first), extracting
    /// `behaviorHints.filename` and `behaviorHints.proxyHeaders.request`!
    pub async fn resolve_video_streams(
        &self,
        addons: &[VideoAddon],
        media_type: &str,
        item_or_episode_id: &str,
    ) -> Result<Vec<VideoStreamOption>> {
        let safe_id = urlencoding(item_or_episode_id).replace("%3A", ":");
        let mut handles = Vec::new();

        for (idx, addon) in addons.iter().enumerate() {
            // Skip metadata-only Cinemeta so we don't waste time
            if addon.manifest_url.contains("v3-cinemeta.strem.io") {
                continue;
            }
            let base = addon.manifest_url.trim_end_matches("/manifest.json").to_string();
            let url = format!("{}/stream/{}/{}.json", base, media_type, safe_id);
            let client = self.net();
            let addon_name = addon.name.clone();

            handles.push(tokio::spawn(async move {
                let mut local_streams = Vec::new();
                if let Ok(resp) = client.get(&url).send().await {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(arr) = val["streams"].as_array() {
                            for s in arr {
                                let Some(stream_url) = s["url"].as_str() else { continue; };
                                let header = s["name"]
                                    .as_str()
                                    .unwrap_or(&addon_name)
                                    .replace("\n", " • ");
                                let raw_details = s["title"]
                                    .as_str()
                                    .or_else(|| s["description"].as_str())
                                    .unwrap_or("Direct Stream")
                                    .to_string();

                                // Extract clean episode filename (from behaviorHints.filename or the .mkv/.mp4 line)
                                let filename = s["behaviorHints"]["filename"]
                                    .as_str()
                                    .map(|f| f.rsplit('/').next().unwrap_or(f).to_string())
                                    .or_else(|| {
                                        raw_details
                                            .lines()
                                            .find(|l| {
                                                let low = l.to_lowercase();
                                                low.ends_with(".mkv") || low.ends_with(".mp4") || low.ends_with(".avi")
                                            })
                                            .map(|l| l.rsplit('/').next().unwrap_or(l).trim().to_string())
                                    })
                                    .unwrap_or_default();

                                // Extract optional Stremio proxyHeaders.request
                                let mut headers = Vec::new();
                                if let Some(obj) = s["behaviorHints"]["proxyHeaders"]["request"].as_object() {
                                    for (k, v) in obj {
                                        if let Some(vs) = v.as_str() {
                                            headers.push((k.clone(), vs.to_string()));
                                        }
                                    }
                                }

                                local_streams.push(VideoStreamOption {
                                    addon_name: addon_name.clone(),
                                    header,
                                    filename,
                                    details: raw_details,
                                    url: stream_url.to_string(),
                                    headers,
                                });
                            }
                        }
                    }
                }
                (idx, local_streams)
            }));
        }

        let mut buckets: Vec<(usize, Vec<VideoStreamOption>)> = Vec::new();
        for h in handles {
            if let Ok(pair) = h.await {
                buckets.push(pair);
            }
        }
        buckets.sort_by_key(|(idx, _)| *idx);

        let mut streams = Vec::new();
        for (_, mut list) in buckets {
            streams.append(&mut list);
        }
        Ok(streams)
    }

    /// Fetches synced external subtitles (English, German, etc.) via OpenSubtitles v3 Stremio addon!
    pub async fn fetch_external_subtitles(
        &self,
        media_type: &str,
        item_or_episode_id: &str,
    ) -> Vec<(String, String, String)> {
        let safe_id = urlencoding(item_or_episode_id).replace("%3A", ":");
        let url = format!("https://opensubtitles-v3.strem.io/subtitles/{}/{}.json", media_type, safe_id);
        let mut out = Vec::new();
        if let Ok(resp) = self.net().get(&url).send().await {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(arr) = val["subtitles"].as_array() {
                    let mut en_count = 0;
                    let mut de_count = 0;
                    for sub in arr {
                        let lang = sub["lang"].as_str().unwrap_or("und");
                        let Some(sub_url) = sub["url"].as_str() else { continue; };
                        match lang {
                            "eng" | "en" if en_count < 2 => {
                                en_count += 1;
                                out.push((sub_url.to_string(), format!("OpenSubtitles English #{}", en_count), "eng".into()));
                            }
                            "deu" | "ger" | "de" if de_count < 2 => {
                                de_count += 1;
                                out.push((sub_url.to_string(), format!("OpenSubtitles German #{}", de_count), "deu".into()));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        out
    }
}

fn normalize_stremio_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.starts_with("stremio://") { s = s.replacen("stremio://", "https://", 1); }
    if !s.ends_with("/manifest.json") { s = format!("{}/manifest.json", s.trim_end_matches('/')); }
    s
}

fn parse_one_suwayomi_ext(item: &Value) -> Option<RepoExtensionEntry> {
    let pkg = item["pkgName"].as_str().unwrap_or_default().to_string();
    if pkg.is_empty() { return None; }
    let name = item["name"].as_str().unwrap_or(&pkg).trim_start_matches("Tachiyomi: ").to_string();
    let apk = item["apkName"].as_str().unwrap_or_default().to_string();
    let lang = item["lang"].as_str().unwrap_or("all").to_string();
    let version = item["versionName"].as_str().unwrap_or("1.0").to_string();
    let code = item["versionCode"].as_i64().unwrap_or(1);
    let nsfw = if item["isNsfw"].as_bool().unwrap_or(false) { 1 } else { 0 };
    Some(RepoExtensionEntry { name, pkg, apk, lang, code, version, nsfw })
}

fn parse_suwayomi_extension_array(arr: &[Value]) -> Vec<RepoExtensionEntry> {
    arr.iter().filter_map(parse_one_suwayomi_ext).collect()
}


fn stable_id_hash(s: &str) -> i64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    (h.finish() & 0x7FFF_FFFF_FFFF_FFFF) as i64
}

fn pb_read_varint(buf: &[u8], i: &mut usize) -> Option<u64> {
    let mut val: u64 = 0;
    let mut shift: u32 = 0;
    while *i < buf.len() {
        let b = buf[*i];
        *i += 1;
        val |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    None
}

fn pb_is_version_str(s: &str) -> bool {
    s.contains('.') && s.chars().all(|c| c.is_ascii_digit() || c == '.')
}

fn pb_is_lang_str(s: &str) -> bool {
    let len = s.len();
    len >= 2 && len <= 10 && s.as_bytes()[0].is_ascii_lowercase() && s.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
}

fn normalize_github_raw_url(raw: &str) -> String {
    let url = raw.trim().to_string();
    if let Some(rest) = url.strip_prefix("https://github.com/") {
        if let Some((repo_part, path_part)) = rest.split_once("/raw/") {
            return format!("https://raw.githubusercontent.com/{}/{}", repo_part, path_part);
        }
    }
    url
}

fn maybe_gunzip(raw_bytes: &[u8]) -> Vec<u8> {
    if raw_bytes.len() >= 2 && raw_bytes[0] == 0x1f && raw_bytes[1] == 0x8b {
        use std::io::Read;
        let mut dec = flate2::read::GzDecoder::new(raw_bytes);
        let mut buf = Vec::new();
        if dec.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
            return buf;
        }
    }
    raw_bytes.to_vec()
}

fn parse_repo_payload(payload: &[u8]) -> Vec<RepoExtensionEntry> {
    let first_non_ws = payload.iter().copied().find(|b| !b.is_ascii_whitespace());
    if matches!(first_non_ws, Some(b'[') | Some(b'{')) {
        if let Ok(val) = serde_json::from_slice::<Value>(payload) {
            let res = parse_repo_json_value(&val);
            if !res.is_empty() {
                return res;
            }
        }
    }

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    scan_pb_recursive(payload, 0, &mut out, &mut seen);
    out
}

fn extract_candidate_repo_links(
    payload: &[u8],
    base_dir: &str,
    links: &mut Vec<String>,
    debug_strs: &mut Vec<String>,
) {
    let mut raw_strings = Vec::new();
    let first_non_ws = payload.iter().copied().find(|b| !b.is_ascii_whitespace());
    if matches!(first_non_ws, Some(b'[') | Some(b'{')) {
        if let Ok(val) = serde_json::from_slice::<Value>(payload) {
            collect_all_json_strings(&val, &mut raw_strings);
        }
    } else {
        collect_all_pb_strings(payload, 0, &mut raw_strings);
    }

    let mut priority_links = Vec::new();
    let mut other_links = Vec::new();
    for s in raw_strings {
        let t = s.trim();
        if t.len() < 4 || t.len() > 500 { continue; }
        if debug_strs.len() < 12 {
            debug_strs.push(t.to_string());
        }
        let low = t.to_lowercase();
        let is_http = low.starts_with("http://") || low.starts_with("https://");
        let is_rel_index = !is_http && (low.ends_with(".pb") || low.ends_with(".json") || low.ends_with(".pb.gz"));
        if is_http {
            if low.ends_with(".pb") || low.ends_with(".pb.gz") || low.contains("extension") || low.contains("index") || low.ends_with(".json") {
                priority_links.push(t.to_string());
            } else if !low.contains("discord") && !low.contains("shields.io") && !low.ends_with(".png") && !low.ends_with(".svg") {
                other_links.push(t.to_string());
            }
        } else if is_rel_index && !t.contains(' ') {
            let resolved = format!("{}/{}", base_dir.trim_end_matches('/'), t.trim_start_matches('/'));
            priority_links.push(resolved);
        }
    }
    for u in priority_links.into_iter().chain(other_links.into_iter()) {
        if !links.contains(&u) {
            links.push(u);
        }
    }
}

fn collect_all_json_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => { for v in arr { collect_all_json_strings(v, out); } }
        Value::Object(obj) => { for (_, v) in obj { collect_all_json_strings(v, out); } }
        _ => {}
    }
}

fn collect_all_pb_strings(buf: &[u8], depth: usize, out: &mut Vec<String>) {
    if depth > 5 || out.len() > 400 { return; }
    let mut i = 0usize;
    while i < buf.len() {
        let Some(tag) = pb_read_varint(buf, &mut i) else { break; };
        let wtype = tag & 7;
        match wtype {
            0 => { if pb_read_varint(buf, &mut i).is_none() { break; } }
            1 => { if i + 8 > buf.len() { break; } i += 8; }
            2 => {
                let Some(ln) = pb_read_varint(buf, &mut i) else { break; };
                let ln = ln as usize;
                if i + ln > buf.len() { break; }
                let slice = &buf[i..i + ln];
                i += ln;
                if let Ok(s) = std::str::from_utf8(slice) {
                    if !s.is_empty() && !s.bytes().any(|b| b < 32) {
                        out.push(s.to_string());
                        continue;
                    }
                }
                if slice.len() >= 4 {
                    collect_all_pb_strings(slice, depth + 1, out);
                }
            }
            5 => { if i + 4 > buf.len() { break; } i += 4; }
            _ => break,
        }
    }
}

fn parse_repo_json_value(val: &Value) -> Vec<RepoExtensionEntry> {
    let arr_opt = val.as_array()
        .or_else(|| val["extensions"].as_array())
        .or_else(|| val["data"].as_array());
    let Some(arr) = arr_opt else { return Vec::new(); };
    let mut entries = Vec::with_capacity(arr.len());
    for item in arr {
        let pkg = item["pkg"].as_str().or_else(|| item["pkgName"].as_str()).unwrap_or_default().to_string();
        let apk = item["apkUrl"].as_str()
            .or_else(|| item["apk"].as_str())
            .or_else(|| item["apkName"].as_str())
            .unwrap_or_default()
            .to_string();
        if pkg.is_empty() || apk.is_empty() { continue; }
        let raw_name = item["name"].as_str().unwrap_or(&pkg);
        let clean_name = raw_name.strip_prefix("Tachiyomi: ").unwrap_or(raw_name).to_string();
        // Skip Keiyoushi legacy stub entry in old index.min.json
        if clean_name.eq_ignore_ascii_case("Outdated App") || pkg.contains("outdated") { continue; }
        entries.push(RepoExtensionEntry {
            name: clean_name,
            pkg,
            apk,
            lang: item["lang"].as_str().unwrap_or("en").to_string(),
            code: item["code"].as_i64().or_else(|| item["versionCode"].as_i64()).unwrap_or(0),
            version: item["version"].as_str().or_else(|| item["versionName"].as_str()).unwrap_or("1.0").to_string(),
            nsfw: item["nsfw"].as_i64().unwrap_or_else(|| if item["isNsfw"].as_bool().unwrap_or(false) { 1 } else { 0 }) as i32,
        });
    }
    entries
}

fn collect_apk_urls_from_json(val: &Value, map: &mut std::collections::HashMap<String, String>) {
    match val {
        Value::Object(obj) => {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    if s.starts_with("http") && s.contains(".apk") {
                        map.insert(k.clone(), s.to_string());
                        if let Some(fname) = s.rsplit('/').next() {
                            map.insert(fname.to_string(), s.to_string());
                        }
                    }
                } else {
                    collect_apk_urls_from_json(v, map);
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(s) = v.as_str() {
                    if s.starts_with("http") && s.contains(".apk") {
                        if let Some(fname) = s.rsplit('/').next() {
                            map.insert(fname.to_string(), s.to_string());
                        }
                    }
                } else {
                    collect_apk_urls_from_json(v, map);
                }
            }
        }
        _ => {}
    }
}

fn decode_pb_extension_msg(payload: &[u8]) -> Option<RepoExtensionEntry> {
    let mut i = 0usize;
    let mut apk = String::new();
    let mut pkg = String::new();
    let mut lang = String::new();
    let mut version = String::new();
    let mut other_strs: Vec<String> = Vec::new();
    let mut code: i64 = 0;
    let mut nsfw: i32 = 0;

    while i < payload.len() {
        let tag = pb_read_varint(payload, &mut i)?;
        let wtype = tag & 7;
        match wtype {
            0 => {
                let v = pb_read_varint(payload, &mut i)?;
                if v > 1 && code == 0 { code = v as i64; }
                else if v <= 1 { nsfw = v as i32; }
            }
            1 => { if i + 8 > payload.len() { break; } i += 8; }
            2 => {
                let ln = pb_read_varint(payload, &mut i)? as usize;
                if i + ln > payload.len() { break; }
                let slice = &payload[i..i + ln];
                i += ln;
                if let Ok(s) = std::str::from_utf8(slice) {
                    if !s.is_empty() && !s.bytes().any(|b| b < 32) {
                        if (s.ends_with(".apk") || (s.starts_with("http") && s.contains(".apk"))) && apk.is_empty() {
                            apk = s.to_string();
                        } else if (s.contains(".extension.") || s.starts_with("eu.kanade.") || s.starts_with("tachiyomi.") || (s.matches('.').count() >= 2 && !s.starts_with("http") && !s.contains(' ') && !s.contains('/') && !s.ends_with(".apk") && !s.ends_with(".png") && !s.ends_with(".jpg") && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_'))) && pkg.is_empty() {
                            pkg = s.to_string();
                        } else if pb_is_version_str(s) && version.is_empty() {
                            version = s.to_string();
                        } else if pb_is_lang_str(s) && lang.is_empty() {
                            lang = s.to_string();
                        } else if !s.starts_with("http") {
                            other_strs.push(s.to_string());
                        }
                    }
                }
            }
            5 => { if i + 4 > payload.len() { break; } i += 4; }
            _ => break,
        }
    }

    if !pkg.is_empty() {
        // Derive standard Keiyoushi APK filename if protobuf stores pkg+version without explicit `.apk` field!
        if apk.is_empty() && !version.is_empty() {
            if let Some(after_ext) = pkg.split_once(".extension.").map(|(_, r)| r) {
                apk = format!("tachiyomi-{}-v{}.apk", after_ext, version);
            }
        }
        if !apk.is_empty() {
            let raw_name = other_strs.first().cloned().unwrap_or_else(|| pkg.clone());
            let name = raw_name.strip_prefix("Tachiyomi: ").unwrap_or(&raw_name).to_string();
            let resolved_lang = if !lang.is_empty() {
                lang
            } else {
                pkg.split_once(".extension.")
                    .and_then(|(_, r)| r.split('.').next())
                    .unwrap_or("en")
                    .to_string()
            };
            return Some(RepoExtensionEntry {
                name,
                pkg,
                apk,
                lang: resolved_lang,
                code,
                version: if version.is_empty() { "1.0".into() } else { version },
                nsfw,
            });
        }
    }
    None
}

fn scan_pb_recursive(
    buf: &[u8],
    depth: usize,
    out: &mut Vec<RepoExtensionEntry>,
    seen: &mut std::collections::HashSet<String>,
) {
    if depth > 6 { return; }
    if let Some(entry) = decode_pb_extension_msg(buf) {
        if seen.insert(entry.pkg.clone()) {
            out.push(entry);
        }
        return;
    }
    let mut i = 0usize;
    while i < buf.len() {
        let Some(tag) = pb_read_varint(buf, &mut i) else { break; };
        let wtype = tag & 7;
        match wtype {
            0 => { if pb_read_varint(buf, &mut i).is_none() { break; } }
            1 => { if i + 8 > buf.len() { break; } i += 8; }
            2 => {
                let Some(ln) = pb_read_varint(buf, &mut i) else { break; };
                let ln = ln as usize;
                if i + ln > buf.len() { break; }
                let slice = &buf[i..i + ln];
                i += ln;
                if slice.len() >= 10 {
                    scan_pb_recursive(slice, depth + 1, out, seen);
                }
            }
            5 => { if i + 4 > buf.len() { break; } i += 4; }
            _ => break,
        }
    }
}
