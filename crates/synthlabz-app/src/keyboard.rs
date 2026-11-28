//! Dual-mode keyboard: QWERTY note entry (two octaves, FL Studio layout) and an
//! on-screen piano that also displays incoming MIDI, pitch bend and mod wheel.

use crate::app::Message;
use crate::style::*;
use iced::alignment::Vertical;
use iced::keyboard::key::{Code, Physical};
use iced::mouse::{self, Cursor};
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke, Text};
use iced::widget::text::Alignment;
use iced::widget::{button, column, container, row, text};
use iced::{Element, Fill, Pixels, Point, Rectangle, Renderer, Size, Theme};
use std::collections::BTreeMap;
use synthlabz_engine::MidiEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMode {
    Desktop,
    Midi,
}

#[derive(Debug, Clone, Copy)]
pub enum KeyMsg {
    Press(u8, f32),
    Release(u8),
    /// Mouse slid from one key to another while held.
    Glide(u8, u8, f32),
    OctaveDown,
    OctaveUp,
    VelocityDown,
    VelocityUp,
    ToggleDynamic,
    SetMode(KeyMode),
}

/// QWERTY layout: semitone offset from the base C for each physical key.
pub fn qwerty_offset(code: Code) -> Option<u8> {
    Some(match code {
        // Lower row: first octave.
        Code::KeyZ => 0,
        Code::KeyS => 1,
        Code::KeyX => 2,
        Code::KeyD => 3,
        Code::KeyC => 4,
        Code::KeyV => 5,
        Code::KeyG => 6,
        Code::KeyB => 7,
        Code::KeyH => 8,
        Code::KeyN => 9,
        Code::KeyJ => 10,
        Code::KeyM => 11,
        Code::Comma => 12,
        Code::KeyL => 13,
        Code::Period => 14,
        Code::Semicolon => 15,
        Code::Slash => 16,
        // Upper row: second octave.
        Code::KeyQ => 12,
        Code::Digit2 => 13,
        Code::KeyW => 14,
        Code::Digit3 => 15,
        Code::KeyE => 16,
        Code::KeyR => 17,
        Code::Digit5 => 18,
        Code::KeyT => 19,
        Code::Digit6 => 20,
        Code::KeyY => 21,
        Code::Digit7 => 22,
        Code::KeyU => 23,
        Code::KeyI => 24,
        Code::Digit9 => 25,
        Code::KeyO => 26,
        Code::Digit0 => 27,
        Code::KeyP => 28,
        _ => return None,
    })
}

/// Label printed on the on-screen key for a semitone offset (desktop mode).
fn qwerty_label(offset: i32) -> Option<&'static str> {
    const LOWER: [&str; 12] = ["Z", "S", "X", "D", "C", "V", "G", "B", "H", "N", "J", "M"];
    const UPPER: [&str; 17] =
        ["Q", "2", "W", "3", "E", "R", "5", "T", "6", "Y", "7", "U", "I", "9", "O", "0", "P"];
    match offset {
        0..=11 => Some(LOWER[offset as usize]),
        12..=28 => Some(UPPER[offset as usize - 12]),
        _ => None,
    }
}

pub struct Keyboard {
    /// Octave of the base C (C3 = MIDI 48 when `octave == 3`).
    pub octave: i8,
    pub velocity: f32,
    pub dynamic: bool,
    pub mode: KeyMode,
    held: BTreeMap<Code, u8>,
    pub active: [bool; 128],
    pub velocities: [f32; 128],
    pub bend: f32,
    pub modwheel: f32,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self {
            octave: 3,
            velocity: 0.8,
            dynamic: true,
            mode: KeyMode::Desktop,
            held: BTreeMap::new(),
            active: [false; 128],
            velocities: [0.0; 128],
            bend: 0.0,
            modwheel: 0.0,
        }
    }
}

impl Keyboard {
    pub fn base_note(&self) -> i32 {
        12 * (self.octave as i32 + 1)
    }

    pub fn qwerty_press(&mut self, key: Physical) -> Option<MidiEvent> {
        let Physical::Code(code) = key else { return None };
        let nav = match code {
            Code::ArrowLeft => Some(KeyMsg::OctaveDown),
            Code::ArrowRight => Some(KeyMsg::OctaveUp),
            Code::ArrowDown => Some(KeyMsg::VelocityDown),
            Code::ArrowUp => Some(KeyMsg::VelocityUp),
            _ => None,
        };
        if let Some(m) = nav {
            self.handle(m);
            return None;
        }
        if self.held.contains_key(&code) {
            return None;
        }
        let note = self.base_note() + qwerty_offset(code)? as i32;
        let note = u8::try_from(note).ok().filter(|n| *n < 128)?;
        self.held.insert(code, note);
        Some(MidiEvent::NoteOn { channel: 0, note, velocity: self.velocity })
    }

