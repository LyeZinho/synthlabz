//! Containers: poly voices and sub-patches.
//!
//! A container node owns an inner [`Graph`]. Its processor compiles that graph
//! once (on the UI thread) and keeps `voices` independent copies — each with its
//! own plan, buffer pool and node instances — then, on the audio thread:
//!
//! * distributes incoming notes over the voices (re-trigger, free voice, or steal
//!   the oldest), broadcasting bend / CC / pressure to all of them;
//! * feeds every voice the container inputs and the four macro knobs through the
//!   inner **Sub Inputs** node;
//! * runs each awake voice with the regular plan executor and sums every inner
//!   **Sub Output** into the container outputs;
//! * puts released voices to sleep once they have been silent for a while.
//!
//! With `voices == 1` the container is a plain sub-patch (grouped nodes with
//! macros); notes go to the single voice, whose **Voice In** handles mono
//! last-note priority and legato.

use crate::compiler::{self, CompileError};
use crate::engine::{NodeInstance, run_plan};
use crate::event::{MidiEvent, TimedEvent};
use crate::graph::{Graph, InPort, InTarget, OutPort};
use crate::macros::MacroTable;
use crate::plan::Plan;
use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};
use crate::{MAX_BLOCK, MAX_NODES};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

pub const CONTAINER_KIND: &str = "sys.container";
pub const VOICE_KIND: &str = "sub.voice";
pub const INPUTS_KIND: &str = "sub.inputs";
pub const SUB_OUTPUT_KIND: &str = "sub.output";

pub const MAX_VOICES: usize = 16;
pub use crate::macros::MACROS;
/// Parameter indices of the container node.
pub const PARAM_VOICES: usize = 4;
pub const PARAM_LEVEL: usize = 5;
/// Number of external inputs (in L, in R, cv 1, cv 2).
pub const EXTERNAL_INPUTS: usize = 4;
/// Events buffered per voice per block.
const VOICE_EVENTS: usize = 256;
/// Silent blocks after release before a voice sleeps.
const SLEEP_AFTER_BLOCKS: u32 = 4;
const SILENCE: f32 = 1e-5;

pub const CONTAINER: NodeDescriptor = NodeDescriptor {
    id: CONTAINER_KIND,
    name: "Poly Container",
    category: Category::Routing,
    description: "Encapsulates a patch and plays it with N voices (1 = sub-patch). Double-click to open. \
                  Macros reach the inside through Sub Inputs.",
    inputs: &[
        PortDesc::new("midi", SignalType::Midi),
        PortDesc::new("in L", SignalType::Audio),
        PortDesc::new("in R", SignalType::Audio),
        PortDesc::new("cv 1", SignalType::Cv),
        PortDesc::new("cv 2", SignalType::Cv),
    ],
    outputs: &[PortDesc::new("left", SignalType::Audio), PortDesc::new("right", SignalType::Audio)],
    params: &[
        ParamDesc::linear("macro 1", 0.0, 1.0, 0.0, ""),
        ParamDesc::linear("macro 2", 0.0, 1.0, 0.0, ""),
        ParamDesc::linear("macro 3", 0.0, 1.0, 0.0, ""),
        ParamDesc::linear("macro 4", 0.0, 1.0, 0.0, ""),
        ParamDesc::stepped("voices", 1.0, MAX_VOICES as f32, 8.0),
        ParamDesc::linear("level", 0.0, 1.0, 0.5, ""),
    ],
    // The real processor needs the inner graph; see `crate::engine::instantiate`.
    factory: |_| Box::new(Silent),
};

pub const VOICE: NodeDescriptor = NodeDescriptor {
    id: VOICE_KIND,
    name: "Voice In",
    category: Category::Routing,
    description: "Inside a container: pitch, gate and velocity of the note assigned to this voice.",
    inputs: &[],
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
    factory: |sr| Box::new(super::midi::MidiCv::new(sr)),
};

