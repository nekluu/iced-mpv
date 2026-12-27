use crate::Error;
use crate::dmabuf_egl::{EglDmabufContext, NUM_SLOTS, PublishedDmabufFrame};
use crate::ffi;
use parking_lot::{Condvar, Mutex, RwLock};
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

static NEXT_VIDEO_ID: AtomicU64 = AtomicU64::new(1);
static MPV_INIT_LOCK: Mutex<()> = Mutex::new(());

const OBS_PAUSE: u64 = 1;
const OBS_TIME_POS: u64 = 2;
const OBS_DURATION: u64 = 3;
const OBS_VOLUME: u64 = 4;
const OBS_MUTE: u64 = 5;
const OBS_LOOP_FILE: u64 = 6;
const OBS_SPEED: u64 = 7;
const OBS_DWIDTH: u64 = 8;
const OBS_DHEIGHT: u64 = 9;
const OBS_WIDTH: u64 = 10;
const OBS_HEIGHT: u64 = 11;
const OBS_EOF: u64 = 12;
const OBS_SUB_TEXT: u64 = 13;
const OBS_IDLE: u64 = 14;

#[derive(Clone)]
pub(crate) struct SwFrame {
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

#[derive(Default)]
struct WorkerWake {
    render_dirty: bool,
    events_dirty: bool,
}

pub(crate) struct VideoShared {
    pub id: u64,
    pub zero_copy: AtomicBool,
    pub need_cpu_readback: AtomicBool,
    pub stop: AtomicBool,

    // Lock-free atomic property cache (never blocks `view()`):
    pub paused: AtomicBool,
    pub looping: AtomicBool,
    pub muted: AtomicBool,
    pub eof: AtomicBool,
    pub idle_active: AtomicBool,
    pub volume_bits: AtomicU64,
    pub speed_bits: AtomicU64,
    pub position_bits: AtomicU64,
    pub duration_bits: AtomicU64,
    pub video_w: AtomicU32,
    pub video_h: AtomicU32,
    raw_w: AtomicU32,
    raw_h: AtomicU32,
    disp_w: AtomicU32,
    disp_h: AtomicU32,
    pub subtitle_text: RwLock<String>,

    // Semantic edge notifications for `VideoPlayer::update` (zero TEA spam):
    pub frame_seq: AtomicU64,
    pub activity_seq: AtomicU64,
    pub pending_eof: AtomicBool,
    pub pending_errors: Mutex<Vec<String>>,

    // Published GPU DMA-BUF frame or fallback CPU frame:
    pub in_use_slot: AtomicUsize,
    pub gpu_frame: Mutex<Option<PublishedDmabufFrame>>,
    pub sw_frame: Mutex<Option<SwFrame>>,

    wake_state: Mutex<WorkerWake>,
    wake_cvar: Condvar,
}

impl std::fmt::Debug for VideoShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoShared")
            .field("id", &self.id)
            .field("zero_copy", &self.zero_copy.load(Ordering::Relaxed))
            .field(
                "size",
                &(
                    self.video_w.load(Ordering::Relaxed),
                    self.video_h.load(Ordering::Relaxed),
                ),
            )
            .finish()
    }
}

impl VideoShared {
    fn new(id: u64) -> Self {
        Self {
            id,
            zero_copy: AtomicBool::new(false),
            need_cpu_readback: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            looping: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            idle_active: AtomicBool::new(true),
            volume_bits: AtomicU64::new(100.0_f64.to_bits()),
            speed_bits: AtomicU64::new(1.0_f64.to_bits()),
            position_bits: AtomicU64::new(0.0_f64.to_bits()),
            duration_bits: AtomicU64::new(0.0_f64.to_bits()),
            video_w: AtomicU32::new(0),
            video_h: AtomicU32::new(0),
            raw_w: AtomicU32::new(0),
            raw_h: AtomicU32::new(0),
            disp_w: AtomicU32::new(0),
            disp_h: AtomicU32::new(0),
            subtitle_text: RwLock::new(String::new()),
            frame_seq: AtomicU64::new(0),
            activity_seq: AtomicU64::new(1),
            pending_eof: AtomicBool::new(false),
            pending_errors: Mutex::new(Vec::new()),
            in_use_slot: AtomicUsize::new(usize::MAX),
            gpu_frame: Mutex::new(None),
            sw_frame: Mutex::new(None),
            wake_state: Mutex::new(WorkerWake {
                render_dirty: true,
                events_dirty: true,
            }),
            wake_cvar: Condvar::new(),
        }
    }

    pub fn signal_worker(&self, render_dirty: bool, events_dirty: bool) {
        let mut guard = self.wake_state.lock();
        if render_dirty {
            guard.render_dirty = true;
        }
        if events_dirty {
            guard.events_dirty = true;
        }
        self.wake_cvar.notify_one();
    }

    pub fn bump_activity(&self) {
        self.activity_seq.fetch_add(1, Ordering::Release);
    }

