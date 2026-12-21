#![cfg(target_os = "android")]

use jni::objects::{JClass, JObject, JString, JValue};
use jni::JNIEnv;
use jni::JavaVM;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

struct AndroidCtx {
    vm: JavaVM,
    activity_raw: usize,
    data_dir: PathBuf,
    downloads_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub enum SafEvent {
    ExportDone { kind: String, target: String, ok: bool, msg: String },
    ImportReady { kind: String, temp_path: String },
    FolderPicked { kind: String, tree_uri: String, display_label: String },
    AudioStarted { uri: String, title: String },
    AudioAdded { playlist: String, items_json: String },
    MediaCommand { cmd: String },
    ImeSubmit,
}

static ANDROID_CTX: OnceLock<AndroidCtx> = OnceLock::new();
static PENDING_PROGRESS_UPDATES: OnceLock<Mutex<Vec<(String, String, String, String, String, f64, f64)>>> = OnceLock::new();
static PENDING_SAF_EVENTS: OnceLock<Mutex<Vec<SafEvent>>> = OnceLock::new();

pub fn init(app: &slint::android::AndroidApp) {
    let data_dir = app
        .internal_data_path()
        .unwrap_or_else(|| PathBuf::from("/data/data/com.omnimedia.app/files"));
    let downloads_dir = app
        .external_data_path()
        .map(|p| p.join("OmniMedia Music"))
        .unwrap_or_else(|| data_dir.join("downloads"));

    let _ = std::fs::create_dir_all(&data_dir);
    let _ = std::fs::create_dir_all(&downloads_dir);
    let _ = PENDING_PROGRESS_UPDATES.set(Mutex::new(Vec::new()));
    let _ = PENDING_SAF_EVENTS.set(Mutex::new(Vec::new()));

    if let Ok(vm) = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) } {
        let _ = ANDROID_CTX.set(AndroidCtx {
            vm,
            activity_raw: app.activity_as_ptr() as usize,
            data_dir,
            downloads_dir,
        });
    }
}

pub fn internal_data_dir() -> PathBuf {
    ANDROID_CTX
        .get()
        .map(|c| c.data_dir.clone())
        .unwrap_or_else(|| PathBuf::from("/data/data/com.omnimedia.app/files"))
}

pub fn downloads_dir() -> PathBuf {
    ANDROID_CTX
        .get()
        .map(|c| c.downloads_dir.clone())
        .unwrap_or_else(|| internal_data_dir().join("downloads"))
}

pub fn drain_video_progress_updates() -> Vec<(String, String, String, String, String, f64, f64)> {
    let Some(lock) = PENDING_PROGRESS_UPDATES.get() else { return Vec::new(); };
    let Ok(mut g) = lock.lock() else { return Vec::new(); };
    std::mem::take(&mut *g)
}

