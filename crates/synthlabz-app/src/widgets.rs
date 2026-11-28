//! Small reusable canvas widgets: level meters and the oscilloscope.

use crate::style::*;
use iced::mouse::Cursor;
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke};
use iced::{Point, Rectangle, Renderer, Size, Theme};

/// Maps a linear peak to 0..1 on a -60..+3 dB scale.
pub fn meter_norm(level: f32) -> f32 {
    let db = 20.0 * level.max(1e-6).log10();
    ((db + 60.0) / 63.0).clamp(0.0, 1.0)
}

pub fn db_label(gain: f32) -> String {
    if gain <= 1e-4 { "-∞ dB".into() } else { format!("{:+.1} dB", 20.0 * gain.log10()) }
}

fn level_color(level: f32) -> iced::Color {
    let db = 20.0 * level.max(1e-6).log10();
    if db > -0.5 {
        DANGER
    } else if db > -9.0 {
        WARN
    } else {
        OK
    }
}

/// Stereo level meter. Vertical or horizontal depending on its aspect ratio.
pub struct Meter {
    pub levels: [f32; 2],
}

impl<Message> canvas::Program<Message> for Meter {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: Cursor) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, bounds.size());
        let s = bounds.size();
        let vertical = s.height >= s.width;
        f.fill(&Path::rounded_rectangle(Point::ORIGIN, s, 3.0.into()), BG0);
        let gap = 2.0;
        for (i, level) in self.levels.iter().enumerate() {
            let n = meter_norm(*level);
            let color = level_color(*level);
            if vertical {
                let w = (s.width - 3.0 * gap) / 2.0;
                let x = gap + i as f32 * (w + gap);
                let h = (s.height - 2.0 * gap) * n;
                f.fill_rectangle(Point::new(x, s.height - gap - h), Size::new(w, h), color);
            } else {
                let h = (s.height - 3.0 * gap) / 2.0;
                let y = gap + i as f32 * (h + gap);
                f.fill_rectangle(Point::new(gap, y), Size::new((s.width - 2.0 * gap) * n, h), color);
            }
        }
        // 0 dB and -12 dB ticks.
        for db in [0.0f32, -12.0, -24.0] {
            let n = (db + 60.0) / 63.0;
            if vertical {
                let y = s.height - gap - (s.height - 2.0 * gap) * n;
                f.fill_rectangle(Point::new(0.0, y), Size::new(s.width, 1.0), with_alpha(TEXT, 0.25));
            } else {
                let x = gap + (s.width - 2.0 * gap) * n;
                f.fill_rectangle(Point::new(x, 0.0), Size::new(1.0, s.height), with_alpha(TEXT, 0.25));
            }
        }
        vec![f.into_geometry()]
    }
}

/// Mini oscilloscope of the master bus, triggered on a rising zero crossing.
pub struct Scope<'a> {
    pub samples: &'a std::collections::VecDeque<f32>,
}

impl<Message> canvas::Program<Message> for Scope<'_> {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: Cursor) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, bounds.size());
        let s = bounds.size();
        f.fill_rectangle(
            Point::new(0.0, s.height / 2.0),
            Size::new(s.width, 1.0),
            with_alpha(TEXT_FAINT, 0.3),
        );
        let data: Vec<f32> = self.samples.iter().copied().collect();
        let window = 400.min(data.len());
        if window < 2 {
            return vec![f.into_geometry()];
        }
        // Trigger: last rising zero crossing that leaves a full window after it.
        let search_end = data.len() - window;
        let start =
            (1..search_end).rev().find(|&i| data[i - 1] < 0.0 && data[i] >= 0.0).unwrap_or(search_end);
        let slice = &data[start..start + window];
        let path = Path::new(|b| {
            for (i, v) in slice.iter().enumerate() {
                let x = s.width * i as f32 / (window - 1) as f32;
                let y = s.height / 2.0 - v.clamp(-1.0, 1.0) * s.height * 0.45;
                if i == 0 { b.move_to(Point::new(x, y)) } else { b.line_to(Point::new(x, y)) }
            }
        });
        f.stroke(&path, Stroke::default().with_color(ACCENT).with_width(1.5));
        vec![f.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_scale() {
        assert_eq!(meter_norm(0.0), 0.0);
        assert!((meter_norm(1.0) - 60.0 / 63.0).abs() < 1e-4);
        assert_eq!(db_label(1.0), "+0.0 dB");
        assert_eq!(db_label(0.0), "-∞ dB");
    }
}
