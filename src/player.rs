use anyhow::{bail, Result};
use libmpv2_sys as mpv;
use slint::{BorrowedOpenGLTextureBuilder, BorrowedOpenGLTextureOrigin, GraphicsAPI, Image, RenderingState};
use std::ffi::{CStr, CString};
use std::num::NonZeroU32;
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

extern "C" {
    fn setlocale(category: c_int, locale: *const c_char) -> *const c_char;
}

const LC_NUMERIC_LINUX: c_int = 1;

// OpenGL constants
const GL_FRAMEBUFFER: c_uint = 0x8D40;
const GL_FRAMEBUFFER_BINDING: c_uint = 0x8CA6;
const GL_COLOR_ATTACHMENT0: c_uint = 0x8CE0;
const GL_TEXTURE_2D: c_uint = 0x0DE1;
const GL_TEXTURE_MIN_FILTER: c_uint = 0x2801;
const GL_TEXTURE_MAG_FILTER: c_uint = 0x2800;
const GL_TEXTURE_WRAP_S: c_uint = 0x2802;
const GL_TEXTURE_WRAP_T: c_uint = 0x2803;
const GL_LINEAR: c_int = 0x2601;
const GL_CLAMP_TO_EDGE: c_int = 0x812F;
const GL_RGBA: c_uint = 0x1908;
const GL_RGBA8: c_int = 0x8058;
const GL_UNSIGNED_BYTE: c_uint = 0x1401;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub id: i64,
    pub label: String,
    pub selected: bool,
}

#[derive(Debug, Clone)]
pub struct ActiveMediaMeta {
    pub path: String,
    pub media_key: String,
    pub title: String,
    pub episode_label: String,
}

#[derive(Debug, Clone, Default)]
pub struct PlaybackStatus {
    pub is_playing: bool,
    pub is_muted: bool,
    pub speed: f64,
    pub is_buffering: bool,
    pub buffer_percent: i32,
    pub position: f64,
    pub duration: f64,
    pub resolution_badge: String,
    pub audio_info: String,
    pub eof_reached: bool,
    pub title: Option<String>,
    pub audio_tracks: Vec<TrackInfo>,
    pub sub_tracks: Vec<TrackInfo>,
    pub active_audio_label: String,
    pub active_sub_label: String,
}

enum PlayerCmd {
    Load {
        path: String,
        media_key: String,
        title: String,
        episode_label: String,
        start_secs: f64,
        http_headers: Vec<(String, String)>,
        audio_only: bool,
    },
    AddSubUrl {
        url: String,
        title: String,
        lang: String,
    },
    TogglePause,
    Stop,
    SeekAbs(f64),
    SeekRel(f64),
    SetVolume(f64),
    SetAudioTrack(i64),
    SetSubTrack(i64),
    SetSpeed(f64),
    ToggleMute,
    SetMaxHeight(i32),
    SetProxy { enabled: bool, url: String },
    PopoutMpv,
    Shutdown,
}

#[derive(Clone, Copy)]
pub struct SendMpvHandle(pub *mut mpv::mpv_handle);
unsafe impl Send for SendMpvHandle {}
unsafe impl Sync for SendMpvHandle {}

pub struct MediaPlayer {
    tx: mpsc::Sender<PlayerCmd>,
    pub mpv_handle: SendMpvHandle,
    pub has_active_video: Arc<AtomicBool>,
    pub max_video_height: Arc<AtomicI32>,
    latest_status: Arc<Mutex<PlaybackStatus>>,
    current_meta: Arc<Mutex<Option<ActiveMediaMeta>>>,
    _worker: Option<thread::JoinHandle<()>>,
}

impl MediaPlayer {
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<PlayerCmd>();
        let latest_status = Arc::new(Mutex::new(PlaybackStatus::default()));
        let current_meta = Arc::new(Mutex::new(None));
        let has_active_video = Arc::new(AtomicBool::new(false));
        let max_video_height = Arc::new(AtomicI32::new(0));

        let status_bg = latest_status.clone();
        let meta_bg = current_meta.clone();
        let active_vid_bg = has_active_video.clone();
        let max_h_bg = max_video_height.clone();

        let (init_tx, init_rx) = mpsc::channel::<Result<SendMpvHandle>>();

