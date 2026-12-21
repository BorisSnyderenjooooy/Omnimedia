use anyhow::{bail, Context, Result};
use reqwest::Client;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Zero-Setup Self-Contained APK Runtime Manager (Suwayomi-Server + bundled JRE).
///
/// On startup, OmniMedia checks if Suwayomi-Server is already running on `127.0.0.1:4567`.
/// If not, it checks `~/.local/share/omnimedia/runtime/suwayomi/`. If missing, it
/// automatically downloads the official `linux-x64.tar.gz` bundle (which includes the JRE)
/// from GitHub Releases, extracts it, and starts it headless in the background.
pub struct SidecarManager {
    runtime_dir: PathBuf,
    child: Arc<Mutex<Option<Child>>>,
}

impl SidecarManager {
    pub fn new(data_dir: &Path) -> Result<Self> {
        let runtime_dir = data_dir.join("runtime").join("suwayomi");
        fs::create_dir_all(&runtime_dir)?;
        Ok(Self {
            runtime_dir,
            child: Arc::new(Mutex::new(None)),
        })
    }

    pub async fn ensure_started<F>(&self, suwayomi_url: &str, on_status: F) -> Result<()>
    where
        F: Fn(String) + Send + Sync + 'static,
    {
        let client = Client::builder()
            .user_agent("OmniMedia-Linux/0.5.0")
            .timeout(Duration::from_secs(300))
            .build()?;

        // 1. Already running?
        if is_server_alive(&client, suwayomi_url).await {
            on_status("APK Runtime ready (Suwayomi-Server active)".into());
            return Ok(());
        }

        // 2. Check if already installed locally (or system `suwayomi-server` binary)
        let mut launch_cmd = find_local_launcher(&self.runtime_dir);
        if launch_cmd.is_none() && system_has_suwayomi() {
            launch_cmd = Some(Launcher::SystemBinary);
        }

        // 3. Auto-download self-contained Linux x64 bundle (includes JRE!) if not found
        if launch_cmd.is_none() {
            on_status("First launch: downloading built-in APK runtime (Suwayomi-Server + JRE)...".into());
            self.download_and_extract_bundle(&client, &on_status).await?;
            launch_cmd = find_local_launcher(&self.runtime_dir);
        }

        let Some(launcher) = launch_cmd else {
            bail!("Could not locate Suwayomi-Server launcher after extraction");
        };

        // 4. Spawn headless in background
        on_status("Starting built-in APK runtime...".into());
        let child = spawn_headless(&launcher, &self.runtime_dir)?;
        *self.child.lock().unwrap() = Some(child);

        // 5. Wait up to 35 seconds for HTTP API to come online
        for _ in 0..70 {
            if is_server_alive(&client, suwayomi_url).await {
                on_status("Built-in APK runtime ready — all .apk extensions active!".into());
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        on_status("APK runtime is still warming up in the background...".into());
        Ok(())
    }

    async fn download_and_extract_bundle<F>(&self, client: &Client, on_status: &F) -> Result<()>
    where
        F: Fn(String),
    {
        let rel: Value = client
            .get("https://api.github.com/repos/Suwayomi/Suwayomi-Server/releases/latest")
            .send()
            .await
            .context("Failed to query Suwayomi-Server GitHub releases")?
            .json()
            .await?;

        let assets = rel["assets"].as_array().context("No assets in Suwayomi release")?;
        let asset = assets
            .iter()
            .find(|a| {
                let name = a["name"].as_str().unwrap_or("");
                name.contains("linux-x64") && name.ends_with(".tar.gz")
            })
            .context("No linux-x64.tar.gz bundle found in latest Suwayomi release")?;

        let dl_url = asset["browser_download_url"]
            .as_str()
            .context("Missing download URL")?;
        let file_name = asset["name"].as_str().unwrap_or("suwayomi-linux-x64.tar.gz");

        on_status(format!("Downloading {} (~90MB, one-time setup)...", file_name));
        let bytes = client
            .get(dl_url)
            .send()
            .await
            .context("Failed downloading Suwayomi bundle")?
            .bytes()
            .await?;

        let archive_path = self.runtime_dir.join(file_name);
        fs::write(&archive_path, &bytes)?;

        on_status("Extracting built-in APK runtime...".into());
        let status = Command::new("tar")
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&self.runtime_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("Failed to run `tar` to extract Suwayomi bundle")?;

        let _ = fs::remove_file(&archive_path);
        if !status.success() {
            bail!("tar extraction failed");
        }
        Ok(())
    }
}

impl Drop for SidecarManager {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

enum Launcher {
    SystemBinary,
    BundledJreAndJar { java_bin: PathBuf, jar_path: PathBuf },
    ShellScript(PathBuf),
}

fn system_has_suwayomi() -> bool {
    Command::new("which")
        .arg("suwayomi-server")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn find_local_launcher(root: &Path) -> Option<Launcher> {
    let mut java_bin: Option<PathBuf> = None;
    let mut jar_path: Option<PathBuf> = None;
    let mut script_path: Option<PathBuf> = None;

    fn walk(dir: &Path, java_bin: &mut Option<PathBuf>, jar_path: &mut Option<PathBuf>, script_path: &mut Option<PathBuf>, depth: usize) {
        if depth > 4 { return; }
        let Ok(entries) = fs::read_dir(dir) else { return; };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, java_bin, jar_path, script_path, depth + 1);
            } else if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                if name == "java" && p.parent().and_then(|d| d.file_name()).and_then(|n| n.to_str()) == Some("bin") {
                    *java_bin = Some(p);
                } else if name.to_lowercase().ends_with(".jar") && !name.to_lowercase().contains("launcher") && (name.to_lowercase().contains("suwayomi-server") || name.to_lowercase().contains("tachidesk") || (jar_path.is_none() && name.to_lowercase().contains("suwayomi"))) {
                    *jar_path = Some(p);
                } else if name.contains("suwayomi-launcher") && name.ends_with(".sh") {
                    *script_path = Some(p);
                }
            }
        }
    }

