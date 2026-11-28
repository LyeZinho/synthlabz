//! MIDI nodes.

use crate::event::{MidiEvent, note_to_pitch};
use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const MIDI_IN: NodeDescriptor = NodeDescriptor {
    id: "midi.in",
    name: "MIDI In",
    category: Category::Midi,
    description: "Notes from the MIDI controller and the computer keyboard.",
    inputs: &[],
    outputs: &[PortDesc::new("midi", SignalType::Midi)],
    params: &[],
    factory: |_| Box::new(MidiIn),
};

pub struct MidiIn;

impl Processor for MidiIn {
    fn process(&mut self, _: &ProcessCtx<'_>, _: &[&[f32]], _: &[&[f32]], _: &mut [&mut [f32]]) {}
}

pub const MIDI_CV: NodeDescriptor = NodeDescriptor {
    id: "midi.cv",
    name: "MIDI → CV",
    category: Category::Midi,
    description: "Monophonic note-to-CV converter (last-note priority) with glide and pitch bend.",
    inputs: &[PortDesc::new("midi", SignalType::Midi)],
    outputs: &[
        PortDesc::new("pitch", SignalType::Cv),
        PortDesc::new("gate", SignalType::Gate),
        PortDesc::new("trig", SignalType::Gate),
        PortDesc::new("velocity", SignalType::Cv),
        PortDesc::new("mod wheel", SignalType::Cv),
        PortDesc::new("pressure", SignalType::Cv),
    ],
    params: &[
        ParamDesc::linear("glide", 0.0, 2.0, 0.0, "s"),
        ParamDesc::stepped("bend range", 0.0, 24.0, 2.0),
        ParamDesc::stepped("channel", 0.0, 16.0, 0.0),
    ],
    factory: |sr| Box::new(MidiCv::new(sr)),
};

const STACK: usize = 32;
const TRIG_SECONDS: f32 = 0.002;

pub struct MidiCv {
    sr: f32,
    stack: [u8; STACK],
    len: usize,
    velocity: f32,
    bend: f32,
    modwheel: f32,
    pressure: f32,
    pitch: f32,
    trig_left: u32,
}

impl MidiCv {
    pub fn new(sr: f32) -> Self {
        Self {
            sr,
            stack: [0; STACK],
            len: 0,
            velocity: 0.0,
            bend: 0.0,
            modwheel: 0.0,
            pressure: 0.0,
            pitch: 0.0,
            trig_left: 0,
        }
    }

    fn remove(&mut self, note: u8) {
        if let Some(pos) = self.stack[..self.len].iter().position(|n| *n == note) {
            self.stack.copy_within(pos + 1..self.len, pos);
            self.len -= 1;
        }
    }

    fn handle(&mut self, ev: MidiEvent, channel_filter: u8) {
        let accept = |ch: u8| channel_filter == 0 || ch + 1 == channel_filter;
        match ev {
            MidiEvent::NoteOn { channel, note, velocity } if accept(channel) => {
                self.remove(note);
                if self.len == STACK {
                    self.stack.copy_within(1.., 0);
                    self.len -= 1;
                }
                self.stack[self.len] = note;
                self.len += 1;
                self.velocity = velocity;
                self.trig_left = (TRIG_SECONDS * self.sr) as u32;
            }
            MidiEvent::NoteOff { channel, note } if accept(channel) => self.remove(note),
            MidiEvent::PitchBend { channel, value } if accept(channel) => self.bend = value,
            MidiEvent::ControlChange { channel, controller: 1, value } if accept(channel) => {
                self.modwheel = value
            }
            MidiEvent::Aftertouch { channel, value } if accept(channel) => self.pressure = value,
            MidiEvent::AllNotesOff => self.len = 0,
            _ => {}
        }
    }
}

impl Processor for MidiCv {
    fn process(&mut self, ctx: &ProcessCtx<'_>, _: &[&[f32]], params: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let mut next = 0;
        let channel = params[2].first().copied().unwrap_or(0.0) as u8;
        for i in 0..ctx.frames {
            while let Some(ev) = ctx.events.get(next).filter(|e| e.offset as usize <= i) {
                self.handle(ev.event, channel);
                next += 1;
            }
            let target =
                if self.len > 0 { note_to_pitch(self.stack[self.len - 1] as f32) } else { self.pitch };
            let glide = params[0][i];
            if glide <= 0.0 || self.trig_left > 0 && self.len == 1 {
                // No glide, or a fresh (non-legato) note: jump.
                self.pitch = target;
            } else {
                let c = 1.0 - (-1.0 / (glide * self.sr)).exp();
                self.pitch += (target - self.pitch) * c;
            }
            outputs[0][i] = self.pitch + self.bend * params[1][i] / 12.0;
            outputs[1][i] = if self.len > 0 { 1.0 } else { 0.0 };
            outputs[2][i] = if self.trig_left > 0 { 1.0 } else { 0.0 };
            self.trig_left = self.trig_left.saturating_sub(1);
            outputs[3][i] = self.velocity;
            outputs[4][i] = self.modwheel;
            outputs[5][i] = self.pressure;
        }
    }

    fn reset(&mut self) {
        self.len = 0;
        self.trig_left = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::TimedEvent;
    use crate::nodes::testutil::*;

    fn on(offset: u32, note: u8) -> TimedEvent {
        TimedEvent { offset, event: MidiEvent::NoteOn { channel: 0, note, velocity: 0.5 } }
    }
    fn off(offset: u32, note: u8) -> TimedEvent {
        TimedEvent { offset, event: MidiEvent::NoteOff { channel: 0, note } }
    }

    fn run(events: &[TimedEvent], port: usize, params: &[f32]) -> Vec<f32> {
        let mut p = (MIDI_CV.factory)(SR);
        render_with(p.as_mut(), &MIDI_CV, |_| vec![], params, 256, 1, port, events, Default::default())
    }

    #[test]
    fn gate_is_sample_accurate() {
        let gate = run(&[on(100, 60), off(200, 60)], 1, &[]);
        assert_eq!(gate[99], 0.0);
        assert_eq!(gate[100], 1.0);
        assert_eq!(gate[199], 1.0);
        assert_eq!(gate[200], 0.0);
    }

    #[test]
    fn last_note_priority_returns_to_held_note() {
        let pitch = run(&[on(0, 60), on(10, 72), off(20, 72)], 0, &[]);
        assert_eq!(pitch[5], 0.0);
        assert_eq!(pitch[15], 1.0);
        assert_eq!(pitch[25], 0.0);
    }

    #[test]
    fn pitch_bend_uses_range() {
        let pitch = run(
            &[on(0, 60), TimedEvent { offset: 0, event: MidiEvent::PitchBend { channel: 0, value: 1.0 } }],
            0,
            &[0.0, 12.0],
        );
        assert!((pitch[10] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn channel_filter_ignores_other_channels() {
        let ev = TimedEvent { offset: 0, event: MidiEvent::NoteOn { channel: 3, note: 60, velocity: 1.0 } };
        assert_eq!(run(&[ev], 1, &[0.0, 2.0, 1.0])[10], 0.0);
        assert_eq!(run(&[ev], 1, &[0.0, 2.0, 4.0])[10], 1.0);
        assert_eq!(run(&[ev], 1, &[0.0, 2.0, 0.0])[10], 1.0, "omni");
    }

    #[test]
    fn trigger_pulses_on_every_note() {
        let trig = run(&[on(0, 60), on(128, 62)], 2, &[]);
        assert_eq!(trig[0], 1.0);
        assert_eq!(trig[120], 0.0);
        assert_eq!(trig[128], 1.0);
    }
}