    pub fn qwerty_release(&mut self, key: Physical) -> Option<MidiEvent> {
        let Physical::Code(code) = key else { return None };
        let note = self.held.remove(&code)?;
        Some(MidiEvent::NoteOff { channel: 0, note })
    }

    /// Note-offs for every held QWERTY key (focus lost).
    pub fn release_qwerty(&mut self) -> Vec<MidiEvent> {
        std::mem::take(&mut self.held)
            .into_values()
            .map(|note| MidiEvent::NoteOff { channel: 0, note })
            .collect()
    }

    pub fn release_all(&mut self) {
        self.held.clear();
        self.active = [false; 128];
    }

    /// Handles a keyboard UI message, returning the events to send (in order).
    pub fn handle(&mut self, msg: KeyMsg) -> Vec<MidiEvent> {
        let vel = |v: f32| if self.dynamic { v } else { self.velocity };
        match msg {
            KeyMsg::Press(note, v) => return vec![MidiEvent::NoteOn { channel: 0, note, velocity: vel(v) }],
            KeyMsg::Release(note) => return vec![MidiEvent::NoteOff { channel: 0, note }],
            KeyMsg::Glide(from, to, v) => {
                return vec![
                    MidiEvent::NoteOff { channel: 0, note: from },
                    MidiEvent::NoteOn { channel: 0, note: to, velocity: vel(v) },
                ];
            }
            KeyMsg::OctaveDown => self.octave = (self.octave - 1).max(-1),
            KeyMsg::OctaveUp => self.octave = (self.octave + 1).min(7),
            KeyMsg::VelocityDown => self.velocity = (self.velocity - 0.1).max(0.1),
            KeyMsg::VelocityUp => self.velocity = (self.velocity + 0.1).min(1.0),
            KeyMsg::ToggleDynamic => self.dynamic = !self.dynamic,
            KeyMsg::SetMode(m) => self.mode = m,
        }
        Vec::new()
    }

    /// Updates the display from an outgoing or incoming event.
    pub fn observe(&mut self, ev: &MidiEvent) {
        match *ev {
            MidiEvent::NoteOn { note, velocity, .. } => {
                self.active[note as usize & 127] = true;
                self.velocities[note as usize & 127] = velocity;
            }
            MidiEvent::NoteOff { note, .. } => self.active[note as usize & 127] = false,
            MidiEvent::PitchBend { value, .. } => self.bend = value,
            MidiEvent::ControlChange { controller: 1, value, .. } => self.modwheel = value,
            MidiEvent::AllNotesOff => self.active = [false; 128],
            _ => {}
        }
    }
}

const NOTE_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

pub fn note_name(n: u8) -> String {
    format!("{}{}", NOTE_NAMES[n as usize % 12], n as i32 / 12 - 1)
}

pub fn view<'a>(kb: &'a Keyboard, midi_ports: &'a [String]) -> Element<'a, Message> {
    let mode_btn = |label: &'static str, m: KeyMode| {
        button(text(label).size(12))
            .padding([4, 10])
            .style(tab(kb.mode == m))
            .on_press(Message::Key(KeyMsg::SetMode(m)))
    };
    let info = match kb.mode {
        KeyMode::Desktop => format!(
            "C{}–B{}  ·  vel {:.0}%{}  ·  ←/→ oitava  ↓/↑ velocity",
            kb.octave,
            kb.octave + 1,
            kb.velocity * 100.0,
            if kb.dynamic { " (dinâmica: rato)" } else { "" }
        ),
        KeyMode::Midi => {
            if midi_ports.is_empty() {
                "Sem controladores — ligue um dispositivo USB (deteção automática)".to_string()
            } else {
                format!("Ligado: {}", midi_ports.join(", "))
            }
        }
    };
    let toolbar = row![
        mode_btn("Desktop", KeyMode::Desktop),
        mode_btn("MIDI", KeyMode::Midi),
        button(text("−").size(13)).style(tool).padding([2, 9]).on_press(Message::Key(KeyMsg::OctaveDown)),
        button(text("+").size(13)).style(tool).padding([2, 9]).on_press(Message::Key(KeyMsg::OctaveUp)),
        button(text(if kb.dynamic { "Vel: dinâmica" } else { "Vel: fixa" }).size(12))
            .style(toggle(kb.dynamic, CV))
            .padding([4, 10])
            .on_press(Message::Key(KeyMsg::ToggleDynamic)),
        text(info).size(12).color(TEXT_DIM),
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center);

    let piano = canvas::Canvas::new(Piano { kb }).width(Fill).height(Fill);
    container(column![toolbar, piano].spacing(8)).padding(8).into()
}

