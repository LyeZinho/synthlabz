//! MIDI / control events and their sample-accurate scheduling.

/// Musical event understood by the engine. Values are normalised so that nodes
/// never have to deal with raw MIDI bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MidiEvent {
    NoteOn {
        channel: u8,
        note: u8,
        velocity: f32,
    },
    NoteOff {
        channel: u8,
        note: u8,
    },
    /// `value` in 0..1.
    ControlChange {
        channel: u8,
        controller: u8,
        value: f32,
    },
    /// `value` in -1..1.
    PitchBend {
        channel: u8,
        value: f32,
    },
    /// Channel pressure, 0..1.
    Aftertouch {
        channel: u8,
        value: f32,
    },
    /// Silence every voice (panic button, transport stop…).
    AllNotesOff,
}

impl MidiEvent {
    /// Parses a raw MIDI 1.0 channel message. Returns `None` for unsupported or
    /// malformed messages (sysex, clock, truncated data…).
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let status = *bytes.first()?;
        if !(0x80..0xF0).contains(&status) {
            return None;
        }
        let channel = status & 0x0F;
        let data = |i: usize| bytes.get(i).copied().filter(|b| *b < 0x80);
        Some(match status & 0xF0 {
            0x80 => MidiEvent::NoteOff { channel, note: data(1)? },
            0x90 => {
                let note = data(1)?;
                let vel = data(2)?;
                if vel == 0 {
                    MidiEvent::NoteOff { channel, note }
                } else {
                    MidiEvent::NoteOn { channel, note, velocity: vel as f32 / 127.0 }
                }
            }
            0xB0 => {
                let controller = data(1)?;
                let value = data(2)? as f32 / 127.0;
                if controller == 123 {
                    MidiEvent::AllNotesOff
                } else {
                    MidiEvent::ControlChange { channel, controller, value }
                }
            }
            0xD0 => MidiEvent::Aftertouch { channel, value: data(1)? as f32 / 127.0 },
            0xE0 => {
                let raw = (data(2)? as i32) << 7 | data(1)? as i32;
                let value = ((raw - 8192) as f32 / 8192.0).clamp(-1.0, 1.0);
                MidiEvent::PitchBend { channel, value }
            }
            _ => return None,
        })
    }
}

/// Event as produced by an input source (MIDI thread, QWERTY keyboard), stamped
/// with the engine clock (nanoseconds since the engine epoch).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputEvent {
    pub time_ns: u64,
    pub event: MidiEvent,
}

/// Event placed inside the block currently being rendered.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimedEvent {
    /// Frame offset relative to the start of the block.
    pub offset: u32,
    pub event: MidiEvent,
}

/// Maps a wall-clock event time to a frame offset inside a block that starts at
/// `block_start_ns`. Events are rendered with a constant latency of `latency_ns`
/// (one host buffer), which keeps the relative timing between events intact
/// (jitter-free) instead of snapping all of them to the start of the next block.
///
/// Returns the offset, which may be `>= frames` for events belonging to a later
/// block. Late events clamp to 0.
pub fn schedule_offset(event_ns: u64, block_start_ns: u64, latency_ns: u64, sample_rate: f32) -> u64 {
    let due = event_ns.saturating_add(latency_ns);
    if due <= block_start_ns {
        return 0;
    }
    let delta = due - block_start_ns;
    (delta as f64 * sample_rate as f64 / 1e9) as u64
}

/// Converts a MIDI note number into 1 V/oct pitch CV (0.0 = middle C, note 60).
pub fn note_to_pitch(note: f32) -> f32 {
    (note - 60.0) / 12.0
}

/// Converts 1 V/oct pitch CV into frequency (0.0 = middle C).
pub fn pitch_to_hz(pitch: f32) -> f32 {
    261.625_58 * pitch.exp2()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_note_on_and_zero_velocity_note_off() {
        assert_eq!(
            MidiEvent::from_bytes(&[0x91, 60, 127]),
            Some(MidiEvent::NoteOn { channel: 1, note: 60, velocity: 1.0 })
        );
        assert_eq!(MidiEvent::from_bytes(&[0x90, 64, 0]), Some(MidiEvent::NoteOff { channel: 0, note: 64 }));
    }

    #[test]
    fn parses_pitch_bend_extremes() {
        let MidiEvent::PitchBend { value, .. } = MidiEvent::from_bytes(&[0xE0, 0, 0]).unwrap() else {
            panic!()
        };
        assert_eq!(value, -1.0);
        let MidiEvent::PitchBend { value, .. } = MidiEvent::from_bytes(&[0xE0, 0, 0x40]).unwrap() else {
            panic!()
        };
        assert_eq!(value, 0.0);
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(MidiEvent::from_bytes(&[]), None);
        assert_eq!(MidiEvent::from_bytes(&[0x90, 60]), None);
        assert_eq!(MidiEvent::from_bytes(&[0xF8]), None);
        assert_eq!(MidiEvent::from_bytes(&[0x90, 0x80, 1]), None);
    }

    #[test]
    fn cc123_is_all_notes_off() {
        assert_eq!(MidiEvent::from_bytes(&[0xB0, 123, 0]), Some(MidiEvent::AllNotesOff));
    }

    #[test]
    fn schedule_keeps_relative_timing() {
        let sr = 48_000.0;
        let latency = 10_000_000; // 10 ms buffer
        // Event at t=1ms, block starts at t=10ms → due at 11ms → 1ms into block = 48 frames.
        assert_eq!(schedule_offset(1_000_000, 10_000_000, latency, sr), 48);
        // Late event clamps to 0.
        assert_eq!(schedule_offset(0, 50_000_000, latency, sr), 0);
    }

    #[test]
    fn pitch_conversions() {
        assert!((pitch_to_hz(note_to_pitch(69.0)) - 440.0).abs() < 0.01);
        assert!((pitch_to_hz(1.0) - 523.25).abs() < 0.01);
    }
}
