//! Real-time guarantees of the engine, checked end to end.
//!
//! The global allocator aborts the test binary if anything inside
//! `assert_no_alloc(|| ...)` allocates or frees memory. The guard only exists
//! in debug builds, so the suite runs there (`cargo test`).
#![cfg(debug_assertions)]

use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use synthlabz_engine::engine::{self, AudioEngine, MixerParam, MixerTarget};
use synthlabz_engine::midimap::{MidiSource, ParamRef};
use synthlabz_engine::{EngineConfig, InPort, InTarget, InputEvent, MidiEvent, NodeId, OutPort, Session};

#[global_allocator]
static ALLOC: AllocDisabler = AllocDisabler;

const SR: f32 = 48_000.0;

fn out(node: NodeId, port: u16) -> OutPort {
    OutPort { node, port }
}
fn inp(node: NodeId, port: u16) -> InPort {
    InPort { node, target: InTarget::Port(port) }
}
fn param(node: NodeId, p: u16) -> InPort {
    InPort { node, target: InTarget::Param(p) }
}

fn setup() -> (Session, AudioEngine) {
    let (handle, engine) = engine::create(EngineConfig::new(SR));
    (Session::new(handle), engine)
}

/// Classic subtractive voice: MIDI → CV → VCO → SVF → VCA ← ADSR, LFO on cutoff,
/// delay + reverb, and an FM feedback loop.
fn build_voice(s: &mut Session) -> [NodeId; 10] {
    let midi = s.add_node("midi.in", [0.0, 0.0]).unwrap();
    let cv = s.add_node("midi.cv", [0.0, 0.0]).unwrap();
    let vco = s.add_node("osc.vco", [0.0, 0.0]).unwrap();
    let svf = s.add_node("flt.svf", [0.0, 0.0]).unwrap();
    let env = s.add_node("env.adsr", [0.0, 0.0]).unwrap();
    let vca = s.add_node("util.vca", [0.0, 0.0]).unwrap();
    let lfo = s.add_node("mod.lfo", [0.0, 0.0]).unwrap();
    let delay = s.add_node("fx.delay", [0.0, 0.0]).unwrap();
    let verb = s.add_node("fx.reverb", [0.0, 0.0]).unwrap();
    let output = s.add_node("io.output", [0.0, 0.0]).unwrap();
    s.connect(out(midi, 0), inp(cv, 0)).unwrap();
    s.connect(out(cv, 0), inp(vco, 0)).unwrap();
    s.connect(out(cv, 1), inp(env, 0)).unwrap();
    s.connect(out(cv, 2), inp(env, 1)).unwrap();
    s.connect(out(vco, 0), inp(svf, 0)).unwrap();
    s.connect(out(svf, 0), inp(vca, 0)).unwrap();
    s.connect(out(env, 0), inp(vca, 1)).unwrap();
    s.connect(out(lfo, 0), param(svf, 1)).unwrap();
    s.connect(out(vca, 0), inp(delay, 0)).unwrap();
    s.connect(out(delay, 0), inp(verb, 0)).unwrap();
    s.connect(out(verb, 0), inp(output, 0)).unwrap();
    s.connect(out(verb, 1), inp(output, 1)).unwrap();
    // Feedback: the VCA output frequency-modulates the oscillator (cycle).
    s.connect(out(vca, 0), inp(vco, 1)).unwrap();
    [midi, cv, vco, svf, env, vca, lfo, delay, verb, output]
}

fn render(engine: &mut AudioEngine, frames: usize, now_ns: u64) -> Vec<f32> {
    let mut buf = vec![0.0; frames * 2];
    assert_no_alloc(|| engine.process_at(&mut buf, 2, now_ns));
    buf
}

fn peak(buf: &[f32]) -> f32 {
    buf.iter().fold(0.0f32, |m, v| m.max(v.abs()))
}

