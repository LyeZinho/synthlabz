//! Modulation sources and shapers.

use super::{Edge, Rng};
use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const LFO_SHAPES: &[&str] = &["Sine", "Triangle", "Saw", "Square", "S&H"];
/// Tempo-sync divisions in beats (index 0 = free running).
pub const SYNC_LABELS: &[&str] = &["Free", "4 bars", "2 bars", "1 bar", "1/2", "1/4", "1/8", "1/16", "1/32"];
const SYNC_BEATS: [f64; 9] = [0.0, 16.0, 8.0, 4.0, 2.0, 1.0, 0.5, 0.25, 0.125];

pub const LFO: NodeDescriptor = NodeDescriptor {
    id: "mod.lfo",
    name: "LFO",
    category: Category::Modulation,
    description: "Low-frequency oscillator, free running or synced to the transport.",
    inputs: &[PortDesc::new("reset", SignalType::Gate)],
    outputs: &[PortDesc::new("out", SignalType::Cv)],
    params: &[
        ParamDesc::choice("shape", LFO_SHAPES, 0),
        ParamDesc::exp("rate", 0.01, 40.0, 1.0, "Hz"),
        ParamDesc::choice("sync", SYNC_LABELS, 0),
        ParamDesc::linear("depth", 0.0, 1.0, 0.5, ""),
        ParamDesc::choice("polarity", &["Bipolar", "Unipolar"], 0),
    ],
    factory: |sr| {
        Box::new(Lfo { phase: 0.0, inv_sr: 1.0 / sr, reset: Edge::default(), held: 0.0, rng: Rng::new(7) })
    },
};

pub struct Lfo {
    phase: f64,
    inv_sr: f32,
    reset: Edge,
    held: f32,
    rng: Rng,
}

impl Processor for Lfo {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        let t = ctx.transport;
        for i in 0..ctx.frames {
            if self.reset.rising(inputs[0][i]) {
                self.phase = 0.0;
            }
            let sync = (params[2][i] as usize).min(SYNC_BEATS.len() - 1);
            let wrapped;
            if sync > 0 && t.playing {
                // Phase locked to the song position.
                let beat = t.beat + t.beats_per_frame * i as f64;
                let p = (beat / SYNC_BEATS[sync]).fract();
                wrapped = p < self.phase;
                self.phase = p;
            } else {
                let inc = if sync > 0 {
                    (t.bpm as f64 / 60.0 / SYNC_BEATS[sync]) * self.inv_sr as f64
                } else {
                    (params[1][i] * self.inv_sr) as f64
                };
                self.phase += inc;
                wrapped = self.phase >= 1.0;
                self.phase = self.phase.fract();
            }
            if wrapped {
                self.held = self.rng.bipolar();
            }
            let ph = self.phase as f32;
            let v = match params[0][i] as u32 {
                0 => (ph * std::f32::consts::TAU).sin(),
                1 => 1.0 - 4.0 * (ph - 0.5).abs(),
                2 => 2.0 * ph - 1.0,
                3 => {
                    if ph < 0.5 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                _ => self.held,
            };
            let v = if params[4][i] >= 0.5 { 0.5 * (v + 1.0) } else { v };
            outputs[0][i] = v * params[3][i];
        }
    }

    fn reset(&mut self) {
        self.phase = 0.0;
    }
}

pub const SAMPLE_HOLD: NodeDescriptor = NodeDescriptor {
    id: "mod.sh",
    name: "Sample & Hold",
    category: Category::Modulation,
    description: "Samples the input on every rising trigger. Unpatched input samples internal noise.",
    inputs: &[PortDesc::new("in", SignalType::Cv), PortDesc::new("trig", SignalType::Gate)],
    outputs: &[PortDesc::new("out", SignalType::Cv)],
    params: &[ParamDesc::choice("source", &["Input", "Noise"], 0)],
    factory: |_| Box::new(SampleHold { trig: Edge::default(), held: 0.0, rng: Rng::new(99) }),
};

