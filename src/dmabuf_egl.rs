use crate::ffi::{self, EGLDisplay, EGLImage, GbmBo, GbmDevice, GlProcs};
use ash::vk;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::mem;
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr;
use std::sync::Arc;

/// Triple-buffered DMA-BUF slots ensure `libmpv` never renders into either the
/// latest published slot or a slot currently sampled by `wgpu`.
pub const NUM_SLOTS: usize = 3;

#[derive(Clone, Debug)]
pub struct PublishedDmabufFrame {
    pub generation: u64,
    pub slot_index: usize,
    pub dmabuf_fd: Arc<OwnedFd>,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
}

pub struct DmabufSlot {
    pub bo: *mut GbmBo,
    pub egl_image: EGLImage,
    pub gl_tex: u32,
    pub gl_fbo: u32,
    pub dmabuf_fd: Arc<OwnedFd>,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
}

pub struct EglDmabufContext {
    _drm_fd: OwnedFd,
    gbm: *mut GbmDevice,
    egl_display: EGLDisplay,
    egl_context: ffi::EGLContext,
    libgl: *mut c_void,
    pub gl: GlProcs,
    export_query: ffi::PfnEglExportDMABUFImageQueryMESA,
    export_image: ffi::PfnEglExportDMABUFImageMESA,
    create_image_khr: Option<ffi::PfnEglCreateImageKHR>,
    destroy_image_khr: Option<ffi::PfnEglDestroyImageKHR>,
    pub slots: Vec<DmabufSlot>,
    pub slot_width: u32,
    pub slot_height: u32,
    pub generation: u64,
}

impl EglDmabufContext {
    pub fn new(initial_w: u32, initial_h: u32) -> Result<Self, String> {
        let candidates = discover_render_node_candidates();
        let mut last_err = String::from("no /dev/dri/renderD* devices found");

        for path in candidates {
            match Self::try_open_node(&path, initial_w, initial_h) {
                Ok(ctx) => return Ok(ctx),
                Err(err) => {
                    last_err = format!("{path}: {err}");
                }
            }
        }

        Err(last_err)
    }