        let worker = thread::spawn(move || {
            unsafe {
                setlocale(LC_NUMERIC_LINUX, b"C\0".as_ptr() as *const c_char);

                let ctx = mpv::mpv_create();
                if ctx.is_null() {
                    let _ = init_tx.send(Err(anyhow::anyhow!("mpv_create() returned null")));
                    return;
                }

                // True native 4K/8K zero-copy OpenGL libmpv config (non-blocking, butter-smooth FPS!)
                set_opt(ctx, "vo", "libmpv");
                set_opt(ctx, "ao", "pipewire,pulse,alsa");
                set_opt(ctx, "hwdec", "auto-safe");
                set_opt(ctx, "gpu-hwdec-interop", "auto");
                set_opt(ctx, "video-timing-offset", "0");
                set_opt(ctx, "cache", "yes");
                set_opt(ctx, "demuxer-max-bytes", "200MiB");
                set_opt(ctx, "demuxer-readahead-secs", "25");
                set_opt(ctx, "keep-open", "yes");
                set_opt(ctx, "sub-auto", "fuzzy");
                set_opt(ctx, "sub-font-size", "46");
                set_opt(ctx, "tone-mapping", "auto");
                set_opt(ctx, "audio-channels", "auto-safe");
                set_opt(ctx, "volume", "85");

                if mpv::mpv_initialize(ctx) < 0 {
                    mpv::mpv_terminate_destroy(ctx);
                    let _ = init_tx.send(Err(anyhow::anyhow!("mpv_initialize() failed")));
                    return;
                }

                let _ = init_tx.send(Ok(SendMpvHandle(ctx)));

                let mut last_poll = Instant::now();

                loop {
                    while let Ok(cmd) = rx.try_recv() {
                        match cmd {
                            PlayerCmd::Load { path, media_key, title, episode_label, start_secs, http_headers, audio_only } => {
                                *meta_bg.lock().unwrap() = Some(ActiveMediaMeta {
                                    path: path.clone(),
                                    media_key,
                                    title: title.clone(),
                                    episode_label,
                                });
                                let is_aud = audio_only || is_audio_file(&path);
                                active_vid_bg.store(!is_aud, Ordering::SeqCst);
                                set_prop_string(ctx, "vid", if is_aud { "no" } else { "auto" });

                                let mut remaining_headers = Vec::new();
                                let mut custom_ua: Option<String> = None;
                                for (k, v) in &http_headers {
                                    if k.eq_ignore_ascii_case("user-agent") {
                                        custom_ua = Some(v.clone());
                                    } else {
                                        remaining_headers.push(format!("{}: {}", k, v));
                                    }
                                }
                                if let Some(ua) = custom_ua {
                                    set_prop_string(ctx, "user-agent", &ua);
                                }
                                if !remaining_headers.is_empty() {
                                    set_prop_string(ctx, "http-header-fields", &remaining_headers.join(","));
                                } else {
                                    set_prop_string(ctx, "http-header-fields", "");
                                }
                                if start_secs > 1.0 {
                                    set_prop_string(ctx, "start", &format!("{:.1}", start_secs));
                                } else {
                                    set_prop_string(ctx, "start", "0");
                                }
                                mpv_cmd(ctx, &["loadfile", &path, "replace"]);
                                set_prop_bool(ctx, "pause", false);
                                if let Ok(mut st) = status_bg.lock() {
                                    st.is_buffering = true;
                                    st.buffer_percent = 0;
                                    st.is_playing = true;
                                    st.position = 0.0;
                                    st.duration = 0.0;
                                    st.eof_reached = false;
                                    st.title = Some(title);
                                }
                            }
                            PlayerCmd::AddSubUrl { url, title, lang } => {
                                mpv_cmd(ctx, &["sub-add", &url, "auto", &title, &lang]);
                            }
                            PlayerCmd::TogglePause => {
                                let paused = get_prop_bool(ctx, "pause").unwrap_or(false);
                                set_prop_bool(ctx, "pause", !paused);
                            }
                            PlayerCmd::Stop => {
                                active_vid_bg.store(false, Ordering::SeqCst);
                                mpv_cmd(ctx, &["stop"]);
                                if let Ok(mut st) = status_bg.lock() {
                                    st.is_playing = false;
                                    st.is_buffering = false;
                                    st.position = 0.0;
                                    st.resolution_badge.clear();
                                }
                            }
                            PlayerCmd::SeekAbs(secs) => {
                                mpv_cmd(ctx, &["seek", &format!("{:.2}", secs.max(0.0)), "absolute"]);
                            }
                            PlayerCmd::SeekRel(delta) => {
                                mpv_cmd(ctx, &["seek", &format!("{:.2}", delta), "relative"]);
                            }
                            PlayerCmd::SetVolume(vol) => {
                                set_prop_f64(ctx, "volume", vol.clamp(0.0, 130.0));
                            }
                            PlayerCmd::SetAudioTrack(id) => {
                                set_prop_string(ctx, "aid", &id.to_string());
                            }
                            PlayerCmd::SetSubTrack(id) => {
                                if id <= 0 {
                                    set_prop_string(ctx, "sid", "no");
                                } else {
                                    set_prop_string(ctx, "sid", &id.to_string());
                                }
                            }
                            PlayerCmd::SetSpeed(spd) => {
                                set_prop_f64(ctx, "speed", spd.clamp(0.25, 3.0));
                            }
                            PlayerCmd::ToggleMute => {
                                let muted = get_prop_bool(ctx, "mute").unwrap_or(false);
                                set_prop_bool(ctx, "mute", !muted);
                            }
                            PlayerCmd::SetMaxHeight(mh) => {
                                max_h_bg.store(mh.max(0), Ordering::SeqCst);
                                if mh > 0 && mh <= 1080 {
                                    set_prop_string(ctx, "scale", "bilinear");
                                    set_prop_string(ctx, "dscale", "bilinear");
                                    set_prop_string(ctx, "cscale", "bilinear");
                                    set_prop_string(ctx, "correct-downscaling", "no");
                                    set_prop_string(ctx, "demuxer-max-bytes", "64MiB");
                                } else {
                                    set_prop_string(ctx, "scale", "spline36");
                                    set_prop_string(ctx, "dscale", "mitchell");
                                    set_prop_string(ctx, "correct-downscaling", "yes");
                                    set_prop_string(ctx, "demuxer-max-bytes", "200MiB");
                                }
                            }
                            PlayerCmd::SetProxy { enabled, url } => {
                                let clean = url.trim();
                                if enabled && (clean.starts_with("http://") || clean.starts_with("https://")) {
                                    set_prop_string(ctx, "http-proxy", clean);
                                } else {
                                    set_prop_string(ctx, "http-proxy", "");
                                }
                            }
                            PlayerCmd::PopoutMpv => {
                                let pos = get_prop_f64(ctx, "time-pos").unwrap_or(0.0);
                                let path_opt = meta_bg.lock().unwrap().as_ref().map(|m| m.path.clone());
                                active_vid_bg.store(false, Ordering::SeqCst);
                                mpv_cmd(ctx, &["stop"]);
                                if let Some(path) = path_opt {
                                    let mut c = Command::new("mpv");
                                    c.arg("--hwdec=auto-safe").arg("--ao=pipewire,pulse,alsa").arg("--osc=yes");
                                    if pos > 1.0 { c.arg(format!("--start={:.1}", pos)); }
                                    let _ = c.arg(&path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
                                }
                            }
                            PlayerCmd::Shutdown => {
                                mpv::mpv_terminate_destroy(ctx);
                                return;
                            }
                        }
                    }

                    // Drain mpv events quickly without blocking
                    loop {
                        let ev = mpv::mpv_wait_event(ctx, 0.0);
                        if ev.is_null() || (*ev).event_id == mpv::mpv_event_id_MPV_EVENT_NONE {
                            break;
                        }
                    }

                    // Poll status every 400ms
                    if last_poll.elapsed() >= Duration::from_millis(400) {
                        last_poll = Instant::now();
                        let idle = get_prop_bool(ctx, "idle-active").unwrap_or(true);
                        let paused = get_prop_bool(ctx, "pause").unwrap_or(false);
                        let core_idle = get_prop_bool(ctx, "core-idle").unwrap_or(false);
                        let paused_for_cache = get_prop_bool(ctx, "paused-for-cache").unwrap_or(false);
                        let cache_pct = get_prop_i64(ctx, "cache-buffering-state").unwrap_or(100) as i32;
                        let pos = get_prop_f64(ctx, "time-pos").unwrap_or(0.0);
                        let dur = get_prop_f64(ctx, "duration").unwrap_or(0.0);
                        let vw = get_prop_i64(ctx, "dwidth").unwrap_or(0) as i32;
                        let vh = get_prop_i64(ctx, "dheight").unwrap_or(0) as i32;
                        let is_muted = get_prop_bool(ctx, "mute").unwrap_or(false);
                        let speed = get_prop_f64(ctx, "speed").unwrap_or(1.0);
                        let eof_reached = get_prop_bool(ctx, "eof-reached").unwrap_or(false);
                        let acodec = get_prop_string(ctx, "audio-codec-name").unwrap_or_default().to_uppercase();
                        let srate = get_prop_i64(ctx, "audio-params/samplerate").unwrap_or(0);
                        let audio_info = match (acodec.is_empty(), srate > 0) {
                            (false, true) => format!("{} • {:.1} kHz", acodec, srate as f64 / 1000.0),
                            (false, false) => acodec,
                            _ => String::new(),
                        };
                        let cap_h = max_h_bg.load(Ordering::Relaxed);

                        let res_badge = if vw > 0 && vh > 0 {
                            let src_tag = if vh >= 4320 { "8K" }
                                else if vh >= 2160 || vw >= 3840 { "4K" }
                                else if vh >= 1440 { "1440p" }
                                else if vh >= 1080 { "1080p" }
                                else if vh >= 720 { "720p" }
                                else { "SD" };
                            if cap_h > 0 && vh > cap_h {
                                format!("{}p ↓ from {} • GPU", cap_h, src_tag)
                            } else {
                                format!("{} • {}×{} • GPU", src_tag, vw, vh)
                            }
                        } else {
                            String::new()
                        };

                        let (audio_tracks, sub_tracks, active_audio_label, active_sub_label) = read_tracks(ctx);
                        let custom_title = meta_bg.lock().unwrap().as_ref().map(|m| m.title.clone()).filter(|s| !s.is_empty());
                        let title = custom_title.or_else(|| get_prop_string(ctx, "media-title"));
                        let is_buffering = !idle && (paused_for_cache || (core_idle && !paused && dur <= 0.1));

                        if let Ok(mut st) = status_bg.lock() {
                            st.is_playing = !idle && !paused;
                            st.is_muted = is_muted;
                            st.speed = speed;
                            st.is_buffering = is_buffering;
                            st.buffer_percent = cache_pct.clamp(0, 100);
                            st.position = pos;
                            st.duration = dur;
                            st.resolution_badge = res_badge;
                            st.audio_info = audio_info;
                            st.eof_reached = eof_reached;
                            st.title = title;
                            st.audio_tracks = audio_tracks;
                            st.sub_tracks = sub_tracks;
                            st.active_audio_label = active_audio_label;
                            st.active_sub_label = active_sub_label;
                        }
                    }

                    thread::sleep(Duration::from_millis(16));
                }
            }
        });

        match init_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(mpv_handle)) => Ok(Self {
                tx,
                mpv_handle,
                has_active_video,
                max_video_height,
                latest_status,
                current_meta,
                _worker: Some(worker),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => bail!("Timed out initializing libmpv"),
        }
    }