    fn update_effective_size(&self) -> bool {
        let dw = self.disp_w.load(Ordering::Relaxed);
        let dh = self.disp_h.load(Ordering::Relaxed);
        let rw = self.raw_w.load(Ordering::Relaxed);
        let rh = self.raw_h.load(Ordering::Relaxed);

        let (w, h) = if dw > 0 && dh > 0 {
            (dw, dh)
        } else {
            (rw, rh)
        };

        let prev_w = self.video_w.swap(w, Ordering::Release);
        let prev_h = self.video_h.swap(h, Ordering::Release);
        prev_w != w || prev_h != h
    }
}

struct RawMpvHandle(*mut ffi::MpvHandle);
unsafe impl Send for RawMpvHandle {}
unsafe impl Sync for RawMpvHandle {}

struct VideoOwner {
    shared: Arc<VideoShared>,
    handle: RawMpvHandle,
    worker: Option<JoinHandle<()>>,
}

impl Drop for VideoOwner {
    fn drop(&mut self) {
        // 1. Signal render/event thread to exit and wait for it to destroy
        //    `mpv_render_context` + GL/EGL/GBM/DMA-BUF resources on its own thread.
        self.shared.stop.store(true, Ordering::Release);
        self.shared.signal_worker(true, true);
        if let Some(join) = self.worker.take() {
            let _ = join.join();
        }

        // 2. Detach wakeup callback and destroy `mpv_handle` while `self.shared`
        //    is still alive so callback userdata can never dangle.
        unsafe {
            ffi::mpv_set_wakeup_callback(self.handle.0, None, ptr::null_mut());
            ffi::mpv_terminate_destroy(self.handle.0);
        }
    }
}

/// Media playback handle backed by `libmpv` and zero-copy GPU rendering.
///
/// Cloning a [`Video`] creates another lightweight handle to the same underlying player;
/// resources are deterministically released when the last clone is dropped.
#[derive(Clone)]
pub struct Video {
    owner: Arc<VideoOwner>,
}

impl std::fmt::Debug for Video {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Video")
            .field("id", &self.owner.shared.id)
            .field("size", &self.size())
            .field("paused", &self.paused())
            .field("zero_copy", &self.is_zero_copy())
            .finish()
    }
}

unsafe extern "C" fn on_mpv_wakeup(ctx: *mut c_void) {
    let shared = unsafe { &*(ctx as *const VideoShared) };
    shared.signal_worker(false, true);
}

unsafe extern "C" fn on_mpv_render_update(ctx: *mut c_void) {
    let shared = unsafe { &*(ctx as *const VideoShared) };
    shared.signal_worker(true, false);
}

impl Video {
    /// Creates an idle [`Video`] player ready to load media via [`Video::load`].
    pub fn idle() -> Result<Self, Error> {
        let handle = {
            let _guard = MPV_INIT_LOCK.lock();
            unsafe {
                libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
                ffi::mpv_create()
            }
        };
        if handle.is_null() {
            return Err(Error::Init("mpv_create returned NULL (ensure LC_NUMERIC=C)".into()));
        }

        let set_opt = |name: &CStr, val: &CStr| -> Result<(), Error> {
            let rc =
                unsafe { ffi::mpv_set_option_string(handle, name.as_ptr(), val.as_ptr()) };
            ffi::check_mpv(rc, "mpv_set_option_string")
        };

        let init_res = (|| -> Result<(), Error> {
            set_opt(c"vo", c"libmpv")?;
            set_opt(c"hwdec", c"auto")?;
            set_opt(c"keep-open", c"yes")?;
            set_opt(c"idle", c"yes")?;
            set_opt(c"video-timing-offset", c"0")?;
            let rc = unsafe { ffi::mpv_initialize(handle) };
            ffi::check_mpv(rc, "mpv_initialize")
        })();

        if let Err(err) = init_res {
            unsafe { ffi::mpv_terminate_destroy(handle) };
            return Err(err);
        }

        let id = NEXT_VIDEO_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(VideoShared::new(id));

        // Observe core playback properties for lock-free reads during `view()`.
        unsafe {
            let _ =
                ffi::mpv_observe_property(handle, OBS_PAUSE, c"pause".as_ptr(), ffi::MPV_FORMAT_FLAG);
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_TIME_POS,
                c"time-pos".as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_DURATION,
                c"duration".as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_VOLUME,
                c"volume".as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
            );
            let _ =
                ffi::mpv_observe_property(handle, OBS_MUTE, c"mute".as_ptr(), ffi::MPV_FORMAT_FLAG);
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_LOOP_FILE,
                c"loop-file".as_ptr(),
                ffi::MPV_FORMAT_STRING,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_SPEED,
                c"speed".as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_DWIDTH,
                c"dwidth".as_ptr(),
                ffi::MPV_FORMAT_INT64,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_DHEIGHT,
                c"dheight".as_ptr(),
                ffi::MPV_FORMAT_INT64,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_WIDTH,
                c"width".as_ptr(),
                ffi::MPV_FORMAT_INT64,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_HEIGHT,
                c"height".as_ptr(),
                ffi::MPV_FORMAT_INT64,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_EOF,
                c"eof-reached".as_ptr(),
                ffi::MPV_FORMAT_FLAG,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_SUB_TEXT,
                c"sub-text".as_ptr(),
                ffi::MPV_FORMAT_STRING,
            );
            let _ = ffi::mpv_observe_property(
                handle,
                OBS_IDLE,
                c"idle-active".as_ptr(),
                ffi::MPV_FORMAT_FLAG,
            );

