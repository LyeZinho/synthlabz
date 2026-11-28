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
mod windows;

/// In debug builds every audio callback runs inside `assert_no_alloc`: any heap
/// allocation or free on the audio thread aborts immediately, so real-time
/// violations are caught during development instead of as random glitches.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

fn main() -> iced::Result {
    // A daemon: the main window plus any detached panels, each its own window.
    iced::daemon(app::App::boot, app::App::update, app::App::view_window)
        .title(app::App::window_title)
        .subscription(app::App::subscription)
        .theme(|app: &app::App, _| app.theme())
        .antialiasing(true)
        .run()
}