    pub fn play(&self, path: &str, media_key: String, title: String, episode_label: String, start_secs: f64, http_headers: Vec<(String, String)>) {
        let _ = self.tx.send(PlayerCmd::Load {
            path: path.to_string(),
            media_key,
            title,
            episode_label,
            start_secs,
            http_headers,
            audio_only: false,
        });
    }

    pub fn play_audio(&self, path: &str, media_key: String, title: String, episode_label: String) {
        let _ = self.tx.send(PlayerCmd::Load {
            path: path.to_string(),
            media_key,
            title,
            episode_label,
            start_secs: 0.0,
            http_headers: Vec::new(),
            audio_only: true,
        });
    }

    pub fn add_external_sub(&self, url: &str, title: &str, lang: &str) {
        let _ = self.tx.send(PlayerCmd::AddSubUrl {
            url: url.to_string(),
            title: title.to_string(),
            lang: lang.to_string(),
        });
    }

    pub fn toggle_pause(&self) { let _ = self.tx.send(PlayerCmd::TogglePause); }
    pub fn stop(&self) { let _ = self.tx.send(PlayerCmd::Stop); }
    pub fn seek_absolute(&self, secs: f64) { let _ = self.tx.send(PlayerCmd::SeekAbs(secs)); }
    pub fn seek_relative(&self, delta: f64) { let _ = self.tx.send(PlayerCmd::SeekRel(delta)); }
    pub fn set_volume(&self, vol: f64) { let _ = self.tx.send(PlayerCmd::SetVolume(vol)); }
    pub fn set_audio_track(&self, id: i64) { let _ = self.tx.send(PlayerCmd::SetAudioTrack(id)); }
    pub fn set_sub_track(&self, id: i64) { let _ = self.tx.send(PlayerCmd::SetSubTrack(id)); }
    pub fn set_speed(&self, speed: f64) { let _ = self.tx.send(PlayerCmd::SetSpeed(speed)); }
    pub fn toggle_mute(&self) { let _ = self.tx.send(PlayerCmd::ToggleMute); }
    pub fn set_max_video_height(&self, max_h: i32) {
        self.max_video_height.store(max_h.max(0), Ordering::SeqCst);
        let _ = self.tx.send(PlayerCmd::SetMaxHeight(max_h));
    }
    pub fn set_proxy(&self, enabled: bool, url: &str) {
        let _ = self.tx.send(PlayerCmd::SetProxy { enabled, url: url.to_string() });
    }
    pub fn popout_native_mpv(&self) { let _ = self.tx.send(PlayerCmd::PopoutMpv); }

