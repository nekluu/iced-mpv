use crate::Video;
use crate::primitive::VideoPrimitive;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::{ContentFit, Element, Event, Length, Rectangle, Size, mouse, window};
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Creates a [`VideoPlayer`] widget displaying `video`, usable just like any built-in `iced` widget.
pub fn video_player<'a, Message, Theme, Renderer>(
    video: &'a Video,
) -> VideoPlayer<'a, Message, Theme, Renderer>
where
    Message: Clone,
    Renderer: iced_wgpu::primitive::Renderer,
{
    VideoPlayer::new(video)
}

#[derive(Debug, Default)]
struct WidgetState {
    last_frame_seq: u64,
    last_activity_seq: u64,
    last_reported_pos_ms: Option<u64>,
    last_video_size: (u32, u32),
    settle_until: Option<Instant>,
}

/// An `iced 0.14` video player widget backed by [`Video`] and zero-copy GPU rendering.
pub struct VideoPlayer<'a, Message, Theme = iced::Theme, Renderer = iced::Renderer> {
    video: &'a Video,
    width: Length,
    height: Length,
    content_fit: ContentFit,
    on_end_of_stream: Option<Message>,
    on_new_frame: Option<Message>,
    on_position: Option<Box<dyn Fn(Duration) -> Message + 'a>>,
    on_error: Option<Box<dyn Fn(String) -> Message + 'a>>,
    _phantom: PhantomData<(Theme, Renderer)>,
}

impl<'a, Message, Theme, Renderer> VideoPlayer<'a, Message, Theme, Renderer>
where
    Message: Clone,
    Renderer: iced_wgpu::primitive::Renderer,
{
    /// Creates a new [`VideoPlayer`] widget for the given [`Video`] handle.
    pub fn new(video: &'a Video) -> Self {
        Self {
            video,
            width: Length::Fill,
            height: Length::Fill,
            content_fit: ContentFit::Contain,
            on_end_of_stream: None,
            on_new_frame: None,
            on_position: None,
            on_error: None,
            _phantom: PhantomData,
        }
    }

    /// Sets the width of the [`VideoPlayer`].
    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    /// Sets the height of the [`VideoPlayer`].
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    /// Sets how the video is scaled/cropped within the widget's bounds.
    pub fn content_fit(mut self, content_fit: ContentFit) -> Self {
        self.content_fit = content_fit;
        self
    }

    /// Publishes `message` once whenever playback reaches end-of-stream.
    pub fn on_end_of_stream(mut self, message: Message) -> Self {
        self.on_end_of_stream = Some(message);
        self
    }

    /// Publishes `message` whenever a new video frame is decoded and rendered.
    ///
    /// Note: Video redraws happen automatically on the GPU without needing `on_new_frame`.
    pub fn on_new_frame(mut self, message: Message) -> Self {
        self.on_new_frame = Some(message);
        self
    }

    /// Publishes a message when the playback position changes (throttled to ~20Hz so UI
    /// timelines update smoothly without spamming `update()`/`view()` on every display refresh).
    pub fn on_position(mut self, f: impl Fn(Duration) -> Message + 'a) -> Self {
        self.on_position = Some(Box::new(f));
        self
    }

    /// Publishes a message if `libmpv` reports an asynchronous playback/loading error.
    pub fn on_error(mut self, f: impl Fn(String) -> Message + 'a) -> Self {
        self.on_error = Some(Box::new(f));
        self
    }
}

impl<'a, Message, Theme, Renderer> Widget<Message, Theme, Renderer>
    for VideoPlayer<'a, Message, Theme, Renderer>
where
    Message: Clone,
    Renderer: iced_wgpu::primitive::Renderer,
{
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<WidgetState>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(WidgetState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let (vw, vh) = self.video.size();
        let intrinsic = if vw > 0 && vh > 0 {
            Size::new(vw as f32, vh as f32)
        } else {
            Size::new(640.0, 360.0)
        };

        let bounds = limits.resolve(self.width, self.height, intrinsic);
        let fitted = self.content_fit.fit(intrinsic, bounds);

        let final_size = Size::new(
            match self.width {
                Length::Shrink => bounds.width.min(fitted.width),
                _ => bounds.width,
            },
            match self.height {
                Length::Shrink => bounds.height.min(fitted.height),
                _ => bounds.height,
            },
        );

        layout::Node::new(final_size)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let Event::Window(window::Event::RedrawRequested(now)) = event else {
            return;
        };

        let state = tree.state.downcast_mut::<WidgetState>();
        let shared = self.video.shared();

        // 1. Invalidate layout if intrinsic video dimensions changed while using `Length::Shrink`.
        let cur_size = self.video.size();
        if cur_size != state.last_video_size {
            state.last_video_size = cur_size;
            if matches!(self.width, Length::Shrink) || matches!(self.height, Length::Shrink) {
                shell.invalidate_layout();
            }
        }

        // 2. Check if a new video frame arrived since last redraw.
        let cur_frame_seq = shared.frame_seq.load(Ordering::Acquire);
        let has_new_frame = cur_frame_seq != state.last_frame_seq;
        if has_new_frame {
            state.last_frame_seq = cur_frame_seq;
            if let Some(msg) = &self.on_new_frame {
                shell.publish(msg.clone());
            }
        }

        // 3. Emit semantic `on_end_of_stream` once on EOF edge.
        if shared.pending_eof.swap(false, Ordering::AcqRel)
            && let Some(msg) = &self.on_end_of_stream
        {
            shell.publish(msg.clone());
        }

        // 4. Emit semantic `on_error` only when `libmpv` reports an actual playback error.
        if let Some(on_err) = &self.on_error {
            let mut errs = shared.pending_errors.lock();
            for err_msg in errs.drain(..) {
                shell.publish(on_err(err_msg));
            }
        } else {
            shared.pending_errors.lock().clear();
        }

        // 5. Emit semantic `on_position` only when quantized playback position (50ms / 20Hz) changes.
        if let Some(on_pos) = &self.on_position {
            let pos = self.video.position();
            let quantized_ms = (pos.as_millis() as u64) / 50 * 50;
            if state.last_reported_pos_ms != Some(quantized_ms) {
                state.last_reported_pos_ms = Some(quantized_ms);
                shell.publish(on_pos(pos));
            }
        }

        // 6. Track recent seek/load activity so paused seeks still redraw once the target
        //    keyframe finishes decoding, then settle to 0% idle CPU/GPU when paused/idle.
        let cur_activity = shared.activity_seq.load(Ordering::Acquire);
        if cur_activity != state.last_activity_seq {
            state.last_activity_seq = cur_activity;
            state.settle_until = Some(*now + Duration::from_millis(400));
        }

        let actively_playing = !shared.paused.load(Ordering::Acquire)
            && !shared.idle_active.load(Ordering::Acquire)
            && !shared.eof.load(Ordering::Acquire);

        if has_new_frame || actively_playing {
            shell.request_redraw();
        } else if let Some(until) = state.settle_until {
            if *now < until {
                shell.request_redraw_at(*now + Duration::from_millis(16));
            } else {
                state.settle_until = None;
            }
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return;
        }
        renderer.draw_primitive(
            bounds,
            VideoPrimitive::new(Arc::clone(self.video.shared()), self.content_fit),
        );
    }
}

impl<'a, Message, Theme, Renderer> From<VideoPlayer<'a, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: Clone + 'a,
    Theme: 'a,
    Renderer: iced_wgpu::primitive::Renderer + 'a,
{
    fn from(player: VideoPlayer<'a, Message, Theme, Renderer>) -> Self {
        Element::new(player)
    }
}