pub struct SampleHold {
    trig: Edge,
    held: f32,
    rng: Rng,
}

impl Processor for SampleHold {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            let noise = self.rng.bipolar();
            if self.trig.rising(inputs[1][i]) {
                self.held = if params[0][i] >= 0.5 { noise } else { inputs[0][i] };
            }
            outputs[0][i] = self.held;
        }
    }
}

pub const SLEW: NodeDescriptor = NodeDescriptor {
    id: "mod.slew",
    name: "Slew / Glide",
    category: Category::Modulation,
    description: "Smooths steps in a signal (portamento, lag).",
    inputs: &[PortDesc::new("in", SignalType::Cv)],
    outputs: &[PortDesc::new("out", SignalType::Cv)],
    params: &[ParamDesc::exp("time", 0.001, 5.0, 0.05, "s")],
    factory: |sr| Box::new(Slew { sr, value: 0.0 }),
};

pub struct Slew {
    sr: f32,
    value: f32,
}

impl Processor for Slew {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            let c = 1.0 - (-1.0 / (params[0][i] * self.sr)).exp();
            self.value += (inputs[0][i] - self.value) * c;
            outputs[0][i] = self.value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::testutil::*;
    use crate::processor::TransportInfo;

    #[test]
    fn lfo_rate_and_depth() {
        let out = render(&LFO, &[], &[0.0, 10.0, 0.0, 0.5, 0.0], 4800, 10, 0);
        assert!((freq(&out) - 10.0).abs() < 0.5);
        assert!((peak(&out) - 0.5).abs() < 0.01);
    }

    #[test]
    fn unipolar_lfo_is_positive() {
        let out = render(&LFO, &[], &[0.0, 10.0, 0.0, 1.0, 1.0], 4800, 2, 0);
        assert!(out.iter().all(|v| *v >= 0.0));
    }

    #[test]
    fn synced_lfo_follows_transport_position() {
        let mut p = (LFO.factory)(SR);
        // 120 bpm → 1/4 sync = 2 Hz.
        let t = TransportInfo { playing: true, bpm: 120.0, beat: 0.0, beats_per_frame: 2.0 / SR as f64 };
        let mut out = Vec::new();
        for b in 0..10 {
            let tb = TransportInfo { beat: b as f64 * 4800.0 * t.beats_per_frame, ..t };
            out.extend(render_with(
                p.as_mut(),
                &LFO,
                |_| vec![],
                &[2.0, 1.0, 5.0, 1.0, 0.0],
                4800,
                1,
                0,
                &[],
                tb,
            ));
        }
        // Saw wraps (downward jump) twice per second.
        let wraps = out.windows(2).filter(|w| w[1] < w[0] - 1.0).count();
        assert_eq!(wraps, 1, "1 second at 2 Hz starting at phase 0 → 1 interior wrap + end");
    }

    #[test]
    fn slew_approaches_input() {
        let out = render(&SLEW, &[1.0], &[0.01], 4800, 1, 0);
        assert!(out[0] < 0.1);
        assert!(out[4799] > 0.99);
    }

    #[test]
    fn sample_hold_holds_between_triggers() {
        let mut p = (SAMPLE_HOLD.factory)(SR);
        let a = render_with(
            p.as_mut(),
            &SAMPLE_HOLD,
            |_| vec![0.3, 1.0],
            &[0.0],
            16,
            1,
            0,
            &[],
            Default::default(),
        );
        assert!(a.iter().all(|v| *v == 0.3));
        let b = render_with(
            p.as_mut(),
            &SAMPLE_HOLD,
            |_| vec![0.9, 1.0],
            &[0.0],
            16,
            1,
            0,
            &[],
            Default::default(),
        );
        assert!(b.iter().all(|v| *v == 0.3), "no new edge → still holding");
    }
}