    pub fn status(&self) -> PlaybackStatus {
        self.latest_status.lock().unwrap().clone()
    }

    pub fn current_meta(&self) -> Option<ActiveMediaMeta> {
        self.current_meta.lock().unwrap().clone()
    }
}

impl Drop for MediaPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(PlayerCmd::Shutdown);
    }
}

// =========================================================================
// Double-Buffered Zero-Copy OpenGL GPU Renderer (Locked 60-144 FPS!)
// =========================================================================
struct GlFns {
    gen_framebuffers: unsafe extern "C" fn(c_int, *mut c_uint),
    delete_framebuffers: unsafe extern "C" fn(c_int, *const c_uint),
    bind_framebuffer: unsafe extern "C" fn(c_uint, c_uint),
    gen_textures: unsafe extern "C" fn(c_int, *mut c_uint),
    delete_textures: unsafe extern "C" fn(c_int, *const c_uint),
    bind_texture: unsafe extern "C" fn(c_uint, c_uint),
    tex_image_2d: unsafe extern "C" fn(c_uint, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint, *const c_void),
    tex_parameter_i: unsafe extern "C" fn(c_uint, c_uint, c_int),
    framebuffer_texture_2d: unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint, c_int),
    get_integer_v: unsafe extern "C" fn(c_uint, *mut c_int),
}

pub struct OpenGlMpvRenderer {
    mpv_handle: SendMpvHandle,
    has_active_video: Arc<AtomicBool>,
    max_video_height: Arc<AtomicI32>,
    render_ctx: *mut mpv::mpv_render_context,
    gl: Option<GlFns>,
    // Double-buffered ping-pong FBOs & Textures so Slint always sees a fresh texture handle!
    fbos: [c_uint; 2],
    texs: [c_uint; 2],
    tex_sizes: [(i32, i32); 2],
    back_idx: usize,
    rendered_this_frame: bool,
    redraw_pending: Arc<AtomicBool>,
    wakeup_box: *mut Box<dyn Fn() + Send + Sync>,
}

