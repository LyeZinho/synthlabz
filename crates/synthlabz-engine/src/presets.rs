//! Built-in sub-patch presets shown in the library drawer.

use crate::graph::{Graph, InPort, InTarget, NodeId, OutPort};

/// A named, ready-made group of nodes.
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub build: fn() -> Graph,
}

pub static PRESETS: &[Preset] = &[
    Preset {
        id: "preset.poly_synth",
        name: "Poly Synth",
        description: "8-voice Poly Container (open it to edit the voice) → delay → reverb. An LFO sweeps macro 1.",
        build: poly_synth,
    },
    Preset {
        id: "preset.subtractive",
        name: "Subtractive Voice",
        description: "MIDI → VCO → filter (LFO on cutoff) → VCA/ADSR → delay → reverb → output 1.",
        build: subtractive_voice,
    },
    Preset {
        id: "preset.fm_pair",
        name: "FM Pair",
        description: "Two oscillators in through-zero FM with an envelope on the modulation index.",
        build: fm_pair,
    },
    Preset {
        id: "preset.sequence",
        name: "Clocked Sequence",
        description: "Transport clock driving an 8-step sequencer into a plucky voice.",
        build: sequence,
    },
];

pub fn find(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

struct Builder {
    g: Graph,
}

impl Builder {
    fn node(&mut self, kind: &str, x: f32, y: f32) -> NodeId {
        self.g.add_node(kind, [x, y]).expect("preset node kinds exist")
    }
    fn set(&mut self, n: NodeId, p: usize, v: f32) {
        self.g.set_param(n, p, v).expect("preset params exist");
    }
    fn wire(&mut self, a: NodeId, ap: u16, b: NodeId, bp: u16) {
        self.g
            .connect(OutPort { node: a, port: ap }, InPort { node: b, target: InTarget::Port(bp) })
            .expect("preset cables are valid");
    }
    fn modulate(&mut self, a: NodeId, ap: u16, b: NodeId, param: u16) {
        self.g
            .connect(OutPort { node: a, port: ap }, InPort { node: b, target: InTarget::Param(param) })
            .expect("preset cables are valid");
    }
}

/// The default patch loaded at start-up: a playable 8-voice synth.
pub fn poly_synth() -> Graph {
    let mut b = Builder { g: Graph::new() };
    let midi = b.node("midi.in", 0.0, 60.0);
    let poly = b.node(crate::nodes::CONTAINER_KIND, 240.0, 0.0);
    let lfo = b.node("mod.lfo", 0.0, 300.0);
    let delay = b.node("fx.delay", 500.0, 0.0);
    let verb = b.node("fx.reverb", 760.0, 0.0);
    let out = b.node("io.output", 1020.0, 60.0);
    b.g.nodes.get_mut(&poly).expect("added").label = Some("Poly Synth".into());
    b.wire(midi, 0, poly, 0);
    b.wire(poly, 0, delay, 0);
    b.wire(delay, 0, verb, 0);
    b.wire(verb, 0, out, 0);
    b.wire(verb, 1, out, 1);
    b.modulate(lfo, 0, poly, 0); // LFO → macro 1 → filter cutoff inside
    b.set(lfo, 1, 0.2);
    b.set(lfo, 3, 0.35);
    b.set(lfo, 4, 1.0); // unipolar
    b.set(poly, 0, 0.25); // macro 1
    b.set(delay, 3, 0.2);
    b.g
}

/// Monophonic subtractive voice built from discrete nodes.
pub fn subtractive_voice() -> Graph {
    let mut b = Builder { g: Graph::new() };
    let midi = b.node("midi.in", 0.0, 120.0);
    let cv = b.node("midi.cv", 240.0, 80.0);
    let vco = b.node("osc.vco", 500.0, 0.0);
    let lfo = b.node("mod.lfo", 500.0, 330.0);
    let flt = b.node("flt.svf", 760.0, 0.0);
    let env = b.node("env.adsr", 760.0, 330.0);
    let vca = b.node("util.vca", 1020.0, 60.0);
    let delay = b.node("fx.delay", 1260.0, 0.0);
    let verb = b.node("fx.reverb", 1500.0, 0.0);
    let out = b.node("io.output", 1740.0, 60.0);
    b.wire(midi, 0, cv, 0);
    b.wire(cv, 0, vco, 0);
    b.wire(cv, 1, env, 0);
    b.wire(cv, 2, env, 1);
    b.wire(vco, 0, flt, 0);
    b.wire(flt, 0, vca, 0);
    b.wire(env, 0, vca, 1);
    b.wire(vca, 0, delay, 0);
    b.wire(delay, 0, verb, 0);
    b.wire(verb, 0, out, 0);
    b.wire(verb, 1, out, 1);
    b.modulate(lfo, 0, flt, 1);
    b.set(lfo, 1, 0.3); // rate
    b.set(lfo, 3, 0.15); // depth
    b.set(flt, 1, 900.0);
    b.set(flt, 2, 0.45);
    b.set(vco, 5, 0.6);
    b.g
}

fn fm_pair() -> Graph {
    let mut b = Builder { g: Graph::new() };
    let midi = b.node("midi.in", 0.0, 100.0);
    let cv = b.node("midi.cv", 240.0, 60.0);
    let modulator = b.node("osc.vco", 500.0, 0.0);
    let carrier = b.node("osc.vco", 760.0, 0.0);
    let env = b.node("env.adsr", 500.0, 330.0);
    let vca = b.node("util.vca", 1020.0, 60.0);
    let out = b.node("io.output", 1260.0, 60.0);
    b.wire(midi, 0, cv, 0);
    b.wire(cv, 0, modulator, 0);
    b.wire(cv, 0, carrier, 0);
    b.wire(cv, 1, env, 0);
    b.wire(modulator, 0, carrier, 1);
    b.modulate(env, 0, carrier, 4); // envelope → FM amount
    b.wire(carrier, 0, vca, 0);
    b.wire(env, 0, vca, 1);
    b.wire(vca, 0, out, 0);
    b.set(modulator, 0, 0.0); // sine
    b.set(modulator, 1, 1.0); // +1 octave
    b.set(carrier, 0, 0.0);
    b.set(carrier, 4, 0.05);
    b.g
}

fn sequence() -> Graph {
    let mut b = Builder { g: Graph::new() };
    let clock = b.node("seq.clock", 0.0, 0.0);
    let steps = b.node("seq.steps", 240.0, 0.0);
    let vco = b.node("osc.vco", 500.0, 0.0);
    let env = b.node("env.adsr", 500.0, 330.0);
    let flt = b.node("flt.svf", 760.0, 0.0);
    let vca = b.node("util.vca", 1020.0, 60.0);
    let out = b.node("io.output", 1260.0, 60.0);
    b.set(clock, 0, 3.0); // 1/8
    b.set(clock, 1, 0.3);
    b.set(env, 0, 0.002);
    b.set(env, 1, 0.18);
    b.set(env, 2, 0.0);
    b.set(env, 3, 0.15);
    b.set(vco, 1, -1.0);
    b.wire(clock, 0, steps, 0);
    b.wire(steps, 0, vco, 0);
    b.wire(steps, 1, env, 0);
    b.wire(vco, 0, flt, 0);
    b.modulate(env, 0, flt, 1);
    b.wire(flt, 0, vca, 0);
    b.wire(env, 0, vca, 1);
    b.wire(vca, 0, out, 0);
    b.set(flt, 1, 300.0);
    b.set(flt, 2, 0.6);
    b.g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_builds_and_compiles() {
        for p in PRESETS {
            let g = (p.build)();
            assert!(!g.nodes.is_empty(), "{}", p.id);
            let c = crate::compiler::compile(&g, 1).unwrap();
            assert_eq!(c.plan.validate(), Ok(()), "{}", p.id);
            assert!(!c.plan.taps().is_empty(), "{} reaches an output", p.id);
            assert!(find(p.id).is_some());
        }
    }
}