#[test]
fn callback_never_allocates_across_block_sizes_events_and_plan_swaps() {
    let (mut s, mut engine) = setup();
    build_voice(&mut s);
    assert_eq!(s.feedback_cables().len(), 1, "FM loop resolved with one-block delay");

    let mut t = 0u64;
    let mut heard = 0.0f32;
    for (i, &frames) in [64usize, 128, 333, 512, 1024, 2048, 17, 256].iter().cycle().take(400).enumerate() {
        if i % 20 == 0 {
            s.engine().keyboard().send(MidiEvent::NoteOn {
                channel: 0,
                note: 48 + (i % 24) as u8,
                velocity: 0.9,
            });
        }
        if i % 20 == 10 {
            s.engine().keyboard().send(MidiEvent::NoteOff { channel: 0, note: 48 + ((i - 10) % 24) as u8 });
        }
        if i % 50 == 25 {
            // Structural edit while "running": builds a new plan on this thread.
            let n = s.add_node("osc.noise", [0.0, 0.0]).unwrap();
            s.remove_node(n).unwrap();
        }
        let buf = render(&mut engine, frames, t);
        assert!(buf.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        heard = heard.max(peak(&buf));
        t += (frames as f64 * 1e9 / SR as f64) as u64;
        s.tick();
    }
    assert!(heard > 0.05, "voice should be audible, peak {heard}");
}

#[test]
fn events_are_sample_accurate() {
    let (mut s, mut engine) = setup();
    let midi = s.add_node("midi.in", [0.0; 2]).unwrap();
    let cv = s.add_node("midi.cv", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(midi, 0), inp(cv, 0)).unwrap();
    s.connect(out(cv, 1), inp(o, 0)).unwrap(); // gate straight to the speakers
    render(&mut engine, 512, 0); // apply plan

    let latency_ns = (512.0 * 1e9 / SR as f64) as u64;
    let frame_ns = 1e9 / SR as f64;
    let at = |frame: f64| (frame * frame_ns).ceil() as u64;
    let kb = s.engine().keyboard();
    assert!(kb.send_at(InputEvent {
        time_ns: at(100.0),
        event: MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 }
    }));
    assert!(
        kb.send_at(InputEvent { time_ns: at(300.0), event: MidiEvent::NoteOff { channel: 0, note: 60 } })
    );

    let buf = render(&mut engine, 512, latency_ns);
    let left: Vec<f32> = buf.chunks(2).map(|f| f[0]).collect();
    let first = left.iter().position(|v| *v > 0.5).unwrap();
    let last = left.iter().rposition(|v| *v > 0.5).unwrap();
    assert_eq!(first, 100);
    assert_eq!(last, 299);
}

#[test]
fn future_events_wait_for_their_block() {
    let (mut s, mut engine) = setup();
    let midi = s.add_node("midi.in", [0.0; 2]).unwrap();
    let cv = s.add_node("midi.cv", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(midi, 0), inp(cv, 0)).unwrap();
    s.connect(out(cv, 1), inp(o, 0)).unwrap();
    render(&mut engine, 256, 0);
    let block_ns = (256.0 * 1e9 / SR as f64) as u64;
    // Event stamped one block in the future relative to the next callback.
    s.engine().keyboard().send_at(InputEvent {
        time_ns: 2 * block_ns,
        event: MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 },
    });
    let a = render(&mut engine, 256, block_ns);
    assert_eq!(peak(&a), 0.0, "not yet");
    let b = render(&mut engine, 256, 2 * block_ns);
    assert!(peak(&b) > 0.5, "played in the following block");
}

#[test]
fn removed_nodes_are_freed_on_the_ui_thread() {
    let (mut s, mut engine) = setup();
    let ids = build_voice(&mut s);
    render(&mut engine, 64, 0);
    // io.output never gets a slot step but still has an instance.
    assert_eq!(engine.live_nodes(), ids.len());
    s.remove_nodes(&ids[2..6]).unwrap();
    render(&mut engine, 64, 0);
    assert_eq!(engine.live_nodes(), ids.len() - 4);
    assert!(s.engine().collect_garbage() > 4, "nodes and old plans come back for dropping");
}

#[test]
fn undo_restores_routing_without_resetting_surviving_nodes() {
    let (mut s, mut engine) = setup();
    let osc = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(osc, 0), inp(o, 0)).unwrap();
    assert!(peak(&render(&mut engine, 512, 0)) > 0.3);
    s.disconnect(s.graph().cables[0]).unwrap();
    render(&mut engine, 512, 0);
    assert_eq!(peak(&render(&mut engine, 512, 0)), 0.0);
    assert!(s.undo().unwrap());
    render(&mut engine, 64, 0);
    assert!(peak(&render(&mut engine, 512, 0)) > 0.3);
    assert!(s.redo().unwrap());
    assert!(s.graph().cables.is_empty());
}

