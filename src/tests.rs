use super::*;
use iced::{ContentFit, Size};
use std::time::Duration;

#[test]
fn content_fit_uv_scale_math() {
    let bounds = Size::new(1000.0, 500.0);
    // 16:9 inside 2:1 -> pillarboxed horizontally (width = 888.89 / 1000 = 0.88889, height = 1.0)
    let contain = primitive::compute_uv_scale(ContentFit::Contain, (1600, 900), bounds);
    assert!((contain[0] - (888.8889 / 1000.0)).abs() < 1e-3);
    assert!((contain[1] - 1.0).abs() < 1e-5);

    // Cover -> fills width (1.0), overflows height (562.5 / 500 = 1.125)
    let cover = primitive::compute_uv_scale(ContentFit::Cover, (1600, 900), bounds);
    assert!((cover[0] - 1.0).abs() < 1e-5);
    assert!((cover[1] - 1.125).abs() < 1e-4);

    // Fill -> stretches 1:1
    let fill = primitive::compute_uv_scale(ContentFit::Fill, (1600, 900), bounds);
    assert_eq!(fill, [1.0, 1.0]);

    // ScaleDown with smaller content -> unscaled centered
    let scale_down = primitive::compute_uv_scale(ContentFit::ScaleDown, (500, 250), bounds);
    assert!((scale_down[0] - 0.5).abs() < 1e-5);
    assert!((scale_down[1] - 0.5).abs() < 1e-5);
}

#[test]
fn video_idle_lifecycle_properties_and_clean_drop() {
    let video = Video::idle().expect("Video::idle() should initialize cleanly");

    assert_eq!(video.size(), (0, 0));
    assert_eq!(video.position(), Duration::ZERO);
    assert_eq!(video.duration(), Duration::ZERO);

    video.set_paused(true).expect("set_paused(true)");
    assert!(video.paused());
    video.toggle_pause().expect("toggle_pause");
    assert!(!video.paused());

    video.set_looping(true).expect("set_looping(true)");
    assert!(video.looping());
    video.set_looping(false).expect("set_looping(false)");
    assert!(!video.looping());

    video.set_volume(65.0).expect("set_volume");
    assert!((video.volume() - 65.0).abs() < 1e-3);

    video.set_muted(true).expect("set_muted");
    assert!(video.muted());

    video.set_speed(1.25).expect("set_speed");
    assert!((video.speed() - 1.25).abs() < 1e-3);

    // Verify widget builder compiles with default `iced::Renderer` & `iced::Theme`.
    let _widget: VideoPlayer<'_, ()> = video_player(&video)
        .width(iced::Length::Fill)
        .height(iced::Length::Fill)
        .content_fit(ContentFit::Contain)
        .on_end_of_stream(())
        .on_new_frame(())
        .on_position(|_| ())
        .on_error(|_| ());

    // Print zero-copy status for diagnostic visibility in `cargo test -- --nocapture`.
    eprintln!("Video::idle() zero_copy = {}", video.is_zero_copy());

    drop(_widget);
    drop(video);
}
