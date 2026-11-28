//! SynthLabz — node-driven synth workstation.

mod app;
mod audio_host;
mod canvas;
mod config;
mod drawer;
mod inspector;
mod keyboard;
mod layout;
mod mixer;
mod project;
mod style;
mod transport;
mod view;
mod widgets;

/// In debug builds every audio callback runs inside `assert_no_alloc`: any heap
/// allocation or free on the audio thread aborts immediately, so real-time
/// violations are caught during development instead of as random glitches.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

fn main() -> iced::Result {
    iced::application(app::App::boot, app::App::update, app::App::view)
        .title(app::App::title)
        .subscription(app::App::subscription)
        .theme(app::App::theme)
        .window_size((1680.0, 1020.0))
        .antialiasing(true)
        .run()
}