impl OpenGlMpvRenderer {
    pub fn new(mpv_handle: SendMpvHandle, has_active_video: Arc<AtomicBool>, max_video_height: Arc<AtomicI32>) -> Self {
        Self {
            mpv_handle,
            has_active_video,
            max_video_height,
            render_ctx: ptr::null_mut(),
            gl: None,
            fbos: [0, 0],
            texs: [0, 0],
            tex_sizes: [(0, 0), (0, 0)],
            back_idx: 0,
            rendered_this_frame: false,
            redraw_pending: Arc::new(AtomicBool::new(false)),
            wakeup_box: ptr::null_mut(),
        }
    }

    pub fn handle_rendering_state<F, W>(
        &mut self,
        state: RenderingState,
        graphics_api: &GraphicsAPI<'_>,
        on_new_texture: F,
        on_wakeup: W,
    ) where
        F: FnOnce(Image),
        W: Fn() + Send + Sync + 'static,
    {
        match state {
            RenderingState::RenderingSetup => {
                if let GraphicsAPI::NativeOpenGL { get_proc_address } = graphics_api {
                    unsafe {
                        let gl = load_gl_fns(get_proc_address);
                        let mut fbos: [c_uint; 2] = [0, 0];
                        let mut texs: [c_uint; 2] = [0, 0];
                        (gl.gen_framebuffers)(2, fbos.as_mut_ptr());
                        (gl.gen_textures)(2, texs.as_mut_ptr());

                        unsafe extern "C" fn mpv_get_proc(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
                            let getter = &*(ctx as *const &dyn Fn(&CStr) -> *const c_void);
                            let cstr = CStr::from_ptr(name);
                            getter(cstr) as *mut c_void
                        }

                        let getter_ref: &dyn Fn(&CStr) -> *const c_void = get_proc_address;
                        let mut gl_init: mpv::mpv_opengl_init_params = std::mem::zeroed();
                        gl_init.get_proc_address = Some(mpv_get_proc);
                        gl_init.get_proc_address_ctx = (&getter_ref as *const &dyn Fn(&CStr) -> *const c_void) as *mut c_void;

                        let api_type = CString::new("opengl").unwrap();
                        let mut params = [
                            mpv::mpv_render_param {
                                type_: mpv::mpv_render_param_type_MPV_RENDER_PARAM_API_TYPE,
                                data: api_type.as_ptr() as *mut c_void,
                            },
                            mpv::mpv_render_param {
                                type_: mpv::mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                                data: (&mut gl_init as *mut mpv::mpv_opengl_init_params) as *mut c_void,
                            },
                            mpv::mpv_render_param {
                                type_: mpv::mpv_render_param_type_MPV_RENDER_PARAM_INVALID,
                                data: ptr::null_mut(),
                            },
                        ];

                        let mut rctx: *mut mpv::mpv_render_context = ptr::null_mut();
                        if mpv::mpv_render_context_create(&mut rctx, self.mpv_handle.0, params.as_mut_ptr()) >= 0 && !rctx.is_null() {
                            // Coalesced wakeup callback: never floods Slint's event queue!
                            let pending_flag = self.redraw_pending.clone();
                            let coalesced: Box<dyn Fn() + Send + Sync> = Box::new(move || {
                                if !pending_flag.swap(true, Ordering::AcqRel) {
                                    on_wakeup();
                                }
                            });
                            unsafe extern "C" fn mpv_wakeup_cb(ctx: *mut c_void) {
                                if !ctx.is_null() {
                                    let cb = &*(ctx as *const Box<dyn Fn() + Send + Sync>);
                                    cb();
                                }
                            }
                            let boxed: Box<Box<dyn Fn() + Send + Sync>> = Box::new(coalesced);
                            let raw_cb = Box::into_raw(boxed);
                            mpv::mpv_render_context_set_update_callback(rctx, Some(mpv_wakeup_cb), raw_cb as *mut c_void);

                            self.render_ctx = rctx;
                            self.gl = Some(gl);
                            self.fbos = fbos;
                            self.texs = texs;
                            self.wakeup_box = raw_cb;
                        }
                    }
                }
            }

            RenderingState::BeforeRendering => {
                self.redraw_pending.store(false, Ordering::Release);
                self.rendered_this_frame = false;

                if self.render_ctx.is_null() || !self.has_active_video.load(Ordering::Relaxed) {
                    return;
                }
                let Some(gl) = &self.gl else { return; };

                unsafe {
                    let flags = mpv::mpv_render_context_update(self.render_ctx);
                    if (flags & (mpv::mpv_render_update_flag_MPV_RENDER_UPDATE_FRAME as u64)) == 0 {
                        return;
                    }

                    // True native resolution (up to 8K) OR downscaled to user's Max Quality Cap for low-end GPUs!
                    let src_w = get_prop_i64(self.mpv_handle.0, "dwidth").unwrap_or(1920).clamp(320, 7680) as i32;
                    let src_h = get_prop_i64(self.mpv_handle.0, "dheight").unwrap_or(1080).clamp(180, 4320) as i32;
                    let cap_h = self.max_video_height.load(Ordering::Relaxed);
                    let (vw, vh) = if cap_h > 0 && src_h > cap_h {
                        let scale = cap_h as f32 / src_h as f32;
                        let rw = ((src_w as f32 * scale).round() as i32).max(320) & !1;
                        let rh = (cap_h.max(240)) & !1;
                        (rw, rh)
                    } else {
                        (src_w, src_h)
                    };

                    let idx = self.back_idx;
                    let fbo = self.fbos[idx];
                    let tex = self.texs[idx];

                    let mut prev_fbo: c_int = 0;
                    (gl.get_integer_v)(GL_FRAMEBUFFER_BINDING, &mut prev_fbo);

                    if self.tex_sizes[idx] != (vw, vh) {
                        self.tex_sizes[idx] = (vw, vh);
                        (gl.bind_texture)(GL_TEXTURE_2D, tex);
                        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
                        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
                        (gl.tex_image_2d)(GL_TEXTURE_2D, 0, GL_RGBA8, vw, vh, 0, GL_RGBA, GL_UNSIGNED_BYTE, ptr::null());
                        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
                        (gl.framebuffer_texture_2d)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
                    }

                    let mut mpv_fbo = mpv::mpv_opengl_fbo {
                        fbo: fbo as c_int,
                        w: vw as c_int,
                        h: vh as c_int,
                        internal_format: GL_RGBA8,
                    };
                    let mut flip_y: c_int = 0;
                    // CRITICAL: Never block the UI thread waiting for target presentation time!
                    let mut block_for_target_time: c_int = 0;
                    let mut rparams = [
                        mpv::mpv_render_param {
                            type_: mpv::mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_FBO,
                            data: (&mut mpv_fbo as *mut mpv::mpv_opengl_fbo) as *mut c_void,
                        },
                        mpv::mpv_render_param {
                            type_: mpv::mpv_render_param_type_MPV_RENDER_PARAM_FLIP_Y,
                            data: (&mut flip_y as *mut c_int) as *mut c_void,
                        },
                        mpv::mpv_render_param {
                            type_: mpv::mpv_render_param_type_MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                            data: (&mut block_for_target_time as *mut c_int) as *mut c_void,
                        },
                        mpv::mpv_render_param {
                            type_: mpv::mpv_render_param_type_MPV_RENDER_PARAM_INVALID,
                            data: ptr::null_mut(),
                        },
                    ];

                    let rc = mpv::mpv_render_context_render(self.render_ctx, rparams.as_mut_ptr());
                    (gl.bind_framebuffer)(GL_FRAMEBUFFER, prev_fbo as c_uint);

                    if rc >= 0 {
                        self.rendered_this_frame = true;
                        self.back_idx = 1 - self.back_idx; // Ping-pong to the other texture next frame!
                        if let Some(nz_tex) = NonZeroU32::new(tex) {
                            let img = BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(
                                nz_tex,
                                [vw as u32, vh as u32].into(),
                            )
                            .origin(BorrowedOpenGLTextureOrigin::TopLeft)
                            .build();
                            on_new_texture(img);
                        }
                    }
                }
            }

            // CRITICAL: Report frame presentation to libmpv so its pacing clock runs at full 60/120fps!
            RenderingState::AfterRendering => {
                if self.rendered_this_frame && !self.render_ctx.is_null() {
                    unsafe {
                        mpv::mpv_render_context_report_swap(self.render_ctx);
                    }
                    self.rendered_this_frame = false;
                }
            }

            RenderingState::RenderingTeardown => {
                unsafe {
                    if !self.render_ctx.is_null() {
                        mpv::mpv_render_context_set_update_callback(self.render_ctx, None, ptr::null_mut());
                        mpv::mpv_render_context_free(self.render_ctx);
                        self.render_ctx = ptr::null_mut();
                    }
                    if !self.wakeup_box.is_null() {
                        let _ = Box::from_raw(self.wakeup_box);
                        self.wakeup_box = ptr::null_mut();
                    }
                    if let Some(gl) = &self.gl {
                        if self.texs[0] != 0 { (gl.delete_textures)(2, self.texs.as_ptr()); self.texs = [0, 0]; }
                        if self.fbos[0] != 0 { (gl.delete_framebuffers)(2, self.fbos.as_ptr()); self.fbos = [0, 0]; }
                    }
                }
            }

            _ => {}
        }
    }
}

