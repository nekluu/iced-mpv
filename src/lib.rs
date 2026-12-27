//! Ergonomic `libmpv` video player widget for `iced 0.14` with true zero-copy GPU rendering.
//!
//! # Architecture
//! - **Primary Zero-Copy GPU Path**: `libmpv` (`vo=libmpv`, `hwdec=auto`, `MPV_RENDER_API_TYPE_OPENGL`)
//!   renders directly into triple-buffered OpenGL FBOs backed by linear GBM buffer objects on a
//!   headless EGL context matched to `wgpu`'s DRM render node. Each slot is exported once via
//!   `EGLImage` + `eglExportDMABUFImageMESA` as a DMA-BUF file descriptor and imported directly
//!   into Vulkan (`VK_EXT_external_memory_dma_buf` + `VK_KHR_external_memory_fd`) ->
//!   `wgpu_hal::vulkan::Device::texture_from_raw` -> `wgpu::Device::create_texture_from_hal`,
//!   then composited inside `iced`'s main render pass by a custom `iced_wgpu::Primitive` WGSL
//!   quad shader supporting all `iced::ContentFit` modes, clip bounds, overlay stacking (`stack!`),
//!   and sRGB color correctness.
//! - **Runtime Fallback Path**: If headless GBM/EGL or Vulkan DMA-BUF import is unavailable at
//!   runtime (e.g., software rasterizer or headless CI without `/dev/dri`), rendering cleanly
//!   falls back to `wgpu::Queue::write_texture` (`Video::is_zero_copy()` returns `false`).


mod dmabuf_egl;
mod error;
mod ffi;
mod primitive;
mod video;
mod vulkan_import;
mod widget;

#[cfg(test)]
mod tests;

pub use crate::error::Error;
pub use crate::video::Video;
pub use crate::widget::{VideoPlayer, video_player};
