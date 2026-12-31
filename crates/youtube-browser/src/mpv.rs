use crate::ui::playback::eof_edge;
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::glow::{self, HasContext as _};
use libloading::Library;

use crate::win::find_companion_file;

const MPV_FORMAT_NONE: c_int = 0;
const MPV_FORMAT_FLAG: c_int = 3;
const MPV_FORMAT_INT64: c_int = 4;
const MPV_FORMAT_STRING: c_int = 1;
const MPV_FORMAT_DOUBLE: c_int = 5;

const MPV_EVENT_NONE: c_int = 0;
const MPV_EVENT_END_FILE: c_int = 7;
const MPV_EVENT_FILE_LOADED: c_int = 8;
const MPV_EVENT_SEEK: c_int = 20;
const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;

const OBS_PAUSE: u64 = 1;
const OBS_BUFFERING: u64 = 2;
const OBS_TIME_POS: u64 = 3;
const OBS_DURATION: u64 = 4;
const OBS_VOLUME: u64 = 5;
const OBS_MUTE: u64 = 6;
const OBS_SPEED: u64 = 7;
const OBS_IDLE_ACTIVE: u64 = 8;
const OBS_EOF: u64 = 9;
const OBS_ASPECT: u64 = 10;
const OBS_CACHE_TIME: u64 = 11;

const MPV_RENDER_PARAM_INVALID: c_int = 0;
const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;

const MPV_RENDER_UPDATE_FRAME: u64 = 1;

#[repr(C)]
struct MpvEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct MpvEventProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct MpvEventEndFile {
    reason: c_int,
    error: c_int,
}

#[repr(C)]
struct MpvRenderParam {
    param_type: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct MpvOpenglInitParams {
    get_proc_address: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct MpvOpenglFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

type FnMpvCreate = unsafe extern "C" fn() -> *mut c_void;
type FnMpvInitialize = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnMpvTerminateDestroy = unsafe extern "C" fn(*mut c_void);
type FnMpvSetOptionString =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int;
type FnMpvCommand = unsafe extern "C" fn(*mut c_void, *const *const c_char) -> c_int;
type FnMpvSetProperty =
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_void) -> c_int;
type FnMpvGetProperty =
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_void) -> c_int;
type FnMpvObserveProperty =
    unsafe extern "C" fn(*mut c_void, u64, *const c_char, c_int) -> c_int;
type FnMpvWaitEvent = unsafe extern "C" fn(*mut c_void, c_double) -> *mut MpvEvent;
type FnMpvRenderContextCreate =
    unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut MpvRenderParam) -> c_int;
type FnMpvRenderContextSetUpdateCallback =
    unsafe extern "C" fn(*mut c_void, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void);
type FnMpvRenderContextUpdate = unsafe extern "C" fn(*mut c_void) -> u64;
type FnMpvRenderContextRender = unsafe extern "C" fn(*mut c_void, *mut MpvRenderParam) -> c_int;
type FnMpvRenderContextFree = unsafe extern "C" fn(*mut c_void);

struct MpvApi {
    _lib: Library,
    create: FnMpvCreate,
    initialize: FnMpvInitialize,
    terminate_destroy: FnMpvTerminateDestroy,
    free: unsafe extern "C" fn(*mut c_void),
    set_option_string: FnMpvSetOptionString,
    command: FnMpvCommand,
    set_property: FnMpvSetProperty,
    get_property: FnMpvGetProperty,
    observe_property: Option<FnMpvObserveProperty>,
    wait_event: FnMpvWaitEvent,
    render_context_create: FnMpvRenderContextCreate,
    render_context_set_update_callback: FnMpvRenderContextSetUpdateCallback,
    render_context_update: FnMpvRenderContextUpdate,
    render_context_render: FnMpvRenderContextRender,
    render_context_free: FnMpvRenderContextFree,
}