    fn try_open_node(path: &str, initial_w: u32, initial_h: u32) -> Result<Self, String> {
        let c_path = CString::new(path).map_err(|_| "invalid device path".to_string())?;
        let raw_fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if raw_fd < 0 {
            return Err("open failed".to_string());
        }
        let drm_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let gbm = unsafe { ffi::gbm_create_device(raw_fd) };
        if gbm.is_null() {
            return Err("gbm_create_device returned null".to_string());
        }

        let egl_display = unsafe {
            ffi::eglGetPlatformDisplay(
                ffi::EGL_PLATFORM_GBM_MESA,
                gbm as *mut c_void,
                ptr::null(),
            )
        };
        if egl_display.is_null() {
            unsafe { ffi::gbm_device_destroy(gbm) };
            return Err("eglGetPlatformDisplay failed".to_string());
        }

        let mut major = 0;
        let mut minor = 0;
        if unsafe { ffi::eglInitialize(egl_display, &mut major, &mut minor) } == ffi::EGL_FALSE
        {
            unsafe { ffi::gbm_device_destroy(gbm) };
            return Err("eglInitialize failed".to_string());
        }

        let exts = unsafe {
            let ptr = ffi::eglQueryString(egl_display, ffi::EGL_EXTENSIONS);
            if ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        };

        if !exts.contains("EGL_MESA_image_dma_buf_export")
            || !exts.contains("EGL_KHR_surfaceless_context")
        {
            unsafe {
                ffi::eglTerminate(egl_display);
                ffi::gbm_device_destroy(gbm);
            }
            return Err("missing EGL_MESA_image_dma_buf_export or surfaceless".to_string());
        }

        if unsafe { ffi::eglBindAPI(ffi::EGL_OPENGL_API) } == ffi::EGL_FALSE {
            unsafe {
                ffi::eglTerminate(egl_display);
                ffi::gbm_device_destroy(gbm);
            }
            return Err("eglBindAPI(EGL_OPENGL_API) failed".to_string());
        }

        let has_no_config = exts.contains("EGL_KHR_no_config_context")
            || exts.contains("EGL_MESA_configless_context");

        let config = if has_no_config {
            ptr::null_mut()
        } else {
            let cfg_attribs = [
                ffi::EGL_SURFACE_TYPE,
                0,
                ffi::EGL_RENDERABLE_TYPE,
                ffi::EGL_OPENGL_BIT,
                ffi::EGL_RED_SIZE,
                8,
                ffi::EGL_GREEN_SIZE,
                8,
                ffi::EGL_BLUE_SIZE,
                8,
                ffi::EGL_ALPHA_SIZE,
                8,
                ffi::EGL_NONE,
            ];
            let mut cfg: ffi::EGLConfig = ptr::null_mut();
            let mut num_cfg = 0;
            if unsafe {
                ffi::eglChooseConfig(
                    egl_display,
                    cfg_attribs.as_ptr(),
                    &mut cfg,
                    1,
                    &mut num_cfg,
                )
            } == ffi::EGL_FALSE
                || num_cfg < 1
            {
                unsafe {
                    ffi::eglTerminate(egl_display);
                    ffi::gbm_device_destroy(gbm);
                }
                return Err("eglChooseConfig failed".to_string());
            }
            cfg
        };

        let core_ctx_attribs = [
            ffi::EGL_CONTEXT_MAJOR_VERSION,
            3,
            ffi::EGL_CONTEXT_MINOR_VERSION,
            3,
            ffi::EGL_CONTEXT_OPENGL_PROFILE_MASK,
            ffi::EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
            ffi::EGL_NONE,
        ];
        let mut egl_context = unsafe {
            ffi::eglCreateContext(
                egl_display,
                config,
                ptr::null_mut(),
                core_ctx_attribs.as_ptr(),
            )
        };
        if egl_context.is_null() {
            let fallback_attribs = [
                ffi::EGL_CONTEXT_MAJOR_VERSION,
                3,
                ffi::EGL_CONTEXT_MINOR_VERSION,
                0,
                ffi::EGL_NONE,
            ];
            egl_context = unsafe {
                ffi::eglCreateContext(
                    egl_display,
                    config,
                    ptr::null_mut(),
                    fallback_attribs.as_ptr(),
                )
            };
        }
        if egl_context.is_null() {
            unsafe {
                ffi::eglTerminate(egl_display);
                ffi::gbm_device_destroy(gbm);
            }
            return Err("eglCreateContext failed".to_string());
        }

        if unsafe {
            ffi::eglMakeCurrent(egl_display, ptr::null_mut(), ptr::null_mut(), egl_context)
        } == ffi::EGL_FALSE
        {
            unsafe {
                ffi::eglDestroyContext(egl_display, egl_context);
                ffi::eglTerminate(egl_display);
                ffi::gbm_device_destroy(gbm);
            }
            return Err("eglMakeCurrent failed".to_string());
        }

        let libgl = unsafe {
            libc::dlopen(
                c"libGL.so.1".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            )
        };

        let resolve_ptr = |sym: &CStr| -> Result<*mut c_void, String> {
            let ptr = resolve_gl_symbol(libgl, sym.as_ptr());
            if ptr.is_null() {
                Err(format!("missing GL/EGL symbol {}", sym.to_string_lossy()))
            } else {
                Ok(ptr)
            }
        };

        unsafe fn load_fn<F: Copy>(
            resolve_ptr: &impl Fn(&CStr) -> Result<*mut c_void, String>,
            sym: &CStr,
        ) -> Result<F, String> {
            debug_assert_eq!(mem::size_of::<F>(), mem::size_of::<*mut c_void>());
            let ptr = resolve_ptr(sym)?;
            Ok(unsafe { mem::transmute_copy::<*mut c_void, F>(&ptr) })
        }

        let procs_res = (|| -> Result<
            (
                GlProcs,
                ffi::PfnEglExportDMABUFImageQueryMESA,
                ffi::PfnEglExportDMABUFImageMESA,
            ),
            String,
        > {
            let gl = unsafe {
                GlProcs {
                    gen_textures: load_fn(&resolve_ptr, c"glGenTextures")?,
                    delete_textures: load_fn(&resolve_ptr, c"glDeleteTextures")?,
                    bind_texture: load_fn(&resolve_ptr, c"glBindTexture")?,
                    tex_parameteri: load_fn(&resolve_ptr, c"glTexParameteri")?,
                    gen_framebuffers: load_fn(&resolve_ptr, c"glGenFramebuffers")?,
                    delete_framebuffers: load_fn(&resolve_ptr, c"glDeleteFramebuffers")?,
                    bind_framebuffer: load_fn(&resolve_ptr, c"glBindFramebuffer")?,
                    framebuffer_texture_2d: load_fn(&resolve_ptr, c"glFramebufferTexture2D")?,
                    check_framebuffer_status: load_fn(
                        &resolve_ptr,
                        c"glCheckFramebufferStatus",
                    )?,
                    finish: load_fn(&resolve_ptr, c"glFinish")?,
                    pixel_storei: load_fn(&resolve_ptr, c"glPixelStorei")?,
                    read_pixels: load_fn(&resolve_ptr, c"glReadPixels")?,
                    egl_image_target_texture_2d_oes: load_fn(
                        &resolve_ptr,
                        c"glEGLImageTargetTexture2DOES",
                    )?,
                }
            };
            let export_query: ffi::PfnEglExportDMABUFImageQueryMESA =
                unsafe { load_fn(&resolve_ptr, c"eglExportDMABUFImageQueryMESA")? };
            let export_image: ffi::PfnEglExportDMABUFImageMESA =
                unsafe { load_fn(&resolve_ptr, c"eglExportDMABUFImageMESA")? };
            Ok((gl, export_query, export_image))
        })();

        let (gl, export_query, export_image) = match procs_res {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    ffi::eglMakeCurrent(
                        egl_display,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    ffi::eglDestroyContext(egl_display, egl_context);
                    ffi::eglTerminate(egl_display);
                    ffi::gbm_device_destroy(gbm);
                    if !libgl.is_null() {
                        libc::dlclose(libgl);
                    }
                }
                return Err(e);
            }
        };