unsafe fn load_gl_fns(get_proc_address: &dyn Fn(&CStr) -> *const c_void) -> GlFns {
    macro_rules! load {
        ($name:literal, $ty:ty) => {{
            let cname = CString::new($name).unwrap();
            std::mem::transmute::<*const c_void, $ty>(get_proc_address(&cname))
        }};
    }
    GlFns {
        gen_framebuffers: load!("glGenFramebuffers", unsafe extern "C" fn(c_int, *mut c_uint)),
        delete_framebuffers: load!("glDeleteFramebuffers", unsafe extern "C" fn(c_int, *const c_uint)),
        bind_framebuffer: load!("glBindFramebuffer", unsafe extern "C" fn(c_uint, c_uint)),
        gen_textures: load!("glGenTextures", unsafe extern "C" fn(c_int, *mut c_uint)),
        delete_textures: load!("glDeleteTextures", unsafe extern "C" fn(c_int, *const c_uint)),
        bind_texture: load!("glBindTexture", unsafe extern "C" fn(c_uint, c_uint)),
        tex_image_2d: load!("glTexImage2D", unsafe extern "C" fn(c_uint, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint, *const c_void)),
        tex_parameter_i: load!("glTexParameteri", unsafe extern "C" fn(c_uint, c_uint, c_int)),
        framebuffer_texture_2d: load!("glFramebufferTexture2D", unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint, c_int)),
        get_integer_v: load!("glGetIntegerv", unsafe extern "C" fn(c_uint, *mut c_int)),
    }
}