#[test]
fn mixer_mute_solo_and_pan() {
    let (mut s, mut engine) = setup();
    let osc = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let a = s.add_node("io.output", [0.0; 2]).unwrap();
    let b = s.add_node("io.output", [0.0; 2]).unwrap();
    s.set_param(b, 0, 2.0).unwrap(); // channel 2
    s.set_param(osc, 0, 0.0).unwrap(); // sine: no BLEP overshoot
    s.set_param(osc, 5, 0.3).unwrap(); // stay below the master limiter
    s.connect(out(osc, 0), inp(a, 0)).unwrap();
    s.connect(out(osc, 0), inp(b, 0)).unwrap();
    for _ in 0..4 {
        render(&mut engine, 512, 0); // let the 5 ms parameter smoothing settle
    }
    let both = peak(&render(&mut engine, 512, 0));

    s.set_mixer(MixerTarget::Channel(1), MixerParam::Solo, 1.0);
    render(&mut engine, 512, 0);
    let solo = peak(&render(&mut engine, 512, 0));
    assert!((both - 0.6).abs() < 0.02, "two channels sum: {both}");
    assert!((solo - 0.3).abs() < 0.02, "solo silences the other channel: {solo}");
    assert!(engine_meter(&s, 0) < 1e-3 || engine_meter(&s, 0) < engine_meter(&s, 1));

    s.set_mixer(MixerTarget::Channel(1), MixerParam::Solo, 0.0);
    s.set_mixer(MixerTarget::Channel(0), MixerParam::Mute, 1.0);
    s.set_mixer(MixerTarget::Channel(1), MixerParam::Pan, -1.0);
    render(&mut engine, 512, 0);
    let buf = render(&mut engine, 512, 0);
    let right: Vec<f32> = buf.chunks(2).map(|f| f[1]).collect();
    assert_eq!(peak(&right), 0.0, "hard left pan + other channel muted");
}

fn engine_meter(s: &Session, ch: usize) -> f32 {
    s.engine_ref().telemetry.channels[ch].get()[0]
}

#[test]
fn transport_advances_and_metronome_clicks() {
    let (mut s, mut engine) = setup();
    s.set_bpm(120.0);
    s.set_metronome(true);
    s.set_playing(true);
    let buf = render(&mut engine, 24_000 / 2, 0);
    assert!(peak(&buf) > 0.1, "click on beat 1");
    let beat = s.engine_ref().telemetry.beat.load();
    assert!((beat - 0.5).abs() < 1e-6, "beat {beat}");
    s.set_playing(false);
    render(&mut engine, 64, 0);
    assert!(!s.engine_ref().telemetry.playing.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn scope_receives_master_samples() {
    let (mut s, mut engine) = setup();
    let osc = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(osc, 0), inp(o, 0)).unwrap();
    render(&mut engine, 512, 0);
    let mut scope = Vec::new();
    s.engine().read_scope(&mut scope);
    assert_eq!(scope.len(), 512);
}

/// Two real threads: the audio thread spins on `process` (inside
/// `assert_no_alloc`) while the UI thread hammers the session with random edits.
#[test]
fn concurrent_editing_stress() {
    let (mut s, mut engine) = setup();
    let ids = build_voice(&mut s);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let audio = std::thread::spawn(move || {
        let mut buf = vec![0.0f32; 256 * 2];
        let mut blocks = 0u64;
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            assert_no_alloc(|| engine.process(&mut buf, 2));
            assert!(buf.iter().all(|v| v.is_finite()));
            blocks += 1;
        }
        blocks
    });

    let kinds = ["osc.vco", "flt.svf", "mod.lfo", "fx.delay", "util.vca", "env.adsr", "io.output"];
    let mut seed = 42u64;
    let mut rand = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((seed >> 33) as usize) % n
    };
    let mut live: Vec<NodeId> = ids.to_vec();
    for i in 0..600 {
        match rand(6) {
            0 if live.len() < 40 => live.push(s.add_node(kinds[rand(kinds.len())], [0.0; 2]).unwrap()),
            1 if live.len() > 2 => {
                let id = live.swap_remove(rand(live.len()));
                s.remove_node(id).unwrap();
            }
            2 | 3 => {
                let (a, b) = (live[rand(live.len())], live[rand(live.len())]);
                let (da, db) = (s.graph().descriptor(a).unwrap(), s.graph().descriptor(b).unwrap());
                if !da.outputs.is_empty() && !db.inputs.is_empty() {
                    let _ = s
                        .connect(out(a, rand(da.outputs.len()) as u16), inp(b, rand(db.inputs.len()) as u16));
                }
            }
            4 => {
                let a = live[rand(live.len())];
                let n = s.graph().descriptor(a).unwrap().params.len();
                if n > 0 {
                    let _ = s.set_param(a, rand(n), (rand(1000) as f32) / 10.0);
                }
            }
            _ => {
                let _ = s.undo();
                live.retain(|id| s.graph().nodes.contains_key(id));
                if live.is_empty() {
                    live.push(s.add_node("osc.vco", [0.0; 2]).unwrap());
                }
            }
        }
        if i % 7 == 0 {
            s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 });
        }
        s.tick();
        std::thread::yield_now();
    }
    while s.pending() > 0 {
        s.tick();
        std::thread::yield_now();
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let blocks = audio.join().expect("audio thread must not panic");
    assert!(blocks > 0);
    let v = s.engine_ref().telemetry.plan_version.load(std::sync::atomic::Ordering::Relaxed);
    assert!(v > 0);
}

