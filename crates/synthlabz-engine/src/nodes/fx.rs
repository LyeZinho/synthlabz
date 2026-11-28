//! Effects.

use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const DRIVE: NodeDescriptor = NodeDescriptor {
    id: "fx.drive",
    name: "Drive",
    category: Category::Effects,
    description: "Soft-clipping saturation.",
    inputs: &[PortDesc::new("in", SignalType::Audio)],
    outputs: &[PortDesc::new("out", SignalType::Audio)],
    params: &[
        ParamDesc::exp("drive", 1.0, 50.0, 4.0, "x"),
        ParamDesc::linear("mix", 0.0, 1.0, 1.0, ""),
        ParamDesc::linear("output", 0.0, 1.0, 0.7, ""),
    ],
    factory: |_| Box::new(Drive),
};

pub struct Drive;

impl Processor for Drive {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            let x = inputs[0][i];
            let wet = (x * params[0][i]).tanh();
            let mix = params[1][i];
            outputs[0][i] = (x + (wet - x) * mix) * params[2][i];
        }
    }
}

const MAX_DELAY_SECONDS: f32 = 2.0;

pub const DELAY: NodeDescriptor = NodeDescriptor {
    id: "fx.delay",
    name: "Delay",
    category: Category::Effects,
    description: "Feedback delay with damping, up to 2 seconds.",
    inputs: &[PortDesc::new("in", SignalType::Audio)],
    outputs: &[PortDesc::new("out", SignalType::Audio)],
    params: &[
        ParamDesc::exp("time", 0.001, MAX_DELAY_SECONDS, 0.35, "s"),
        ParamDesc::linear("feedback", 0.0, 0.95, 0.4, ""),
        ParamDesc::exp("tone", 500.0, 20_000.0, 6_000.0, "Hz"),
        ParamDesc::linear("mix", 0.0, 1.0, 0.3, ""),
    ],
    factory: |sr| Box::new(Delay::new(sr)),
};

pub struct Delay {
    sr: f32,
    /// Allocated once by the factory (UI thread).
    buf: Box<[f32]>,
    write: usize,
    damp: f32,
}

impl Delay {
    pub fn new(sr: f32) -> Self {
        let len = (MAX_DELAY_SECONDS * sr) as usize + 4;
        Self { sr, buf: vec![0.0; len].into_boxed_slice(), write: 0, damp: 0.0 }
    }
}

impl Processor for Delay {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        let len = self.buf.len();
        for i in 0..ctx.frames {
            let delay = (params[0][i] * self.sr).clamp(1.0, (len - 3) as f32);
            let read = self.write as f32 + len as f32 - delay;
            let idx = read as usize;
            let frac = read - idx as f32;
            let a = self.buf[idx % len];
            let b = self.buf[(idx + 1) % len];
            let delayed = a + (b - a) * frac;

            let coef = 1.0 - (-std::f32::consts::TAU * params[2][i] / self.sr).exp();
            self.damp += (delayed - self.damp) * coef;

            let x = inputs[0][i];
            let fb = (x + self.damp * params[1][i]).clamp(-4.0, 4.0);
            self.buf[self.write] = fb;
            self.write = (self.write + 1) % len;
            let mix = params[3][i];
            outputs[0][i] = x * (1.0 - mix) + delayed * mix;
        }
        if self.damp.abs() < 1e-20 {
            self.damp = 0.0;
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.damp = 0.0;
    }
}

pub const REVERB: NodeDescriptor = NodeDescriptor {
    id: "fx.reverb",
    name: "Reverb",
    category: Category::Effects,
    description: "Stereo Schroeder/Moorer (Freeverb-style) reverb. Mono in, stereo out.",
    inputs: &[PortDesc::new("in", SignalType::Audio)],
    outputs: &[PortDesc::new("left", SignalType::Audio), PortDesc::new("right", SignalType::Audio)],
    params: &[
        ParamDesc::linear("size", 0.0, 1.0, 0.7, ""),
        ParamDesc::linear("damping", 0.0, 1.0, 0.4, ""),
        ParamDesc::linear("width", 0.0, 1.0, 1.0, ""),
        ParamDesc::linear("mix", 0.0, 1.0, 0.3, ""),
    ],
    factory: |sr| Box::new(Reverb::new(sr)),
};

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;

struct Comb {
    buf: Box<[f32]>,
    pos: usize,
    store: f32,
}