impl MpvApi {
    fn load() -> Result<Self, String> {
        let dll_path = find_companion_file(&["libmpv-2.dll", "mpv-2.dll", "mpv-1.dll"])
            .ok_or_else(|| {
                "libmpv-2.dll が見つかりません。tools/fetch_deps.ps1 を実行するか bin/ に配置してください。"
                    .to_string()
            })?;

        unsafe {
            let lib = Library::new(&dll_path)
                .map_err(|e| format!("libmpv ロード失敗 ({}): {e}", dll_path.display()))?;
            let create = *lib
                .get::<FnMpvCreate>(b"mpv_create\0")
                .map_err(|e| e.to_string())?;
            let initialize = *lib
                .get::<FnMpvInitialize>(b"mpv_initialize\0")
                .map_err(|e| e.to_string())?;
            let terminate_destroy = *lib
                .get::<FnMpvTerminateDestroy>(b"mpv_terminate_destroy\0")
                .map_err(|e| e.to_string())?;
            let free = *lib
                .get::<unsafe extern "C" fn(*mut c_void)>(b"mpv_free\0")
                .map_err(|e| e.to_string())?;
            let set_option_string = *lib
                .get::<FnMpvSetOptionString>(b"mpv_set_option_string\0")
                .map_err(|e| e.to_string())?;
            let command = *lib
                .get::<FnMpvCommand>(b"mpv_command\0")
                .map_err(|e| e.to_string())?;
            let set_property = *lib
                .get::<FnMpvSetProperty>(b"mpv_set_property\0")
                .map_err(|e| e.to_string())?;
            let get_property = *lib
                .get::<FnMpvGetProperty>(b"mpv_get_property\0")
                .map_err(|e| e.to_string())?;
            let observe_property = lib
                .get::<FnMpvObserveProperty>(b"mpv_observe_property\0")
                .ok()
                .map(|s| *s);
            let wait_event = *lib
                .get::<FnMpvWaitEvent>(b"mpv_wait_event\0")
                .map_err(|e| e.to_string())?;
            let render_context_create = *lib
                .get::<FnMpvRenderContextCreate>(b"mpv_render_context_create\0")
                .map_err(|e| e.to_string())?;
            let render_context_set_update_callback = *lib
                .get::<FnMpvRenderContextSetUpdateCallback>(
                    b"mpv_render_context_set_update_callback\0",
                )
                .map_err(|e| e.to_string())?;
            let render_context_update = *lib
                .get::<FnMpvRenderContextUpdate>(b"mpv_render_context_update\0")
                .map_err(|e| e.to_string())?;
            let render_context_render = *lib
                .get::<FnMpvRenderContextRender>(b"mpv_render_context_render\0")
                .map_err(|e| e.to_string())?;
            let render_context_free = *lib
                .get::<FnMpvRenderContextFree>(b"mpv_render_context_free\0")
                .map_err(|e| e.to_string())?;

            Ok(Self {
                _lib: lib,
                create,
                initialize,
                terminate_destroy,
                free,
                set_option_string,
                command,
                set_property,
                get_property,
                observe_property,
                wait_event,
                render_context_create,
                render_context_set_update_callback,
                render_context_update,
                render_context_render,
                render_context_free,
            })
        }
    }
}

struct ProcAddrCtx {
    get_proc_address: Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>,
}

unsafe extern "C" fn mpv_get_proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    if ctx.is_null() || name.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let holder = &*(ctx as *const ProcAddrCtx);
        let cname = CStr::from_ptr(name);
        (holder.get_proc_address)(cname) as *mut c_void
    }
}

unsafe extern "C" fn mpv_update_callback(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    unsafe {
        let egui_ctx = &*(ctx as *const egui::Context);
        egui_ctx.request_repaint();
    }
}

struct OffscreenTarget {
    fbo: glow::Framebuffer,
    color_tex: glow::Texture,
    width: i32,
    height: i32,
}

#[derive(Debug, Clone, Default)]
pub struct PlayerStatus {
    /// 映像の縦横比（幅 ÷ 高さ）。分からなければ 0。
    pub aspect: f64,
    pub loaded: bool,
    pub paused: bool,
    pub buffering: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    /// 先読みが届いている位置（秒）。分からなければ 0。
    pub cached_secs: f64,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub ended_eof: bool,
    pub last_error: Option<String>,
}

struct PollCache {
    status: PlayerStatus,
    last_query_at: Option<Instant>,
    last_step_at: Instant,
    dirty: bool,
    observing: bool,
    loaded_sub_urls: std::collections::HashSet<String>,
    /// 直前に見た `eof-reached`。立ち上がりを終了とみなす。
    eof_reached: bool,
    /// loadfile を指示した時刻と、ファイルが開けるまでの時間。
    opening: Option<(Instant, Option<u128>)>,
    /// 直近の開始にかかった時間（開くまで, 映像が動くまで）。ミリ秒。
    startup: Option<(u128, u128)>,
}

impl Default for PollCache {
    fn default() -> Self {
        Self {
            status: PlayerStatus {
                volume: 80.0,
                speed: 1.0,
                ..Default::default()
            },
            last_query_at: None,
            last_step_at: Instant::now(),
            dirty: true,
            observing: false,
            loaded_sub_urls: std::collections::HashSet::new(),
            eof_reached: false,
            opening: None,
            startup: None,
        }
    }
}

struct MpvCore {
    api: MpvApi,
    handle: *mut c_void,
    render_ctx: *mut c_void,
    _proc_ctx: Box<ProcAddrCtx>,
    _repaint_ctx: Box<egui::Context>,
    offscreen: Mutex<Option<OffscreenTarget>>,
    poll_cache: Mutex<PollCache>,
}

unsafe impl Send for MpvCore {}
unsafe impl Sync for MpvCore {}

impl Drop for MpvCore {
    fn drop(&mut self) {
        unsafe {
            (self.api.render_context_set_update_callback)(self.render_ctx, None, ptr::null_mut());
            (self.api.render_context_free)(self.render_ctx);
            (self.api.terminate_destroy)(self.handle);
        }
    }
}

