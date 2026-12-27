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

