//! Owns the audio stream and MIDI thread; recovers when the device disappears.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use synthlabz_engine::engine::{self, AudioEngine};
use synthlabz_engine::{EngineConfig, EngineHandle, Session};
use synthlabz_io::{
    AudioOutput, AudioSettings, MidiManager, MidiNotice, OutputInfo, list_output_devices, prepare_output,
};

const RETRY_EVERY: Duration = Duration::from_secs(2);
const NULL_SAMPLE_RATE: f32 = 48_000.0;

/// Runs the engine in real time without a device so the UI stays alive.
struct NullDriver {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NullDriver {
    fn start(mut engine: AudioEngine, sample_rate: f32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("synthlabz-null-audio".into())
            .spawn(move || {
                let frames = 512usize;
                let period = Duration::from_secs_f64(frames as f64 / sample_rate as f64);
                let mut buf = vec![0.0f32; frames * 2];
                let mut next = Instant::now();
                while !stop2.load(Ordering::Relaxed) {
                    engine.process(&mut buf, 2);
                    next += period;
                    if let Some(wait) = next.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                    } else {
                        next = Instant::now();
                    }
                }
            })
            .expect("spawn null audio thread");
        Self { stop, thread: Some(thread) }
    }
}

impl Drop for NullDriver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct AudioHost {
    output: Option<AudioOutput>,
    null: Option<NullDriver>,
    midi: Option<MidiManager>,
    pub info: Option<OutputInfo>,
    pub error: Option<String>,
    pub settings: AudioSettings,
    pub devices: Vec<String>,
    last_retry: Instant,
    /// The device was lost; keep retrying until audio comes back.
    recovering: bool,
}

/// Opens a device (or the null driver) and returns the engine handle.
fn open(
    settings: &AudioSettings,
) -> (EngineHandle, Option<AudioOutput>, Option<NullDriver>, Result<OutputInfo, String>) {
    match prepare_output(settings) {
        Ok(prepared) => {
            let (handle, engine) = engine::create(EngineConfig::new(prepared.sample_rate()));
            let info = prepared.info.clone();
            match prepared.start(engine) {
                Ok(out) => (handle, Some(out), None, Ok(info)),
                Err(e) => {
                    // The engine was consumed by the failed stream; make a fresh one.
                    let (handle, engine) = engine::create(EngineConfig::new(NULL_SAMPLE_RATE));
                    (handle, None, Some(NullDriver::start(engine, NULL_SAMPLE_RATE)), Err(e.to_string()))
                }
            }
        }
        Err(e) => {
            let (handle, engine) = engine::create(EngineConfig::new(NULL_SAMPLE_RATE));
            (handle, None, Some(NullDriver::start(engine, NULL_SAMPLE_RATE)), Err(e.to_string()))
        }
    }
}

impl AudioHost {
    pub fn boot() -> (Session, AudioHost) {
        let settings = AudioSettings::default();
        let (mut handle, output, null, info) = open(&settings);
        let midi = handle.take_midi_sender().map(|tx| MidiManager::start(tx, handle.clock()));
        let mut host = AudioHost {
            output,
            null,
            midi,
            info: None,
            error: None,
            settings,
            devices: list_output_devices(),
            last_retry: Instant::now(),
            recovering: false,
        };
        host.set_info(info);
        (Session::new(handle), host)
    }

    /// A host with no device and no MIDI thread (tests drive the engine).
    #[cfg(test)]
    pub fn detached() -> Self {
        AudioHost {
            output: None,
            null: None,
            midi: None,
            info: None,
            error: None,
            settings: AudioSettings::default(),
            devices: Vec::new(),
            last_retry: Instant::now(),
            recovering: false,
        }
    }

    fn set_info(&mut self, info: Result<OutputInfo, String>) {
        match info {
            Ok(i) => {
                self.info = Some(i);
                self.error = None;
            }
            Err(e) => {
                self.info = None;
                self.error = Some(format!("Áudio indisponível ({e}) — a correr em modo silencioso"));
            }
        }
    }

    /// Re-opens audio with `settings`, moving the whole patch to the new engine.
    fn reopen(&mut self, session: &mut Session) -> Result<(), String> {
        // Stop the old stream first so two engines never fight over the device.
        self.output = None;
        self.null = None;
        self.midi = None;
        let (mut handle, output, null, info) = open(&self.settings);
        let midi_tx = handle.take_midi_sender();
        let clock = handle.clock();
        session.rebind(handle).map_err(|e| e.to_string())?;
        self.output = output;
        self.null = null;
        self.midi = midi_tx.map(|tx| MidiManager::start(tx, clock));
        let failed = info.is_err();
        self.set_info(info);
        if failed { Err(self.error.clone().unwrap_or_default()) } else { Ok(()) }
    }

    pub fn switch_device(&mut self, session: &mut Session, device: Option<String>) -> Result<(), String> {
        self.settings.device = device.filter(|d| d != DEFAULT_DEVICE);
        self.devices = list_output_devices();
        self.reopen(session)
    }

    /// Called every UI frame: detects a lost device (unplugged USB interface…) and
    /// retries every couple of seconds, falling back to the default device. The
    /// patch is moved to the new engine by `Session::rebind`.
    pub fn poll(&mut self, session: &mut Session) -> Option<String> {
        if self.output.as_ref().is_some_and(|o| o.failed()) && !self.recovering {
            self.recovering = true;
            self.settings.device = None;
            self.last_retry = Instant::now() - RETRY_EVERY;
        }
        if !self.recovering || self.last_retry.elapsed() < RETRY_EVERY {
            return None;
        }
        self.last_retry = Instant::now();
        match self.reopen(session) {
            Ok(()) => {
                self.recovering = false;
                Some(format!(
                    "Áudio recuperado: {}",
                    self.info.as_ref().map(|i| i.device_name.as_str()).unwrap_or("?")
                ))
            }
            Err(e) => Some(e),
        }
    }

    pub fn midi_notices(&self) -> Vec<MidiNotice> {
        self.midi.as_ref().map(|m| m.poll().collect()).unwrap_or_default()
    }

    pub fn device_label(&self) -> String {
        self.settings.device.clone().unwrap_or_else(|| DEFAULT_DEVICE.to_string())
    }

    pub fn device_choices(&self) -> Vec<String> {
        std::iter::once(DEFAULT_DEVICE.to_string()).chain(self.devices.iter().cloned()).collect()
    }
}

pub const DEFAULT_DEVICE: &str = "Sistema (padrão)";