#[test]
fn rebind_restores_patch_and_mixer_on_a_new_engine() {
    let (mut s, mut old_engine) = setup();
    let osc = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(osc, 0), inp(o, 0)).unwrap();
    s.set_mixer(MixerTarget::Channel(0), MixerParam::Mute, 1.0);
    render(&mut old_engine, 256, 0);

    let (handle, mut engine) = engine::create(EngineConfig::new(44_100.0));
    let _old = s.rebind(handle).unwrap();
    render(&mut engine, 256, 0);
    assert_eq!(engine.live_nodes(), 2);
    assert_eq!(peak(&render(&mut engine, 256, 0)), 0.0, "mute survived the rebind");
    s.set_mixer(MixerTarget::Channel(0), MixerParam::Mute, 0.0);
    render(&mut engine, 256, 0);
    assert!(peak(&render(&mut engine, 256, 0)) > 0.3);
    assert!(s.mix().channels[0].gain == 1.0 && !s.mix().channels[0].mute);
}

fn poly_patch(s: &mut Session) -> NodeId {
    let midi = s.add_node("midi.in", [0.0; 2]).unwrap();
    let poly = s.add_node("sys.container", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(midi, 0), inp(poly, 0)).unwrap();
    s.connect(out(poly, 0), inp(o, 0)).unwrap();
    s.connect(out(poly, 1), inp(o, 1)).unwrap();
    poly
}

#[test]
fn poly_container_plays_chords_without_allocating() {
    let (mut s, mut engine) = setup();
    let poly = poly_patch(&mut s);
    render(&mut engine, 256, 0);
    for note in [60, 64, 67, 71] {
        s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note, velocity: 1.0 });
    }
    let mut heard = 0.0f32;
    let mut t = 0u64;
    for _ in 0..20 {
        t += 5_333_333;
        heard = heard.max(peak(&render(&mut engine, 256, t)));
    }
    assert!(heard > 0.05, "{heard}");
    let mon = s.voice_monitor(poly).unwrap();
    assert_eq!(mon.awake_count(), 4);
    assert_eq!(mon.voices.load(std::sync::atomic::Ordering::Relaxed), 8);
}

#[test]
fn editing_inside_a_container_updates_the_running_voices() {
    let (mut s, mut engine) = setup();
    let poly = poly_patch(&mut s);
    s.enter(poly).unwrap();
    assert_eq!(s.scope(), &[poly]);
    let vca = *s.scoped_graph().nodes.iter().find(|(_, n)| n.kind == "util.vca").unwrap().0;
    render(&mut engine, 256, 0);
    s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 });
    for i in 0..6 {
        render(&mut engine, 256, i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 40_000_000)) > 0.01);

    // Parameter change inside the scope → SetInnerParam, no re-instantiation.
    s.set_param(vca, 0, 0.0).unwrap();
    for i in 0..10 {
        render(&mut engine, 256, 50_000_000 + i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 120_000_000)) < 1e-3, "inner VCA gain reached the voice");
    assert_eq!(s.graph().scope(&[poly]).unwrap().nodes[&vca].params[0], 0.0);

    // Structural edit inside → container rebuilt in place, still real-time safe.
    let noise = s.add_node("osc.noise", [0.0; 2]).unwrap();
    render(&mut engine, 256, 130_000_000);
    assert!(s.scoped_graph().nodes.contains_key(&noise));
    assert!(s.add_node("io.output", [0.0; 2]).is_err(), "root-only nodes are rejected inside");

    // Undo out of existence keeps the scope valid.
    s.exit_to(0);
    s.remove_node(poly).unwrap();
    s.enter(poly).unwrap_err();
    s.undo().unwrap();
    s.enter(poly).unwrap();
    render(&mut engine, 256, 140_000_000);
}

#[test]
fn voices_param_rebuilds_the_container() {
    let (mut s, mut engine) = setup();
    let poly = poly_patch(&mut s);
    s.set_param(poly, 4, 3.0).unwrap();
    render(&mut engine, 64, 0);
    let mon = s.voice_monitor(poly).unwrap();
    assert_eq!(mon.voices.load(std::sync::atomic::Ordering::Relaxed), 3);
}