        let create_image_khr = unsafe {
            let p = ffi::eglGetProcAddress(c"eglCreateImageKHR".as_ptr());
            (!p.is_null()).then(|| mem::transmute::<*mut c_void, ffi::PfnEglCreateImageKHR>(p))
        };
        let destroy_image_khr = unsafe {
            let p = ffi::eglGetProcAddress(c"eglDestroyImageKHR".as_ptr());
            (!p.is_null())
                .then(|| mem::transmute::<*mut c_void, ffi::PfnEglDestroyImageKHR>(p))
        };

        let mut ctx = Self {
            _drm_fd: drm_fd,
            gbm,
            egl_display,
            egl_context,
            libgl,
            gl,
            export_query,
            export_image,
            create_image_khr,
            destroy_image_khr,
            slots: Vec::with_capacity(NUM_SLOTS),
            slot_width: 0,
            slot_height: 0,
            generation: 0,
        };

        ctx.ensure_slots(initial_w, initial_h)?;
        Ok(ctx)
    }

    pub fn proc_address_ctx(&self) -> *mut c_void {
        self.libgl
    }

    pub unsafe extern "C" fn mpv_get_proc_address(
        ctx: *mut c_void,
        name: *const c_char,
    ) -> *mut c_void {
        if name.is_null() {
            return ptr::null_mut();
        }
        resolve_gl_symbol(ctx, name)
    }

    fn destroy_slots(&mut self) {
        if self.slots.is_empty() {
            return;
        }
        unsafe {
            (self.gl.finish)();
            (self.gl.bind_framebuffer)(ffi::GL_FRAMEBUFFER, 0);
            (self.gl.bind_texture)(ffi::GL_TEXTURE_2D, 0);
        }
        let slots = mem::take(&mut self.slots);
        for slot in slots {
            unsafe {
                if slot.gl_fbo != 0 {
                    (self.gl.delete_framebuffers)(1, &slot.gl_fbo);
                }
                if slot.gl_tex != 0 {
                    (self.gl.delete_textures)(1, &slot.gl_tex);
                }
                if !slot.egl_image.is_null() {
                    self.destroy_egl_image(slot.egl_image);
                }
                if !slot.bo.is_null() {
                    ffi::gbm_bo_destroy(slot.bo);
                }
            }
            // `slot.dmabuf_fd` (`Arc<OwnedFd>`) drops cleanly once no reader references it.
        }
    }

    fn create_egl_image(&self, bo: *mut GbmBo) -> EGLImage {
        let attribs = [ffi::EGL_ATTRIB_NONE];
        let img = unsafe {
            ffi::eglCreateImage(
                self.egl_display,
                ptr::null_mut(),
                ffi::EGL_NATIVE_PIXMAP_KHR,
                bo as ffi::EGLClientBuffer,
                attribs.as_ptr(),
            )
        };
        if !img.is_null() {
            return img;
        }
        if let Some(create_khr) = self.create_image_khr {
            let khr_attribs = [ffi::EGL_NONE];
            return unsafe {
                create_khr(
                    self.egl_display,
                    ptr::null_mut(),
                    ffi::EGL_NATIVE_PIXMAP_KHR,
                    bo as ffi::EGLClientBuffer,
                    khr_attribs.as_ptr(),
                )
            };
        }
        ptr::null_mut()
    }

    fn destroy_egl_image(&self, image: EGLImage) {
        let ok = unsafe { ffi::eglDestroyImage(self.egl_display, image) };
        if ok == ffi::EGL_FALSE
            && let Some(destroy_khr) = self.destroy_image_khr
        {
            unsafe {
                destroy_khr(self.egl_display, image);
            }
        }
    }

    pub fn ensure_slots(&mut self, width: u32, height: u32) -> Result<(), String> {
        let w = width.clamp(64, 4096);
        let h = height.clamp(64, 4096);
        if self.slots.len() == NUM_SLOTS && self.slot_width == w && self.slot_height == h {
            return Ok(());
        }

        self.destroy_slots();
        let mut new_slots = Vec::with_capacity(NUM_SLOTS);

        for _ in 0..NUM_SLOTS {
            let bo = unsafe {
                ffi::gbm_bo_create(
                    self.gbm,
                    w,
                    h,
                    ffi::GBM_FORMAT_ABGR8888,
                    ffi::GBM_BO_USE_RENDERING | ffi::GBM_BO_USE_LINEAR,
                )
            };
            if bo.is_null() {
                self.slots = new_slots;
                self.destroy_slots();
                return Err(format!("gbm_bo_create({w}x{h} linear) failed"));
            }

            let egl_image = self.create_egl_image(bo);
            if egl_image.is_null() {
                unsafe { ffi::gbm_bo_destroy(bo) };
                self.slots = new_slots;
                self.destroy_slots();
                return Err("eglCreateImage(EGL_NATIVE_PIXMAP_KHR) failed".to_string());
            }

            let mut gl_tex: u32 = 0;
            let mut gl_fbo: u32 = 0;
            let status = unsafe {
                (self.gl.gen_textures)(1, &mut gl_tex);
                (self.gl.bind_texture)(ffi::GL_TEXTURE_2D, gl_tex);
                (self.gl.tex_parameteri)(
                    ffi::GL_TEXTURE_2D,
                    ffi::GL_TEXTURE_MIN_FILTER,
                    ffi::GL_LINEAR,
                );
                (self.gl.tex_parameteri)(
                    ffi::GL_TEXTURE_2D,
                    ffi::GL_TEXTURE_MAG_FILTER,
                    ffi::GL_LINEAR,
                );
                (self.gl.tex_parameteri)(
                    ffi::GL_TEXTURE_2D,
                    ffi::GL_TEXTURE_WRAP_S,
                    ffi::GL_CLAMP_TO_EDGE,
                );
                (self.gl.tex_parameteri)(
                    ffi::GL_TEXTURE_2D,
                    ffi::GL_TEXTURE_WRAP_T,
                    ffi::GL_CLAMP_TO_EDGE,
                );
                (self.gl.egl_image_target_texture_2d_oes)(ffi::GL_TEXTURE_2D, egl_image);

                (self.gl.gen_framebuffers)(1, &mut gl_fbo);
                (self.gl.bind_framebuffer)(ffi::GL_FRAMEBUFFER, gl_fbo);
                (self.gl.framebuffer_texture_2d)(
                    ffi::GL_FRAMEBUFFER,
                    ffi::GL_COLOR_ATTACHMENT0,
                    ffi::GL_TEXTURE_2D,
                    gl_tex,
                    0,
                );
                let status = (self.gl.check_framebuffer_status)(ffi::GL_FRAMEBUFFER);
                (self.gl.bind_framebuffer)(ffi::GL_FRAMEBUFFER, 0);
                (self.gl.bind_texture)(ffi::GL_TEXTURE_2D, 0);
                status
            };

            if status != ffi::GL_FRAMEBUFFER_COMPLETE {
                unsafe {
                    if gl_fbo != 0 {
                        (self.gl.delete_framebuffers)(1, &gl_fbo);
                    }
                    if gl_tex != 0 {
                        (self.gl.delete_textures)(1, &gl_tex);
                    }
                    self.destroy_egl_image(egl_image);
                    ffi::gbm_bo_destroy(bo);
                }
                self.slots = new_slots;
                self.destroy_slots();
                return Err(format!("GL FBO incomplete: 0x{status:x}"));
            }

            let mut fourcc: c_int = 0;
            let mut num_planes: c_int = 0;
            let mut modifiers = [u64::MAX; 4];
            let q_ok = unsafe {
                (self.export_query)(
                    self.egl_display,
                    egl_image,
                    &mut fourcc,
                    &mut num_planes,
                    modifiers.as_mut_ptr(),
                )
            };
            if q_ok == ffi::EGL_FALSE || num_planes != 1 || modifiers[0] != 0 {
                unsafe {
                    (self.gl.delete_framebuffers)(1, &gl_fbo);
                    (self.gl.delete_textures)(1, &gl_tex);
                    self.destroy_egl_image(egl_image);
                    ffi::gbm_bo_destroy(bo);
                }
                self.slots = new_slots;
                self.destroy_slots();
                return Err(format!(
                    "DMA-BUF query non-linear or multi-plane (planes={num_planes}, mod=0x{:x})",
                    modifiers[0]
                ));
            }

            let mut fds = [-1i32; 4];
            let mut strides = [0i32; 4];
            let mut offsets = [0i32; 4];
            let exp_ok = unsafe {
                (self.export_image)(
                    self.egl_display,
                    egl_image,
                    fds.as_mut_ptr(),
                    strides.as_mut_ptr(),
                    offsets.as_mut_ptr(),
                )
            };
            // Close any auxiliary plane fds defensively if returned.
            for &extra_fd in &fds[1..] {
                if extra_fd >= 0 {
                    unsafe {
                        libc::close(extra_fd);
                    }
                }
            }

            if exp_ok == ffi::EGL_FALSE || fds[0] < 0 || strides[0] <= 0 || offsets[0] != 0 {
                if fds[0] >= 0 {
                    unsafe {
                        libc::close(fds[0]);
                    }
                }
                unsafe {
                    (self.gl.delete_framebuffers)(1, &gl_fbo);
                    (self.gl.delete_textures)(1, &gl_tex);
                    self.destroy_egl_image(egl_image);
                    ffi::gbm_bo_destroy(bo);
                }
                self.slots = new_slots;
                self.destroy_slots();
                return Err("eglExportDMABUFImageMESA failed".to_string());
            }

            let owned_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
            new_slots.push(DmabufSlot {
                bo,
                egl_image,
                gl_tex,
                gl_fbo,
                dmabuf_fd: Arc::new(owned_fd),
                width: w,
                height: h,
                stride: strides[0] as u32,
                offset: offsets[0] as u32,
            });
        }

        self.slots = new_slots;
        self.slot_width = w;
        self.slot_height = h;
        self.generation = self.generation.wrapping_add(1).max(1);
        Ok(())
    }
}

