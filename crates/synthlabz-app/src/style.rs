//! Visual design: palette, signal colours and widget styles.

use iced::widget::{button, container, pane_grid, text_input};
use iced::{Background, Border, Color, Shadow, Theme, Vector, color};
use synthlabz_engine::{Category, SignalType};

pub const BG0: Color = color!(0x0b0e13); // canvas
pub const BG1: Color = color!(0x12161d); // panels
pub const BG2: Color = color!(0x1a2029); // cards / nodes
pub const BG3: Color = color!(0x232b36); // hover
pub const BORDER: Color = color!(0x2c3644);
pub const TEXT: Color = color!(0xe6edf3);
pub const TEXT_DIM: Color = color!(0x8b98a9);
pub const TEXT_FAINT: Color = color!(0x566274);
pub const ACCENT: Color = color!(0x8b6cff);
pub const DANGER: Color = color!(0xff5c7a);
pub const WARN: Color = color!(0xffc857);
pub const OK: Color = color!(0x3ddc97);

pub const AUDIO: Color = color!(0xff9f43);
pub const CV: Color = color!(0x3fb8ff);
pub const GATE: Color = color!(0x3ddc97);
pub const MIDI: Color = color!(0xe056fd);

pub fn signal(ty: SignalType) -> Color {
    match ty {
        SignalType::Audio => AUDIO,
        SignalType::Cv => CV,
        SignalType::Gate => GATE,
        SignalType::Midi => MIDI,
    }
}

pub fn category(c: Category) -> Color {
    match c {
        Category::Oscillators => color!(0xff9f43),
        Category::Filters => color!(0xff6b9a),
        Category::Envelopes => color!(0x3ddc97),
        Category::Modulation => color!(0x3fb8ff),
        Category::Effects => color!(0x8b6cff),
        Category::Utilities => color!(0x9aa7b8),
        Category::Midi => color!(0xe056fd),
        Category::Routing => color!(0xffc857),
    }
}

pub fn with_alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

pub fn theme() -> Theme {
    Theme::custom(
        "SynthLabz",
        iced::theme::Palette {
            background: BG1,
            text: TEXT,
            primary: ACCENT,
            success: OK,
            warning: WARN,
            danger: DANGER,
        },
    )
}

// ---- containers ----------------------------------------------------------

pub fn app_bg(_: &Theme) -> container::Style {
    container::Style { background: Some(BG0.into()), text_color: Some(TEXT), ..Default::default() }
}

pub fn topbar(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG1.into()),
        border: Border { color: BORDER, width: 1.0, radius: 0.0.into() },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn pane(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG1.into()),
        border: Border { color: BORDER, width: 1.0, radius: 8.0.into() },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn pane_focused(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG1.into()),
        border: Border { color: with_alpha(ACCENT, 0.6), width: 1.0, radius: 8.0.into() },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn title_bar(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG2.into()),
        border: Border { color: BORDER, width: 0.0, radius: iced::border::top(8.0) },
        text_color: Some(TEXT_DIM),
        ..Default::default()
    }
}

pub fn card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG2.into()),
        border: Border { color: BORDER, width: 1.0, radius: 6.0.into() },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn lcd(_: &Theme) -> container::Style {
    container::Style {
        background: Some(color!(0x07090d).into()),
        border: Border { color: BORDER, width: 1.0, radius: 6.0.into() },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn tooltip(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG3.into()),
        border: Border { color: BORDER, width: 1.0, radius: 6.0.into() },
        text_color: Some(TEXT),
        shadow: Shadow {
            color: with_alpha(Color::BLACK, 0.5),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 12.0,
        },
        ..Default::default()
    }
}

pub fn toast(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG3.into()),
        border: Border { color: with_alpha(WARN, 0.7), width: 1.0, radius: 8.0.into() },
        text_color: Some(TEXT),
        shadow: Shadow {
            color: with_alpha(Color::BLACK, 0.5),
            offset: Vector::new(0.0, 6.0),
            blur_radius: 18.0,
        },
        ..Default::default()
    }
}

pub fn grid_style(_: &Theme) -> pane_grid::Style {
    pane_grid::Style {
        hovered_region: pane_grid::Highlight {
            background: Background::Color(with_alpha(ACCENT, 0.15)),
            border: Border { color: ACCENT, width: 2.0, radius: 8.0.into() },
        },
        picked_split: pane_grid::Line { color: ACCENT, width: 2.0 },
        hovered_split: pane_grid::Line { color: with_alpha(ACCENT, 0.6), width: 2.0 },
    }
}

// ---- buttons -------------------------------------------------------------

fn base_button(bg: Option<Color>, fg: Color, border: Color) -> button::Style {
    button::Style {
        background: bg.map(Background::Color),
        text_color: fg,
        border: Border { color: border, width: 1.0, radius: 6.0.into() },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Subtle button that lights up on hover.
pub fn ghost(_: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Active => base_button(None, TEXT_DIM, Color::TRANSPARENT),
        button::Status::Hovered => base_button(Some(BG3), TEXT, BORDER),
        button::Status::Pressed => base_button(Some(BG2), TEXT, ACCENT),
        button::Status::Disabled => base_button(None, TEXT_FAINT, Color::TRANSPARENT),
    }
}

pub fn tool(_: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Active => base_button(Some(BG2), TEXT, BORDER),
        button::Status::Hovered => base_button(Some(BG3), TEXT, with_alpha(ACCENT, 0.5)),
        button::Status::Pressed => base_button(Some(BG2), TEXT, ACCENT),
        button::Status::Disabled => base_button(Some(BG1), TEXT_FAINT, BORDER),
    }
}

/// Toggle-style button: coloured when `on`.
pub fn toggle(on: bool, tint: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        if on {
            let bg = match status {
                button::Status::Hovered => mix(tint, Color::WHITE, 0.12),
                _ => tint,
            };
            base_button(Some(bg), BG0, tint)
        } else {
            tool(theme, status)
        }
    }
}

pub fn tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let mut s = match (active, status) {
            (true, _) => base_button(Some(BG3), TEXT, BORDER),
            (false, button::Status::Hovered) => base_button(Some(BG2), TEXT, Color::TRANSPARENT),
            (false, button::Status::Disabled) => base_button(None, TEXT_FAINT, Color::TRANSPARENT),
            (false, _) => base_button(None, TEXT_DIM, Color::TRANSPARENT),
        };
        if active {
            s.border = Border { color: ACCENT, width: 1.0, radius: 6.0.into() };
        }
        s
    }
}

pub fn library_card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG2.into()),
        border: Border { color: Color::TRANSPARENT, width: 1.0, radius: 6.0.into() },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let border = match status {
        text_input::Status::Focused { .. } => ACCENT,
        text_input::Status::Hovered => with_alpha(ACCENT, 0.5),
        _ => BORDER,
    };
    text_input::Style {
        background: Background::Color(color!(0x07090d)),
        border: Border { color: border, width: 1.0, radius: 6.0.into() },
        icon: TEXT_DIM,
        placeholder: TEXT_FAINT,
        value: TEXT,
        selection: with_alpha(ACCENT, 0.4),
    }
}