#[test]
fn grouping_a_running_chain_keeps_it_audible() {
    let (mut s, mut engine) = setup();
    let osc = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let flt = s.add_node("flt.svf", [200.0, 0.0]).unwrap();
    let o = s.add_node("io.output", [400.0, 0.0]).unwrap();
    s.connect(out(osc, 0), inp(flt, 0)).unwrap();
    s.connect(out(flt, 0), inp(o, 0)).unwrap();
    for _ in 0..4 {
        render(&mut engine, 256, 0);
    }
    let before = peak(&render(&mut engine, 256, 0));
    let c = s.group(&[osc, flt]).unwrap();
    // A sub-patch runs without notes, like the nodes it replaced.
    let mut after = 0.0f32;
    for i in 0..8 {
        after = after.max(peak(&render(&mut engine, 256, 10_000_000 + i * 5_333_333)));
    }
    assert!(s.graph().nodes[&c].is_container());
    assert!(before > 0.1 && after > 0.1, "before {before} after {after}");
    assert!(s.undo().unwrap());
    assert!(s.graph().nodes.contains_key(&osc));
}

fn cc(controller: u8, value: f32) -> MidiEvent {
    MidiEvent::ControlChange { channel: 0, controller, value }
}

fn vco_ref(s: &Session, path: &[NodeId], node: NodeId, param: u16) -> ParamRef {
    let kind = s.graph().scope(path).unwrap().nodes[&node].kind.clone();
    ParamRef { path: path.to_vec(), node, kind, param }
}

#[test]
fn learned_cc_drives_a_parameter_on_the_audio_thread() {
    let (mut s, mut engine) = setup();
    let vco = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(vco, 0), inp(o, 0)).unwrap();
    let src = MidiSource::Cc { channel: 0, controller: 7 };
    s.bind(src, vco_ref(&s, &[], vco, 5)).unwrap(); // VCO level
    assert_eq!(s.binding_for(&vco_ref(&s, &[], vco, 5)), Some(src));
    for i in 0..4 {
        render(&mut engine, 256, i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 30_000_000)) > 0.1);

    // The CC reaches the engine without any UI involvement.
    s.engine().take_midi_sender().unwrap().send(cc(7, 0.0));
    for i in 0..10 {
        render(&mut engine, 256, 40_000_000 + i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 100_000_000)) < 1e-3, "CC 7 = 0 silenced the VCO");
    // UI mirror moves the knob to the same value.
    assert!(s.mirror_midi(&cc(7, 0.0)));
    assert_eq!(s.graph().nodes[&vco].params[5], 0.0);
    assert!(!s.mirror_midi(&cc(8, 0.5)), "unbound controller");
}

#[test]
fn learned_cc_reaches_parameters_inside_containers() {
    let (mut s, mut engine) = setup();
    let poly = poly_patch(&mut s);
    let vca = *s.graph().scope(&[poly]).unwrap().nodes.iter().find(|(_, n)| n.kind == "util.vca").unwrap().0;
    let target = vco_ref(&s, &[poly], vca, 0);
    s.bind(MidiSource::Cc { channel: 0, controller: 11 }, target.clone()).unwrap();
    render(&mut engine, 256, 0);
    s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 });
    for i in 0..6 {
        render(&mut engine, 256, i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 40_000_000)) > 0.01);
    s.engine().keyboard().send(cc(11, 0.0));
    for i in 0..10 {
        render(&mut engine, 256, 50_000_000 + i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 120_000_000)) < 1e-3);
    s.mirror_midi(&cc(11, 0.0));
    assert_eq!(s.graph().scope(&[poly]).unwrap().nodes[&vca].params[0], 0.0);
}

#[test]
fn bindings_survive_edits_and_reject_unlearnable_targets() {
    let (mut s, mut engine) = setup();
    let vco = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    let src = MidiSource::Cc { channel: 0, controller: 1 };
    assert!(s.bind(src, vco_ref(&s, &[], o, 0)).is_err(), "output params go through the mixer");
    s.bind(src, vco_ref(&s, &[], vco, 2)).unwrap();
    // Re-learning a target replaces its source; one target, one source.
    let other = MidiSource::Cc { channel: 0, controller: 2 };
    s.bind(other, vco_ref(&s, &[], vco, 2)).unwrap();
    assert_eq!(s.midi_bindings().len(), 1);
    // Structural edits resend the table; all of it stays real-time safe.
    s.add_node("fx.delay", [0.0; 2]).unwrap();
    s.engine().take_midi_sender().unwrap().send(cc(2, 1.0));
    render(&mut engine, 256, 0);
    s.unbind(&vco_ref(&s, &[], vco, 2));
    assert!(s.midi_bindings().is_empty());
    render(&mut engine, 256, 10_000_000);
}