unsafe fn set_opt(ctx: *mut mpv::mpv_handle, key: &str, val: &str) {
    if let (Ok(k), Ok(v)) = (CString::new(key), CString::new(val)) {
        mpv::mpv_set_option_string(ctx, k.as_ptr(), v.as_ptr());
    }
}

unsafe fn set_prop_string(ctx: *mut mpv::mpv_handle, key: &str, val: &str) {
    if let (Ok(k), Ok(v)) = (CString::new(key), CString::new(val)) {
        mpv::mpv_set_property_string(ctx, k.as_ptr(), v.as_ptr());
    }
}

unsafe fn set_prop_bool(ctx: *mut mpv::mpv_handle, key: &str, val: bool) {
    if let Ok(k) = CString::new(key) {
        let mut flag: c_int = if val { 1 } else { 0 };
        mpv::mpv_set_property(ctx, k.as_ptr(), mpv::mpv_format_MPV_FORMAT_FLAG, (&mut flag as *mut c_int) as *mut c_void);
    }
}

unsafe fn set_prop_f64(ctx: *mut mpv::mpv_handle, key: &str, mut val: f64) {
    if let Ok(k) = CString::new(key) {
        mpv::mpv_set_property(ctx, k.as_ptr(), mpv::mpv_format_MPV_FORMAT_DOUBLE, (&mut val as *mut f64) as *mut c_void);
    }
}

unsafe fn get_prop_bool(ctx: *mut mpv::mpv_handle, key: &str) -> Option<bool> {
    let k = CString::new(key).ok()?;
    let mut flag: c_int = 0;
    if mpv::mpv_get_property(ctx, k.as_ptr(), mpv::mpv_format_MPV_FORMAT_FLAG, (&mut flag as *mut c_int) as *mut c_void) >= 0 {
        Some(flag != 0)
    } else {
        None
    }
}

unsafe fn get_prop_i64(ctx: *mut mpv::mpv_handle, key: &str) -> Option<i64> {
    let k = CString::new(key).ok()?;
    let mut v: i64 = 0;
    if mpv::mpv_get_property(ctx, k.as_ptr(), mpv::mpv_format_MPV_FORMAT_INT64, (&mut v as *mut i64) as *mut c_void) >= 0 {
        Some(v)
    } else {
        None
    }
}

unsafe fn get_prop_f64(ctx: *mut mpv::mpv_handle, key: &str) -> Option<f64> {
    let k = CString::new(key).ok()?;
    let mut v: f64 = 0.0;
    if mpv::mpv_get_property(ctx, k.as_ptr(), mpv::mpv_format_MPV_FORMAT_DOUBLE, (&mut v as *mut f64) as *mut c_void) >= 0 {
        Some(v)
    } else {
        None
    }
}

unsafe fn get_prop_string(ctx: *mut mpv::mpv_handle, key: &str) -> Option<String> {
    let k = CString::new(key).ok()?;
    let ptr = mpv::mpv_get_property_string(ctx, k.as_ptr());
    if ptr.is_null() { return None; }
    let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    mpv::mpv_free(ptr as *mut c_void);
    Some(s)
}

unsafe fn mpv_cmd(ctx: *mut mpv::mpv_handle, args: &[&str]) {
    let cstrings: Vec<CString> = args.iter().filter_map(|a| CString::new(*a).ok()).collect();
    let mut ptrs: Vec<*const c_char> = cstrings.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(ptr::null());
    mpv::mpv_command(ctx, ptrs.as_mut_ptr());
}

