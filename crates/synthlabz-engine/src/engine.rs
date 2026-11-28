//! The real-time audio engine and its UI-side handle.
//!
//! Everything reachable from [`AudioEngine::process`] is allocation-, lock- and
//! syscall-free (apart from reading the monotonic clock). This is enforced by the
//! `assert_no_alloc` integration tests.

use crate::event::{InputEvent, MidiEvent, TimedEvent, schedule_offset};
use crate::param::ParamState;
use crate::plan::{MidiRoutes, NO_BUF, Plan, Step};
use crate::processor::{ProcessCtx, Processor, TransportInfo};
use crate::telemetry::Telemetry;
use crate::types::NodeDescriptor;
use crate::{MAX_BLOCK, MAX_NODES, MAX_PORTS, MIXER_CHANNELS};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::time::Instant;

/// Capacity of the per-callback event buffer.
pub const MAX_EVENTS: usize = 1024;
/// Commands handled per callback at most (bounds the callback's worst case).
const MAX_COMMANDS_PER_CALLBACK: usize = 256;
/// Capacity of the oscilloscope ring (master mono samples).
pub const SCOPE_CAPACITY: usize = 1 << 15;

/// A processor plus its parameter state. Created on the UI thread.
pub struct NodeInstance {
    processor: Box<dyn Processor>,
    params: [ParamState; MAX_PORTS],
    n_inputs: usize,
    n_outputs: usize,
    n_params: usize,
}

impl NodeInstance {
    pub fn new(desc: &NodeDescriptor, values: &[f32], sample_rate: f32) -> Self {
        Self::with_processor(desc, values, sample_rate, (desc.factory)(sample_rate))
    }

    /// Wraps an already built processor (containers).
    pub fn with_processor(
        desc: &NodeDescriptor,
        values: &[f32],
        sample_rate: f32,
        processor: Box<dyn Processor>,
    ) -> Self {
        let filler = crate::types::ParamDesc::linear("", 0.0, 1.0, 0.0, "");
        let params = std::array::from_fn(|i| match desc.params.get(i) {
            Some(d) => ParamState::new(*d, values.get(i).copied().unwrap_or(d.default), sample_rate),
            None => ParamState::new(filler, 0.0, sample_rate),
        });
        Self {
            processor,
            params,
            n_inputs: desc.inputs.len(),
            n_outputs: desc.outputs.len(),
            n_params: desc.params.len(),
        }
    }
}

impl NodeInstance {
    pub(crate) fn set_param(&mut self, param: usize, value: f32) {
        if param < self.n_params {
            self.params[param].set(value);
        }
    }

    /// Sets a parameter without smoothing (the node is not producing sound).
    pub(crate) fn set_param_now(&mut self, param: usize, value: f32) {
        if param < self.n_params {
            self.params[param].set(value);
            self.params[param].current = self.params[param].target;
        }
    }

    pub(crate) fn reset(&mut self) {
        self.processor.reset();
    }
}

/// Instantiates the processor for `node`, including containers (whose inner
/// graph is compiled here). `monitor` receives live voice activity.
pub fn instantiate(
    node: &crate::graph::Node,
    sample_rate: f32,
    monitor: Option<Arc<crate::nodes::container::VoiceMonitor>>,
) -> Result<NodeInstance, crate::nodes::container::BuildError> {
    use crate::nodes::container::{BuildError, Container, PARAM_VOICES};
    let desc = node.descriptor().ok_or(BuildError::Compile(crate::compiler::CompileError::UnknownKind(
        crate::graph::NodeId(u32::MAX),
    )))?;
    if node.is_container() {
        let empty = crate::graph::Graph::new();
        let inner = node.subgraph.as_deref().unwrap_or(&empty);
        let voices = node.params.get(PARAM_VOICES).copied().unwrap_or(1.0).round() as usize;
        let macros = crate::macros::compile(node);
        let c = Container::build(inner, voices, sample_rate, monitor.unwrap_or_default(), macros)?;
        return Ok(NodeInstance::with_processor(desc, &node.params, sample_rate, Box::new(c)));
    }
    Ok(NodeInstance::new(desc, &node.params, sample_rate))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixerParam {
    /// Linear gain 0..2.
    Gain,
    /// -1 (left) .. 1 (right).
    Pan,
    Mute,
    Solo,
}

/// Mixer target: one of the channels or the master bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixerTarget {
    Channel(u8),
    Master,
}