            ffi::mpv_set_wakeup_callback(
                handle,
                Some(on_mpv_wakeup),
                Arc::as_ptr(&shared) as *mut c_void,
            );
        }

        // Synchronize thread startup so `is_zero_copy()` is already accurate as soon
        // as `Video::idle()` / `Video::new()` returns.
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<bool, Error>>(1);
        let worker_shared = Arc::clone(&shared);
        let raw_handle = RawMpvHandle(handle);
        let worker_mpv = RawMpvHandle(handle);

        let worker = match thread::Builder::new()
            .name(format!("iced-mpv-{id}"))
            .spawn(move || {
                run_worker_thread(worker_mpv, worker_shared, init_tx);
            }) {
            Ok(w) => w,
            Err(e) => {
                unsafe {
                    ffi::mpv_set_wakeup_callback(handle, None, ptr::null_mut());
                    ffi::mpv_terminate_destroy(handle);
                }
                return Err(Error::Init(format!("failed to spawn render thread: {e}")));
            }
        };

        match init_rx.recv() {
            Ok(Ok(is_zc)) => {
                shared.zero_copy.store(is_zc, Ordering::Release);
                Ok(Self {
                    owner: Arc::new(VideoOwner {
                        shared,
                        handle: raw_handle,
                        worker: Some(worker),
                    }),
                })
            }
            Ok(Err(err)) => {
                shared.stop.store(true, Ordering::Release);
                shared.signal_worker(true, true);
                let _ = worker.join();
                unsafe {
                    ffi::mpv_set_wakeup_callback(raw_handle.0, None, ptr::null_mut());
                    ffi::mpv_terminate_destroy(raw_handle.0);
                }
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                unsafe {
                    ffi::mpv_set_wakeup_callback(raw_handle.0, None, ptr::null_mut());
                    ffi::mpv_terminate_destroy(raw_handle.0);
                }
                Err(Error::Init("render thread exited during startup".into()))
            }
        }
    }

    /// Creates a [`Video`] player and immediately begins loading `uri` (file path or URL).
    pub fn new(uri: impl AsRef<str>) -> Result<Self, Error> {
        let video = Self::idle()?;
        video.load(uri.as_ref())?;
        Ok(video)
    }

    /// Creates a [`Video`] player from a local filesystem [`Path`].
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::InvalidPath(path.to_path_buf()))?;
        let video = Self::idle()?;
        video.load_cstr(&c_path)?;
        Ok(video)
    }

    /// Loads and plays a file path or stream URL.
    pub fn load(&self, uri: &str) -> Result<(), Error> {
        let c_uri = CString::new(uri).map_err(|_| Error::InvalidInput("uri"))?;
        self.load_cstr(&c_uri)
    }

    fn load_cstr(&self, c_uri: &CStr) -> Result<(), Error> {
        let args = [c"loadfile".as_ptr(), c_uri.as_ptr(), ptr::null()];
        let rc = unsafe { ffi::mpv_command(self.mpv_ptr(), args.as_ptr()) };
        ffi::check_mpv(rc, "loadfile")?;
        let sh = &self.owner.shared;
        sh.eof.store(false, Ordering::Release);
        sh.pending_eof.store(false, Ordering::Release);
        sh.idle_active.store(false, Ordering::Release);
        sh.bump_activity();
        Ok(())
    }

    /// Returns whether playback is currently paused.
    pub fn paused(&self) -> bool {
        self.owner.shared.paused.load(Ordering::Acquire)
    }

    /// Pauses or resumes playback.
    pub fn set_paused(&self, paused: bool) -> Result<(), Error> {
        self.set_flag_property(c"pause", paused, "set pause")?;
        self.owner.shared.paused.store(paused, Ordering::Release);
        self.owner.shared.bump_activity();
        Ok(())
    }

    /// Toggles between paused and playing states.
    pub fn toggle_pause(&self) -> Result<(), Error> {
        self.set_paused(!self.paused())
    }

    /// Returns whether single-file looping (`loop-file=inf`) is active.
    pub fn looping(&self) -> bool {
        self.owner.shared.looping.load(Ordering::Acquire)
    }

    /// Enables or disables seamless file looping (`loop-file=inf` vs `no`).
    pub fn set_looping(&self, looping: bool) -> Result<(), Error> {
        let val = if looping { c"inf" } else { c"no" };
        let rc = unsafe {
            ffi::mpv_set_property_string(self.mpv_ptr(), c"loop-file".as_ptr(), val.as_ptr())
        };
        ffi::check_mpv(rc, "set loop-file")?;
        self.owner.shared.looping.store(looping, Ordering::Release);
        if looping {
            self.owner.shared.eof.store(false, Ordering::Release);
            self.owner.shared.pending_eof.store(false, Ordering::Release);
        }
        self.owner.shared.bump_activity();
        Ok(())
    }

    /// Returns the current audio volume (`0.0..=100.0`, up to `150.0` boost).
    pub fn volume(&self) -> f64 {
        f64::from_bits(self.owner.shared.volume_bits.load(Ordering::Acquire))
    }

    /// Sets the audio volume (`0.0..=150.0`).
    pub fn set_volume(&self, volume: f64) -> Result<(), Error> {
        let clamped = volume.clamp(0.0, 150.0);
        self.set_double_property(c"volume", clamped, "set volume")?;
        self.owner
            .shared
            .volume_bits
            .store(clamped.to_bits(), Ordering::Release);
        Ok(())
    }

    /// Returns whether audio output is muted.
    pub fn muted(&self) -> bool {
        self.owner.shared.muted.load(Ordering::Acquire)
    }

    /// Mutes or unmutes audio output.
    pub fn set_muted(&self, muted: bool) -> Result<(), Error> {
        self.set_flag_property(c"mute", muted, "set mute")?;
        self.owner.shared.muted.store(muted, Ordering::Release);
        Ok(())
    }

    /// Returns the playback speed multiplier (`1.0` = normal speed).
    pub fn speed(&self) -> f64 {
        f64::from_bits(self.owner.shared.speed_bits.load(Ordering::Acquire))
    }

    /// Sets the playback speed multiplier (`0.01..=100.0`).
    pub fn set_speed(&self, speed: f64) -> Result<(), Error> {
        let clamped = speed.clamp(0.01, 100.0);
        self.set_double_property(c"speed", clamped, "set speed")?;
        self.owner
            .shared
            .speed_bits
            .store(clamped.to_bits(), Ordering::Release);
        self.owner.shared.bump_activity();
        Ok(())
    }

    /// Returns the current playback position.
    pub fn position(&self) -> Duration {
        let secs = f64::from_bits(self.owner.shared.position_bits.load(Ordering::Acquire));
        if secs.is_finite() && secs > 0.0 {
            Duration::from_secs_f64(secs)
        } else {
            Duration::ZERO
        }
    }

    /// Returns the total media duration (`Duration::ZERO` if unknown or live/idle).
    pub fn duration(&self) -> Duration {
        let secs = f64::from_bits(self.owner.shared.duration_bits.load(Ordering::Acquire));
        if secs.is_finite() && secs > 0.0 {
            Duration::from_secs_f64(secs)
        } else {
            Duration::ZERO
        }
    }

    /// Seeks to an exact absolute timestamp.
    pub fn seek(&self, position: Duration) -> Result<(), Error> {
        let secs = position.as_secs_f64().max(0.0);
        let secs_str = CString::new(format!("{secs:.6}")).unwrap();
        let args = [
            c"seek".as_ptr(),
            secs_str.as_ptr(),
            c"absolute".as_ptr(),
            ptr::null(),
        ];
        let rc = unsafe { ffi::mpv_command(self.mpv_ptr(), args.as_ptr()) };
        ffi::check_mpv(rc, "seek absolute")?;
        let sh = &self.owner.shared;
        sh.position_bits.store(secs.to_bits(), Ordering::Release);
        sh.eof.store(false, Ordering::Release);
        sh.pending_eof.store(false, Ordering::Release);
        sh.bump_activity();
        Ok(())
    }

    /// Seeks relative to the current playback position by `seconds` (negative rewinds).
    pub fn seek_relative(&self, seconds: f64) -> Result<(), Error> {
        let secs = if seconds.is_finite() { seconds } else { 0.0 };
        let secs_str = CString::new(format!("{secs:.6}")).unwrap();
        let args = [
            c"seek".as_ptr(),
            secs_str.as_ptr(),
            c"relative".as_ptr(),
            ptr::null(),
        ];
        let rc = unsafe { ffi::mpv_command(self.mpv_ptr(), args.as_ptr()) };
        ffi::check_mpv(rc, "seek relative")?;
        let sh = &self.owner.shared;
        sh.eof.store(false, Ordering::Release);
        sh.pending_eof.store(false, Ordering::Release);
        sh.bump_activity();
        Ok(())
    }

    /// Returns the display video dimensions `(width, height)`, or `(0, 0)` before video loads.
    pub fn size(&self) -> (u32, u32) {
        (
            self.owner.shared.video_w.load(Ordering::Acquire),
            self.owner.shared.video_h.load(Ordering::Acquire),
        )
    }

    /// Returns `true` when zero-copy GPU rendering (OpenGL/EGL -> DMA-BUF -> Vulkan `wgpu`)
    /// is active, or `false` if using the CPU texture upload fallback.
    pub fn is_zero_copy(&self) -> bool {
        self.owner.shared.zero_copy.load(Ordering::Acquire)
    }

    /// Returns `true` if the player has reached end-of-stream (`keep-open=yes`).
    pub fn eof(&self) -> bool {
        self.owner.shared.eof.load(Ordering::Acquire)
    }

    /// Returns the currently active subtitle line, if any.
    pub fn subtitle_text(&self) -> String {
        self.owner.shared.subtitle_text.read().clone()
    }

    /// Executes an arbitrary `libmpv` client command (e.g. `&["frame-step"]`).
    pub fn command(&self, args: &[&str]) -> Result<(), Error> {
        let mut c_args = Vec::with_capacity(args.len());
        for &arg in args {
            c_args.push(CString::new(arg).map_err(|_| Error::InvalidInput("command arg"))?);
        }
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());

        let rc = unsafe { ffi::mpv_command(self.mpv_ptr(), ptrs.as_ptr()) };
        ffi::check_mpv(rc, "mpv_command")?;
        self.owner.shared.bump_activity();
        Ok(())
    }

    /// Sets any `libmpv` property or option string by name.
    pub fn set_option_or_property(&self, name: &str, value: &str) -> Result<(), Error> {
        let c_name = CString::new(name).map_err(|_| Error::InvalidInput("property name"))?;
        let c_val = CString::new(value).map_err(|_| Error::InvalidInput("property value"))?;
        let rc = unsafe {
            ffi::mpv_set_property_string(self.mpv_ptr(), c_name.as_ptr(), c_val.as_ptr())
        };
        if rc < 0 {
            let opt_rc = unsafe {
                ffi::mpv_set_option_string(self.mpv_ptr(), c_name.as_ptr(), c_val.as_ptr())
            };
            if opt_rc < 0 {
                return ffi::check_mpv(rc, "mpv_set_property_string");
            }
        }
        self.owner.shared.bump_activity();
        Ok(())
    }

    pub(crate) fn shared(&self) -> &Arc<VideoShared> {
        &self.owner.shared
    }

    fn mpv_ptr(&self) -> *mut ffi::MpvHandle {
        self.owner.handle.0
    }

    fn set_flag_property(
        &self,
        name: &CStr,
        value: bool,
        action: &'static str,
    ) -> Result<(), Error> {
        let mut flag: c_int = i32::from(value);
        let rc = unsafe {
            ffi::mpv_set_property(
                self.mpv_ptr(),
                name.as_ptr(),
                ffi::MPV_FORMAT_FLAG,
                (&mut flag as *mut c_int).cast::<c_void>(),
            )
        };
        ffi::check_mpv(rc, action)
    }

    fn set_double_property(
        &self,
        name: &CStr,
        value: f64,
        action: &'static str,
    ) -> Result<(), Error> {
        let mut val: c_double = value;
        let rc = unsafe {
            ffi::mpv_set_property(
                self.mpv_ptr(),
                name.as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
                (&mut val as *mut c_double).cast::<c_void>(),
            )
        };
        ffi::check_mpv(rc, action)
    }
}