pub const INPUTS: NodeDescriptor = NodeDescriptor {
    id: INPUTS_KIND,
    name: "Sub Inputs",
    category: Category::Routing,
    description: "Inside a container: its MIDI, audio/CV inputs and the four macro knobs.",
    inputs: &[],
    outputs: &[
        PortDesc::new("midi", SignalType::Midi),
        PortDesc::new("in L", SignalType::Audio),
        PortDesc::new("in R", SignalType::Audio),
        PortDesc::new("cv 1", SignalType::Cv),
        PortDesc::new("cv 2", SignalType::Cv),
        PortDesc::new("macro 1", SignalType::Cv),
        PortDesc::new("macro 2", SignalType::Cv),
        PortDesc::new("macro 3", SignalType::Cv),
        PortDesc::new("macro 4", SignalType::Cv),
    ],
    params: &[],
    factory: |_| Box::new(Silent),
};

pub const SUB_OUTPUT: NodeDescriptor = NodeDescriptor {
    id: SUB_OUTPUT_KIND,
    name: "Sub Output",
    category: Category::Routing,
    description: "Inside a container: what reaches the container outputs (summed over voices).",
    inputs: &[PortDesc::new("left", SignalType::Audio), PortDesc::new("right", SignalType::Audio)],
    outputs: &[],
    params: &[],
    factory: |_| Box::new(Silent),
};

/// Writes nothing. Used for nodes whose buffers are filled by someone else.
pub struct Silent;