fn inner_of(s: &Session, poly: NodeId, kind: &str) -> NodeId {
    *s.graph().scope(&[poly]).unwrap().nodes.iter().find(|(_, n)| n.kind == kind).unwrap().0
}

#[test]
fn named_macro_drives_inner_parameters_of_every_voice() {
    let (mut s, mut engine) = setup();
    let poly = poly_patch(&mut s);
    let vca = inner_of(&s, poly, "util.vca");
    s.assign_macro(poly, Some(1), vca, 0).unwrap();
    s.set_macro_name(poly, 1, "Volume");
    assert_eq!(s.graph().nodes[&poly].macros[1].name, "Volume");
    s.set_param(poly, 1, 1.0).unwrap();
    render(&mut engine, 256, 0);
    for note in [60, 64] {
        s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note, velocity: 1.0 });
    }
    for i in 0..6 {
        render(&mut engine, 256, i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 40_000_000)) > 0.01);
    // Macro 2 down → VCA gain 0 in both voices; the inner knob mirrors it.
    s.set_param(poly, 1, 0.0).unwrap();
    assert_eq!(s.graph().scope(&[poly]).unwrap().nodes[&vca].params[0], 0.0);
    for i in 0..10 {
        render(&mut engine, 256, 50_000_000 + i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 120_000_000)) < 1e-3, "macro silenced every voice");
    // Undo the assignment: one step, macro no longer controls the gain.
    assert!(s.undo().unwrap());
    assert!(s.graph().nodes[&poly].macros.iter().all(|m| m.targets.is_empty()));
}

#[test]
fn macro_ranges_and_midi_learn_compose_in_real_time() {
    let (mut s, mut engine) = setup();
    let poly = poly_patch(&mut s);
    let vca = inner_of(&s, poly, "util.vca");
    s.assign_macro(poly, Some(0), vca, 0).unwrap();
    // Range swap is a table swap on the audio thread — no voice reset.
    s.set_macro_range(poly, 0, 0, 1.0, 0.0);
    let kind = s.graph().nodes[&poly].kind.clone();
    s.bind(
        MidiSource::Cc { channel: 0, controller: 21 },
        ParamRef { path: vec![], node: poly, kind, param: 0 },
    )
    .unwrap();
    render(&mut engine, 256, 0);
    s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 });
    // CC 21 = 1 → macro 1 = 1 → inverted range → gain 0.
    s.engine().keyboard().send(cc(21, 1.0));
    for i in 0..10 {
        render(&mut engine, 256, i * 5_333_333);
    }
    assert!(peak(&render(&mut engine, 256, 80_000_000)) < 1e-3);
    assert!(s.mirror_midi(&cc(21, 1.0)));
    assert_eq!(s.graph().scope(&[poly]).unwrap().nodes[&vca].params[0], 0.0, "mirror follows the macro");
}

/// Poly container fed by `source` (a "midi.in" or a "seq.track") → output.
fn instrument_on(s: &mut Session, source: &str) -> (NodeId, NodeId) {
    let src = s.add_node(source, [0.0; 2]).unwrap();
    let poly = s.add_node("sys.container", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(src, 0), inp(poly, 0)).unwrap();
    s.connect(out(poly, 0), inp(o, 0)).unwrap();
    (src, poly)
}

fn play_live_note(s: &mut Session, engine: &mut AudioEngine) -> f32 {
    render(engine, 256, 0);
    s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 });
    let mut p = 0.0f32;
    for i in 0..12 {
        p = p.max(peak(&render(engine, 256, i * 5_333_333)));
    }
    p
}

#[test]
fn track_in_isolates_its_instrument_from_live_input() {
    let (mut s, mut engine) = setup();
    instrument_on(&mut s, "seq.track");
    assert!(play_live_note(&mut s, &mut engine) < 1e-4, "live notes do not reach a track's instrument");

    let (mut s, mut engine) = setup();
    instrument_on(&mut s, "midi.in");
    assert!(play_live_note(&mut s, &mut engine) > 0.01, "MIDI In still plays as before");
}

#[test]
fn an_instrument_on_both_live_and_a_track_hears_live_notes() {
    let (mut s, mut engine) = setup();
    let (_, poly) = instrument_on(&mut s, "seq.track");
    let live = s.add_node("midi.in", [0.0; 2]).unwrap();
    s.connect(out(live, 0), inp(poly, 0)).unwrap();
    assert!(play_live_note(&mut s, &mut engine) > 0.01, "merged streams, no allocation");
}

