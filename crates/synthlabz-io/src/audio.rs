//! Audio output through `cpal`.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use synthlabz_engine::AudioEngine;

/// Largest callback handled in one conversion pass for non-f32 devices.
const SCRATCH_FRAMES: usize = 8192;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("no audio output device available")]
    NoDevice,
    #[error("audio device `{0}` not found")]
    DeviceNotFound(String),
    #[error("audio backend error: {0}")]
    Backend(String),
}

fn backend<E: std::fmt::Display>(e: E) -> AudioError {
    AudioError::Backend(e.to_string())
}

/// User preferences for the output device.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioSettings {
    /// Device name; `None` = system default.
    pub device: Option<String>,
    /// Preferred sample rate; `None` = device default.
    pub sample_rate: Option<u32>,
    /// Preferred buffer size in frames; `None` = device default.
    pub buffer_size: Option<u32>,
}

/// A device opened and configured, ready to receive an engine.
pub struct PreparedOutput {
    device: cpal::Device,
    config: cpal::StreamConfig,
    format: SampleFormat,
    pub info: OutputInfo,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputInfo {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub buffer_size: Option<u32>,
    pub format: String,
}

fn device_name(d: &cpal::Device) -> String {
    d.description().map(|desc| desc.name().to_string()).unwrap_or_else(|_| d.to_string())
}

/// Names of every output device of the default host.
pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names: Vec<String> =
        host.output_devices().map(|devs| devs.map(|d| device_name(&d)).collect()).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    names
}

/// Opens the requested (or default) output device and picks a configuration,
/// preferring `f32` samples.
pub fn prepare_output(settings: &AudioSettings) -> Result<PreparedOutput, AudioError> {
    let host = cpal::default_host();
    let device = match &settings.device {
        Some(name) => host
            .output_devices()
            .map_err(backend)?
            .find(|d| &device_name(d) == name)
            .ok_or_else(|| AudioError::DeviceNotFound(name.clone()))?,
        None => host.default_output_device().ok_or(AudioError::NoDevice)?,
    };

    let default = device.default_output_config().map_err(backend)?;
    let wanted_rate = settings.sample_rate.unwrap_or(default.sample_rate());
    // Prefer an f32 config at the wanted rate, then any f32 config, then the default.
    let supported = device.supported_output_configs().map(|it| it.collect::<Vec<_>>()).unwrap_or_default();
    // Among f32 configs supporting the rate, prefer stereo, then the default
    // channel count, then anything.
    let rank = |c: &cpal::SupportedStreamConfigRange| match c.channels() {
        2 => 0,
        n if n == default.channels() => 1,
        _ => 2,
    };
    let pick = supported
        .iter()
        .filter(|c| c.sample_format() == SampleFormat::F32)
        .filter(|c| c.min_sample_rate() <= wanted_rate && wanted_rate <= c.max_sample_rate())
        .min_by_key(|c| rank(c))
        .map(|c| c.with_sample_rate(wanted_rate));
    let chosen = pick.unwrap_or(default);

    let mut config: cpal::StreamConfig = chosen.config();
    if let Some(frames) = settings.buffer_size {
        let ok = match chosen.buffer_size() {
            cpal::SupportedBufferSize::Range { min, max } => (*min..=*max).contains(&frames),
            cpal::SupportedBufferSize::Unknown => true,
        };
        if ok {
            config.buffer_size = cpal::BufferSize::Fixed(frames);
        }
    }
    let info = OutputInfo {
        device_name: device_name(&device),
        sample_rate: config.sample_rate,
        channels: config.channels,
        buffer_size: match config.buffer_size {
            cpal::BufferSize::Fixed(n) => Some(n),
            cpal::BufferSize::Default => None,
        },
        format: format!("{}", chosen.sample_format()),
    };
    Ok(PreparedOutput { device, config, format: chosen.sample_format(), info })
}

/// A running output stream. Dropping it stops audio (and drops the engine).
pub struct AudioOutput {
    _stream: cpal::Stream,
    pub info: OutputInfo,
    failed: Arc<AtomicBool>,
}

impl AudioOutput {
    /// True once the backend reported a fatal stream error (device unplugged…).
    /// The app should then rebuild the engine on a new device.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl PreparedOutput {
    pub fn sample_rate(&self) -> f32 {
        self.info.sample_rate as f32
    }

    /// Starts the stream, moving `engine` into the real-time callback.
    pub fn start(self, engine: AudioEngine) -> Result<AudioOutput, AudioError> {
        let failed = Arc::new(AtomicBool::new(false));
        let stream = match self.format {
            SampleFormat::F32 => build::<f32>(&self.device, self.config, engine, failed.clone()),
            SampleFormat::F64 => build::<f64>(&self.device, self.config, engine, failed.clone()),
            SampleFormat::I16 => build::<i16>(&self.device, self.config, engine, failed.clone()),
            SampleFormat::I32 => build::<i32>(&self.device, self.config, engine, failed.clone()),
            SampleFormat::U16 => build::<u16>(&self.device, self.config, engine, failed.clone()),
            other => return Err(AudioError::Backend(format!("unsupported sample format {other}"))),
        }?;
        stream.play().map_err(backend)?;
        Ok(AudioOutput { _stream: stream, info: self.info, failed })
    }
}

/// Runs the engine for `out`, converting from `f32` when needed. Allocation free:
/// `scratch` is pre-allocated.
pub fn render_into<T>(engine: &mut AudioEngine, out: &mut [T], channels: usize, scratch: &mut [f32])
where
    T: SizedSample + FromSample<f32> + 'static,
{
    let channels = channels.max(1);
    let max = (scratch.len() / channels) * channels;
    for chunk in out.chunks_mut(max.max(channels)) {
        let s = &mut scratch[..chunk.len()];
        engine.process(s, channels);
        for (o, v) in chunk.iter_mut().zip(s.iter()) {
            *o = T::from_sample(*v);
        }
    }
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut engine: AudioEngine,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32> + 'static,
{
    let channels = config.channels as usize;
    // Debug builds abort on any allocation inside the callback; release runs it bare.
    #[cfg(debug_assertions)]
    use assert_no_alloc::assert_no_alloc as rt_guard;
    #[cfg(not(debug_assertions))]
    fn rt_guard(f: impl FnOnce()) {
        f()
    }
    let is_f32 = T::FORMAT == SampleFormat::F32;
    let mut scratch = vec![0.0f32; if is_f32 { 0 } else { SCRATCH_FRAMES * channels.max(1) }];
    let data = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
        let run = || {
            if is_f32 {
                // SAFETY: `T` is `f32` (checked via `SampleFormat` above); same layout.
                let out = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut f32, out.len()) };
                engine.process(out, channels);
            } else {
                render_into(&mut engine, out, channels, &mut scratch);
            }
        };
        rt_guard(run);
    };
    let err = move |e: cpal::Error| {
        log_stream_error(&e);
        if matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::DeviceChanged) {
            failed.store(true, Ordering::Relaxed);
        }
    };
    device.build_output_stream(config, data, err, None).map_err(backend)
}

fn log_stream_error(e: &cpal::Error) {
    eprintln!("[synthlabz] audio stream: {e}");
}
