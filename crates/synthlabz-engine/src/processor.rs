//! The DSP interface implemented by every node.

use crate::event::TimedEvent;

/// Transport state visible to nodes (clock dividers, sequencers, LFO sync…).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransportInfo {
    pub playing: bool,
    pub bpm: f32,
    /// Position in quarter-note beats at the first frame of the block.
    pub beat: f64,
    /// Beats advanced per frame (0 when stopped).
    pub beats_per_frame: f64,
}

impl Default for TransportInfo {
    fn default() -> Self {
        Self { playing: false, bpm: 120.0, beat: 0.0, beats_per_frame: 0.0 }
    }
}

/// Per-block context handed to [`Processor::process`].
pub struct ProcessCtx<'a> {
    pub sample_rate: f32,
    /// Number of frames in this block (`<= MAX_BLOCK`). All buffers have this length.
    pub frames: usize,
    /// MIDI events for this block, sorted by offset. Only populated for nodes whose
    /// MIDI input is patched.
    pub events: &'a [TimedEvent],
    pub transport: TransportInfo,
}

/// Real-time DSP processor.
///
/// Implementations **must not allocate, free, lock or block** inside `process`.
/// Everything they need must be allocated by their factory on the UI thread.
pub trait Processor: Send {
    /// Renders one block.
    ///
    /// * `inputs[i]` – samples of input port `i` (a constant buffer holding the port
    ///   default when unpatched).
    /// * `params[i]` – per-sample, smoothed and modulated value of parameter `i`.
    /// * `outputs[i]` – buffers to fill for output port `i`.
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    );

    /// Clears internal state (voices, delay lines…). Called on panic / transport stop.
    fn reset(&mut self) {}

    /// Containers: sets parameter `param` of inner node `inner` in every voice.
    /// Must be real-time safe.
    fn set_inner_param(&mut self, _inner: u32, _param: u16, _value: f32) {}

    /// Containers: installs a new macro table and returns the previous one (to
    /// be retired). Others hand the table straight back.
    fn swap_macros(&mut self, table: crate::macros::MacroTable) -> crate::macros::MacroTable {
        table
    }
}