struct Piano<'a> {
    kb: &'a Keyboard,
}

#[derive(Default)]
struct PianoState {
    pressed: Option<u8>,
}

const WHEEL_W: f32 = 26.0;

impl Piano<'_> {
    /// First and last displayed notes (three octaves starting one below the base).
    fn range(&self) -> (i32, i32) {
        let start = (self.kb.base_note() - 12).clamp(0, 127 - 47);
        (start, start + 47)
    }

    fn keys_rect(&self, bounds: Size) -> Rectangle {
        let x = 2.0 * WHEEL_W + 16.0;
        Rectangle::new(Point::new(x, 0.0), Size::new(bounds.width - x, bounds.height))
    }

    /// (note, rect, is_black) for every displayed key.
    fn keys(&self, bounds: Size) -> Vec<(u8, Rectangle, bool)> {
        let area = self.keys_rect(bounds);
        let (lo, hi) = self.range();
        let whites = (lo..=hi).filter(|n| !is_black(*n)).count() as f32;
        let ww = area.width / whites;
        let mut out = Vec::new();
        let mut wi = 0.0;
        for n in lo..=hi {
            if is_black(n) {
                continue;
            }
            out.push((
                n as u8,
                Rectangle::new(Point::new(area.x + wi * ww, 0.0), Size::new(ww, area.height)),
                false,
            ));
            wi += 1.0;
        }
        let mut blacks = Vec::new();
        for (n, r, _) in &out {
            let b = *n as i32 + 1;
            if b <= hi && is_black(b) {
                let w = ww * 0.62;
                blacks.push((
                    b as u8,
                    Rectangle::new(Point::new(r.x + ww - w / 2.0, 0.0), Size::new(w, area.height * 0.62)),
                    true,
                ));
            }
        }
        out.extend(blacks);
        out
    }

    fn note_at(&self, bounds: Size, p: Point) -> Option<(u8, f32)> {
        let keys = self.keys(bounds);
        let hit = keys.iter().rev().find(|(_, r, _)| r.contains(p))?;
        let vel = ((p.y - hit.1.y) / hit.1.height).clamp(0.15, 1.0);
        Some((hit.0, vel))
    }
}