enum RenderBackend {
    OpenGlZeroCopy {
        egl: Box<EglDmabufContext>,
        front_slot: Option<usize>,
        readback_buf: Vec<u8>,
    },
    Software {
        scratch_buf: Vec<u8>,
    },
}

fn run_worker_thread(
    mpv: RawMpvHandle,
    shared: Arc<VideoShared>,
    init_tx: std::sync::mpsc::SyncSender<Result<bool, Error>>,
) {
    let mut render_ctx: *mut ffi::MpvRenderContext = ptr::null_mut();

    // 1. Try initializing headless GBM + EGL + OpenGL zero-copy backend first.
    let mut backend = match EglDmabufContext::new(64, 64) {
        Ok(egl) => {
            let gl_init = ffi::MpvOpenglInitParams {
                get_proc_address: Some(EglDmabufContext::mpv_get_proc_address),
                get_proc_address_ctx: egl.proc_address_ctx(),
            };
            let mut params = [
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_API_TYPE,
                    data: c"opengl".as_ptr() as *mut c_void,
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                    data: (&gl_init as *const ffi::MpvOpenglInitParams)
                        .cast_mut()
                        .cast::<c_void>(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_INVALID,
                    data: ptr::null_mut(),
                },
            ];
            let rc = unsafe {
                ffi::mpv_render_context_create(&mut render_ctx, mpv.0, params.as_mut_ptr())
            };
            if rc >= 0 && !render_ctx.is_null() {
                Some(RenderBackend::OpenGlZeroCopy {
                    egl: Box::new(egl),
                    front_slot: None,
                    readback_buf: Vec::new(),
                })
            } else {
                render_ctx = ptr::null_mut();
                drop(egl);
                None
            }
        }
        Err(_) => None,
    };

    // 2. Fallback to software `MPV_RENDER_API_TYPE_SW` ONLY if headless EGL/GBM/DMA-BUF failed.
    if backend.is_none() {
        unsafe {
            let _ =
                ffi::mpv_set_property_string(mpv.0, c"hwdec".as_ptr(), c"no".as_ptr());
        }
        let mut sw_params = [
            ffi::MpvRenderParam {
                kind: ffi::MPV_RENDER_PARAM_API_TYPE,
                data: c"sw".as_ptr() as *mut c_void,
            },
            ffi::MpvRenderParam {
                kind: ffi::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        let rc = unsafe {
            ffi::mpv_render_context_create(&mut render_ctx, mpv.0, sw_params.as_mut_ptr())
        };
        if let Err(err) = ffi::check_mpv(rc, "mpv_render_context_create") {
            let _ = init_tx.send(Err(err));
            return;
        }
        backend = Some(RenderBackend::Software {
            scratch_buf: Vec::new(),
        });
    }

    let mut backend = backend.expect("backend initialized");
    let is_zero_copy = matches!(backend, RenderBackend::OpenGlZeroCopy { .. });
    shared.zero_copy.store(is_zero_copy, Ordering::Release);

    unsafe {
        ffi::mpv_render_context_set_update_callback(
            render_ctx,
            Some(on_mpv_render_update),
            Arc::as_ptr(&shared) as *mut c_void,
        );
    }

    let _ = init_tx.send(Ok(is_zero_copy));

    loop {
        let (do_render, do_events) = {
            let mut guard = shared.wake_state.lock();
            while !guard.render_dirty
                && !guard.events_dirty
                && !shared.stop.load(Ordering::Acquire)
            {
                shared.wake_cvar.wait(&mut guard);
            }
            if shared.stop.load(Ordering::Acquire) {
                break;
            }
            let r = guard.render_dirty;
            let e = guard.events_dirty;
            guard.render_dirty = false;
            guard.events_dirty = false;
            (r, e)
        };

        if do_events {
            drain_mpv_events(mpv.0, &shared);
        }

        if do_render {
            let flags = unsafe { ffi::mpv_render_context_update(render_ctx) };
            if (flags & ffi::MPV_RENDER_UPDATE_FRAME) != 0 {
                // Drain any newly queued video-reconfig/dimension events right before rendering.
                drain_mpv_events(mpv.0, &shared);
                render_next_frame(render_ctx, &shared, &mut backend);
            }
        }
    }

    // Strict teardown order on the render thread while the EGL context is current:
    // 1. Unset render update callback.
    // 2. `mpv_render_context_free(render_ctx)`.
    // 3. Drop `backend` (`EglDmabufContext::drop` frees GL FBOs/textures, EGLImages,
    //    GBM BOs, DMA-BUF fds, EGL context/display, GBM device, and DRM fd).
    unsafe {
        ffi::mpv_render_context_set_update_callback(render_ctx, None, ptr::null_mut());
        ffi::mpv_render_context_free(render_ctx);
    }
    drop(backend);
}

fn drain_mpv_events(mpv: *mut ffi::MpvHandle, shared: &VideoShared) {
    while !shared.stop.load(Ordering::Acquire) {
        let ev_ptr = unsafe { ffi::mpv_wait_event(mpv, 0.0) };
        if ev_ptr.is_null() {
            break;
        }
        let ev = unsafe { &*ev_ptr };
        match ev.event_id {
            ffi::MPV_EVENT_NONE => break,
            ffi::MPV_EVENT_START_FILE => {
                shared.eof.store(false, Ordering::Release);
                shared.pending_eof.store(false, Ordering::Release);
                shared.idle_active.store(false, Ordering::Release);
                shared
                    .position_bits
                    .store(0.0_f64.to_bits(), Ordering::Release);
                shared.bump_activity();
            }
            ffi::MPV_EVENT_FILE_LOADED
            | ffi::MPV_EVENT_VIDEO_RECONFIG
            | ffi::MPV_EVENT_SEEK
            | ffi::MPV_EVENT_PLAYBACK_RESTART => {
                shared.bump_activity();
            }
            ffi::MPV_EVENT_END_FILE => {
                if !ev.data.is_null() {
                    let end = unsafe { &*(ev.data as *const ffi::MpvEventEndFile) };
                    if end.reason == ffi::MPV_END_FILE_REASON_EOF
                        && !shared.looping.load(Ordering::Acquire)
                    {
                        let was_eof = shared.eof.swap(true, Ordering::AcqRel);
                        if !was_eof {
                            shared.pending_eof.store(true, Ordering::Release);
                        }
                    } else if end.reason == ffi::MPV_END_FILE_REASON_ERROR {
                        let msg = format!(
                            "playback error: {} ({})",
                            ffi::mpv_err_msg(end.error),
                            end.error
                        );
                        shared.pending_errors.lock().push(msg);
                    }
                }
                shared.bump_activity();
            }
            ffi::MPV_EVENT_PROPERTY_CHANGE => {
                if !ev.data.is_null() {
                    let prop = unsafe { &*(ev.data as *const ffi::MpvEventProperty) };
                    handle_property_change(ev.reply_userdata, prop, shared);
                }
            }
            ffi::MPV_EVENT_SHUTDOWN => {
                shared.idle_active.store(true, Ordering::Release);
                break;
            }
            _ => {}
        }
    }
}

fn prop_flag(prop: &ffi::MpvEventProperty) -> Option<bool> {
    (prop.format == ffi::MPV_FORMAT_FLAG && !prop.data.is_null())
        .then(|| unsafe { *(prop.data as *const c_int) != 0 })
}

fn prop_double(prop: &ffi::MpvEventProperty) -> Option<f64> {
    (prop.format == ffi::MPV_FORMAT_DOUBLE && !prop.data.is_null())
        .then(|| unsafe { *(prop.data as *const c_double) })
}

fn prop_u32(prop: &ffi::MpvEventProperty) -> u32 {
    if prop.format == ffi::MPV_FORMAT_INT64 && !prop.data.is_null() {
        (unsafe { *(prop.data as *const i64) }).max(0) as u32
    } else {
        0
    }
}

fn handle_property_change(
    userdata: u64,
    prop: &ffi::MpvEventProperty,
    shared: &VideoShared,
) {
    match userdata {
        OBS_PAUSE => {
            if let Some(v) = prop_flag(prop) {
                shared.paused.store(v, Ordering::Release);
                shared.bump_activity();
            }
        }
        OBS_TIME_POS => {
            if let Some(v) = prop_double(prop) {
                shared
                    .position_bits
                    .store(v.max(0.0).to_bits(), Ordering::Release);
            }
        }
        OBS_DURATION => {
            if let Some(v) = prop_double(prop) {
                shared
                    .duration_bits
                    .store(v.max(0.0).to_bits(), Ordering::Release);
            }
        }
        OBS_VOLUME => {
            if let Some(v) = prop_double(prop) {
                shared.volume_bits.store(v.to_bits(), Ordering::Release);
            }
        }
        OBS_MUTE => {
            if let Some(v) = prop_flag(prop) {
                shared.muted.store(v, Ordering::Release);
            }
        }
        OBS_LOOP_FILE => {
            if prop.format == ffi::MPV_FORMAT_STRING && !prop.data.is_null() {
                let s_ptr = unsafe { *(prop.data as *const *const c_char) };
                if !s_ptr.is_null() {
                    let s = unsafe { CStr::from_ptr(s_ptr) }.to_string_lossy();
                    let is_loop = s != "no" && !s.is_empty() && s != "0";
                    shared.looping.store(is_loop, Ordering::Release);
                }
            }
        }
        OBS_SPEED => {
            if let Some(v) = prop_double(prop) {
                shared.speed_bits.store(v.to_bits(), Ordering::Release);
            }
        }
        OBS_DWIDTH => {
            shared.disp_w.store(prop_u32(prop), Ordering::Relaxed);
            if shared.update_effective_size() {
                shared.bump_activity();
            }
        }
        OBS_DHEIGHT => {
            shared.disp_h.store(prop_u32(prop), Ordering::Relaxed);
            if shared.update_effective_size() {
                shared.bump_activity();
            }
        }
        OBS_WIDTH => {
            shared.raw_w.store(prop_u32(prop), Ordering::Relaxed);
            if shared.update_effective_size() {
                shared.bump_activity();
            }
        }
        OBS_HEIGHT => {
            shared.raw_h.store(prop_u32(prop), Ordering::Relaxed);
            if shared.update_effective_size() {
                shared.bump_activity();
            }
        }
        OBS_EOF => {
            if let Some(is_eof) = prop_flag(prop) {
                let was_eof = shared.eof.swap(is_eof, Ordering::AcqRel);
                if is_eof && !was_eof && !shared.looping.load(Ordering::Acquire) {
                    shared.pending_eof.store(true, Ordering::Release);
                }
                shared.bump_activity();
            }
        }
        OBS_SUB_TEXT => {
            let text = if prop.format == ffi::MPV_FORMAT_STRING && !prop.data.is_null() {
                let s_ptr = unsafe { *(prop.data as *const *const c_char) };
                if s_ptr.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(s_ptr) }
                        .to_string_lossy()
                        .into_owned()
                }
            } else {
                String::new()
            };
            *shared.subtitle_text.write() = text;
        }
        OBS_IDLE => {
            if let Some(idle) = prop_flag(prop) {
                shared.idle_active.store(idle, Ordering::Release);
                shared.bump_activity();
            }
        }
        _ => {}
    }
}