#[test]
fn track_number_is_routing_not_learnable() {
    let (mut s, mut engine) = setup();
    let (track, _) = instrument_on(&mut s, "seq.track");
    let v = s.plan_version();
    s.set_param(track, 0, 5.0).unwrap();
    assert!(s.plan_version() > v, "changing the track recompiles the plan");
    render(&mut engine, 256, 0);
    let kind = s.graph().nodes[&track].kind.clone();
    let target = ParamRef { path: vec![], node: track, kind, param: 0 };
    assert!(s.bind(MidiSource::Cc { channel: 0, controller: 3 }, target).is_err());
    assert!(s.add_node("seq.track", [0.0; 2]).is_ok());
}

/// Track 1 with a clip repeating a 1-beat note on C4 for 8 beats; instrument
/// on Track In `track`.
fn song_setup(track: f32) -> (Session, AudioEngine) {
    use synthlabz_engine::song::{Clip, Note, Outcome, PPQ, SongEdit};
    let q = PPQ as u64;
    let (mut s, engine) = setup();
    let (src, _) = instrument_on(&mut s, "seq.track");
    s.set_param(src, 0, track).unwrap();
    let Outcome::Track(t) = s.edit_song(SongEdit::AddTrack { name: "Lead".into() }).unwrap() else {
        panic!()
    };
    let Outcome::Pattern(p) = s.edit_song(SongEdit::AddPattern { name: "A".into(), length: q }).unwrap()
    else {
        panic!()
    };
    s.edit_song(SongEdit::AddNotes {
        pattern: p,
        notes: vec![Note { start: 0, key: 60, length: q / 2, velocity: 120 }],
    })
    .unwrap();
    s.edit_song(SongEdit::AddClip {
        track: t,
        clip: Clip { pattern: p, start: 0, length: 8 * q, offset: 0 },
    })
    .unwrap();
    (s, engine)
}

fn run(engine: &mut AudioEngine, blocks: u64, t0: u64) -> f32 {
    (0..blocks).map(|i| peak(&render(engine, 256, t0 + i * 5_333_333))).fold(0.0, f32::max)
}

#[test]
fn song_plays_its_track_through_track_in_without_allocating() {
    let (mut s, mut engine) = song_setup(1.0);
    run(&mut engine, 2, 0);
    assert!(run(&mut engine, 10, 20_000_000) < 1e-4, "stopped: silent");
    s.set_playing(true);
    assert!(run(&mut engine, 40, 100_000_000) > 0.01, "playing: the track's notes sound");
    // Stop releases sequencer notes: the voice dies away, nothing hangs.
    s.set_playing(false);
    run(&mut engine, 200, 400_000_000);
    assert!(run(&mut engine, 10, 1_500_000_000) < 1e-4, "no stuck notes after stop");
}

#[test]
fn other_tracks_do_not_reach_this_instrument() {
    let (mut s, mut engine) = song_setup(2.0); // song only has track 1
    s.set_playing(true);
    assert!(run(&mut engine, 40, 0) < 1e-4);
}

#[test]
fn locate_and_live_song_edits_are_real_time_safe() {
    use synthlabz_engine::song::SongEdit;
    let (mut s, mut engine) = song_setup(1.0);
    s.set_playing(true);
    run(&mut engine, 10, 0);
    s.locate(4.0);
    run(&mut engine, 4, 60_000_000);
    // Editing while playing swaps the snapshot (old one retired via garbage).
    let p = s.song().patterns[0].id;
    s.edit_song(SongEdit::MoveNotes { pattern: p, indices: vec![0], dt: 0, dkey: 7 }).unwrap();
    assert!(run(&mut engine, 20, 90_000_000) > 0.01);
    s.tick();
}

fn loop_over(s: &mut Session, beats: f64) {
    use synthlabz_engine::song::{LoopRegion, PPQ, SongEdit};
    let end = (beats * PPQ as f64) as u64;
    s.edit_song(SongEdit::SetLoop(Some(LoopRegion { start: 0, end, enabled: true }))).unwrap();
}

#[test]
fn loop_wraps_every_lap_without_drift() {
    use std::sync::atomic::Ordering::Relaxed;
    let (mut s, mut engine) = song_setup(1.0);
    loop_over(&mut s, 1.0);
    s.set_playing(true);
    let blocks = 11_250u64; // 256 frames each = 60 s at 48 kHz = 120 beats at 120 bpm
    let mut loudest = 0.0f32;
    for i in 0..blocks {
        loudest = loudest.max(peak(&render(&mut engine, 256, i * 5_333_333)));
        let beat = s.engine_ref().telemetry.beat.load();
        assert!((0.0..1.0).contains(&beat), "beat {beat} escaped the loop at block {i}");
    }
    let t = &s.engine_ref().telemetry;
    assert_eq!(
        t.loops.load(Relaxed),
        120,
        "exactly 120 beats rendered: one wrap per beat, none lost or doubled"
    );
    assert_eq!(t.dropped_events.load(Relaxed), 0);
    assert!(loudest > 0.01, "notes keep sounding on every lap");
}

