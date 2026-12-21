use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "android" {
        println!("cargo:rerun-if-changed=ui/mobile.slint");
        slint_build::compile("ui/mobile.slint").expect("Failed to compile Mobile Slint UI");
    } else {
        println!("cargo:rerun-if-changed=ui/app.slint");
        slint_build::compile("ui/app.slint").expect("Failed to compile Desktop Slint UI");
    }

    println!("cargo:rerun-if-env-changed=OMNIMEDIA_ICON");
    println!("cargo:rerun-if-changed=assets/icon.png");
    println!("cargo:rerun-if-changed=assets/default_icon.png");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let dest = out_dir.join("app_icon.png");

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(custom) = env::var("OMNIMEDIA_ICON") {
        candidates.push(PathBuf::from(custom));
    }
    candidates.push(PathBuf::from("assets/icon.png"));
    if let Ok(home) = env::var("HOME") {
        let dl_icon = PathBuf::from(home).join("Downloads").join("Omnimedia.png");
        if dl_icon.exists() {
            println!("cargo:rerun-if-changed={}", dl_icon.display());
            candidates.push(dl_icon);
        }
    }
    candidates.push(PathBuf::from("assets/default_icon.png"));

    let chosen = candidates
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("assets/default_icon.png"));

    if Path::new(&chosen).is_file() {
        fs::copy(&chosen, &dest).expect("Failed to embed app icon into build output");
        // Also populate Android app icon drawable automatically if android/ exists
        let android_icon = PathBuf::from("android/app/src/main/res/drawable/ic_launcher.png");
        if let Some(parent) = android_icon.parent() {
            if parent.exists() || fs::create_dir_all(parent).is_ok() {
                let _ = fs::copy(&chosen, &android_icon);
            }
        }
    } else {
        panic!("Could not locate any app icon to embed");
    }
}