unsafe fn read_tracks(ctx: *mut mpv::mpv_handle) -> (Vec<TrackInfo>, Vec<TrackInfo>, String, String) {
    let count = get_prop_i64(ctx, "track-list/count").unwrap_or(0).clamp(0, 64);
    let mut audio = Vec::new();
    let mut subs = Vec::new();
    let mut active_audio = "🔊 Audio".to_string();
    let mut active_sub = "💬 Subtitles: Off".to_string();
    let mut any_sub_selected = false;

    for i in 0..count {
        let kind = get_prop_string(ctx, &format!("track-list/{}/type", i)).unwrap_or_default();
        if kind != "audio" && kind != "sub" { continue; }

        let id = get_prop_i64(ctx, &format!("track-list/{}/id", i)).unwrap_or(i + 1);
        let lang_code = get_prop_string(ctx, &format!("track-list/{}/lang", i)).unwrap_or_default();
        let title = get_prop_string(ctx, &format!("track-list/{}/title", i)).unwrap_or_default();
        let codec = get_prop_string(ctx, &format!("track-list/{}/codec", i)).unwrap_or_default();
        let channels = get_prop_i64(ctx, &format!("track-list/{}/demux-channel-count", i)).unwrap_or(0);
        let forced = get_prop_bool(ctx, &format!("track-list/{}/forced", i)).unwrap_or(false);
        let selected = get_prop_bool(ctx, &format!("track-list/{}/selected", i)).unwrap_or(false);

        let lang_human = human_language(&lang_code).or_else(|| detect_language_from_text(&title));
        let ch_str = match channels {
            8 => "7.1",
            6 => "5.1",
            2 => "Stereo",
            1 => "Mono",
            _ => "",
        };
        let codec_up = codec.trim().to_uppercase();
        let tech = match (ch_str.is_empty(), codec_up.is_empty()) {
            (false, false) => format!("{} {}", ch_str, codec_up),
            (false, true) => ch_str.to_string(),
            (true, false) => codec_up,
            (true, true) => String::new(),
        };

        let mut label = match (lang_human, title.trim().is_empty()) {
            (Some(l), false) => {
                if title.to_lowercase().contains(&l.to_lowercase()) {
                    title.trim().to_string()
                } else {
                    format!("{} — {}", l, title.trim())
                }
            }
            (Some(l), true) => l.to_string(),
            (None, false) => title.trim().to_string(),
            (None, true) => {
                if !lang_code.is_empty() && lang_code != "und" {
                    format!("{} (#{})", lang_code.to_uppercase(), id)
                } else {
                    format!("Track #{}", id)
                }
            }
        };

        if forced && !label.to_lowercase().contains("forced") {
            label.push_str(" [Forced]");
        }
        if !tech.is_empty() {
            label.push_str(&format!(" ({})", tech));
        }

        if kind == "audio" {
            if selected { active_audio = format!("🔊 {}", label); }
            audio.push(TrackInfo { id, label, selected });
        } else {
            if selected {
                any_sub_selected = true;
                active_sub = format!("💬 {}", label);
            }
            subs.push(TrackInfo { id, label, selected });
        }
    }

    subs.insert(0, TrackInfo {
        id: 0,
        label: "Off (No Subtitles)".into(),
        selected: !any_sub_selected,
    });

    (audio, subs, active_audio, active_sub)
}

fn human_language(code: &str) -> Option<&'static str> {
    let base = code.trim().to_lowercase();
    let primary = base.split(['-', '_']).next().unwrap_or("");
    match primary {
        "en" | "eng" => Some("English"),
        "de" | "deu" | "ger" => Some("German"),
        "ja" | "jpn" | "jp" => Some("Japanese"),
        "ru" | "rus" => Some("Russian"),
        "fr" | "fra" | "fre" => Some("French"),
        "es" | "spa" => Some("Spanish"),
        "it" | "ita" => Some("Italian"),
        "pt" | "por" => Some("Portuguese"),
        "ko" | "kor" => Some("Korean"),
        "zh" | "zho" | "chi" => Some("Chinese"),
        "pl" | "pol" => Some("Polish"),
        "nl" | "nld" | "dut" => Some("Dutch"),
        "ar" | "ara" => Some("Arabic"),
        "tr" | "tur" => Some("Turkish"),
        "sv" | "swe" => Some("Swedish"),
        "uk" | "ukr" => Some("Ukrainian"),
        "cs" | "ces" | "cze" => Some("Czech"),
        "hu" | "hun" => Some("Hungarian"),
        "ro" | "ron" | "rum" => Some("Romanian"),
        "hi" | "hin" => Some("Hindi"),
        "fi" | "fin" => Some("Finnish"),
        "da" | "dan" => Some("Danish"),
        "no" | "nor" | "nb" => Some("Norwegian"),
        "el" | "ell" | "gre" => Some("Greek"),
        "he" | "heb" => Some("Hebrew"),
        "th" | "tha" => Some("Thai"),
        "vi" | "vie" => Some("Vietnamese"),
        "id" | "ind" => Some("Indonesian"),
        _ => None,
    }
}

fn detect_language_from_text(text: &str) -> Option<&'static str> {
    let low = text.to_lowercase();
    for (kw, name) in [
        ("english", "English"),
        ("german", "German"),
        ("deutsch", "German"),
        ("japanese", "Japanese"),
        ("russian", "Russian"),
        ("русский", "Russian"),
        ("french", "French"),
        ("français", "French"),
        ("spanish", "Spanish"),
        ("español", "Spanish"),
        ("italian", "Italian"),
        ("portuguese", "Portuguese"),
        ("korean", "Korean"),
        ("chinese", "Chinese"),
        ("polish", "Polish"),
        ("dutch", "Dutch"),
    ] {
        if low.contains(kw) {
            return Some(name);
        }
    }
    None
}

pub fn is_image_file(path: &str) -> bool {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp")
}

pub fn is_audio_file(path: &str) -> bool {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "flac" | "mp3" | "wav" | "ogg" | "opus" | "m4a" | "aac" | "alac" | "aiff")
}