impl Processor for Silent {
    fn process(&mut self, _: &ProcessCtx<'_>, _: &[&[f32]], _: &[&[f32]], _: &mut [&mut [f32]]) {}
}

/// Inner patch of a freshly created container: a playable subtractive voice.
pub fn default_subgraph() -> Graph {
    let mut g = Graph::new();
    let add = |g: &mut Graph, kind: &str, x: f32, y: f32| g.add_node(kind, [x, y]).expect("built-in kind");
    let voice = add(&mut g, VOICE_KIND, 0.0, 0.0);
    let inputs = add(&mut g, INPUTS_KIND, 0.0, 300.0);
    let vco = add(&mut g, "osc.vco", 260.0, 0.0);
    let flt = add(&mut g, "flt.svf", 520.0, 0.0);
    let env = add(&mut g, "env.adsr", 260.0, 380.0);
    let vca = add(&mut g, "util.vca", 780.0, 60.0);
    let out = add(&mut g, SUB_OUTPUT_KIND, 1020.0, 60.0);
    let wire = |g: &mut Graph, a, ap, b, target| {
        g.connect(OutPort { node: a, port: ap }, InPort { node: b, target }).expect("valid default wiring");
    };
    wire(&mut g, voice, 0, vco, InTarget::Port(0));
    wire(&mut g, voice, 1, env, InTarget::Port(0));
    wire(&mut g, voice, 2, env, InTarget::Port(1));
    wire(&mut g, vco, 0, flt, InTarget::Port(0));
    wire(&mut g, flt, 0, vca, InTarget::Port(0));
    wire(&mut g, env, 0, vca, InTarget::Port(1));
    wire(&mut g, vca, 0, out, InTarget::Port(0));
    // Macro 1 opens the filter.
    wire(&mut g, inputs, 5, flt, InTarget::Param(1));
    g.set_param(flt, 1, 700.0).expect("cutoff");
    g
}

/// Live voice activity shared with the UI (relaxed atomics, display only).
#[derive(Debug, Default)]
pub struct VoiceMonitor {
    /// Note held by each voice + 1 (0 = released/idle).
    pub notes: [AtomicU8; MAX_VOICES],
    /// 1 while the voice is rendering, 0 when asleep.
    pub awake: [AtomicU8; MAX_VOICES],
    pub voices: AtomicU8,
}

impl VoiceMonitor {
    pub fn awake_count(&self) -> usize {
        self.awake.iter().filter(|a| a.load(Ordering::Relaxed) != 0).count()
    }
}

struct Voice {
    plan: Box<Plan>,
    nodes: Vec<Option<Box<NodeInstance>>>,
    events: Vec<TimedEvent>,
    note: Option<u8>,
    held: bool,
    /// Logical time of the last note-on / note-off (allocation order).
    age: u64,
    asleep: bool,
    quiet_blocks: u32,
}

pub struct Container {
    voices: Vec<Voice>,
    clock: u64,
    /// Last bend / mod wheel / pressure, replayed to voices that wake up.
    bend: f32,
    modwheel: f32,
    pressure: f32,
    /// Notes currently held (mono mode sleep detection).
    held: [bool; 128],
    monitor: Arc<VoiceMonitor>,
    macros: MacroTable,
}

/// Sets inner parameter `param` of node `inner` in every voice. Sleeping voices
/// do not advance their smoothing, so they are snapped to the new value.
fn apply_inner(voices: &mut [Voice], inner: u32, param: u16, value: f32) {
    for v in voices.iter_mut() {
        let Some(Some(n)) = v.nodes.get_mut(inner as usize) else { continue };
        if v.asleep {
            n.set_param_now(param as usize, value);
        } else {
            n.set_param(param as usize, value);
        }
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BuildError {
    #[error(transparent)]
    Compile(#[from] CompileError),
    #[error("containers cannot be nested")]
    Nested,
}

impl Container {
    /// Compiles `inner` and instantiates `voices` copies. UI thread only.
    pub fn build(
        inner: &Graph,
        voices: usize,
        sample_rate: f32,
        monitor: Arc<VoiceMonitor>,
        macros: MacroTable,
    ) -> Result<Self, BuildError> {
        if inner.nodes.values().any(|n| n.kind == CONTAINER_KIND) {
            return Err(BuildError::Nested);
        }
        let compiled = compiler::compile(inner, 0)?;
        let slots = inner.nodes.keys().map(|id| id.0 as usize + 1).max().unwrap_or(0).min(MAX_NODES);
        let voices = voices.clamp(1, MAX_VOICES);
        // A sub-patch (one voice) behaves like ordinary nodes: always running,
        // even without notes (drones, effect chains). Poly voices start asleep.
        let mono = voices == 1;
        let voices = (0..voices)
            .map(|_| {
                let mut nodes: Vec<Option<Box<NodeInstance>>> = (0..slots).map(|_| None).collect();
                for (id, node) in &inner.nodes {
                    if let Some(desc) = node.descriptor() {
                        nodes[id.0 as usize] =
                            Some(Box::new(NodeInstance::new(desc, &node.params, sample_rate)));
                    }
                }
                Voice {
                    plan: Box::new(compiled.plan.clone()),
                    nodes,
                    events: Vec::with_capacity(VOICE_EVENTS),
                    note: None,
                    held: false,
                    age: 0,
                    asleep: !mono,
                    quiet_blocks: 0,
                }
            })
            .collect::<Vec<_>>();
        monitor.voices.store(voices.len() as u8, Ordering::Relaxed);
        Ok(Self {
            voices,
            clock: 0,
            bend: 0.0,
            modwheel: 0.0,
            pressure: 0.0,
            held: [false; 128],
            monitor,
            macros,
        })
    }

    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }

    fn push(voice: &mut Voice, ev: TimedEvent) {
        if voice.events.len() < voice.events.capacity() {
            voice.events.push(ev);
        }
    }

    /// Wakes a sleeping voice, replaying controller state first.
    fn wake(&mut self, v: usize, offset: u32) {
        let (bend, modwheel, pressure) = (self.bend, self.modwheel, self.pressure);
        let voice = &mut self.voices[v];
        voice.quiet_blocks = 0;
        if voice.asleep {
            voice.asleep = false;
            for event in [
                MidiEvent::PitchBend { channel: 0, value: bend },
                MidiEvent::ControlChange { channel: 0, controller: 1, value: modwheel },
                MidiEvent::Aftertouch { channel: 0, value: pressure },
            ] {
                Self::push(voice, TimedEvent { offset, event });
            }
        }
    }

    fn note_on(&mut self, ev: TimedEvent, note: u8) {
        self.clock += 1;
        if self.voices.len() == 1 {
            self.wake(0, ev.offset);
            Self::push(&mut self.voices[0], ev);
            return;
        }
        let pick = self
            .voices
            .iter()
            .position(|v| v.note == Some(note))
            .or_else(|| {
                // Oldest released voice (sleeping ones first).
                (0..self.voices.len())
                    .filter(|&i| !self.voices[i].held)
                    .min_by_key(|&i| (!self.voices[i].asleep, self.voices[i].age))
            })
            .unwrap_or_else(|| {
                // Steal the oldest held voice.
                (0..self.voices.len()).min_by_key(|&i| self.voices[i].age).expect("at least one voice")
            });
        let stolen = self.voices[pick].note.filter(|n| *n != note && self.voices[pick].held);
        self.wake(pick, ev.offset);
        let clock = self.clock;
        let voice = &mut self.voices[pick];
        if let Some(old) = stolen {
            Self::push(
                voice,
                TimedEvent { offset: ev.offset, event: MidiEvent::NoteOff { channel: 0, note: old } },
            );
        }
        voice.note = Some(note);
        voice.held = true;
        voice.age = clock;
        Self::push(voice, ev);
    }

    fn note_off(&mut self, ev: TimedEvent, note: u8) {
        self.clock += 1;
        let clock = self.clock;
        if self.voices.len() == 1 {
            Self::push(&mut self.voices[0], ev);
            return;
        }
        if let Some(voice) = self.voices.iter_mut().find(|v| v.note == Some(note) && v.held) {
            voice.held = false;
            voice.age = clock;
            Self::push(voice, ev);
        }
    }

    fn distribute(&mut self, events: &[TimedEvent]) {
        for v in self.voices.iter_mut() {
            v.events.clear();
        }
        for ev in events {
            match ev.event {
                MidiEvent::NoteOn { note, .. } => {
                    self.held[note as usize & 127] = true;
                    self.note_on(*ev, note);
                }
                MidiEvent::NoteOff { note, .. } => {
                    self.held[note as usize & 127] = false;
                    self.note_off(*ev, note);
                }
                other => {
                    match other {
                        MidiEvent::PitchBend { value, .. } => self.bend = value,
                        MidiEvent::ControlChange { controller: 1, value, .. } => self.modwheel = value,
                        MidiEvent::Aftertouch { value, .. } => self.pressure = value,
                        MidiEvent::AllNotesOff => {
                            self.held = [false; 128];
                            for v in self.voices.iter_mut() {
                                v.held = false;
                            }
                        }
                        _ => {}
                    }
                    for v in self.voices.iter_mut().filter(|v| !v.asleep) {
                        Self::push(v, *ev);
                    }
                }
            }
        }
    }
}

impl Processor for Container {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        let frames = ctx.frames;
        for o in outputs.iter_mut() {
            o[..frames].fill(0.0);
        }
        self.distribute(ctx.events);
        // Macros: block-rate, only when the (smoothed / modulated) knob moved.
        for m in self.macros.iter_mut() {
            let x = params.get(m.index as usize).and_then(|p| p.get(frames.saturating_sub(1))).copied();
            let x = x.unwrap_or(0.0);
            if x != m.last {
                m.last = x;
                apply_inner(&mut self.voices, m.inner, m.param, m.value(x));
            }
        }
        let mono = self.voices.len() == 1;
        let mono_held = mono && self.held.iter().any(|h| *h);

        for (vi, voice) in self.voices.iter_mut().enumerate() {
            if voice.asleep {
                self.monitor.awake[vi].store(0, Ordering::Relaxed);
                continue;
            }
            // External inputs and macros into the Sub Inputs buffers.
            let ext = &voice.plan.externals;
            for (k, &buf) in ext.iter().enumerate().skip(1) {
                let src: &[f32] = if k <= EXTERNAL_INPUTS {
                    inputs.get(k).copied().unwrap_or(&[])
                } else {
                    params.get(k - 1 - EXTERNAL_INPUTS).copied().unwrap_or(&[])
                };
                let dst = &mut voice.plan.pool[buf as usize * MAX_BLOCK..][..frames];
                if src.len() >= frames {
                    dst.copy_from_slice(&src[..frames]);
                } else {
                    dst.fill(0.0);
                }
            }

            // Inside a voice everything MIDI is the voice's own (live) stream.
            run_plan(
                &mut voice.plan,
                &mut voice.nodes,
                std::slice::from_ref(&voice.events),
                &mut Vec::new(),
                ctx.transport,
                ctx.sample_rate,
                frames,
            );

            let mut peak = 0.0f32;
            for tap in &voice.plan.taps {
                for (side, buf) in [tap.left, tap.right].into_iter().enumerate() {
                    let src = &voice.plan.pool[buf as usize * MAX_BLOCK..][..frames];
                    if let Some(out) = outputs.get_mut(side) {
                        for ((o, s), lvl) in out.iter_mut().zip(src).zip(params[PARAM_LEVEL]) {
                            *o += *s * *lvl;
                            peak = peak.max(s.abs());
                        }
                    }
                }
            }

            let held = voice.held || mono_held;
            if mono {
                // Sub-patches never sleep.
            } else if held || peak > SILENCE {
                voice.quiet_blocks = 0;
            } else {
                voice.quiet_blocks += 1;
                if voice.quiet_blocks >= SLEEP_AFTER_BLOCKS {
                    voice.asleep = true;
                }
            }
            let note = if held { voice.note.map_or(1, |n| n.saturating_add(1)) } else { 0 };
            self.monitor.notes[vi].store(note, Ordering::Relaxed);
            self.monitor.awake[vi].store(1, Ordering::Relaxed);
        }
    }

    fn reset(&mut self) {
        self.held = [false; 128];
        for v in self.voices.iter_mut() {
            for n in v.nodes.iter_mut().flatten() {
                n.reset();
            }
            v.held = false;
            v.note = None;
        }
        let poly = self.voices.len() > 1;
        for v in self.voices.iter_mut() {
            v.asleep = poly;
        }
    }

    fn set_inner_param(&mut self, inner: u32, param: u16, value: f32) {
        apply_inner(&mut self.voices, inner, param, value);
    }

    fn swap_macros(&mut self, table: MacroTable) -> MacroTable {
        std::mem::replace(&mut self.macros, table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processor::TransportInfo;

    const SR: f32 = 48_000.0;
    const N: usize = 256;

    fn on(offset: u32, note: u8) -> TimedEvent {
        TimedEvent { offset, event: MidiEvent::NoteOn { channel: 0, note, velocity: 1.0 } }
    }
    fn off(offset: u32, note: u8) -> TimedEvent {
        TimedEvent { offset, event: MidiEvent::NoteOff { channel: 0, note } }
    }

    struct Rig {
        c: Container,
        monitor: Arc<VoiceMonitor>,
    }

    impl Rig {
        fn new(voices: usize) -> Self {
            let monitor = Arc::new(VoiceMonitor::default());
            let c = Container::build(&default_subgraph(), voices, SR, monitor.clone(), Box::new([])).unwrap();
            Self { c, monitor }
        }

        /// Renders one block; returns the left output.
        fn block(&mut self, events: &[TimedEvent]) -> Vec<f32> {
            let zeros = vec![0.0f32; N];
            let macros = vec![0.0f32; N];
            let voices = vec![self.c.voice_count() as f32; N];
            let level = vec![1.0f32; N];
            let inputs: Vec<&[f32]> = vec![&zeros; 5];
            let params: Vec<&[f32]> = vec![&macros, &macros, &macros, &macros, &voices, &level];
            let mut l = vec![0.0f32; N];
            let mut r = vec![0.0f32; N];
            let ctx = ProcessCtx { sample_rate: SR, frames: N, events, transport: TransportInfo::default() };
            self.c.process(&ctx, &inputs, &params, &mut [l.as_mut_slice(), r.as_mut_slice()]);
            l
        }

        fn notes(&self) -> Vec<u8> {
            let mut v: Vec<u8> = self
                .monitor
                .notes
                .iter()
                .map(|n| n.load(Ordering::Relaxed))
                .filter(|n| *n > 0)
                .map(|n| n - 1)
                .collect();
            v.sort();
            v
        }
    }

    fn peak(b: &[f32]) -> f32 {
        b.iter().fold(0.0, |m, v| m.max(v.abs()))
    }

    #[test]
    fn silent_until_a_note_and_voices_start_asleep() {
        let mut r = Rig::new(4);
        assert_eq!(peak(&r.block(&[])), 0.0);
        assert_eq!(r.monitor.awake_count(), 0);
        r.block(&[on(0, 60)]);
        assert!(peak(&r.block(&[])) > 0.01);
        assert_eq!(r.monitor.awake_count(), 1);
    }

    #[test]
    fn chord_uses_one_voice_per_note() {
        let mut r = Rig::new(4);
        r.block(&[on(0, 60), on(0, 64), on(0, 67)]);
        assert_eq!(r.notes(), vec![60, 64, 67]);
        assert_eq!(r.monitor.awake_count(), 3);
        let chord = peak(&r.block(&[]));
        let mut single = Rig::new(4);
        single.block(&[on(0, 60)]);
        assert!(chord > peak(&single.block(&[])) * 1.3, "three voices are louder than one");
    }

    #[test]
    fn stealing_takes_the_oldest_held_voice() {
        let mut r = Rig::new(2);
        r.block(&[on(0, 60)]);
        r.block(&[on(0, 62)]);
        r.block(&[on(0, 64)]);
        assert_eq!(r.notes(), vec![62, 64]);
    }

    #[test]
    fn released_voice_is_reused_before_stealing() {
        let mut r = Rig::new(2);
        r.block(&[on(0, 60), on(0, 62)]);
        r.block(&[off(0, 60)]);
        r.block(&[on(0, 65)]);
        assert_eq!(r.notes(), vec![62, 65]);
    }

    #[test]
    fn voices_sleep_after_release_tail() {
        let mut r = Rig::new(4);
        r.block(&[on(0, 60)]);
        r.block(&[off(0, 60)]);
        for _ in 0..400 {
            r.block(&[]);
        }
        assert_eq!(r.monitor.awake_count(), 0, "release tail finished → asleep");
    }

    #[test]
    fn mono_container_follows_last_note() {
        let mut r = Rig::new(1);
        r.block(&[on(0, 60), on(10, 67)]);
        assert_eq!(r.monitor.awake_count(), 1);
        assert!(peak(&r.block(&[])) > 0.01);
    }

    #[test]
    fn inner_param_reaches_every_voice() {
        let mut r = Rig::new(3);
        // VCA gain 0 (set while the voices sleep) silences every voice at once.
        let g = default_subgraph();
        let vca = g.nodes.iter().find(|(_, n)| n.kind == "util.vca").unwrap().0;
        r.c.set_inner_param(vca.0, 0, 0.0);
        r.block(&[on(0, 60), on(0, 64)]);
        for _ in 0..4 {
            r.block(&[]);
        }
        assert!(peak(&r.block(&[])) < 1e-4);
    }

    #[test]
    fn nested_containers_are_rejected() {
        let mut g = Graph::new();
        g.add_node(CONTAINER_KIND, [0.0, 0.0]).unwrap();
        assert!(matches!(
            Container::build(&g, 2, SR, Default::default(), Box::new([])),
            Err(BuildError::Nested)
        ));
    }
}