impl Comb {
    fn new(len: usize) -> Self {
        Self { buf: vec![0.0; len.max(1)].into_boxed_slice(), pos: 0, store: 0.0 }
    }

    #[inline]
    fn tick(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let out = self.buf[self.pos];
        self.store = out * (1.0 - damp) + self.store * damp;
        self.buf[self.pos] = x + self.store * feedback;
        self.pos = (self.pos + 1) % self.buf.len();
        out
    }
}

struct Allpass {
    buf: Box<[f32]>,
    pos: usize,
}

impl Allpass {
    fn new(len: usize) -> Self {
        Self { buf: vec![0.0; len.max(1)].into_boxed_slice(), pos: 0 }
    }

    #[inline]
    fn tick(&mut self, x: f32) -> f32 {
        let b = self.buf[self.pos];
        self.buf[self.pos] = x + b * 0.5;
        self.pos = (self.pos + 1) % self.buf.len();
        b - x
    }
}

pub struct Reverb {
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
}

impl Reverb {
    pub fn new(sr: f32) -> Self {
        let scale = sr / 44_100.0;
        let make = |spread: usize| {
            (
                COMBS.iter().map(|l| Comb::new(((l + spread) as f32 * scale) as usize)).collect(),
                ALLPASSES.iter().map(|l| Allpass::new(((l + spread) as f32 * scale) as usize)).collect(),
            )
        };
        let (cl, al) = make(0);
        let (cr, ar) = make(STEREO_SPREAD);
        Self { combs: [cl, cr], allpasses: [al, ar] }
    }
}

impl Processor for Reverb {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            let x = inputs[0][i] * 0.015;
            let feedback = 0.7 + 0.28 * params[0][i];
            let damp = params[1][i] * 0.4;
            let mut wet = [0.0f32; 2];
            for (ch, w) in wet.iter_mut().enumerate() {
                let mut acc = 0.0;
                for c in self.combs[ch].iter_mut() {
                    acc += c.tick(x, feedback, damp);
                }
                for a in self.allpasses[ch].iter_mut() {
                    acc = a.tick(acc);
                }
                *w = acc;
            }
            let width = params[2][i];
            let wet1 = width * 0.5 + 0.5;
            let wet2 = (1.0 - width) * 0.5;
            let mix = params[3][i];
            let dry = inputs[0][i] * (1.0 - mix);
            outputs[0][i] = dry + (wet[0] * wet1 + wet[1] * wet2) * mix * 3.0;
            outputs[1][i] = dry + (wet[1] * wet1 + wet[0] * wet2) * mix * 3.0;
        }
    }

    fn reset(&mut self) {
        for side in self.combs.iter_mut() {
            for c in side {
                c.buf.fill(0.0);
                c.store = 0.0;
            }
        }
        for side in self.allpasses.iter_mut() {
            for a in side {
                a.buf.fill(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::testutil::*;

    #[test]
    fn drive_saturates_to_output_level() {
        let out = render(&DRIVE, &[10.0], &[50.0, 1.0, 0.5], 64, 1, 0);
        assert!(out.iter().all(|v| (*v - 0.5).abs() < 1e-3));
    }

    #[test]
    fn delay_echoes_an_impulse_after_delay_time() {
        let mut d = (DELAY.factory)(SR);
        let mut first = true;
        let out = render_with(
            d.as_mut(),
            &DELAY,
            |_| vec![if std::mem::replace(&mut first, false) { 1.0 } else { 0.0 }],
            &[0.01, 0.0, 20_000.0, 1.0],
            480,
            2,
            0,
            &[],
            Default::default(),
        );
        // First block contains a constant 1.0 input; the echo appears 480 samples later.
        assert!(out[..479].iter().all(|v| v.abs() < 1e-6));
        assert!(out[480..].iter().any(|v| *v > 0.5));
    }

    #[test]
    fn reverb_tail_decays_and_is_stereo() {
        let mut r = (REVERB.factory)(SR);
        let mut n = 0;
        let l = render_with(
            r.as_mut(),
            &REVERB,
            |_| {
                n += 1;
                vec![if n == 1 { 1.0 } else { 0.0 }]
            },
            &[0.5, 0.5, 1.0, 1.0],
            512,
            400,
            0,
            &[],
            Default::default(),
        );
        let early = rms(&l[4096..16384]);
        let late = rms(&l[l.len() - 8192..]);
        assert!(early > 0.0 && late < early * 0.1, "early {early} late {late}");
    }
}