#[derive(Clone)]
pub struct MpvPlayer {
    core: Option<Arc<MpvCore>>,
    pub init_error: Option<String>,
}

impl MpvPlayer {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        match Self::try_init(cc) {
            Ok(core) => Self {
                core: Some(Arc::new(core)),
                init_error: None,
            },
            Err(e) => Self {
                core: None,
                init_error: Some(e),
            },
        }
    }

    fn try_init(cc: &eframe::CreationContext<'_>) -> Result<MpvCore, String> {
        let get_proc = cc
            .get_proc_address
            .clone()
            .ok_or_else(|| "OpenGL get_proc_address が利用できません".to_string())?;
        let api = MpvApi::load()?;

        unsafe {
            let handle = (api.create)();
            if handle.is_null() {
                return Err("mpv_create に失敗しました".to_string());
            }

            set_opt_str(&api, handle, "vo", "libmpv");
            // auto-safe が選ぶ d3d11va-copy は開始のたびに 0.3〜0.7 秒かかるので、NVIDIA では nvdec を先に使う
            set_opt_str(&api, handle, "hwdec", "nvdec,nvdec-copy,auto-safe");
            set_opt_str(&api, handle, "opengl-pbo", "yes");
            set_opt_str(&api, handle, "video-timing-offset", "0");
            set_opt_str(&api, handle, "keep-open", "yes");
            set_opt_str(&api, handle, "ytdl", "no");
            set_opt_str(&api, handle, "cache", "yes");
            set_opt_str(&api, handle, "cache-pause-initial", "no");
            // 見終わった分の保持は小さくする（既定は 50MiB で、先読みの空き分まで借りる）
            set_opt_str(&api, handle, "demuxer-max-back-bytes", "16MiB");
            set_opt_str(&api, handle, "demuxer-donate-buffer", "no");
            set_opt_str(&api, handle, "demuxer-lavf-probesize", "500000");
            set_opt_str(&api, handle, "demuxer-lavf-analyzeduration", "0.5");
            set_opt_str(
                &api,
                handle,
                "stream-lavf-o",
                "reconnect=1,reconnect_streamed=1,reconnect_delay_max=2",
            );
            set_opt_str(&api, handle, "network-timeout", "15");
            set_opt_str(&api, handle, "user-agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36");
            set_opt_str(&api, handle, "referrer", "https://www.youtube.com/");

            let rc = (api.initialize)(handle);
            if rc < 0 {
                (api.terminate_destroy)(handle);
                return Err(format!("mpv_initialize 失敗: code {rc}"));
            }

            let proc_ctx = Box::new(ProcAddrCtx {
                get_proc_address: get_proc,
            });
            let mut gl_init = MpvOpenglInitParams {
                get_proc_address: Some(mpv_get_proc_address),
                get_proc_address_ctx: (&*proc_ctx as *const ProcAddrCtx) as *mut c_void,
            };
            let api_type = CString::new("opengl").unwrap();
            let mut params = [
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_API_TYPE,
                    data: api_type.as_ptr() as *mut c_void,
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                    data: (&mut gl_init as *mut MpvOpenglInitParams) as *mut c_void,
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_INVALID,
                    data: ptr::null_mut(),
                },
            ];

            let mut render_ctx: *mut c_void = ptr::null_mut();
            let rrc = (api.render_context_create)(&mut render_ctx, handle, params.as_mut_ptr());
            if rrc < 0 || render_ctx.is_null() {
                (api.terminate_destroy)(handle);
                return Err(format!("mpv_render_context_create 失敗: code {rrc}"));
            }

            let mut observing = false;
            if let Some(obs_fn) = api.observe_property {
                let mut ok = true;
                for (id, name, fmt) in [
                    (OBS_PAUSE, c"pause", MPV_FORMAT_FLAG),
                    (OBS_BUFFERING, c"paused-for-cache", MPV_FORMAT_FLAG),
                    (OBS_TIME_POS, c"time-pos", MPV_FORMAT_DOUBLE),
                    (OBS_DURATION, c"duration", MPV_FORMAT_DOUBLE),
                    (OBS_VOLUME, c"volume", MPV_FORMAT_DOUBLE),
                    (OBS_MUTE, c"mute", MPV_FORMAT_FLAG),
                    (OBS_SPEED, c"speed", MPV_FORMAT_DOUBLE),
                    (OBS_IDLE_ACTIVE, c"idle-active", MPV_FORMAT_FLAG),
                    (OBS_EOF, c"eof-reached", MPV_FORMAT_FLAG),
                    (OBS_ASPECT, c"video-params/aspect", MPV_FORMAT_DOUBLE),
                    (OBS_CACHE_TIME, c"demuxer-cache-time", MPV_FORMAT_DOUBLE),
                ] {
                    if obs_fn(handle, id, name.as_ptr(), fmt) < 0 {
                        ok = false;
                    }
                }
                observing = ok;
            }

            let repaint_ctx = Box::new(cc.egui_ctx.clone());
            (api.render_context_set_update_callback)(
                render_ctx,
                Some(mpv_update_callback),
                (&*repaint_ctx as *const egui::Context) as *mut c_void,
            );

            Ok(MpvCore {
                api,
                handle,
                render_ctx,
                _proc_ctx: proc_ctx,
                _repaint_ctx: repaint_ctx,
                offscreen: Mutex::new(None),
                poll_cache: Mutex::new(PollCache {
                    observing,
                    ..PollCache::default()
                }),
            })
        }
    }

    pub fn is_available(&self) -> bool {
        self.core.is_some()
    }

    pub fn load_stream(
        &self,
        video_url: &str,
        audio_url: Option<&str>,
        subtitle_url: Option<&str>,
        start_secs: Option<f64>,
    ) {
        let Some(core) = &self.core else {
            return;
        };
        if let Some(s) = start_secs {
            if s > 1.0 {
                set_opt_str(&core.api, core.handle, "start", &format!("{s:.1}"));
            } else {
                set_opt_str(&core.api, core.handle, "start", "0");
            }
        } else {
            set_opt_str(&core.api, core.handle, "start", "0");
        }

        if let Some(a) = audio_url {
            set_opt_str(&core.api, core.handle, "audio-files", a);
        } else {
            set_opt_str(&core.api, core.handle, "audio-files", "");
        }

        if let Some(sub) = subtitle_url {
            set_opt_str(&core.api, core.handle, "sub-files", sub);
        } else {
            set_opt_str(&core.api, core.handle, "sub-files", "");
        }

        run_command(&core.api, core.handle, &["loadfile", video_url, "replace"]);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.opening = Some((Instant::now(), None));
            cache.startup = None;
            cache.status.position_secs = start_secs.unwrap_or(0.0).max(0.0);
            cache.status.ended_eof = false;
            cache.eof_reached = false;
            cache.status.last_error = None;
            cache.loaded_sub_urls.clear();
            if let Some(sub) = subtitle_url {
                cache.loaded_sub_urls.insert(sub.to_string());
            }
            cache.dirty = true;
        }
        self.set_paused(false);
    }

    /// いま使っている映像デコードの方式（ソフトなら "no"）。
    pub fn decoder(&self) -> String {
        let Some(core) = &self.core else {
            return String::new();
        };
        let mut value: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            (core.api.get_property)(
                core.handle,
                c"hwdec-current".as_ptr(),
                MPV_FORMAT_STRING,
                &mut value as *mut _ as *mut c_void,
            )
        };
        if rc < 0 || value.is_null() {
            return String::new();
        }
        unsafe {
            let text = CStr::from_ptr(value).to_string_lossy().into_owned();
            (core.api.free)(value.cast());
            text
        }
    }

    pub fn stop(&self) {
        let Some(core) = &self.core else {
            return;
        };
        run_command(&core.api, core.handle, &["stop"]);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.status.loaded = false;
            cache.status.paused = false;
            cache.status.position_secs = 0.0;
            cache.status.duration_secs = 0.0;
            cache.status.cached_secs = 0.0;
            cache.status.last_error = None;
            cache.loaded_sub_urls.clear();
            cache.dirty = true;
        }
    }

    pub fn set_paused(&self, paused: bool) {
        let Some(core) = &self.core else {
            return;
        };
        set_flag(&core.api, core.handle, "pause", paused);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.status.paused = paused;
            cache.dirty = true;
        }
    }

    pub fn seek_absolute(&self, secs: f64) {
        let Some(core) = &self.core else {
            return;
        };
        let target = secs.max(0.0);
        let s = format!("{target:.2}");
        run_command(&core.api, core.handle, &["seek", &s, "absolute"]);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.status.position_secs = target;
            cache.dirty = true;
        }
    }

    pub fn seek_relative(&self, delta: f64) {
        let Some(core) = &self.core else {
            return;
        };
        let s = format!("{delta:.2}");
        run_command(&core.api, core.handle, &["seek", &s, "relative"]);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.status.position_secs = (cache.status.position_secs + delta).max(0.0);
            cache.dirty = true;
        }
    }

    /// 先読みの長さと方法。再生中に変えても反映される。
    pub fn set_readahead(&self, secs: u32, batch: bool) {
        let Some(core) = &self.core else {
            return;
        };
        for (key, value) in readahead_options(secs, batch) {
            run_command(&core.api, core.handle, &["set", key, &value]);
        }
    }

    pub fn set_volume(&self, percent_0_to_100: f64) {
        let Some(core) = &self.core else {
            return;
        };
        let v = percent_0_to_100.clamp(0.0, 130.0);
        set_double(&core.api, core.handle, "volume", v);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.status.volume = v;
            cache.dirty = true;
        }
    }

    pub fn set_muted(&self, muted: bool) {
        let Some(core) = &self.core else {
            return;
        };
        set_flag(&core.api, core.handle, "mute", muted);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.status.muted = muted;
            cache.dirty = true;
        }
    }

    pub fn set_speed(&self, speed: f64) {
        let Some(core) = &self.core else {
            return;
        };
        let sp = speed.clamp(0.25, 3.0);
        set_double(&core.api, core.handle, "speed", sp);
        if let Ok(mut cache) = core.poll_cache.lock() {
            cache.status.speed = sp;
            cache.dirty = true;
        }
    }

    /// 字幕の大きさ・色・背景。`background` は 0〜100。
    pub fn set_caption_style(&self, scale: f32, color: &str, background: u8) {
        let Some(core) = &self.core else {
            return;
        };
        let alpha = u32::from(background.min(100)) * 255 / 100;
        let border = if alpha == 0 { "outline-and-shadow" } else { "background-box" };
        for (key, value) in [
            ("sub-scale", format!("{:.2}", scale.clamp(0.25, 3.0))),
            ("sub-color", color.to_string()),
            ("sub-back-color", format!("#{alpha:02X}000000")),
            ("sub-border-style", border.to_string()),
        ] {
            set_opt_str(&core.api, core.handle, key, &value);
        }
    }

    pub fn set_sub_visibility(&self, visible: bool) {
        let Some(core) = &self.core else {
            return;
        };
        set_flag(&core.api, core.handle, "sub-visibility", visible);
    }

    pub fn add_subtitle(&self, sub_url: &str) {
        let Some(core) = &self.core else {
            return;
        };
        if let Ok(mut cache) = core.poll_cache.lock() {
            if !cache.loaded_sub_urls.insert(sub_url.to_string()) {
                return;
            }
        }
        // sub-add は字幕を取り終えるまで戻らないので、画面の処理とは別で呼ぶ。
        let (core, url) = (core.clone(), sub_url.to_string());
        std::thread::spawn(move || run_command(&core.api, core.handle, &["sub-add", &url, "select"]));
    }

    /// 直近の `load_stream` で映像が動き出していれば、かかった時間を一度だけ返す。
    pub fn take_startup(&self) -> Option<(u128, u128)> {
        self.core.as_ref()?.poll_cache.lock().ok()?.startup.take()
    }

    pub fn poll_status(&self) -> PlayerStatus {
        let Some(core) = &self.core else {
            return PlayerStatus::default();
        };

        let mut saw_file_loaded = false;
        let mut saw_reconfig = false;
        let mut ended_eof_this_frame = false;

        let now = Instant::now();
        let mut cache = core.poll_cache.lock().unwrap_or_else(|e| e.into_inner());
        let dt = now
            .saturating_duration_since(cache.last_step_at)
            .as_secs_f64()
            .min(0.25);
        cache.last_step_at = now;

        let mut got_time_pos = false;

        unsafe {
            loop {
                let ev = (core.api.wait_event)(core.handle, 0.0);
                if ev.is_null() {
                    break;
                }
                let id = (*ev).event_id;
                if id == MPV_EVENT_NONE {
                    break;
                }
                if id == MPV_EVENT_FILE_LOADED {
                    saw_file_loaded = true;
                    saw_reconfig = true;
                    cache.status.last_error = None;
                    if let Some((since, opened)) = &mut cache.opening {
                        *opened = Some(since.elapsed().as_millis());
                    }
                } else if id == MPV_EVENT_SEEK || id == MPV_EVENT_PLAYBACK_RESTART {
                    saw_reconfig = true;
                    if id == MPV_EVENT_PLAYBACK_RESTART
                        && let Some((since, Some(opened))) = cache.opening
                    {
                        cache.startup = Some((opened, since.elapsed().as_millis()));
                        cache.opening = None;
                    }
                } else if id == MPV_EVENT_END_FILE && !(*ev).data.is_null() {
                    let end = &*((*ev).data as *const MpvEventEndFile);
                    // MPV_END_FILE_REASON_EOF == 0, ERROR == 4
                    if end.reason == 0 {
                        ended_eof_this_frame = true;
                    } else if end.reason == 4 {
                        cache.status.loaded = false;
                        cache.status.buffering = false;
                        cache.status.last_error =
                            Some(format!("mpv 再生エラー (code {})", end.error));
                    }
                    saw_reconfig = true;
                } else if id == MPV_EVENT_PROPERTY_CHANGE && !(*ev).data.is_null() {
                    let prop = &*((*ev).data as *const MpvEventProperty);
                    let ud = (*ev).reply_userdata;
                    if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() {
                        let flag = *(prop.data as *const c_int) != 0;
                        match ud {
                            OBS_PAUSE => cache.status.paused = flag,
                            OBS_BUFFERING => cache.status.buffering = flag,
                            OBS_MUTE => cache.status.muted = flag,
                            OBS_IDLE_ACTIVE => cache.status.loaded = !flag,
                            OBS_EOF => {
                                ended_eof_this_frame |= eof_edge(&mut cache.eof_reached, flag);
                            }
                            _ => {}
                        }
                    } else if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() {
                        let val = *(prop.data as *const c_double);
                        match ud {
                            OBS_TIME_POS => {
                                cache.status.position_secs = val.max(0.0);
                                got_time_pos = true;
                            }
                            OBS_DURATION => cache.status.duration_secs = val.max(0.0),
                            OBS_VOLUME => cache.status.volume = val,
                            OBS_SPEED => cache.status.speed = val,
                            OBS_ASPECT => cache.status.aspect = val,
                            OBS_CACHE_TIME => cache.status.cached_secs = val.max(0.0),
                            _ => {}
                        }
                    } else if prop.format == MPV_FORMAT_NONE && ud == OBS_CACHE_TIME {
                        cache.status.cached_secs = 0.0;
                    } else if prop.format == MPV_FORMAT_NONE && ud == OBS_IDLE_ACTIVE {
                        cache.status.loaded = false;
                    }
                }
            }
        }

        if saw_reconfig {
            cache.dirty = true;
        }

        if !cache.observing {
            let should_query = cache.dirty
                || cache
                    .last_query_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(80));

            if should_query {
                if let Some(v) = get_flag_cstr(&core.api, core.handle, c"pause") {
                    cache.status.paused = v;
                }
                if let Some(v) = get_flag_cstr(&core.api, core.handle, c"paused-for-cache") {
                    cache.status.buffering = v;
                }
                if let Some(v) = get_double_cstr(&core.api, core.handle, c"time-pos") {
                    cache.status.position_secs = v.max(0.0);
                    got_time_pos = true;
                }
                if let Some(v) = get_double_cstr(&core.api, core.handle, c"duration") {
                    cache.status.duration_secs = v.max(0.0);
                }
                cache.status.cached_secs =
                    get_double_cstr(&core.api, core.handle, c"demuxer-cache-time").unwrap_or(0.0).max(0.0);
                if let Some(v) = get_double_cstr(&core.api, core.handle, c"volume") {
                    cache.status.volume = v;
                }
                if let Some(v) = get_flag_cstr(&core.api, core.handle, c"mute") {
                    cache.status.muted = v;
                }
                if let Some(v) = get_double_cstr(&core.api, core.handle, c"speed") {
                    cache.status.speed = v;
                }
                if let Some(eof) = get_flag_cstr(&core.api, core.handle, c"eof-reached") {
                    ended_eof_this_frame |= eof_edge(&mut cache.eof_reached, eof);
                }
                if let Some(idle) = get_flag_cstr(&core.api, core.handle, c"idle-active") {
                    cache.status.loaded = !idle;
                }
                cache.last_query_at = Some(now);
                cache.dirty = false;
            }
        }

        if saw_file_loaded {
            cache.status.loaded = true;
        }
        if !got_time_pos && cache.status.loaded && !cache.status.paused && !cache.status.buffering {
            let next_pos = cache.status.position_secs + dt * cache.status.speed.max(0.25);
            cache.status.position_secs = if cache.status.duration_secs > 0.0 {
                next_pos.min(cache.status.duration_secs)
            } else {
                next_pos
            };
        }

        let mut out = cache.status.clone();
        out.ended_eof = ended_eof_this_frame;
        out
    }

    pub fn shutdown(&self, gl: Option<&glow::Context>) {
        self.stop();
        let Some(core) = &self.core else {
            return;
        };
        if let Some(gl) = gl {
            let mut guard = core.offscreen.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = guard.take() {
                unsafe {
                    gl.delete_framebuffer(old.fbo);
                    gl.delete_texture(old.color_tex);
                }
            }
        }
    }

    pub fn paint_into_rect(&self, ui: &mut egui::Ui, rect: egui::Rect) {
        let Some(core) = self.core.clone() else {
            ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
            return;
        };

        let callback = egui_glow::CallbackFn::new(move |info, painter| {
            let gl = painter.gl();
            // 画面の外にはみ出た分は、GL と切り抜き（scissor）が捨てる
            let [x, y, w, h] = video_pixels(info.viewport, info.pixels_per_point, info.screen_size_px[1]);
            let clip = info.clip_rect_in_pixels();
            let visible = visible_blit(
                [x, y, w, h],
                [clip.left_px, clip.from_bottom_px, clip.width_px, clip.height_px],
            );

            unsafe {
                let flags = (core.api.render_context_update)(core.render_ctx);
                let mut guard = core.offscreen.lock().unwrap_or_else(|e| e.into_inner());
                let need_recreate = match guard.as_ref() {
                    Some(t) => t.width != w || t.height != h,
                    None => true,
                };

                if need_recreate {
                    if let Some(old) = guard.take() {
                        gl.delete_framebuffer(old.fbo);
                        gl.delete_texture(old.color_tex);
                    }
                    if let (Ok(fbo), Ok(tex)) =
                        (gl.create_framebuffer(), gl.create_texture())
                    {
                        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                        gl.tex_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            glow::RGBA8 as i32,
                            w,
                            h,
                            0,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(None),
                        );
                        gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MIN_FILTER,
                            glow::LINEAR as i32,
                        );
                        gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MAG_FILTER,
                            glow::LINEAR as i32,
                        );
                        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                        gl.framebuffer_texture_2d(
                            glow::FRAMEBUFFER,
                            glow::COLOR_ATTACHMENT0,
                            glow::TEXTURE_2D,
                            Some(tex),
                            0,
                        );
                        gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo());
                        gl.bind_texture(glow::TEXTURE_2D, None);

                        *guard = Some(OffscreenTarget {
                            fbo,
                            color_tex: tex,
                            width: w,
                            height: h,
                        });
                    }
                }

                if let Some(target) = guard.as_ref() {
                    if (flags & MPV_RENDER_UPDATE_FRAME) != 0 || need_recreate {
                        let fbo_id: c_int = std::mem::transmute::<glow::Framebuffer, u32>(target.fbo) as c_int;
                        // egui の切り抜きが残っていると、映像用バッファが欠ける
                        gl.disable(glow::SCISSOR_TEST);
                        let mut fbo_param = MpvOpenglFbo {
                            fbo: fbo_id,
                            w,
                            h,
                            internal_format: 0,
                        };
                        let mut flip_y: c_int = 1;
                        let mut block_for_target_time: c_int = 0;
                        let mut params = [
                            MpvRenderParam {
                                param_type: MPV_RENDER_PARAM_OPENGL_FBO,
                                data: (&mut fbo_param as *mut MpvOpenglFbo) as *mut c_void,
                            },
                            MpvRenderParam {
                                param_type: MPV_RENDER_PARAM_FLIP_Y,
                                data: (&mut flip_y as *mut c_int) as *mut c_void,
                            },
                            MpvRenderParam {
                                param_type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                                data: (&mut block_for_target_time as *mut c_int) as *mut c_void,
                            },
                            MpvRenderParam {
                                param_type: MPV_RENDER_PARAM_INVALID,
                                data: ptr::null_mut(),
                            },
                        ];
                        (core.api.render_context_render)(core.render_ctx, params.as_mut_ptr());
                    }

                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(target.fbo));
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, painter.intermediate_fbo());
                    // mpv は描くと scissor を切るので、任せずに見える範囲だけを写す
                    // （任せると、新しいコマのときだけ枠の外へはみ出して、ちらつく）
                    gl.disable(glow::SCISSOR_TEST);
                    if let Some(([sx, sy], [dx, dy], [vw, vh])) = visible {
                        gl.blit_framebuffer(
                            sx,
                            sy,
                            sx + vw,
                            sy + vh,
                            dx,
                            dy,
                            dx + vw,
                            dy + vh,
                            glow::COLOR_BUFFER_BIT,
                            glow::NEAREST,
                        );
                    }
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, painter.intermediate_fbo());
                }
            }
        });

        ui.painter().add(egui::PaintCallback {
            rect,
            callback: Arc::new(callback),
        });
    }
}

