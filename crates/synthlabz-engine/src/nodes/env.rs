//! Envelopes.

use super::Edge;
use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const ADSR: NodeDescriptor = NodeDescriptor {
    id: "env.adsr",
    name: "ADSR",
    category: Category::Envelopes,
    description: "Attack / Decay / Sustain / Release envelope. A rising `retrig` restarts the attack while the gate is held.",
    inputs: &[PortDesc::new("gate", SignalType::Gate), PortDesc::new("retrig", SignalType::Gate)],
    outputs: &[PortDesc::new("env", SignalType::Cv)],
    params: &[
        ParamDesc::exp("attack", 0.001, 10.0, 0.005, "s"),
        ParamDesc::exp("decay", 0.001, 10.0, 0.25, "s"),
        ParamDesc::linear("sustain", 0.0, 1.0, 0.6, ""),
        ParamDesc::exp("release", 0.001, 20.0, 0.4, "s"),
    ],
    factory: |sr| Box::new(Adsr::new(sr)),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

pub struct Adsr {
    sr: f32,
    stage: Stage,
    value: f32,
    gate: Edge,
    retrig: Edge,
}

impl Adsr {
    pub fn new(sr: f32) -> Self {
        Self { sr, stage: Stage::Idle, value: 0.0, gate: Edge::default(), retrig: Edge::default() }
    }

    /// Per-sample coefficient reaching −60 dB of the distance after `seconds`.
    #[inline]
    fn coef(&self, seconds: f32) -> f32 {
        (-6.907_755 / (seconds.max(1e-4) * self.sr)).exp()
    }
}

/// Shape of the envelope for UI previews: samples `points` values over a note held
/// for `hold` seconds, normalised in time.
pub fn preview(params: &[f32], hold: f32, points: usize) -> Vec<f32> {
    let sr = 2000.0;
    let mut env = Adsr::new(sr);
    let total = params[0] + params[1] + hold + params[3];
    let frames = (total * sr).ceil().max(1.0) as usize;
    let gate_off = ((params[0] + params[1] + hold) * sr) as usize;
    let mut out = Vec::with_capacity(points);
    let step = frames as f32 / points as f32;
    let mut next = 0.0;
    for i in 0..frames {
        let gate = if i < gate_off { 1.0 } else { 0.0 };
        let v = env.tick(gate, 0.0, params[0], params[1], params[2], params[3]);
        if i as f32 >= next && out.len() < points {
            out.push(v);
            next += step;
        }
    }
    out.resize(points, 0.0);
    out
}

impl Adsr {
    #[inline]
    fn tick(&mut self, gate: f32, retrig: f32, a: f32, d: f32, s: f32, r: f32) -> f32 {
        let rose = self.gate.rising(gate);
        let re = self.retrig.rising(retrig);
        if rose || (re && self.gate.is_high()) {
            self.stage = Stage::Attack;
        } else if !self.gate.is_high() && matches!(self.stage, Stage::Attack | Stage::Decay | Stage::Sustain)
        {
            self.stage = Stage::Release;
        }
        match self.stage {
            Stage::Idle => self.value = 0.0,
            Stage::Attack => {
                self.value += 1.0 / (a.max(1e-4) * self.sr);
                if self.value >= 1.0 {
                    self.value = 1.0;
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => {
                let c = self.coef(d);
                self.value = s + (self.value - s) * c;
                if (self.value - s).abs() < 1e-4 {
                    self.value = s;
                    self.stage = Stage::Sustain;
                }
            }
            Stage::Sustain => self.value = s,
            Stage::Release => {
                self.value *= self.coef(r);
                if self.value < 1e-4 {
                    self.value = 0.0;
                    self.stage = Stage::Idle;
                }
            }
        }
        self.value
    }
}

impl Processor for Adsr {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            outputs[0][i] =
                self.tick(inputs[0][i], inputs[1][i], params[0][i], params[1][i], params[2][i], params[3][i]);
        }
    }

    fn reset(&mut self) {
        self.stage = Stage::Idle;
        self.value = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::testutil::*;

    #[test]
    fn full_cycle() {
        let mut env = Adsr::new(SR);
        let p = [0.01, 0.1, 0.5, 0.1];
        let gate_on = |n: usize, g: f32, env: &mut Adsr| -> Vec<f32> {
            (0..n).map(|_| env.tick(g, 0.0, p[0], p[1], p[2], p[3])).collect()
        };
        let attack = gate_on(480, 1.0, &mut env);
        assert!((attack[479] - 1.0).abs() < 0.01, "peak after attack: {}", attack[479]);
        let sustain = gate_on(48_000, 1.0, &mut env);
        assert!((sustain.last().unwrap() - 0.5).abs() < 1e-3);
        let release = gate_on(48_000, 0.0, &mut env);
        assert_eq!(*release.last().unwrap(), 0.0);
        assert!(release.windows(2).all(|w| w[1] <= w[0]));
    }

    #[test]
    fn retrigger_restarts_attack_only_while_gate_held() {
        let mut env = Adsr::new(SR);
        for _ in 0..48_000 {
            env.tick(1.0, 0.0, 0.01, 0.01, 0.2, 0.5);
        }
        assert!((env.value - 0.2).abs() < 1e-3);
        env.tick(1.0, 1.0, 0.01, 0.01, 0.2, 0.5);
        assert_eq!(env.stage, Stage::Attack);
    }

    #[test]
    fn preview_has_requested_length_and_peaks_at_one() {
        let p = preview(&[0.1, 0.2, 0.5, 0.3], 0.3, 64);
        assert_eq!(p.len(), 64);
        let max = p.iter().copied().fold(0.0, f32::max);
        assert!(max > 0.95);
    }
}
