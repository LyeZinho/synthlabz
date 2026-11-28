//! Device I/O for SynthLabz: audio output (`cpal`) and hot-pluggable MIDI input
//! (`midir`).

pub mod audio;
pub mod midi;

pub use audio::{
    AudioError, AudioOutput, AudioSettings, OutputInfo, PreparedOutput, list_output_devices, prepare_output,
};
pub use midi::{MidiManager, MidiNotice};
