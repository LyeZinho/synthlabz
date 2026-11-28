//! Compiled, linear execution plan consumed by the audio thread.

use crate::MAX_BLOCK;

/// Sentinel buffer index meaning "not connected".
pub const NO_BUF: u32 = u32::MAX;
/// Buffer 0 is always silent and never written.
pub const ZERO_BUF: u32 = 0;

/// A `[start, start+len)` range into [`Plan::indices`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: u32,
    pub len: u32,
}

impl Span {
    pub fn range(self) -> std::ops::Range<usize> {
        self.start as usize..(self.start + self.len) as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `dst = sum(srcs)` – used when several cables feed one input.
    Mix { dst: u32, srcs: Span },
    /// Run the processor in `slot`.
    Node {
        slot: u32,
        inputs: Span,
        outputs: Span,
        /// One buffer per parameter, filled by the engine before the call.
        params: Span,
        /// One modulation source per parameter (`NO_BUF` when unmodulated).
        mods: Span,
        /// Which event streams reach the node's MIDI input.
        midi: MidiRoutes,
    },
}

/// Set of MIDI event streams: bit 0 = live input (controller, QWERTY, a
/// container's voice events), bit `1 + n` = sequencer track slot `n`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MidiRoutes(pub u32);

impl MidiRoutes {
    pub const NONE: Self = Self(0);
    pub const LIVE: Self = Self(1);
    /// Number of streams (live + one per track).
    pub const STREAMS: usize = 1 + crate::song::MAX_TRACKS;

    /// Route of sequencer track slot `slot` (clamped to the valid range).
    pub const fn track(slot: usize) -> Self {
        let s = if slot < crate::song::MAX_TRACKS { slot } else { crate::song::MAX_TRACKS - 1 };
        Self(1 << (1 + s))
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && !other.is_empty()
    }

    /// Stream indices in this set.
    pub fn streams(self) -> impl Iterator<Item = usize> {
        (0..Self::STREAMS).filter(move |i| self.0 & (1 << i) != 0)
    }
}

/// Stereo signal delivered to a mixer channel by an Output node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputTap {
    pub channel: u8,
    pub left: u32,
    pub right: u32,
}

/// Linear execution plan. Built on the UI thread, owned and executed by the audio
/// thread, and sent back to the UI thread to be dropped.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub(crate) steps: Vec<Step>,
    pub(crate) indices: Vec<u32>,
    /// `n_bufs * MAX_BLOCK` samples. Constant buffers are pre-filled.
    pub(crate) pool: Vec<f32>,
    pub(crate) n_bufs: u32,
    /// Buffers that are never written during processing (zero + constants).
    pub(crate) n_const: u32,
    /// `(source, feedback)` pairs copied at the end of every block, giving cyclic
    /// cables a one-block delay.
    pub(crate) feedback: Vec<(u32, u32)>,
    pub(crate) taps: Vec<OutputTap>,
    /// Output buffers of the first Sub Inputs node (filled by the enclosing
    /// container before each block). Empty at the top level.
    pub(crate) externals: Vec<u32>,
    pub version: u64,
}

impl Plan {
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    pub fn taps(&self) -> &[OutputTap] {
        &self.taps
    }

    pub fn feedback_count(&self) -> usize {
        self.feedback.len()
    }

    pub fn idx(&self, span: Span) -> &[u32] {
        &self.indices[span.range()]
    }

    pub fn buffer_count(&self) -> u32 {
        self.n_bufs
    }

    /// Checks the invariants the audio thread's `unsafe` buffer aliasing relies
    /// on. Run in debug builds before a plan is sent, and in tests.
    ///
    /// * every index is in range;
    /// * every buffer is written by at most one step and never a constant one;
    /// * a step never reads a buffer it writes;
    /// * non-constant buffers are written before they are read, except feedback
    ///   buffers (which hold the previous block).
    pub fn validate(&self) -> Result<(), String> {
        if self.pool.len() != self.n_bufs as usize * MAX_BLOCK {
            return Err("pool size mismatch".into());
        }
        let n = self.n_bufs as usize;
        let mut written = vec![false; n];
        let fb: std::collections::HashSet<u32> = self.feedback.iter().map(|(_, d)| *d).collect();
        let in_range = |b: u32| (b as usize) < n;
        let readable = |b: u32, written: &[bool]| b < self.n_const || fb.contains(&b) || written[b as usize];

        for (si, step) in self.steps.iter().enumerate() {
            let (reads, writes): (Vec<u32>, Vec<u32>) = match *step {
                Step::Mix { dst, srcs } => (self.idx(srcs).to_vec(), vec![dst]),
                Step::Node { inputs, outputs, params, mods, .. } => {
                    let mut r = self.idx(inputs).to_vec();
                    r.extend(self.idx(mods).iter().copied().filter(|b| *b != NO_BUF));
                    let mut w = self.idx(outputs).to_vec();
                    w.extend_from_slice(self.idx(params));
                    (r, w)
                }
            };
            for &b in reads.iter().chain(&writes) {
                if !in_range(b) {
                    return Err(format!("step {si}: buffer {b} out of range"));
                }
            }
            for &b in &reads {
                if !readable(b, &written) {
                    return Err(format!("step {si}: reads buffer {b} before it is written"));
                }
                if writes.contains(&b) {
                    return Err(format!("step {si}: reads and writes buffer {b}"));
                }
            }
            for &b in &writes {
                if b < self.n_const || fb.contains(&b) {
                    return Err(format!("step {si}: writes protected buffer {b}"));
                }
                if std::mem::replace(&mut written[b as usize], true) {
                    return Err(format!("step {si}: buffer {b} written twice"));
                }
            }
        }
        for &(src, dst) in &self.feedback {
            if !in_range(src) || !in_range(dst) || src == dst {
                return Err(format!("bad feedback pair {src}->{dst}"));
            }
        }
        for tap in &self.taps {
            for b in [tap.left, tap.right] {
                if !in_range(b) || !readable(b, &written) {
                    return Err(format!("tap reads invalid buffer {b}"));
                }
            }
        }
        Ok(())
    }
}