pub fn drain_saf_events() -> Vec<SafEvent> {
    let Some(lock) = PENDING_SAF_EVENTS.get() else { return Vec::new(); };
    let Ok(mut g) = lock.lock() else { return Vec::new(); };
    std::mem::take(&mut *g)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_omnimedia_app_PlayerActivity_nativeSaveVideoProgress(
    mut env: JNIEnv,
    _cls: JClass,
    j_key: JString,
    j_mtype: JString,
    j_title: JString,
    j_ep_label: JString,
    j_url: JString,
    pos_secs: f64,
    dur_secs: f64,
) {
    let key: String = env.get_string(&j_key).map(|s| s.into()).unwrap_or_default();
    let mtype: String = env.get_string(&j_mtype).map(|s| s.into()).unwrap_or_default();
    let title: String = env.get_string(&j_title).map(|s| s.into()).unwrap_or_default();
    let ep_label: String = env.get_string(&j_ep_label).map(|s| s.into()).unwrap_or_default();
    let url: String = env.get_string(&j_url).map(|s| s.into()).unwrap_or_default();
    if key.is_empty() || dur_secs < 10.0 { return; }
    if let Some(lock) = PENDING_PROGRESS_UPDATES.get() {
        if let Ok(mut g) = lock.lock() {
            g.push((key, mtype, title, ep_label, url, pos_secs, dur_secs));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_omnimedia_app_OmniMediaActivity_nativeOnSafEvent(
    mut env: JNIEnv,
    _cls: JClass,
    j_event_type: JString,
    j_kind: JString,
    j_arg1: JString,
    j_arg2: JString,
    ok: jni::sys::jboolean,
) {
    let ev: String = env.get_string(&j_event_type).map(|s| s.into()).unwrap_or_default();
    let kind: String = env.get_string(&j_kind).map(|s| s.into()).unwrap_or_default();
    let a1: String = env.get_string(&j_arg1).map(|s| s.into()).unwrap_or_default();
    let a2: String = env.get_string(&j_arg2).map(|s| s.into()).unwrap_or_default();
    let is_ok = ok != 0;
    let parsed = match ev.as_str() {
        "export" => Some(SafEvent::ExportDone { kind, target: a1, ok: is_ok, msg: a2 }),
        "import" => Some(SafEvent::ImportReady { kind, temp_path: a1 }),
        "folder" => Some(SafEvent::FolderPicked { kind, tree_uri: a1, display_label: a2 }),
        "audio_started" => Some(SafEvent::AudioStarted { uri: kind, title: a1 }),
        "audio_added" => Some(SafEvent::AudioAdded { playlist: kind, items_json: a1 }),
        "media_cmd" => Some(SafEvent::MediaCommand { cmd: kind }),
        "ime_submit" => Some(SafEvent::ImeSubmit),
        _ => None,
    };
    if let (Some(item), Some(lock)) = (parsed, PENDING_SAF_EVENTS.get()) {
        if let Ok(mut g) = lock.lock() {
            g.push(item);
        }
    }
}

pub fn get_safe_area_insets() -> (f32, f32) {
    let Some(ctx) = ANDROID_CTX.get() else { return (32.0, 16.0); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return (32.0, 16.0); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(val) = env.call_method(&*activity, "getSafeAreaInsets", "()Ljava/lang/String;", &[]) {
        if let Ok(obj) = val.l() {
            let jstr = JString::from(obj);
            let parsed = if let Ok(s) = env.get_string(&jstr) {
                let txt: String = s.into();
                let mut it = txt.split('|');
                let top = it.next().and_then(|v| v.parse::<f32>().ok()).unwrap_or(32.0);
                let bot = it.next().and_then(|v| v.parse::<f32>().ok()).unwrap_or(16.0);
                Some((top, bot))
            } else {
                None
            };
            if let Some(p) = parsed { return p; }
        }
    }
    (32.0, 16.0)
}

pub fn open_url(url: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jurl) = env.new_string(url) {
        let _ = env.call_method(&*activity, "openUrl", "(Ljava/lang/String;)V", &[JValue::Object(&jurl)]);
    }
}

pub fn copy_to_clipboard(text: &str) -> bool {
    let Some(ctx) = ANDROID_CTX.get() else { return false; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return false; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jtxt) = env.new_string(text) {
        return env
            .call_method(&*activity, "copyToClipboard", "(Ljava/lang/String;)Z", &[JValue::Object(&jtxt)])
            .and_then(|v| v.z())
            .unwrap_or(false);
    }
    false
}

pub fn open_video_player(
    url: &str,
    title: &str,
    media_key: &str,
    media_type: &str,
    ep_label: &str,
    start_secs: f64,
    max_height: i32,
    headers_json: &str,
    subs_json: &str,
) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(jurl), Ok(jtitle), Ok(jkey), Ok(jmtype), Ok(jep), Ok(jhdrs), Ok(jsubs)) = (
        env.new_string(url),
        env.new_string(title),
        env.new_string(media_key),
        env.new_string(media_type),
        env.new_string(ep_label),
        env.new_string(headers_json),
        env.new_string(subs_json),
    ) {
        let _ = env.call_method(
            &*activity,
            "openVideoPlayer",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;DILjava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(&jurl),
                JValue::Object(&jtitle),
                JValue::Object(&jkey),
                JValue::Object(&jmtype),
                JValue::Object(&jep),
                JValue::Double(start_secs),
                JValue::Int(max_height),
                JValue::Object(&jhdrs),
                JValue::Object(&jsubs),
            ],
        );
    }
}

pub fn pick_local_media_file(max_height: i32) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    let _ = env.call_method(&*activity, "pickLocalMediaFile", "(I)V", &[JValue::Int(max_height)]);
}

/// Interactive SAF "Save As" picker: copies staged local file into user-selected folder/filename!
pub fn pick_export_file(kind: &str, staged_path: &str, suggested_name: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(jk), Ok(jp), Ok(jn)) = (env.new_string(kind), env.new_string(staged_path), env.new_string(suggested_name)) {
        let _ = env.call_method(
            &*activity,
            "pickExportFile",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
            &[JValue::Object(&jk), JValue::Object(&jp), JValue::Object(&jn)],
        );
    }
}