/// Messages from the UI thread to the audio thread.
pub enum Command {
    InsertNode {
        slot: u32,
        node: Box<NodeInstance>,
    },
    RemoveNode {
        slot: u32,
    },
    SetParam {
        slot: u32,
        param: u16,
        value: f32,
    },
    /// Parameter of node `inner` inside the container in `slot`.
    SetInnerParam {
        slot: u32,
        inner: u32,
        param: u16,
        value: f32,
    },
    SwapPlan(Box<Plan>),
    /// Replaces the macro table of the container in `slot`.
    SetMacros {
        slot: u32,
        table: crate::macros::MacroTable,
    },
    /// Sets or clears the loop region (beats).
    SetLoop(Option<(f64, f64)>),
    /// Replaces the song being played.
    SetSong(Box<crate::sequencer::SongSnapshot>),
    /// Replaces the MIDI Learn table.
    SetBindings(crate::midimap::BindingTable),
    SetPlaying(bool),
    SetBpm(f32),
    Locate(f64),
    SetMetronome(bool),
    Mixer {
        target: MixerTarget,
        param: MixerParam,
        value: f32,
    },
    /// Reset every node's internal state and release all notes.
    Panic,
}

/// Objects retired by the audio thread, to be dropped on the UI thread.
pub enum Garbage {
    Node(#[allow(dead_code)] Box<NodeInstance>),
    Plan(#[allow(dead_code)] Box<Plan>),
    Bindings(#[allow(dead_code)] crate::midimap::BindingTable),
    Song(#[allow(dead_code)] Box<crate::sequencer::SongSnapshot>),
    Macros(#[allow(dead_code)] crate::macros::MacroTable),
}

/// Monotonic clock shared by event producers and the audio thread.
#[derive(Debug, Clone, Copy)]
pub struct EngineClock {
    epoch: Instant,
}

impl EngineClock {
    pub fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }
}

/// Producer side of an event ring (one per input source: MIDI thread, QWERTY…).
pub struct EventSender {
    tx: Producer<InputEvent>,
    clock: EngineClock,
}

impl EventSender {
    /// Timestamps and sends an event. Returns `false` if the ring is full.
    pub fn send(&mut self, event: MidiEvent) -> bool {
        let time_ns = self.clock.now_ns();
        self.tx.push(InputEvent { time_ns, event }).is_ok()
    }

    pub fn send_at(&mut self, event: InputEvent) -> bool {
        self.tx.push(event).is_ok()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EngineConfig {
    pub sample_rate: f32,
    pub command_capacity: usize,
    pub event_capacity: usize,
}

impl EngineConfig {
    pub fn new(sample_rate: f32) -> Self {
        Self { sample_rate, command_capacity: 4096, event_capacity: 1024 }
    }
}

/// UI-side handle to the engine.
pub struct EngineHandle {
    commands: Producer<Command>,
    garbage: Consumer<Garbage>,
    scope: Consumer<f32>,
    pub telemetry: Arc<Telemetry>,
    keyboard: EventSender,
    midi: Option<EventSender>,
    clock: EngineClock,
    sample_rate: f32,
}

impl EngineHandle {
    /// Sends a command; gives it back if the ring is full.
    pub fn send(&mut self, cmd: Command) -> Result<(), Command> {
        self.commands.push(cmd).map_err(|rtrb::PushError::Full(c)| c)
    }

    pub fn command_slots(&self) -> usize {
        self.commands.slots()
    }

    /// Drops everything the audio thread has retired. Call regularly (every UI frame).
    pub fn collect_garbage(&mut self) -> usize {
        let mut n = 0;
        while let Ok(g) = self.garbage.pop() {
            drop(g);
            n += 1;
        }
        n
    }

    /// Appends pending oscilloscope samples to `out`.
    pub fn read_scope(&mut self, out: &mut Vec<f32>) {
        let n = self.scope.slots();
        if let Ok(chunk) = self.scope.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            chunk.commit_all();
        }
    }

    /// Event sender for the computer keyboard / UI.
    pub fn keyboard(&mut self) -> &mut EventSender {
        &mut self.keyboard
    }

    /// Takes the event sender reserved for the MIDI thread.
    pub fn take_midi_sender(&mut self) -> Option<EventSender> {
        self.midi.take()
    }

    pub fn clock(&self) -> EngineClock {
        self.clock
    }

    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }
}

#[derive(Debug, Clone, Copy)]
struct Strip {
    gain: f32,
    pan: f32,
    mute: bool,
    solo: bool,
    /// Gains actually applied (ramped per block to avoid zipper noise).
    cur: [f32; 2],
    meter: [f32; 2],
}

impl Default for Strip {
    fn default() -> Self {
        Self { gain: 1.0, pan: 0.0, mute: false, solo: false, cur: [0.0; 2], meter: [0.0; 2] }
    }
}

impl Strip {
    fn target(&self, any_solo: bool) -> [f32; 2] {
        if self.mute || (any_solo && !self.solo) {
            return [0.0; 2];
        }
        // Balance law: unity at centre, the far side fades out.
        let l = (1.0 - self.pan).min(1.0);
        let r = (1.0 + self.pan).min(1.0);
        [self.gain * l, self.gain * r]
    }
}

/// The audio-thread half. Owned by the audio callback.
pub struct AudioEngine {
    sr: f32,
    commands: Consumer<Command>,
    garbage: Producer<Garbage>,
    sources: [Consumer<InputEvent>; 2],
    scope: Producer<f32>,
    telemetry: Arc<Telemetry>,
    clock: EngineClock,

    nodes: Vec<Option<Box<NodeInstance>>>,
    plan: Option<Box<Plan>>,
    bindings: crate::midimap::BindingTable,
    events: Vec<TimedEvent>,
    /// Per-chunk events of each MIDI stream (`MidiRoutes`): live + one per track.
    routes: Vec<Vec<TimedEvent>>,
    /// Scratch for nodes fed by several streams.
    merge: Vec<TimedEvent>,
    seq: crate::sequencer::SeqRuntime,
    /// Active loop `(start, end)` in beats.
    loop_region: Option<(f64, f64)>,
    /// Release every sequencer note at the next chunk (stop / locate / panic).
    seq_release: bool,
    channel_bufs: Vec<f32>,
    master: Vec<f32>,

    playing: bool,
    bpm: f32,
    beat: f64,
    metronome: bool,
    click_phase: f32,
    click_env: f32,
    click_freq: f32,
    last_click_beat: i64,
    strips: [Strip; MIXER_CHANNELS],
    master_strip: Strip,
    panic: bool,
    load: f32,
}

/// Creates a connected engine pair.
pub fn create(config: EngineConfig) -> (EngineHandle, AudioEngine) {
    let (cmd_tx, cmd_rx) = RingBuffer::new(config.command_capacity);
    let (gb_tx, gb_rx) = RingBuffer::new(config.command_capacity + 16);
    let (kb_tx, kb_rx) = RingBuffer::new(config.event_capacity);
    let (midi_tx, midi_rx) = RingBuffer::new(config.event_capacity);
    let (scope_tx, scope_rx) = RingBuffer::new(SCOPE_CAPACITY);
    let clock = EngineClock { epoch: Instant::now() };
    let telemetry = Arc::new(Telemetry::default());
    telemetry.sample_rate.store(config.sample_rate);
    telemetry.bpm.store(120.0);

    let handle = EngineHandle {
        commands: cmd_tx,
        garbage: gb_rx,
        scope: scope_rx,
        telemetry: telemetry.clone(),
        keyboard: EventSender { tx: kb_tx, clock },
        midi: Some(EventSender { tx: midi_tx, clock }),
        clock,
        sample_rate: config.sample_rate,
    };
    let engine = AudioEngine {
        sr: config.sample_rate,
        commands: cmd_rx,
        garbage: gb_tx,
        sources: [kb_rx, midi_rx],
        scope: scope_tx,
        telemetry,
        clock,
        nodes: (0..MAX_NODES).map(|_| None).collect(),
        plan: None,
        bindings: Box::new([]),
        events: Vec::with_capacity(MAX_EVENTS),
        routes: (0..MidiRoutes::STREAMS).map(|_| Vec::with_capacity(MAX_EVENTS)).collect(),
        merge: Vec::with_capacity(MAX_EVENTS),
        seq: Default::default(),
        loop_region: None,
        seq_release: false,
        channel_bufs: vec![0.0; MIXER_CHANNELS * 2 * MAX_BLOCK],
        master: vec![0.0; 2 * MAX_BLOCK],
        playing: false,
        bpm: 120.0,
        beat: 0.0,
        metronome: false,
        click_phase: 0.0,
        click_env: 0.0,
        click_freq: 1000.0,
        last_click_beat: -1,
        strips: [Strip::default(); MIXER_CHANNELS],
        master_strip: Strip::default(),
        panic: false,
        load: 0.0,
    };
    (handle, engine)
}

impl AudioEngine {
    /// Renders `out` (interleaved, `channels` channels) using the engine clock.
    /// Call this from the audio callback.
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        let now = self.clock.now_ns();
        self.process_at(out, channels, now);
    }

    /// Like [`process`](Self::process) with an explicit block start time (offline
    /// rendering, tests).
    pub fn process_at(&mut self, out: &mut [f32], channels: usize, now_ns: u64) {
        let started = Instant::now();
        let channels = channels.max(1);
        let total = out.len() / channels;
        if total == 0 {
            return;
        }
        self.drain_commands();
        let budget_ns = total as f64 * 1e9 / self.sr as f64;
        self.collect_events(now_ns, budget_ns as u64, total);
        self.apply_bindings();

        let mut pos = 0;
        let mut ev_cursor = 0;
        while pos < total {
            let frames = (total - pos).min(MAX_BLOCK).min(self.frames_to_loop_end());
            for r in self.routes.iter_mut() {
                r.clear();
            }
            let live = &mut self.routes[0];
            while let Some(e) = self.events.get(ev_cursor) {
                if (e.offset as usize) >= pos + frames {
                    break;
                }
                live.push(TimedEvent { offset: e.offset - pos as u32, event: e.event });
                ev_cursor += 1;
            }
            self.render_sequencer(frames);
            self.render_chunk(frames);
            self.wrap_loop();
            let dst = &mut out[pos * channels..(pos + frames) * channels];
            for (i, frame) in dst.chunks_exact_mut(channels).enumerate() {
                let l = self.master[i];
                let r = self.master[MAX_BLOCK + i];
                if channels == 1 {
                    frame[0] = 0.5 * (l + r);
                } else {
                    frame[0] = l;
                    frame[1] = r;
                    frame[2..].fill(0.0);
                }
            }
            pos += frames;
        }

        let t = &self.telemetry;
        t.frames.store(t.frames.load(std::sync::atomic::Ordering::Relaxed) + total as u64, relaxed());
        t.block_size.store(total as u32, relaxed());
        let used = started.elapsed().as_nanos() as f64 / budget_ns;
        let used = used as f32;
        self.load = self.load * 0.9 + used * 0.1;
        t.cpu_load.store(self.load);
        if used > t.cpu_peak.load() {
            t.cpu_peak.store(used);
        }
        if used > 1.0 {
            t.overloads.fetch_add(1, relaxed());
        }
    }

    /// Frames until the playhead reaches the loop end (so a chunk never spans
    /// the jump); unbounded when not looping or already past the end.
    fn frames_to_loop_end(&self) -> usize {
        let bpf = self.bpm as f64 / 60.0 / self.sr as f64;
        match self.loop_region {
            Some((_, end)) if self.playing && self.beat < end => {
                (((end - self.beat) / bpf).ceil() as usize).max(1)
            }
            _ => usize::MAX,
        }
    }

    /// Jumps back to the loop start once the chunk crossed the loop end. The
    /// overshoot (under one frame) is carried over so laps never drift; the
    /// notes still sounding are cut at the start of the next chunk.
    fn wrap_loop(&mut self) {
        let Some((start, end)) = self.loop_region else { return };
        if !self.playing || self.beat < end {
            return;
        }
        self.beat = start + (self.beat - end);
        self.seq.seek(start);
        self.seq_release = true;
        self.telemetry.loops.fetch_add(1, relaxed());
        self.telemetry.beat.store(self.beat);
    }

    /// Sequencer notes of this chunk into the track routes.
    fn render_sequencer(&mut self, frames: usize) {
        let mut dropped = 0;
        if std::mem::take(&mut self.seq_release) {
            dropped += self.seq.release_all(&mut self.routes, 0);
        }
        if self.playing {
            let bpf = self.bpm as f64 / 60.0 / self.sr as f64;
            self.seq.automate(self.beat + bpf * frames as f64 / 2.0, &mut self.nodes);
            let limit = self.loop_region.map_or(f64::INFINITY, |(_, end)| end);
            dropped += self.seq.render(self.beat, bpf, frames, limit, &mut self.routes);
        }
        if dropped > 0 {
            self.telemetry.dropped_events.fetch_add(dropped as u32, relaxed());
        }
    }

    /// MIDI Learn: drives bound parameters from this callback's controller events.
    fn apply_bindings(&mut self) {
        use crate::midimap::MidiSource;
        if self.bindings.is_empty() {
            return;
        }
        for e in &self.events {
            let Some((source, norm)) = MidiSource::of(&e.event) else { continue };
            for b in self.bindings.iter().filter(|b| b.source == source) {
                apply_target(&mut self.nodes, b.slot, b.inner, b.param, b.desc.from_norm(norm));
            }
        }
    }

    fn retire(&mut self, g: Garbage) {
        // `drain_commands` guarantees a free slot before taking a command that can
        // produce garbage, so this push cannot fail. If it ever did, leaking is the
        // only real-time safe option.
        if let Err(rtrb::PushError::Full(g)) = self.garbage.push(g) {
            std::mem::forget(g);
        }
    }

    fn drain_commands(&mut self) {
        for _ in 0..MAX_COMMANDS_PER_CALLBACK {
            if self.garbage.slots() == 0 {
                break;
            }
            let Ok(cmd) = self.commands.pop() else { break };
            match cmd {
                Command::InsertNode { slot, node } => {
                    if let Some(entry) = self.nodes.get_mut(slot as usize) {
                        if let Some(old) = entry.replace(node) {
                            self.retire(Garbage::Node(old));
                        }
                    } else {
                        self.retire(Garbage::Node(node));
                    }
                }
                Command::RemoveNode { slot } => {
                    if let Some(old) = self.nodes.get_mut(slot as usize).and_then(Option::take) {
                        self.retire(Garbage::Node(old));
                    }
                }
                Command::SetInnerParam { slot, inner, param, value } => {
                    if let Some(Some(n)) = self.nodes.get_mut(slot as usize) {
                        n.processor.set_inner_param(inner, param, value);
                    }
                }
                Command::SetParam { slot, param, value } => {
                    if let Some(Some(n)) = self.nodes.get_mut(slot as usize)
                        && (param as usize) < n.n_params
                    {
                        n.params[param as usize].set(value);
                    }
                }
                Command::SwapPlan(plan) => {
                    self.telemetry.plan_version.store(plan.version, relaxed());
                    if let Some(old) = self.plan.replace(plan) {
                        self.retire(Garbage::Plan(old));
                    }
                }
                Command::SetMacros { slot, table } => {
                    let old = match self.nodes.get_mut(slot as usize) {
                        Some(Some(n)) => n.processor.swap_macros(table),
                        _ => table,
                    };
                    self.retire(Garbage::Macros(old));
                }
                Command::SetLoop(region) => {
                    self.loop_region = region.filter(|(s, e)| e > s);
                }
                Command::SetSong(song) => {
                    if let Some(old) = self.seq.swap(song, self.beat) {
                        self.retire(Garbage::Song(old));
                    }
                }
                Command::SetBindings(table) => {
                    let old = std::mem::replace(&mut self.bindings, table);
                    self.retire(Garbage::Bindings(old));
                }
                Command::SetPlaying(p) => {
                    if self.playing && !p {
                        self.panic = true;
                        self.seq_release = true;
                    }
                    if !self.playing && p {
                        self.seq.seek(self.beat);
                    }
                    self.playing = p;
                    self.last_click_beat = -1;
                    self.telemetry.playing.store(p, relaxed());
                }
                Command::SetBpm(bpm) => {
                    self.bpm = bpm.clamp(20.0, 400.0);
                    self.telemetry.bpm.store(self.bpm);
                }
                Command::Locate(beat) => {
                    self.beat = beat.max(0.0);
                    self.seq.seek(self.beat);
                    self.seq_release = true;
                    self.last_click_beat = -1;
                    self.telemetry.beat.store(self.beat);
                }
                Command::SetMetronome(on) => self.metronome = on,
                Command::Mixer { target, param, value } => {
                    let strip = match target {
                        MixerTarget::Master => Some(&mut self.master_strip),
                        MixerTarget::Channel(c) => self.strips.get_mut(c as usize),
                    };
                    if let Some(s) = strip {
                        match param {
                            MixerParam::Gain => s.gain = value.clamp(0.0, 2.0),
                            MixerParam::Pan => s.pan = value.clamp(-1.0, 1.0),
                            MixerParam::Mute => s.mute = value >= 0.5,
                            MixerParam::Solo => s.solo = value >= 0.5,
                        }
                    }
                }
                Command::Panic => {
                    self.panic = true;
                    self.seq_release = true;
                    for n in self.nodes.iter_mut().flatten() {
                        n.processor.reset();
                    }
                }
            }
        }
    }

    /// Moves due events from the input rings into `self.events`, sorted by offset.
    fn collect_events(&mut self, now_ns: u64, latency_ns: u64, frames: usize) {
        self.events.clear();
        if self.panic {
            self.panic = false;
            self.events.push(TimedEvent { offset: 0, event: MidiEvent::AllNotesOff });
        }
        for src in self.sources.iter_mut() {
            while let Ok(ev) = src.peek() {
                let offset = schedule_offset(ev.time_ns, now_ns, latency_ns, self.sr);
                if offset >= frames as u64 {
                    break; // belongs to a later callback
                }
                let ev = *ev;
                let _ = src.pop();
                if self.events.len() < self.events.capacity() {
                    self.events.push(TimedEvent { offset: offset as u32, event: ev.event });
                } else {
                    self.telemetry.dropped_events.fetch_add(1, relaxed());
                }
            }
        }
        // Stable insertion sort: in place, allocation free, and events from each
        // source are already ordered.
        for i in 1..self.events.len() {
            let mut j = i;
            while j > 0 && self.events[j - 1].offset > self.events[j].offset {
                self.events.swap(j - 1, j);
                j -= 1;
            }
        }
    }

    fn render_chunk(&mut self, frames: usize) {
        let transport = TransportInfo {
            playing: self.playing,
            bpm: self.bpm,
            beat: self.beat,
            beats_per_frame: if self.playing { self.bpm as f64 / 60.0 / self.sr as f64 } else { 0.0 },
        };
        self.channel_bufs.fill(0.0);
        let mut active = [false; MIXER_CHANNELS];

        if let Some(plan) = self.plan.as_deref_mut() {
            run_plan(plan, &mut self.nodes, &self.routes, &mut self.merge, transport, self.sr, frames);
            // Sum taps into channel buffers.
            let pool = &plan.pool;
            for tap in &plan.taps {
                let ch = tap.channel as usize;
                active[ch] = true;
                let base = ch * 2 * MAX_BLOCK;
                for (side, buf) in [tap.left, tap.right].into_iter().enumerate() {
                    let src = &pool[buf as usize * MAX_BLOCK..][..frames];
                    let dst = &mut self.channel_bufs[base + side * MAX_BLOCK..][..frames];
                    for (d, s) in dst.iter_mut().zip(src) {
                        *d += *s;
                    }
                }
            }
        }

        // Channel strips → master.
        self.master.fill(0.0);
        let any_solo = self.strips.iter().any(|s| s.solo);
        let decay = (-(frames as f32) / (0.3 * self.sr)).exp();
        let inv = 1.0 / frames as f32;
        for (ch, strip) in self.strips.iter_mut().enumerate() {
            let target = strip.target(any_solo);
            let base = ch * 2 * MAX_BLOCK;
            for side in 0..2 {
                let start = strip.cur[side];
                let step = (target[side] - start) * inv;
                let mut peak = 0.0f32;
                if active[ch] {
                    let src = &self.channel_bufs[base + side * MAX_BLOCK..][..frames];
                    let dst = &mut self.master[side * MAX_BLOCK..][..frames];
                    for (i, (d, s)) in dst.iter_mut().zip(src).enumerate() {
                        let v = *s * (start + step * (i + 1) as f32);
                        peak = peak.max(v.abs());
                        *d += v;
                    }
                }
                strip.cur[side] = target[side];
                strip.meter[side] = peak.max(strip.meter[side] * decay);
            }
            self.telemetry.channels[ch].left.store(strip.meter[0]);
            self.telemetry.channels[ch].right.store(strip.meter[1]);
        }

        self.render_metronome(frames, transport);

        // Master strip (no solo), soft safety limiter, meters, scope.
        let target = self.master_strip.target(false);
        for side in 0..2 {
            let start = self.master_strip.cur[side];
            let step = (target[side] - start) * inv;
            let mut peak = 0.0f32;
            for (i, v) in self.master[side * MAX_BLOCK..][..frames].iter_mut().enumerate() {
                let x = *v * (start + step * (i + 1) as f32);
                // Transparent below ~0.9, never exceeds ±1.
                let y = if x.abs() <= 0.9 {
                    x
                } else {
                    x.signum() * (0.9 + 0.1 * ((x.abs() - 0.9) / 0.1).tanh())
                };
                let y = if y.is_finite() { y } else { 0.0 };
                peak = peak.max(y.abs());
                *v = y;
            }
            self.master_strip.cur[side] = target[side];
            self.master_strip.meter[side] = peak.max(self.master_strip.meter[side] * decay);
        }
        self.telemetry.master.left.store(self.master_strip.meter[0]);
        self.telemetry.master.right.store(self.master_strip.meter[1]);

        if let Ok(mut chunk) = self.scope.write_chunk(frames.min(self.scope.slots())) {
            let (a, b) = chunk.as_mut_slices();
            for (i, s) in a.iter_mut().chain(b.iter_mut()).enumerate() {
                *s = 0.5 * (self.master[i] + self.master[MAX_BLOCK + i]);
            }
            chunk.commit_all();
        }

        if self.playing {
            self.beat += transport.beats_per_frame * frames as f64;
        }
        self.telemetry.beat.store(self.beat);
    }

    fn render_metronome(&mut self, frames: usize, t: TransportInfo) {
        if !self.playing && self.click_env < 1e-4 {
            return;
        }
        let decay = (-1.0 / (0.03 * self.sr)).exp();
        let inc = std::f32::consts::TAU / self.sr;
        for i in 0..frames {
            if self.metronome && self.playing {
                let beat_index = (t.beat + t.beats_per_frame * i as f64).floor() as i64;
                if beat_index != self.last_click_beat {
                    self.last_click_beat = beat_index;
                    self.click_freq = if beat_index % 4 == 0 { 1760.0 } else { 1320.0 };
                    self.click_env = 0.35;
                    self.click_phase = 0.0;
                }
            }
            if self.click_env > 1e-4 {
                let v = self.click_phase.sin() * self.click_env;
                self.click_phase += inc * self.click_freq;
                self.click_env *= decay;
                self.master[i] += v;
                self.master[MAX_BLOCK + i] += v;
            }
        }
    }

    /// Number of live node instances (diagnostics/tests).
    pub fn live_nodes(&self) -> usize {
        self.nodes.iter().filter(|n| n.is_some()).count()
    }
}

#[inline]
fn relaxed() -> std::sync::atomic::Ordering {
    std::sync::atomic::Ordering::Relaxed
}

/// Raw view of a plan's buffer pool, used to hand out disjoint slices.
#[derive(Clone, Copy)]
struct Pool {
    base: *mut f32,
    n_bufs: usize,
    frames: usize,
}

impl Pool {
    /// # Safety
    /// No mutable slice of buffer `b` may be alive while the returned slice is.
    #[inline]
    unsafe fn buf<'a>(self, b: u32) -> &'a [f32] {
        assert!((b as usize) < self.n_bufs && self.frames <= MAX_BLOCK);
        // SAFETY: in bounds per the assert; aliasing guaranteed by the caller.
        unsafe { std::slice::from_raw_parts(self.base.add(b as usize * MAX_BLOCK), self.frames) }
    }

    /// # Safety
    /// No other slice of buffer `b` may be alive while the returned slice is.
    #[inline]
    #[allow(clippy::mut_from_ref)]
    unsafe fn buf_mut<'a>(self, b: u32) -> &'a mut [f32] {
        assert!((b as usize) < self.n_bufs && self.frames <= MAX_BLOCK);
        // SAFETY: in bounds per the assert; aliasing guaranteed by the caller.
        unsafe { std::slice::from_raw_parts_mut(self.base.add(b as usize * MAX_BLOCK), self.frames) }
    }
}

/// Executes every step of `plan` for one chunk.
/// Sets a parameter by engine slot: a top-level node, or an inner node of a
/// container when `inner != NO_INNER`. Shared by MIDI Learn and automation.
pub(crate) fn apply_target(
    nodes: &mut [Option<Box<NodeInstance>>],
    slot: u32,
    inner: u32,
    param: u16,
    value: f32,
) {
    let Some(Some(n)) = nodes.get_mut(slot as usize) else { return };
    match inner {
        crate::midimap::NO_INNER => n.set_param(param as usize, value),
        _ => n.processor.set_inner_param(inner, param, value),
    }
}

/// Events of the streams in `mask`: none, one stream as is (the common case,
/// no copy), or several merged into `merge` in offset order (stable insertion,
/// bounded by its capacity — no allocation).
fn route_events<'a>(
    routes: &'a [Vec<TimedEvent>],
    mask: MidiRoutes,
    merge: &'a mut Vec<TimedEvent>,
) -> &'a [TimedEvent] {
    let mut streams = mask.streams().filter(|&i| i < routes.len());
    let (Some(first), second) = (streams.next(), streams.next()) else { return &[] };
    let Some(second) = second else { return &routes[first] };
    merge.clear();
    for i in [first, second].into_iter().chain(streams) {
        for e in &routes[i] {
            if merge.len() == merge.capacity() {
                break;
            }
            let at = merge.partition_point(|m| m.offset <= e.offset);
            merge.insert(at, *e);
        }
    }
    merge
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_plan(
    plan: &mut Plan,
    nodes: &mut [Option<Box<NodeInstance>>],
    routes: &[Vec<TimedEvent>],
    merge: &mut Vec<TimedEvent>,
    transport: TransportInfo,
    sample_rate: f32,
    frames: usize,
) {
    let pool = Pool { base: plan.pool.as_mut_ptr(), n_bufs: plan.n_bufs as usize, frames };
    // SAFETY (for every `pool.buf` / `pool.buf_mut` below): indices come from a
    // `Plan` built by the compiler, which upholds — and `Plan::validate` checks —
    // that every index is `< n_bufs` (asserted again in `Pool`), that a step never
    // reads a buffer it writes, and that all buffers written by one step are
    // distinct. Hence the shared and mutable slices created for one step never
    // overlap, and none of them outlives the step. `pool` has exactly
    // `n_bufs * MAX_BLOCK` elements and is not otherwise accessed until the loop ends.
    let buf = |b: u32| unsafe { pool.buf(b) };
    let buf_mut = |b: u32| unsafe { pool.buf_mut(b) };

    for step in &plan.steps {
        match *step {
            Step::Mix { dst, srcs } => {
                let d = buf_mut(dst);
                d.fill(0.0);
                for &s in &plan.indices[srcs.range()] {
                    for (o, x) in d.iter_mut().zip(buf(s)) {
                        *o += *x;
                    }
                }
            }
            Step::Node { slot, inputs, outputs, params, mods, midi } => {
                let in_idx = &plan.indices[inputs.range()];
                let out_idx = &plan.indices[outputs.range()];
                let par_idx = &plan.indices[params.range()];
                let mod_idx = &plan.indices[mods.range()];
                let node = match nodes.get_mut(slot as usize) {
                    Some(Some(n))
                        if n.n_inputs == in_idx.len()
                            && n.n_outputs == out_idx.len()
                            && n.n_params == par_idx.len() =>
                    {
                        n
                    }
                    // Missing or mismatched instance: output silence, never panic.
                    _ => {
                        for &o in out_idx {
                            buf_mut(o).fill(0.0);
                        }
                        continue;
                    }
                };
                for (p, (&pb, &mb)) in par_idx.iter().zip(mod_idx).enumerate() {
                    let m = if mb == NO_BUF { None } else { Some(buf(mb)) };
                    node.params[p].render(buf_mut(pb), m);
                }
                let mut ins: [&[f32]; MAX_PORTS] = [&[]; MAX_PORTS];
                for (slot, &b) in ins.iter_mut().zip(in_idx) {
                    *slot = buf(b);
                }
                let mut pars: [&[f32]; MAX_PORTS] = [&[]; MAX_PORTS];
                for (slot, &b) in pars.iter_mut().zip(par_idx) {
                    *slot = buf(b);
                }
                let mut outs: [&mut [f32]; MAX_PORTS] = std::array::from_fn(|_| &mut [][..]);
                for (slot, &b) in outs.iter_mut().zip(out_idx) {
                    *slot = buf_mut(b);
                }
                let ctx =
                    ProcessCtx { sample_rate, frames, events: route_events(routes, midi, merge), transport };
                node.processor.process(
                    &ctx,
                    &ins[..in_idx.len()],
                    &pars[..par_idx.len()],
                    &mut outs[..out_idx.len()],
                );
            }
        }
    }
    for &(src, dst) in &plan.feedback {
        let (s, d) = (src as usize * MAX_BLOCK, dst as usize * MAX_BLOCK);
        plan.pool.copy_within(s..s + frames, d);
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;

    fn ev(offset: u32, note: u8) -> TimedEvent {
        TimedEvent { offset, event: MidiEvent::NoteOn { channel: 0, note, velocity: 1.0 } }
    }

    #[test]
    fn route_selection_is_copy_free_for_one_stream_and_merges_in_order() {
        let mut routes: Vec<Vec<TimedEvent>> =
            (0..MidiRoutes::STREAMS).map(|_| Vec::with_capacity(8)).collect();
        routes[0].extend([ev(0, 1), ev(10, 2)]);
        routes[3].extend([ev(5, 3), ev(10, 4)]);
        let mut merge = Vec::with_capacity(8);
        assert!(route_events(&routes, MidiRoutes::NONE, &mut merge).is_empty());
        assert!(std::ptr::eq(route_events(&routes, MidiRoutes::LIVE, &mut merge), routes[0].as_slice()));
        let both = MidiRoutes::LIVE.union(MidiRoutes::track(2));
        let notes: Vec<u8> = route_events(&routes, both, &mut merge)
            .iter()
            .map(|e| match e.event {
                MidiEvent::NoteOn { note, .. } => note,
                _ => 0,
            })
            .collect();
        assert_eq!(notes, vec![1, 3, 2, 4], "offset order, stable for equal offsets");
        // Capacity bounds the merge instead of allocating.
        let mut small = Vec::with_capacity(2);
        assert_eq!(route_events(&routes, both, &mut small).len(), 2);
        assert_eq!(small.capacity(), 2);
    }
}
