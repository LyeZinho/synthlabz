//! Opens the default output, plays an arpeggio for ~2 s and prints telemetry.
//! `cargo run -p synthlabz-io --example smoke`
use std::sync::atomic::Ordering;
use std::time::Duration;
use synthlabz_engine::{EngineConfig, InPort, InTarget, MidiEvent, OutPort, Session, engine};
use synthlabz_io::{AudioSettings, MidiManager, MidiNotice, list_output_devices, prepare_output};

fn main() {
    println!("devices: {:?}", list_output_devices());
    let prepared = prepare_output(&AudioSettings::default()).expect("open output");
    println!("output: {:?}", prepared.info);
    let (handle, audio) = engine::create(EngineConfig::new(prepared.sample_rate()));
    let mut s = Session::new(handle);
    let midi_tx = s.engine().take_midi_sender().unwrap();
    let midi = MidiManager::start(midi_tx, s.engine_ref().clock());

    let p = |node, port| InPort { node, target: InTarget::Port(port) };
    let o = |node, port| OutPort { node, port };
    let mi = s.add_node("midi.in", [0.0; 2]).unwrap();
    let cv = s.add_node("midi.cv", [0.0; 2]).unwrap();
    let vco = s.add_node("osc.vco", [0.0; 2]).unwrap();
    let env = s.add_node("env.adsr", [0.0; 2]).unwrap();
    let vca = s.add_node("util.vca", [0.0; 2]).unwrap();
    let out = s.add_node("io.output", [0.0; 2]).unwrap();
    s.connect(o(mi, 0), p(cv, 0)).unwrap();
    s.connect(o(cv, 0), p(vco, 0)).unwrap();
    s.connect(o(cv, 1), p(env, 0)).unwrap();
    s.connect(o(vco, 0), p(vca, 0)).unwrap();
    s.connect(o(env, 0), p(vca, 1)).unwrap();
    s.connect(o(vca, 0), p(out, 0)).unwrap();
    s.set_mixer(engine::MixerTarget::Master, engine::MixerParam::Gain, 0.2);

    let stream = prepared.start(audio).expect("start stream");
    for (i, note) in [60u8, 64, 67, 72, 67, 64, 60, 55].iter().enumerate() {
        s.engine().keyboard().send(MidiEvent::NoteOn { channel: 0, note: *note, velocity: 0.8 });
        std::thread::sleep(Duration::from_millis(200));
        s.engine().keyboard().send(MidiEvent::NoteOff { channel: 0, note: *note });
        std::thread::sleep(Duration::from_millis(50));
        s.tick();
        let t = &s.engine_ref().telemetry;
        println!(
            "step {i}: frames={} block={} load={:.3} peak={:.3} master={:?} failed={}",
            t.frames.load(Ordering::Relaxed),
            t.block_size.load(Ordering::Relaxed),
            t.cpu_load.load(),
            t.cpu_peak.load(),
            t.master.get(),
            stream.failed()
        );
    }
    for n in midi.poll() {
        match n {
            MidiNotice::Ports(p) => println!("midi ports: {p:?}"),
            other => println!("midi: {other:?}"),
        }
    }
}