/// Interactive SAF "Open File" picker: copies user-selected file to temp path and fires `SafEvent::ImportReady`!
pub fn pick_import_file(kind: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jk) = env.new_string(kind) {
        let _ = env.call_method(&*activity, "pickImportFile", "(Ljava/lang/String;)V", &[JValue::Object(&jk)]);
    }
}

/// Interactive SAF Folder picker (`ACTION_OPEN_DOCUMENT_TREE`) for APK install folder or Music Downloads!
pub fn pick_folder_tree(kind: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jk) = env.new_string(kind) {
        let _ = env.call_method(&*activity, "pickFolderTree", "(Ljava/lang/String;)V", &[JValue::Object(&jk)]);
    }
}

/// Copies a local file (e.g. downloaded `.apk` or `.webm`/`.m4a` song) into the user's chosen SAF folder tree URI!
pub fn copy_file_to_folder_tree(tree_uri: &str, src_path: &str, dest_filename: &str, mime: &str) -> bool {
    let Some(ctx) = ANDROID_CTX.get() else { return false; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return false; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(jt), Ok(js), Ok(jd), Ok(jm)) = (
        env.new_string(tree_uri),
        env.new_string(src_path),
        env.new_string(dest_filename),
        env.new_string(mime),
    ) {
        return env
            .call_method(
                &*activity,
                "copyFileToFolderTree",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
                &[JValue::Object(&jt), JValue::Object(&js), JValue::Object(&jd), JValue::Object(&jm)],
            )
            .and_then(|v| v.z())
            .unwrap_or(false);
    }
    false
}

/// On-device NewPipeExtractor audio resolver & cacher (blocking — call inside `spawn_blocking`!)
pub fn resolve_and_cache_web_audio(artist: &str, title: &str, quality: &str, cache_dir: &str, stem: &str) -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return "ERR:Android context missing".into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return "ERR:JNI attach failed".into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(ja), Ok(jt), Ok(jq), Ok(jc), Ok(js)) = (
        env.new_string(artist),
        env.new_string(title),
        env.new_string(quality),
        env.new_string(cache_dir),
        env.new_string(stem),
    ) {
        if let Ok(val) = env.call_method(
            &*activity,
            "resolveAndCacheWebAudio",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(&ja), JValue::Object(&jt), JValue::Object(&jq), JValue::Object(&jc), JValue::Object(&js)],
        ) {
            if let Ok(obj) = val.l() {
                let jstr = JString::from(obj);
                let out = env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| "ERR:UTF8 decode failed".to_string());
                return out;
            }
        }
    }
    "ERR:JNI web audio call failed".into()
}

pub fn audio_play(url_or_path: &str, title: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(jurl), Ok(jtitle)) = (env.new_string(url_or_path), env.new_string(title)) {
        let _ = env.call_method(&*activity, "audioPlay", "(Ljava/lang/String;Ljava/lang/String;)V", &[JValue::Object(&jurl), JValue::Object(&jtitle)]);
    }
}

pub fn audio_toggle_pause() {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    let _ = env.call_method(&*activity, "audioTogglePause", "()V", &[]);
}

pub fn audio_seek(secs: f64) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    let _ = env.call_method(&*activity, "audioSeek", "(D)V", &[JValue::Double(secs)]);
}

pub fn audio_poll_state() -> (bool, f64, f64, bool) {
    let Some(ctx) = ANDROID_CTX.get() else { return (false, 0.0, 0.0, false); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return (false, 0.0, 0.0, false); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(val) = env.call_method(&*activity, "audioPollState", "()Ljava/lang/String;", &[]) {
        if let Ok(obj) = val.l() {
            let jstr = JString::from(obj);
            let parsed = if let Ok(s) = env.get_string(&jstr) {
                let txt: String = s.into();
                let parts: Vec<&str> = txt.split('|').collect();
                if parts.len() == 4 {
                    Some((
                        parts[0] == "1",
                        parts[1].parse::<f64>().unwrap_or(0.0),
                        parts[2].parse::<f64>().unwrap_or(0.0),
                        parts[3] == "1",
                    ))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(p) = parsed { return p; }
        }
    }
    (false, 0.0, 0.0, false)
}

pub fn list_installed_manga_extensions_json() -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return "[]".into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return "[]".into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(val) = env.call_method(&*activity, "listInstalledMangaExtensions", "()Ljava/lang/String;", &[]) {
        if let Ok(obj) = val.l() {
            let jstr = JString::from(obj);
            let out = env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| "[]".to_string());
            return out;
        }
    }
    "[]".into()
}

pub fn install_apk_file(path: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jpath) = env.new_string(path) {
        let _ = env.call_method(&*activity, "installApkFile", "(Ljava/lang/String;)V", &[JValue::Object(&jpath)]);
    }
}

