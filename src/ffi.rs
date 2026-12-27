#![allow(dead_code)]

use std::ffi::{CStr, c_char, c_double, c_int, c_uint, c_void};

// ---- libmpv (client.h + render.h + render_gl.h) ----

#[repr(C)]
pub struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MpvRenderContext {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MpvRenderParam {
    pub kind: c_int,
    pub data: *mut c_void,
}

pub type MpvGetProcAddressFn =
    unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MpvOpenglInitParams {
    pub get_proc_address: Option<MpvGetProcAddressFn>,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MpvOpenglFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvEventProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvEventEndFile {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

pub const MPV_FORMAT_NONE: c_int = 0;
pub const MPV_FORMAT_STRING: c_int = 1;
pub const MPV_FORMAT_FLAG: c_int = 3;
pub const MPV_FORMAT_INT64: c_int = 4;
pub const MPV_FORMAT_DOUBLE: c_int = 5;

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_VIDEO_RECONFIG: c_int = 17;
pub const MPV_EVENT_SEEK: c_int = 20;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;

pub const MPV_END_FILE_REASON_EOF: c_int = 0;
pub const MPV_END_FILE_REASON_ERROR: c_int = 4;

pub const MPV_RENDER_PARAM_INVALID: c_int = 0;
pub const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const MPV_RENDER_PARAM_SW_SIZE: c_int = 17;
pub const MPV_RENDER_PARAM_SW_FORMAT: c_int = 18;
pub const MPV_RENDER_PARAM_SW_STRIDE: c_int = 19;
pub const MPV_RENDER_PARAM_SW_POINTER: c_int = 20;

pub const MPV_RENDER_UPDATE_FRAME: u64 = 1 << 0;

pub type MpvWakeupFn = unsafe extern "C" fn(ctx: *mut c_void);
pub type MpvRenderUpdateFn = unsafe extern "C" fn(cb_ctx: *mut c_void);

#[link(name = "mpv")]
unsafe extern "C" {
    pub fn mpv_create() -> *mut MpvHandle;
    pub fn mpv_initialize(ctx: *mut MpvHandle) -> c_int;
    pub fn mpv_terminate_destroy(ctx: *mut MpvHandle);
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_free(data: *mut c_void);

    pub fn mpv_set_option_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    pub fn mpv_set_property(
        ctx: *mut MpvHandle,
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    ) -> c_int;
    pub fn mpv_set_property_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    pub fn mpv_get_property(
        ctx: *mut MpvHandle,
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    ) -> c_int;
    pub fn mpv_command(ctx: *mut MpvHandle, args: *const *const c_char) -> c_int;

    pub fn mpv_observe_property(
        mpv: *mut MpvHandle,
        reply_userdata: u64,
        name: *const c_char,
        format: c_int,
    ) -> c_int;
    pub fn mpv_wait_event(ctx: *mut MpvHandle, timeout: c_double) -> *mut MpvEvent;
    pub fn mpv_set_wakeup_callback(
        ctx: *mut MpvHandle,
        cb: Option<MpvWakeupFn>,
        d: *mut c_void,
    );

    pub fn mpv_render_context_create(
        res: *mut *mut MpvRenderContext,
        mpv: *mut MpvHandle,
        params: *mut MpvRenderParam,
    ) -> c_int;
    pub fn mpv_render_context_set_update_callback(
        ctx: *mut MpvRenderContext,
        callback: Option<MpvRenderUpdateFn>,
        callback_ctx: *mut c_void,
    );
    pub fn mpv_render_context_update(ctx: *mut MpvRenderContext) -> u64;
    pub fn mpv_render_context_render(
        ctx: *mut MpvRenderContext,
        params: *mut MpvRenderParam,
    ) -> c_int;
    pub fn mpv_render_context_free(ctx: *mut MpvRenderContext);
}

pub fn mpv_err_msg(code: c_int) -> String {
    unsafe {
        let ptr = mpv_error_string(code);
        if ptr.is_null() {
            "unknown error".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

pub fn check_mpv(code: c_int, action: &'static str) -> Result<(), crate::Error> {
    if code >= 0 {
        Ok(())
    } else {
        Err(crate::Error::Mpv {
            action,
            code,
            message: mpv_err_msg(code),
        })
    }
}

// ---- libgbm (gbm.h) ----

#[repr(C)]
pub struct GbmDevice {
    _private: [u8; 0],
}

#[repr(C)]
pub struct GbmBo {
    _private: [u8; 0],
}

/// `DRM_FORMAT_ABGR8888` (`'A','B','2','4'`): `[R, G, B, A]` in memory on little-endian,
/// matching `GL_RGBA8` and `VK_FORMAT_R8G8B8A8_UNORM` / `VK_FORMAT_R8G8B8A8_SRGB`.
pub const GBM_FORMAT_ABGR8888: u32 = 0x3432_4241;
pub const GBM_BO_USE_RENDERING: u32 = 1 << 2;
pub const GBM_BO_USE_LINEAR: u32 = 1 << 4;

#[link(name = "gbm")]
unsafe extern "C" {
    pub fn gbm_create_device(fd: c_int) -> *mut GbmDevice;
    pub fn gbm_device_destroy(gbm: *mut GbmDevice);
    pub fn gbm_bo_create(
        gbm: *mut GbmDevice,
        width: u32,
        height: u32,
        format: u32,
        flags: u32,
    ) -> *mut GbmBo;
    pub fn gbm_bo_destroy(bo: *mut GbmBo);
}

// ---- libEGL (egl.h + eglext.h) ----

pub type EGLDisplay = *mut c_void;
pub type EGLConfig = *mut c_void;
pub type EGLContext = *mut c_void;
pub type EGLSurface = *mut c_void;
pub type EGLImage = *mut c_void;
pub type EGLClientBuffer = *mut c_void;
pub type EGLBoolean = c_uint;
pub type EGLint = i32;
pub type EGLenum = c_uint;
pub type EGLAttrib = isize;

pub const EGL_FALSE: EGLBoolean = 0;
pub const EGL_TRUE: EGLBoolean = 1;
pub const EGL_PLATFORM_GBM_MESA: EGLenum = 0x31D7;
pub const EGL_OPENGL_API: EGLenum = 0x30A2;
pub const EGL_OPENGL_BIT: EGLint = 0x0008;
pub const EGL_RENDERABLE_TYPE: EGLint = 0x3040;
pub const EGL_SURFACE_TYPE: EGLint = 0x3033;
pub const EGL_RED_SIZE: EGLint = 0x3024;
pub const EGL_GREEN_SIZE: EGLint = 0x3023;
pub const EGL_BLUE_SIZE: EGLint = 0x3022;
pub const EGL_ALPHA_SIZE: EGLint = 0x3021;
pub const EGL_CONTEXT_MAJOR_VERSION: EGLint = 0x3098;
pub const EGL_CONTEXT_MINOR_VERSION: EGLint = 0x30FB;
pub const EGL_CONTEXT_OPENGL_PROFILE_MASK: EGLint = 0x30FD;
pub const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: EGLint = 0x0000_0001;
pub const EGL_NONE: EGLint = 0x3038;
pub const EGL_ATTRIB_NONE: EGLAttrib = 0x3038;
pub const EGL_EXTENSIONS: EGLint = 0x3055;
pub const EGL_NATIVE_PIXMAP_KHR: EGLenum = 0x30B0;

pub type PfnEglCreateImageKHR = unsafe extern "C" fn(
    dpy: EGLDisplay,
    ctx: EGLContext,
    target: EGLenum,
    buffer: EGLClientBuffer,
    attrib_list: *const EGLint,
) -> EGLImage;
pub type PfnEglDestroyImageKHR =
    unsafe extern "C" fn(dpy: EGLDisplay, image: EGLImage) -> EGLBoolean;
pub type PfnEglExportDMABUFImageQueryMESA = unsafe extern "C" fn(
    dpy: EGLDisplay,
    image: EGLImage,
    fourcc: *mut c_int,
    num_planes: *mut c_int,
    modifiers: *mut u64,
) -> EGLBoolean;
pub type PfnEglExportDMABUFImageMESA = unsafe extern "C" fn(
    dpy: EGLDisplay,
    image: EGLImage,
    fds: *mut c_int,
    strides: *mut EGLint,
    offsets: *mut EGLint,
) -> EGLBoolean;

#[link(name = "EGL")]
unsafe extern "C" {
    pub fn eglGetPlatformDisplay(
        platform: EGLenum,
        native_display: *mut c_void,
        attrib_list: *const EGLAttrib,
    ) -> EGLDisplay;
    pub fn eglInitialize(
        dpy: EGLDisplay,
        major: *mut EGLint,
        minor: *mut EGLint,
    ) -> EGLBoolean;
    pub fn eglTerminate(dpy: EGLDisplay) -> EGLBoolean;
    pub fn eglQueryString(dpy: EGLDisplay, name: EGLint) -> *const c_char;
    pub fn eglBindAPI(api: EGLenum) -> EGLBoolean;
    pub fn eglChooseConfig(
        dpy: EGLDisplay,
        attrib_list: *const EGLint,
        configs: *mut EGLConfig,
        config_size: EGLint,
        num_config: *mut EGLint,
    ) -> EGLBoolean;
    pub fn eglCreateContext(
        dpy: EGLDisplay,
        config: EGLConfig,
        share_context: EGLContext,
        attrib_list: *const EGLint,
    ) -> EGLContext;
    pub fn eglDestroyContext(dpy: EGLDisplay, ctx: EGLContext) -> EGLBoolean;
    pub fn eglMakeCurrent(
        dpy: EGLDisplay,
        draw: EGLSurface,
        read: EGLSurface,
        ctx: EGLContext,
    ) -> EGLBoolean;
    pub fn eglGetProcAddress(procname: *const c_char) -> *mut c_void;
    pub fn eglCreateImage(
        dpy: EGLDisplay,
        ctx: EGLContext,
        target: EGLenum,
        buffer: EGLClientBuffer,
        attrib_list: *const EGLAttrib,
    ) -> EGLImage;
    pub fn eglDestroyImage(dpy: EGLDisplay, image: EGLImage) -> EGLBoolean;
}

// ---- OpenGL constants & dynamic procedure table ----

pub const GL_TEXTURE_2D: u32 = 0x0DE1;
pub const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
pub const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
pub const GL_TEXTURE_WRAP_S: u32 = 0x2802;
pub const GL_TEXTURE_WRAP_T: u32 = 0x2803;
pub const GL_LINEAR: i32 = 0x2601;
pub const GL_CLAMP_TO_EDGE: i32 = 0x812F;
pub const GL_FRAMEBUFFER: u32 = 0x8D40;
pub const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
pub const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
pub const GL_RGBA: u32 = 0x1908;
pub const GL_RGBA8: i32 = 0x8058;
pub const GL_UNSIGNED_BYTE: u32 = 0x1401;
pub const GL_PACK_ALIGNMENT: u32 = 0x0D05;

pub struct GlProcs {
    pub gen_textures: unsafe extern "C" fn(n: i32, textures: *mut u32),
    pub delete_textures: unsafe extern "C" fn(n: i32, textures: *const u32),
    pub bind_texture: unsafe extern "C" fn(target: u32, texture: u32),
    pub tex_parameteri: unsafe extern "C" fn(target: u32, pname: u32, param: i32),
    pub gen_framebuffers: unsafe extern "C" fn(n: i32, framebuffers: *mut u32),
    pub delete_framebuffers: unsafe extern "C" fn(n: i32, framebuffers: *const u32),
    pub bind_framebuffer: unsafe extern "C" fn(target: u32, framebuffer: u32),
    pub framebuffer_texture_2d: unsafe extern "C" fn(
        target: u32,
        attachment: u32,
        textarget: u32,
        texture: u32,
        level: i32,
    ),
    pub check_framebuffer_status: unsafe extern "C" fn(target: u32) -> u32,
    pub finish: unsafe extern "C" fn(),
    pub pixel_storei: unsafe extern "C" fn(pname: u32, param: i32),
    pub read_pixels: unsafe extern "C" fn(
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        pixels: *mut c_void,
    ),
    pub egl_image_target_texture_2d_oes:
        unsafe extern "C" fn(target: u32, image: *mut c_void),
}