impl Drop for EglDmabufContext {
    fn drop(&mut self) {
        self.destroy_slots();
        unsafe {
            ffi::eglMakeCurrent(
                self.egl_display,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if !self.egl_context.is_null() {
                ffi::eglDestroyContext(self.egl_display, self.egl_context);
            }
            if !self.egl_display.is_null() {
                ffi::eglTerminate(self.egl_display);
            }
            if !self.gbm.is_null() {
                ffi::gbm_device_destroy(self.gbm);
            }
            if !self.libgl.is_null() {
                libc::dlclose(self.libgl);
            }
        }
    }
}

fn resolve_gl_symbol(libgl: *mut c_void, name: *const c_char) -> *mut c_void {
    let ptr = unsafe { ffi::eglGetProcAddress(name) };
    if !ptr.is_null() {
        return ptr;
    }
    if !libgl.is_null() {
        let sym = unsafe { libc::dlsym(libgl, name) };
        if !sym.is_null() {
            return sym;
        }
    }
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name) }
}

/// Probes Vulkan physical devices in the same priority order as `iced_wgpu`
/// (`HighPerformance` unless `WGPU_POWER_PREFERENCE` requests low power) and
/// extracts their DRM `/dev/dri/renderD*` nodes via `VK_EXT_physical_device_drm`.
fn discover_render_node_candidates() -> Vec<String> {
    let mut paths = Vec::new();

    if let Ok(entry) = unsafe { ash::Entry::load() } {
        let app_info = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
        let create_info = vk::InstanceCreateInfo::default().application_info(&app_info);

        if let Ok(instance) = unsafe { entry.create_instance(&create_info, None) } {
            if let Ok(pdevs) = unsafe { instance.enumerate_physical_devices() } {
                let prefer_low_power = std::env::var("WGPU_POWER_PREFERENCE")
                    .map(|v| v.eq_ignore_ascii_case("low") || v.eq_ignore_ascii_case("low_power"))
                    .unwrap_or(false);

                let mut scored: Vec<(u8, String)> = Vec::new();

                for pdev in pdevs {
                    let exts = unsafe {
                        instance
                            .enumerate_device_extension_properties(pdev)
                            .unwrap_or_default()
                    };
                    let has_ext = |target: &CStr| {
                        exts.iter().any(|e| {
                            let name = unsafe { CStr::from_ptr(e.extension_name.as_ptr()) };
                            name == target
                        })
                    };

                    if !has_ext(ash::khr::external_memory_fd::NAME)
                        || !has_ext(ash::ext::external_memory_dma_buf::NAME)
                        || !has_ext(ash::ext::physical_device_drm::NAME)
                    {
                        continue;
                    }

                    let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
                    let device_type = {
                        let mut props2 =
                            vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
                        unsafe {
                            instance.get_physical_device_properties2(pdev, &mut props2);
                        }
                        props2.properties.device_type
                    };

                    if drm_props.has_render == vk::TRUE && drm_props.render_minor >= 0 {
                        let rank = match device_type {
                            vk::PhysicalDeviceType::DISCRETE_GPU => {
                                if prefer_low_power { 2 } else { 0 }
                            }
                            vk::PhysicalDeviceType::INTEGRATED_GPU => {
                                if prefer_low_power { 0 } else { 1 }
                            }
                            vk::PhysicalDeviceType::VIRTUAL_GPU => 3,
                            vk::PhysicalDeviceType::OTHER => 4,
                            _ => 5,
                        };
                        scored.push((
                            rank,
                            format!("/dev/dri/renderD{}", drm_props.render_minor),
                        ));
                    }
                }

                scored.sort_by_key(|(rank, _)| *rank);
                for (_, p) in scored {
                    if !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            }
            unsafe {
                instance.destroy_instance(None);
            }
        }
    }

    for minor in 128..136 {
        let candidate = format!("/dev/dri/renderD{minor}");
        if !paths.contains(&candidate) && std::path::Path::new(&candidate).exists() {
            paths.push(candidate);
        }
    }

    paths
}
