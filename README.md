# iced-mpv

An ergonomic [`libmpv`](https://mpv.io/) video player widget for [`iced`](https://iced.rs/) `0.14` with true **zero-copy GPU rendering** on Linux.

Built to feel like a normal `iced` widget (`iced_video_player` style): drop `video_player(&self.video)` into a `stack!` and layer ordinary `iced` overlays right on top — without flooding your TEA `update()` / `view()` loop with video frames.

## Features

- **Zero-copy GPU pipeline (Linux):** `libmpv` (`vo=libmpv`, `hwdec=auto`) renders into triple-buffered OpenGL FBOs backed by linear GBM buffer objects on a headless EGL context matched to `wgpu`'s Vulkan device. Buffers are exported as DMA-BUF file descriptors and imported directly into Vulkan (`VkImage` + `wgpu_hal::vulkan::Device::texture_from_raw` → `wgpu::Texture`), then drawn in `iced`'s main render pass via a WGSL quad shader.
- **Automatic fallback:** If headless GBM/EGL or Vulkan DMA-BUF import is unavailable at runtime, rendering falls back to `wgpu::Queue::write_texture`. Check `video.is_zero_copy()` at runtime.
- **Native `iced` widget ergonomics:** Implements `iced::advanced::Widget`, supports `Length`, all `ContentFit` modes (`Contain`, `Cover`, `Fill`, `ScaleDown`, `None`), clip bounds, sRGB color correctness, and overlay stacking (`stack!`).
- **Low TEA overhead:** Frames stay on the GPU. Only semantic events (`on_end_of_stream`, `on_position`, `on_error`, or optional `on_new_frame`) emit messages.
- **No `libmpv2` / `bindgen` dependency:** Minimal direct FFI to system `libmpv`, `EGL`, `GL`, and `gbm`.

## Requirements

- Linux with a Vulkan driver supporting `VK_KHR_external_memory_fd` and `VK_EXT_external_memory_dma_buf`
- System libraries: `libmpv`, `libEGL`, `libGL`, `libgbm`
  - Arch: `pacman -S mpv mesa`
  - Debian/Ubuntu: `apt install libmpv-dev libegl-dev libgbm-dev`
- Rust `edition = "2024"` and `iced 0.14`

## Quick Start

Add `iced-mpv` to your `Cargo.toml`, then use `Video` and `video_player`:

```rust
use iced::widget::{button, container, stack};
use iced::{ContentFit, Element, Length};
use iced_mpv::{Video, video_player};

fn main() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("iced-mpv")
        .run()
}

struct App {
    video: Video,
}

#[derive(Debug, Clone)]
enum Message {
    TogglePause,
}

impl App {
    fn boot() -> Self {
        let video = match std::env::args().nth(1) {
            // Btw, if you pass a wrong path or URL, it opens with literally just a black screen and 1 button.
            // Since this is just a basic example, we can ignore that for now.
            Some(uri) => Video::new(uri).expect("failed to load video"),
            None => {
                eprintln!("Usage: cargo run --release --example simple -- <path-or-url>");
                std::process::exit(1);
            },
        };
        Self { video }
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::TogglePause => {
                let _ = self.video.toggle_pause();
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let label = if self.video.paused() { "Play" } else { "Pause" };
        let controls = container(button(label).on_press(Message::TogglePause))
            .padding(16)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_bottom(Length::Fill)
            .align_right(Length::Fill);

        stack![
            video_player(&self.video)
                .width(Length::Fill)
                .height(Length::Fill)
                .content_fit(ContentFit::Contain),
            controls,
        ]
        .into()
    }
}
```

## Run the Example

```bash
cargo run --release --example simple -- /path/to/video.mp4
```

## Public API

- **`Video`** (`Clone + Send + Sync`):
  - Creation: `Video::new(uri)`, `Video::from_path(path)`, `Video::idle()`
  - Playback: `load`, `paused`, `set_paused`, `toggle_pause`, `looping`, `set_looping`, `eof`
  - Audio & timing: `volume`, `set_volume`, `muted`, `set_muted`, `speed`, `set_speed`, `position`, `duration`, `seek`, `seek_relative`
  - Info: `size() -> (u32, u32)`, `subtitle_text() -> String`, `is_zero_copy() -> bool`
  - Escape hatches: `command(&[&str])`, `set_option_or_property(name, value)`
- **`VideoPlayer` / `video_player(&video)`**:
  - `.width(Length)`, `.height(Length)`, `.content_fit(ContentFit)`
  - `.on_end_of_stream(Message)`, `.on_new_frame(Message)`, `.on_position(Fn(Duration) -> Message)`, `.on_error(Fn(String) -> Message)`
- **`Error`**: Implements `Display` and `std::error::Error`.

## Architecture

```text
src/
├── lib.rs            # Public exports and module wiring
├── error.rs          # Error enum
├── ffi.rs            # Direct FFI bindings for libmpv, EGL, GL, and GBM
├── dmabuf_egl.rs     # Headless GBM/EGL context & DMA-BUF export (triple-buffered)
├── vulkan_import.rs  # DMA-BUF fd -> Vulkan VkImage -> wgpu::Texture
├── video.rs          # Video handle, render thread, and mpv property observation
├── primitive.rs      # iced_wgpu::Primitive & pipeline management
├── shader.wgsl       # WGSL vertex/fragment shader (ContentFit + sampling)
├── widget.rs         # VideoPlayer widget implementation
└── tests.rs          # Unit tests
```

## Limitations

- **Platform support:** The zero-copy DMA-BUF path currently targets **Linux (Vulkan + EGL/GBM)**. Windows (D3D11/DXGI) and macOS (Metal/IOSurface) backends are not implemented yet.

## LLM USAGE
* Yeah, probably this project AI SLOP.