/// 映像を描く位置と大きさ（左、下から、幅、高さ）。
/// `viewport_in_pixels` は画面内に切り詰めるので、スクロールではみ出すと大きさが変わり、
/// 映像が縮んで毎回描き直しになる（ちらつく）。切り詰めずに求める。
fn video_pixels(rect: egui::Rect, pixels_per_point: f32, screen_height: u32) -> [i32; 4] {
    let px = |v: f32| (v * pixels_per_point).round() as i32;
    let (w, h) = (px(rect.width()).max(1), px(rect.height()).max(1));
    [px(rect.min.x), screen_height as i32 - px(rect.min.y) - h, w, h]
}

/// 先読みの設定値。動画の残りが短ければ、終わりまでで止まる。
/// 容量の上限は、4K（約25Mbps）でもその長さが入る大きさ（使う分だけ確保される）。
/// まとめ読みは、残りが4分の3を切ったら、また上限まで読む。
pub fn readahead_options(secs: u32, batch: bool) -> [(&'static str, String); 4] {
    let secs = secs.clamp(10, 600);
    [
        ("cache-secs", secs.to_string()),
        ("demuxer-readahead-secs", secs.to_string()),
        ("demuxer-max-bytes", format!("{}MiB", (secs * 16 / 5).clamp(128, 1024))),
        ("demuxer-hysteresis-secs", if batch { secs * 3 / 4 } else { 0 }.to_string()),
    ]
}

/// 映像（左、下から、幅、高さ）のうち、切り抜きの中に見える部分。
/// (映像用バッファの中の位置, 画面の位置, 大きさ)。見えなければ None。
fn visible_blit(video: [i32; 4], clip: [i32; 4]) -> Option<([i32; 2], [i32; 2], [i32; 2])> {
    let [x, y, w, h] = video;
    let [cx, cy, cw, ch] = clip;
    let (left, bottom) = (x.max(cx), y.max(cy));
    let (right, top) = ((x + w).min(cx + cw), (y + h).min(cy + ch));
    (right > left && top > bottom)
        .then(|| ([left - x, bottom - y], [left, bottom], [right - left, top - bottom]))
}

fn set_opt_str(api: &MpvApi, handle: *mut c_void, key: &str, val: &str) {
    if let (Ok(k), Ok(v)) = (CString::new(key), CString::new(val)) {
        unsafe {
            let _ = (api.set_option_string)(handle, k.as_ptr(), v.as_ptr());
        }
    }
}

fn run_command(api: &MpvApi, handle: *mut c_void, args: &[&str]) {
    let cstrs: Vec<CString> = args.iter().filter_map(|s| CString::new(*s).ok()).collect();
    if cstrs.len() != args.len() {
        return;
    }
    let mut ptrs: Vec<*const c_char> = cstrs.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(ptr::null());
    unsafe {
        let _ = (api.command)(handle, ptrs.as_ptr());
    }
}

fn set_flag(api: &MpvApi, handle: *mut c_void, key: &str, val: bool) {
    if let Ok(k) = CString::new(key) {
        let mut v: c_int = if val { 1 } else { 0 };
        unsafe {
            let _ = (api.set_property)(
                handle,
                k.as_ptr(),
                MPV_FORMAT_FLAG,
                (&mut v as *mut c_int) as *mut c_void,
            );
        }
    }
}

fn get_flag_cstr(api: &MpvApi, handle: *mut c_void, key: &CStr) -> Option<bool> {
    let mut v: c_int = 0;
    let rc = unsafe {
        (api.get_property)(
            handle,
            key.as_ptr(),
            MPV_FORMAT_FLAG,
            (&mut v as *mut c_int) as *mut c_void,
        )
    };
    if rc >= 0 { Some(v != 0) } else { None }
}

fn set_double(api: &MpvApi, handle: *mut c_void, key: &str, val: f64) {
    if let Ok(k) = CString::new(key) {
        let mut v: c_double = val;
        unsafe {
            let _ = (api.set_property)(
                handle,
                k.as_ptr(),
                MPV_FORMAT_DOUBLE,
                (&mut v as *mut c_double) as *mut c_void,
            );
        }
    }
}

fn get_double_cstr(api: &MpvApi, handle: *mut c_void, key: &CStr) -> Option<f64> {
    let mut v: c_double = 0.0;
    let rc = unsafe {
        (api.get_property)(
            handle,
            key.as_ptr(),
            MPV_FORMAT_DOUBLE,
            (&mut v as *mut c_double) as *mut c_void,
        )
    };
    if rc >= 0 { Some(v) } else { None }
}

#[allow(dead_code)]
const _KEEP_INT64: c_int = MPV_FORMAT_INT64;

#[cfg(test)]
mod tests {
    #[test]
    fn video_is_copied_only_inside_the_frame() {
        // 画面は高さ900。上の帯が50なので、切り抜きは下から850まで。
        let clip = [300, 0, 1000, 850];
        // 全部見える
        assert_eq!(super::visible_blit([310, 400, 640, 360], clip), Some(([0, 0], [310, 400], [640, 360])));
        // 上にはみ出した分（帯の上）は写さない
        assert_eq!(super::visible_blit([310, 700, 640, 360], clip), Some(([0, 0], [310, 700], [640, 150])));
        // 下にはみ出したら、バッファの途中から写す
        assert_eq!(super::visible_blit([310, -100, 640, 360], clip), Some(([0, 100], [310, 0], [640, 260])));
        // すっかり外
        assert_eq!(super::visible_blit([310, 900, 640, 360], clip), None);
    }

    #[test]
    fn readahead_follows_the_settings() {
        let values = |secs, batch| super::readahead_options(secs, batch).map(|(_, v)| v);
        assert_eq!(values(120, true), ["120", "120", "384MiB", "90"]);
        assert_eq!(values(30, false), ["30", "30", "128MiB", "0"]);
        assert_eq!(values(300, true), ["300", "300", "960MiB", "225"]);
        let saved: crate::model::AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!((saved.readahead_secs, saved.readahead_batch), (120, true));
    }

    #[test]
    fn video_keeps_its_size_while_scrolled_off_the_screen() {
        let size = egui::vec2(640.0, 360.0);
        for top in [100.0, 0.0, -40.3, -200.7, -500.0] {
            let rect = egui::Rect::from_min_size(egui::pos2(8.0, top), size);
            let [x, y, w, h] = super::video_pixels(rect, 1.25, 900);
            assert_eq!((x, w, h), (10, 800, 450), "{top}");
            assert_eq!(y + h, 900 - (top * 1.25_f32).round() as i32, "上端はそのまま: {top}");
        }
    }
}