fn render_next_frame(
    render_ctx: *mut ffi::MpvRenderContext,
    shared: &VideoShared,
    backend: &mut RenderBackend,
) {
    let vw = shared.video_w.load(Ordering::Acquire);
    let vh = shared.video_h.load(Ordering::Acquire);
    let (target_w, target_h) = if vw > 0 && vh > 0 {
        (vw.clamp(64, 4096), vh.clamp(64, 4096))
    } else {
        (640, 360)
    };

    match backend {
        RenderBackend::OpenGlZeroCopy {
            egl,
            front_slot,
            readback_buf,
        } => {
            if egl.ensure_slots(target_w, target_h).is_err() {
                return;
            }
            if egl.slot_width != target_w || egl.slot_height != target_h {
                *front_slot = None;
            }

            // Pick a back-buffer slot distinct from both `front_slot` and `in_use_slot`
            // so `mpv` render and `wgpu` sampling never touch the same buffer.
            let in_use = shared.in_use_slot.load(Ordering::Acquire);
            let back_idx = (0..NUM_SLOTS)
                .find(|&idx| Some(idx) != *front_slot && idx != in_use)
                .unwrap_or_else(|| front_slot.map_or(0, |f| (f + 1) % NUM_SLOTS));

            let slot = &egl.slots[back_idx];
            let mut fbo = ffi::MpvOpenglFbo {
                fbo: slot.gl_fbo as c_int,
                w: slot.width as c_int,
                h: slot.height as c_int,
                internal_format: ffi::GL_RGBA8,
            };
            // `flip_y = 0` places the top row of the video at linear memory offset 0
            // (Vulkan UV `(0, 0)`).
            let mut flip_y: c_int = 0;
            let mut block_target: c_int = 0;
            let mut params = [
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_OPENGL_FBO,
                    data: (&mut fbo as *mut ffi::MpvOpenglFbo).cast::<c_void>(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_FLIP_Y,
                    data: (&mut flip_y as *mut c_int).cast::<c_void>(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                    data: (&mut block_target as *mut c_int).cast::<c_void>(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_INVALID,
                    data: ptr::null_mut(),
                },
            ];

            let rc = unsafe { ffi::mpv_render_context_render(render_ctx, params.as_mut_ptr()) };
            if rc < 0 {
                return;
            }

            // Ensure all GL writes into the linear GBM DMA-BUF are globally visible
            // before `wgpu`/Vulkan samples from this slot.
            unsafe {
                (egl.gl.finish)();
            }

            if shared.need_cpu_readback.load(Ordering::Acquire) {
                // Runtime fallback ONLY when `wgpu` is not running on a DMA-BUF-capable
                // Vulkan device (never executed on the zero-copy GPU path).
                let len = (slot.width as usize) * (slot.height as usize) * 4;
                readback_buf.resize(len, 0);
                unsafe {
                    (egl.gl.bind_framebuffer)(ffi::GL_FRAMEBUFFER, slot.gl_fbo);
                    (egl.gl.pixel_storei)(ffi::GL_PACK_ALIGNMENT, 1);
                    (egl.gl.read_pixels)(
                        0,
                        0,
                        slot.width as i32,
                        slot.height as i32,
                        ffi::GL_RGBA,
                        ffi::GL_UNSIGNED_BYTE,
                        readback_buf.as_mut_ptr().cast::<c_void>(),
                    );
                    (egl.gl.bind_framebuffer)(ffi::GL_FRAMEBUFFER, 0);
                }
                let seq = shared.frame_seq.fetch_add(1, Ordering::AcqRel) + 1;
                *shared.sw_frame.lock() = Some(SwFrame {
                    frame_seq: seq,
                    width: slot.width,
                    height: slot.height,
                    rgba: Arc::new(readback_buf.clone()),
                });
            } else {
                *front_slot = Some(back_idx);
                *shared.gpu_frame.lock() = Some(PublishedDmabufFrame {
                    generation: egl.generation,
                    slot_index: back_idx,
                    dmabuf_fd: Arc::clone(&slot.dmabuf_fd),
                    width: slot.width,
                    height: slot.height,
                    stride: slot.stride,
                    offset: slot.offset,
                });
                shared.frame_seq.fetch_add(1, Ordering::AcqRel);
            }
            shared.bump_activity();
        }
        RenderBackend::Software { scratch_buf } => {
            let stride = (target_w as usize) * 4;
            let needed = stride * (target_h as usize);
            if scratch_buf.len() != needed {
                scratch_buf.resize(needed, 0);
            }
            let mut size = [target_w as c_int, target_h as c_int];
            let mut stride_c = stride;
            let mut params = [
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_SW_SIZE,
                    data: size.as_mut_ptr().cast::<c_void>(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_SW_FORMAT,
                    data: c"rgb0".as_ptr() as *mut c_void,
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_SW_STRIDE,
                    data: (&mut stride_c as *mut usize).cast::<c_void>(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_SW_POINTER,
                    data: scratch_buf.as_mut_ptr().cast::<c_void>(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::MPV_RENDER_PARAM_INVALID,
                    data: ptr::null_mut(),
                },
            ];

            let rc = unsafe { ffi::mpv_render_context_render(render_ctx, params.as_mut_ptr()) };
            if rc >= 0 {
                for px in scratch_buf.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                let seq = shared.frame_seq.fetch_add(1, Ordering::AcqRel) + 1;
                *shared.sw_frame.lock() = Some(SwFrame {
                    frame_seq: seq,
                    width: target_w,
                    height: target_h,
                    rgba: Arc::new(scratch_buf.clone()),
                });
                shared.bump_activity();
            }
        }
    }
}