#[test]
fn notes_crossing_the_loop_end_are_cut_and_nothing_hangs() {
    use synthlabz_engine::song::{Note, PPQ, SongEdit};
    let (mut s, mut engine) = song_setup(1.0);
    let p = s.song().patterns[0].id;
    // A note longer than the loop (4 beats in a 0.5-beat loop).
    s.edit_song(SongEdit::AddNotes {
        pattern: p,
        notes: vec![Note { start: 0, key: 64, length: 4 * PPQ as u64, velocity: 100 }],
    })
    .unwrap();
    loop_over(&mut s, 0.5);
    s.set_playing(true);
    run(&mut engine, 200, 0);
    s.set_playing(false);
    run(&mut engine, 200, 2_000_000_000);
    assert!(run(&mut engine, 10, 4_000_000_000) < 1e-4, "no stuck notes after stop");
}

#[test]
fn disabling_the_loop_lets_playback_run_on() {
    use synthlabz_engine::song::{LoopRegion, SongEdit};
    let (mut s, mut engine) = song_setup(1.0);
    loop_over(&mut s, 1.0);
    s.set_playing(true);
    run(&mut engine, 400, 0);
    s.edit_song(SongEdit::SetLoop(Some(LoopRegion { start: 0, end: 960, enabled: false }))).unwrap();
    run(&mut engine, 400, 3_000_000_000);
    assert!(s.engine_ref().telemetry.beat.load() > 1.5, "free-running past the old loop end");
}

/// A free-running VCO → output with an automation lane on its level: silent at
/// beat 0, full at beat 4 (linear).
fn automated_level() -> (Session, AudioEngine) {
    use synthlabz_engine::song::{AutoPoint, Curve, PPQ, SongEdit};
    let (mut s, engine) = setup();
    let osc = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let o = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(out(osc, 0), inp(o, 0)).unwrap();
    let synthlabz_engine::song::Outcome::Track(t) =
        s.edit_song(SongEdit::AddTrack { name: "Auto".into() }).unwrap()
    else {
        panic!()
    };
    let target = vco_ref(&s, &[], osc, 5);
    for (tick, value) in [(0, 0.0), (4 * PPQ as u64, 1.0)] {
        let point = AutoPoint { tick, value, curve: Curve::Linear };
        s.edit_song(SongEdit::AddPoint { track: t, target: target.clone(), point }).unwrap();
    }
    (s, engine)
}

#[test]
fn automation_lane_moves_a_parameter_while_playing_and_holds_it_after_stop() {
    let (mut s, mut engine) = automated_level();
    run(&mut engine, 4, 0);
    s.set_playing(true);
    run(&mut engine, 8, 50_000_000); // let the 5 ms smoothing leave the default level
    let early = run(&mut engine, 10, 100_000_000); // ≈ beats 0.1–0.2
    run(&mut engine, 330, 200_000_000); // → ≈ beat 3.6
    let late = run(&mut engine, 10, 2_000_000_000);
    assert!(early < 0.35, "starts near silence: {early}");
    assert!(late > 0.8 * 0.95 * 0.9, "ends near full level: {late}");
    s.set_playing(false);
    run(&mut engine, 20, 3_000_000_000);
    let held = run(&mut engine, 10, 4_000_000_000);
    assert!(held > 0.6, "stop keeps the last automated value: {held}");
}

#[test]
fn locating_reapplies_automation_and_edits_while_playing_are_safe() {
    use synthlabz_engine::song::SongEdit;
    let (mut s, mut engine) = automated_level();
    s.set_playing(true);
    run(&mut engine, 20, 0);
    s.locate(0.0);
    run(&mut engine, 40, 100_000_000);
    s.locate(3.9);
    run(&mut engine, 40, 400_000_000);
    assert!(run(&mut engine, 10, 900_000_000) > 0.5, "jumped near the end: value re-applied");
    // Undoing the lane while playing swaps the snapshot without allocating.
    assert!(s.undo().unwrap());
    run(&mut engine, 20, 1_500_000_000);
    s.edit_song(SongEdit::SetLoop(None)).unwrap();
    run(&mut engine, 20, 2_000_000_000);
}