pub fn uninstall_package(pkg: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jpkg) = env.new_string(pkg) {
        let _ = env.call_method(&*activity, "uninstallPackage", "(Ljava/lang/String;)V", &[JValue::Object(&jpkg)]);
    }
}


/// Fast ~1-2s direct HTTPS audio stream URL resolver (streams straight into Media3 without waiting for full file download!)
pub fn resolve_web_audio_url(artist: &str, title: &str, quality: &str) -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return "ERR:Android context missing".into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return "ERR:JNI attach failed".into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(ja), Ok(jt), Ok(jq)) = (env.new_string(artist), env.new_string(title), env.new_string(quality)) {
        if let Ok(val) = env.call_method(
            &*activity,
            "resolveWebAudioUrl",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(&ja), JValue::Object(&jt), JValue::Object(&jq)],
        ) {
            if let Ok(obj) = val.l() {
                let jstr = JString::from(obj);
                let out = env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| "ERR:UTF8 decode failed".to_string());
                return out;
            }
        }
    }
    "ERR:JNI stream URL call failed".into()
}

pub fn list_loaded_manga_sources_json() -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return "[]".into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return "[]".into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(val) = env.call_method(&*activity, "listLoadedMangaSources", "()Ljava/lang/String;", &[]) {
        if let Ok(obj) = val.l() {
            let jstr = JString::from(obj);
            let out = env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| "[]".to_string());
            return out;
        }
    }
    "[]".into()
}

pub fn mihon_search_manga(source_key: &str, query: &str, page: i32) -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return r#"{"ok":false,"error":"No Android ctx"}"#.into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return r#"{"ok":false,"error":"JNI attach failed"}"#.into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(js), Ok(jq)) = (env.new_string(source_key), env.new_string(query)) {
        if let Ok(val) = env.call_method(
            &*activity,
            "mihonSearchManga",
            "(Ljava/lang/String;Ljava/lang/String;I)Ljava/lang/String;",
            &[JValue::Object(&js), JValue::Object(&jq), JValue::Int(page)],
        ) {
            if let Ok(obj) = val.l() {
                let jstr = JString::from(obj);
                let out = env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| r#"{"ok":false,"error":"Decode error"}"#.to_string());
                return out;
            }
        }
    }
    r#"{"ok":false,"error":"JNI search call failed"}"#.into()
}

pub fn mihon_fetch_chapters(source_key: &str, manga_url: &str, manga_title: &str) -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return r#"{"ok":false,"error":"No Android ctx"}"#.into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return r#"{"ok":false,"error":"JNI attach failed"}"#.into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(js), Ok(ju), Ok(jt)) = (env.new_string(source_key), env.new_string(manga_url), env.new_string(manga_title)) {
        if let Ok(val) = env.call_method(
            &*activity,
            "mihonFetchChapters",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(&js), JValue::Object(&ju), JValue::Object(&jt)],
        ) {
            if let Ok(obj) = val.l() {
                let jstr = JString::from(obj);
                let out = env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| r#"{"ok":false,"error":"Decode error"}"#.to_string());
                return out;
            }
        }
    }
    r#"{"ok":false,"error":"JNI chapters call failed"}"#.into()
}

pub fn mihon_fetch_pages(source_key: &str, chapter_url: &str) -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return r#"{"ok":false,"error":"No Android ctx"}"#.into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return r#"{"ok":false,"error":"JNI attach failed"}"#.into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(js), Ok(ju)) = (env.new_string(source_key), env.new_string(chapter_url)) {
        if let Ok(val) = env.call_method(
            &*activity,
            "mihonFetchPages",
            "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(&js), JValue::Object(&ju)],
        ) {
            if let Ok(obj) = val.l() {
                let jstr = JString::from(obj);
                let out = env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| r#"{"ok":false,"error":"Decode error"}"#.to_string());
                return out;
            }
        }
    }
    r#"{"ok":false,"error":"JNI pages call failed"}"#.into()
}


