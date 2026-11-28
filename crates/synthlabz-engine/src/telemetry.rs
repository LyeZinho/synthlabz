//! Lock-free telemetry written by the audio thread and read by the UI.

use crate::MIXER_CHANNELS;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// `f32` stored in an `AtomicU32`.
#[derive(Debug, Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }

    #[inline]
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
}

/// `f64` stored in an `AtomicU64`.
#[derive(Debug, Default)]
pub struct AtomicF64(AtomicU64);

impl AtomicF64 {
    #[inline]
    pub fn load(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn store(&self, v: f64) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
}

/// Stereo meter with peak-hold-and-decay computed on the audio thread.
#[derive(Debug, Default)]
pub struct StereoMeter {
    pub left: AtomicF32,
    pub right: AtomicF32,
}

impl StereoMeter {
    pub fn get(&self) -> [f32; 2] {
        [self.left.load(), self.right.load()]
    }
}

/// Everything the UI may want to visualise. All fields are relaxed atomics: values
/// are independent and a torn *set* of readings is harmless for display.
#[derive(Debug, Default)]
pub struct Telemetry {
    /// Smoothed DSP load: time spent rendering / time available (1.0 = xrun).
    pub cpu_load: AtomicF32,
    /// Highest load observed since the UI last reset it.
    pub cpu_peak: AtomicF32,
    /// Callbacks that took longer than their real-time budget.
    pub overloads: AtomicU32,
    pub master: StereoMeter,
    pub channels: [StereoMeter; MIXER_CHANNELS],
    pub playing: AtomicBool,
    pub beat: AtomicF64,
    pub bpm: AtomicF32,
    pub plan_version: AtomicU64,
    pub sample_rate: AtomicF32,
    /// Frames rendered since start (wall-clock of the audio device).
    pub frames: AtomicU64,
    /// Events dropped because the block event buffer was full.
    pub dropped_events: AtomicU32,
    /// Times the playhead wrapped around the loop region.
    pub loops: AtomicU32,
    /// Most recent block size requested by the host.
    pub block_size: AtomicU32,
}
