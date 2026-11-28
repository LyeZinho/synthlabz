//! Oscillators.

use super::{Edge, Rng};
use crate::event::pitch_to_hz;
use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const SHAPES: &[&str] = &["Sine", "Triangle", "Saw", "Square"];

pub const VCO: NodeDescriptor = NodeDescriptor {
    id: "osc.vco",
    name: "VCO",
    category: Category::Oscillators,
    description: "Band-limited oscillator (PolyBLEP) with 1V/oct pitch, through-zero FM and hard sync.",
    inputs: &[
        PortDesc::new("pitch", SignalType::Cv),
        PortDesc::new("fm", SignalType::Audio),
        PortDesc::new("sync", SignalType::Gate),
    ],
    outputs: &[PortDesc::new("out", SignalType::Audio)],
    params: &[
        ParamDesc::choice("shape", SHAPES, 2),
        ParamDesc::stepped("octave", -4.0, 4.0, 0.0),
        ParamDesc::linear("tune", -12.0, 12.0, 0.0, "st"),
        ParamDesc::linear("pw", 0.05, 0.95, 0.5, ""),
        ParamDesc::linear("fm", 0.0, 1.0, 0.0, ""),
        ParamDesc::linear("level", 0.0, 1.0, 0.8, ""),
    ],
    factory: |sr| Box::new(Vco::new(sr)),
};

/// PolyBLEP residual for a discontinuity at phase 0 (`t` in 0..1, `dt` = |phase increment|).
#[inline]
pub(crate) fn poly_blep(t: f32, dt: f32) -> f32 {
    if dt <= 0.0 {
        0.0
    } else if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

/// Naive-with-BLEP waveform at phase `t`.
#[inline]
pub(crate) fn waveform(shape: u32, t: f32, dt: f32, pw: f32) -> f32 {
    match shape {
        0 => (t * std::f32::consts::TAU).sin(),
        1 => 1.0 - 4.0 * (t - 0.5).abs(),
        2 => 2.0 * t - 1.0 - poly_blep(t, dt),
        _ => {
            let naive = if t < pw { 1.0 } else { -1.0 };
            naive + poly_blep(t, dt) - poly_blep((t + 1.0 - pw).fract(), dt)
        }
    }
}

pub struct Vco {
    phase: f32,
    inv_sr: f32,
    sync: Edge,
}

impl Vco {
    pub fn new(sample_rate: f32) -> Self {
        Self { phase: 0.0, inv_sr: 1.0 / sample_rate, sync: Edge::default() }
    }
}

impl Processor for Vco {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        let (pitch, fm, sync) = (inputs[0], inputs[1], inputs[2]);
        let [shape, octave, tune, pw, fm_amt, level] =
            [params[0], params[1], params[2], params[3], params[4], params[5]];
        let nyquist = 0.5 * ctx.sample_rate;
        for i in 0..ctx.frames {
            if self.sync.rising(sync[i]) {
                self.phase = 0.0;
            }
            let base = pitch_to_hz(pitch[i] + octave[i] + tune[i] / 12.0).min(nyquist);
            // Through-zero linear FM: index up to 8 at full amount.
            let freq = base * (1.0 + fm[i] * fm_amt[i] * 8.0);
            let inc = freq * self.inv_sr;
            let dt = inc.abs().min(0.5);
            outputs[0][i] = waveform(shape[i] as u32, self.phase, dt, pw[i]) * level[i];
            self.phase += inc;
            self.phase -= self.phase.floor();
        }
    }

    fn reset(&mut self) {
        self.phase = 0.0;
    }
}

pub const NOISE: NodeDescriptor = NodeDescriptor {
    id: "osc.noise",
    name: "Noise",
    category: Category::Oscillators,
    description: "White or pink noise source.",
    inputs: &[],
    outputs: &[PortDesc::new("out", SignalType::Audio)],
    params: &[
        ParamDesc::choice("color", &["White", "Pink"], 0),
        ParamDesc::linear("level", 0.0, 1.0, 0.5, ""),
    ],
    factory: |_| Box::new(Noise { rng: Rng::new(0x9e37_79b9), b: [0.0; 7] }),
};

pub struct Noise {
    rng: Rng,
    b: [f32; 7],
}

impl Processor for Noise {
    fn process(&mut self, ctx: &ProcessCtx<'_>, _: &[&[f32]], params: &[&[f32]], outputs: &mut [&mut [f32]]) {
        for i in 0..ctx.frames {
            let white = self.rng.bipolar();
            let v = if params[0][i] >= 0.5 {
                // Paul Kellet's refined pink noise filter.
                let b = &mut self.b;
                b[0] = 0.99886 * b[0] + white * 0.0555179;
                b[1] = 0.99332 * b[1] + white * 0.0750759;
                b[2] = 0.96900 * b[2] + white * 0.153_852;
                b[3] = 0.86650 * b[3] + white * 0.3104856;
                b[4] = 0.55000 * b[4] + white * 0.5329522;
                b[5] = -0.7616 * b[5] - white * 0.0168980;
                let pink = b[0] + b[1] + b[2] + b[3] + b[4] + b[5] + b[6] + white * 0.5362;
                b[6] = white * 0.115926;
                pink * 0.11
            } else {
                white
            };
            outputs[0][i] = v * params[1][i];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::testutil::*;

    #[test]
    fn vco_default_pitch_is_middle_c() {
        let out = render(&VCO, &[0.0, 0.0, 0.0], &[0.0], 4800, 10, 0);
        let f = freq(&out);
        assert!((f - 261.6).abs() < 2.0, "freq {f}");
    }

    #[test]
    fn vco_tracks_one_volt_per_octave() {
        let out = render(&VCO, &[1.0, 0.0, 0.0], &[0.0], 4800, 10, 0);
        assert!((freq(&out) - 523.25).abs() < 3.0);
        let out = render(&VCO, &[0.0], &[0.0, -1.0], 4800, 10, 0);
        assert!((freq(&out) - 130.8).abs() < 2.0, "octave param");
    }

    #[test]
    fn saw_is_bounded_and_level_scales() {
        let out = render(&VCO, &[2.0], &[2.0, 0.0, 0.0, 0.5, 0.0, 0.5], 512, 4, 0);
        assert!(peak(&out) <= 0.5 * 1.05);
        assert!(peak(&out) > 0.4);
    }

    #[test]
    fn poly_blep_is_zero_away_from_discontinuity() {
        assert_eq!(poly_blep(0.5, 0.01), 0.0);
        assert!(poly_blep(0.001, 0.01) < 0.0);
        assert!(poly_blep(0.999, 0.01) > 0.0);
    }

    #[test]
    fn noise_is_bipolar_and_not_constant() {
        let out = render(&NOISE, &[], &[0.0, 1.0], 1024, 1, 0);
        assert!(out.iter().any(|v| *v > 0.5) && out.iter().any(|v| *v < -0.5));
        let pink = render(&NOISE, &[], &[1.0, 1.0], 4096, 4, 0);
        assert!(rms(&pink) > 0.01 && peak(&pink) < 1.5);
    }
}