    walk(root, &mut java_bin, &mut jar_path, &mut script_path, 0);

    if let (Some(j), Some(jar)) = (java_bin, jar_path) {
        return Some(Launcher::BundledJreAndJar { java_bin: j, jar_path: jar });
    }
    if let Some(sh) = script_path {
        return Some(Launcher::ShellScript(sh));
    }
    None
}

fn spawn_headless(launcher: &Launcher, runtime_dir: &Path) -> Result<Child> {
    let data_root = runtime_dir.join("data");
    fs::create_dir_all(&data_root)?;

    match launcher {
        Launcher::SystemBinary => Command::new("suwayomi-server")
            .env("SUWAYOMI_INITIAL_OPEN_IN_BROWSER_ENABLED", "false")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Failed to start system suwayomi-server"),
        Launcher::BundledJreAndJar { java_bin, jar_path } => Command::new(java_bin)
            .arg("-Djava.awt.headless=true")
            .arg("-Dsuwayomi.tachidesk.config.server.initialOpenInBrowserEnabled=false")
            .arg("-Dsuwayomi.tachidesk.config.server.systemTrayEnabled=false")
            .arg(format!("-Dsuwayomi.tachidesk.config.server.rootDir={}", data_root.display()))
            .arg("-jar")
            .arg(jar_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Failed to start bundled JRE + Suwayomi-Server jar"),
        Launcher::ShellScript(sh) => Command::new("sh")
            .arg(sh)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Failed to start Suwayomi launcher script"),
    }
}

async fn is_server_alive(client: &Client, base_url: &str) -> bool {
    let url = format!("{}/api/v1/source/list", base_url.trim_end_matches('/'));
    client
        .get(&url)
        .timeout(Duration::from_millis(800))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}