/// Downloads a single manga page through the extension's own OkHttp client (runs descrambler interceptors!).
pub fn mihon_fetch_page_image(source_key: &str, index: i32, page_url: &str, image_url: &str) -> Option<Vec<u8>> {
    let ctx = ANDROID_CTX.get()?;
    let mut env = ctx.vm.attach_current_thread().ok()?;
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    let js = env.new_string(source_key).ok()?;
    let jp = env.new_string(page_url).ok()?;
    let ji = env.new_string(image_url).ok()?;
    let val = env.call_method(
        &*activity,
        "mihonFetchPageImage",
        "(Ljava/lang/String;ILjava/lang/String;Ljava/lang/String;)[B",
        &[JValue::Object(&js), JValue::Int(index), JValue::Object(&jp), JValue::Object(&ji)],
    ).ok()?;
    let obj = val.l().ok()?;
    if obj.is_null() { return None; }
    let jarr = jni::objects::JByteArray::from(obj);
    env.convert_byte_array(&jarr).ok().filter(|b| b.len() > 32)
}

pub fn mihon_fetch_cover_image(source_key: &str, cover_url: &str) -> Option<Vec<u8>> {
    let ctx = ANDROID_CTX.get()?;
    let mut env = ctx.vm.attach_current_thread().ok()?;
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    let js = env.new_string(source_key).ok()?;
    let ju = env.new_string(cover_url).ok()?;
    let val = env.call_method(
        &*activity,
        "mihonFetchCoverImage",
        "(Ljava/lang/String;Ljava/lang/String;)[B",
        &[JValue::Object(&js), JValue::Object(&ju)],
    ).ok()?;
    let obj = val.l().ok()?;
    if obj.is_null() { return None; }
    let jarr = jni::objects::JByteArray::from(obj);
    env.convert_byte_array(&jarr).ok().filter(|b| b.len() > 32)
}


pub fn pick_local_audio_only(for_playlist: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jp) = env.new_string(for_playlist) {
        let _ = env.call_method(&*activity, "pickLocalAudioOnly", "(Ljava/lang/String;)V", &[JValue::Object(&jp)]);
    }
}

pub fn list_audio_files_in_tree_json(tree_uri: &str) -> String {
    let Some(ctx) = ANDROID_CTX.get() else { return "[]".into(); };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return "[]".into(); };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let Ok(jt) = env.new_string(tree_uri) {
        if let Ok(val) = env.call_method(&*activity, "listAudioFilesInTree", "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&jt)]) {
            if let Ok(obj) = val.l() {
                let jstr = JString::from(obj);
                return env.get_string(&jstr).map(|s| s.into()).unwrap_or_else(|_| "[]".to_string());
            }
        }
    }
    "[]".into()
}


pub fn audio_play_meta(url_or_path: &str, title: &str, artist: &str, artwork_url: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(ju), Ok(jt), Ok(ja), Ok(jw)) = (
        env.new_string(url_or_path),
        env.new_string(title),
        env.new_string(artist),
        env.new_string(artwork_url),
    ) {
        let _ = env.call_method(
            &*activity,
            "audioPlayMeta",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
            &[JValue::Object(&ju), JValue::Object(&jt), JValue::Object(&ja), JValue::Object(&jw)],
        );
    }
}


pub fn hide_soft_keyboard() {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    let _ = env.call_method(&*activity, "hideSoftKeyboard", "()V", &[]);
}

pub fn audio_play_meta_full(url_or_path: &str, title: &str, artist: &str, album: &str, artwork_url: &str) {
    let Some(ctx) = ANDROID_CTX.get() else { return; };
    let Ok(mut env) = ctx.vm.attach_current_thread() else { return; };
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(ctx.activity_raw as jni::sys::jobject) });
    if let (Ok(ju), Ok(jt), Ok(ja), Ok(jalb), Ok(jw)) = (
        env.new_string(url_or_path),
        env.new_string(title),
        env.new_string(artist),
        env.new_string(album),
        env.new_string(artwork_url),
    ) {
        let _ = env.call_method(
            &*activity,
            "audioPlayMetaFull",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(&ju),
                JValue::Object(&jt),
                JValue::Object(&ja),
                JValue::Object(&jalb),
                JValue::Object(&jw),
            ],
        );
    }
}