fn is_black(n: i32) -> bool {
    matches!(n.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

impl canvas::Program<Message> for Piano<'_> {
    type State = PianoState;

    fn update(
        &self,
        state: &mut PianoState,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<canvas::Action<Message>> {
        use canvas::Action;
        let canvas::Event::Mouse(e) = event else { return None };
        match e {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let p = cursor.position_in(bounds)?;
                let (note, vel) = self.note_at(bounds.size(), p)?;
                state.pressed = Some(note);
                Some(Action::publish(Message::Key(KeyMsg::Press(note, vel))).and_capture())
            }
            mouse::Event::CursorMoved { .. } => {
                let held = state.pressed?;
                let (note, vel) = cursor.position_in(bounds).and_then(|p| self.note_at(bounds.size(), p))?;
                if note == held {
                    return None;
                }
                // Glissando: release the old key, press the new one.
                state.pressed = Some(note);
                Some(Action::publish(Message::Key(KeyMsg::Glide(held, note, vel))).and_capture())
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                let note = state.pressed.take()?;
                Some(Action::publish(Message::Key(KeyMsg::Release(note))).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _: &PianoState,
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, bounds.size());
        let size = bounds.size();
        // Wheels.
        for (i, (label, value, bipolar)) in
            [("PB", self.kb.bend, true), ("MOD", self.kb.modwheel, false)].iter().enumerate()
        {
            let x = i as f32 * (WHEEL_W + 6.0);
            let r = Rectangle::new(Point::new(x, 0.0), Size::new(WHEEL_W, size.height - 16.0));
            f.fill(&Path::rounded_rectangle(r.position(), r.size(), 6.0.into()), BG0);
            f.stroke(
                &Path::rounded_rectangle(r.position(), r.size(), 6.0.into()),
                Stroke::default().with_color(BORDER),
            );
            let (y0, y1) = if *bipolar {
                let mid = r.center_y();
                let y = mid - value * r.height / 2.0;
                (mid.min(y), mid.max(y))
            } else {
                (r.y + r.height * (1.0 - value), r.y + r.height)
            };
            f.fill_rectangle(
                Point::new(r.x + 4.0, y0),
                Size::new(r.width - 8.0, (y1 - y0).max(2.0)),
                if *bipolar { CV } else { MIDI },
            );
            f.fill_text(Text {
                content: label.to_string(),
                position: Point::new(r.center_x(), size.height - 6.0),
                color: TEXT_FAINT,
                size: Pixels(10.0),
                align_x: Alignment::Center,
                align_y: Vertical::Center,
                ..Text::default()
            });
        }

        let base = self.kb.base_note();
        for (note, r, black) in self.keys(size) {
            let active = self.kb.active[note as usize];
            let fill = match (black, active) {
                (_, true) => mix(ACCENT, AUDIO, 0.25 * (1.0 - self.kb.velocities[note as usize])),
                (false, false) => iced::color!(0xdfe5ec),
                (true, false) => iced::color!(0x161b22),
            };
            let shape = Path::rounded_rectangle(
                r.position(),
                Size::new(r.width - 1.5, r.height),
                iced::border::bottom(5.0),
            );
            f.fill(&shape, fill);
            if !black {
                f.stroke(&shape, Stroke::default().with_color(iced::color!(0x9aa7b8)).with_width(0.8));
            }
            let label_color = if black || active { TEXT } else { iced::color!(0x56606f) };
            if self.kb.mode == KeyMode::Desktop
                && let Some(l) = qwerty_label(note as i32 - base)
            {
                f.fill_text(Text {
                    content: l.to_string(),
                    position: Point::new(r.center_x(), r.y + r.height - if black { 12.0 } else { 26.0 }),
                    color: label_color,
                    size: Pixels(11.0),
                    align_x: Alignment::Center,
                    align_y: Vertical::Center,
                    ..Text::default()
                });
            }
            if !black && note % 12 == 0 {
                f.fill_text(Text {
                    content: note_name(note),
                    position: Point::new(r.center_x(), r.y + r.height - 10.0),
                    color: label_color,
                    size: Pixels(10.0),
                    align_x: Alignment::Center,
                    align_y: Vertical::Center,
                    ..Text::default()
                });
            }
        }
        vec![f.into_geometry()]
    }

    fn mouse_interaction(&self, _: &PianoState, bounds: Rectangle, cursor: Cursor) -> mouse::Interaction {
        if cursor.position_in(bounds).is_some_and(|p| self.note_at(bounds.size(), p).is_some()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwerty_covers_two_octaves_from_base() {
        let mut kb = Keyboard::default();
        let on = kb.qwerty_press(Physical::Code(Code::KeyZ));
        assert_eq!(on, Some(MidiEvent::NoteOn { channel: 0, note: 48, velocity: 0.8 }));
        let on = kb.qwerty_press(Physical::Code(Code::KeyU)).unwrap();
        assert!(matches!(on, MidiEvent::NoteOn { note: 71, .. }));
        assert_eq!(kb.qwerty_press(Physical::Code(Code::KeyZ)), None, "held key does not retrigger");
        assert_eq!(
            kb.qwerty_release(Physical::Code(Code::KeyZ)),
            Some(MidiEvent::NoteOff { channel: 0, note: 48 })
        );
    }

    #[test]
    fn octave_shift_moves_notes_and_release_uses_original_note() {
        let mut kb = Keyboard::default();
        kb.qwerty_press(Physical::Code(Code::KeyZ));
        kb.qwerty_press(Physical::Code(Code::ArrowRight));
        assert_eq!(kb.octave, 4);
        // Releasing after the shift turns off the note that was actually played.
        assert_eq!(
            kb.qwerty_release(Physical::Code(Code::KeyZ)),
            Some(MidiEvent::NoteOff { channel: 0, note: 48 })
        );
        assert!(matches!(
            kb.qwerty_press(Physical::Code(Code::KeyZ)),
            Some(MidiEvent::NoteOn { note: 60, .. })
        ));
    }

    #[test]
    fn focus_loss_releases_everything() {
        let mut kb = Keyboard::default();
        kb.qwerty_press(Physical::Code(Code::KeyZ));
        kb.qwerty_press(Physical::Code(Code::KeyX));
        assert_eq!(kb.release_qwerty().len(), 2);
        assert!(kb.release_qwerty().is_empty());
    }

    #[test]
    fn note_names() {
        assert_eq!(note_name(60), "C4");
        assert_eq!(note_name(61), "C#4");
    }
}
