//! Filters.

use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const SVF: NodeDescriptor = NodeDescriptor {
    id: "flt.svf",
    name: "Multimode Filter",
    category: Category::Filters,
    description: "Zero-delay-feedback state-variable filter (LP / BP / HP / Notch). Modulate cutoff to sweep.",
    inputs: &[PortDesc::new("in", SignalType::Audio)],
    outputs: &[PortDesc::new("out", SignalType::Audio)],
    params: &[
        ParamDesc::choice("mode", &["Lowpass", "Bandpass", "Highpass", "Notch"], 0),
        ParamDesc::exp("cutoff", 20.0, 20_000.0, 1_200.0, "Hz"),
        ParamDesc::linear("resonance", 0.0, 1.0, 0.2, ""),
        ParamDesc::exp("drive", 1.0, 8.0, 1.0, "x"),
    ],
    factory: |sr| Box::new(Svf::new(sr)),
};

/// Andrew Simper's trapezoidal SVF.
pub struct Svf {
    sr: f32,
    ic1: f32,
    ic2: f32,
    last_fc: f32,
    last_res: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    k: f32,
}

impl Svf {
    pub fn new(sr: f32) -> Self {
        let mut s =
            Self { sr, ic1: 0.0, ic2: 0.0, last_fc: -1.0, last_res: -1.0, a1: 0.0, a2: 0.0, a3: 0.0, k: 0.0 };
        s.update(1000.0, 0.0);
        s
    }

    #[inline]
    fn update(&mut self, fc: f32, res: f32) {
        if fc == self.last_fc && res == self.last_res {
            return;
        }
        self.last_fc = fc;
        self.last_res = res;
        let fc = fc.clamp(10.0, self.sr * 0.49);
        let g = (std::f32::consts::PI * fc / self.sr).tan();
        self.k = 2.0 - 1.98 * res.clamp(0.0, 1.0);
        self.a1 = 1.0 / (1.0 + g * (g + self.k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
    }
}

impl Processor for Svf {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            self.update(params[1][i], params[2][i]);
            let drive = params[3][i];
            let v0 = if drive > 1.0 { (inputs[0][i] * drive).tanh() } else { inputs[0][i] };
            let v3 = v0 - self.ic2;
            let v1 = self.a1 * self.ic1 + self.a2 * v3;
            let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
            self.ic1 = 2.0 * v1 - self.ic1;
            self.ic2 = 2.0 * v2 - self.ic2;
            let high = v0 - self.k * v1 - v2;
            outputs[0][i] = match params[0][i] as u32 {
                0 => v2,
                1 => v1,
                2 => high,
                _ => v2 + high,
            };
        }
        // Flush denormals.
        if self.ic1.abs() < 1e-20 {
            self.ic1 = 0.0;
        }
        if self.ic2.abs() < 1e-20 {
            self.ic2 = 0.0;
        }
    }

    fn reset(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::osc::VCO;
    use crate::nodes::testutil::*;

    /// Feeds a sine of `hz` through the filter and returns output RMS.
    fn response(mode: f32, cutoff: f32, hz: f32) -> f32 {
        let pitch = (hz / 261.625_58).log2();
        let sine = render(&VCO, &[pitch], &[0.0, 0.0, 0.0, 0.5, 0.0, 1.0], 4800, 4, 0);
        let mut f = Svf::new(SR);
        let blocks: Vec<Vec<f32>> = sine.chunks(4800).map(|c| c.to_vec()).collect();
        let mut out = Vec::new();
        for b in &blocks {
            let p = [vec![mode; b.len()], vec![cutoff; b.len()], vec![0.0; b.len()], vec![1.0; b.len()]];
            let p_refs: Vec<&[f32]> = p.iter().map(|v| v.as_slice()).collect();
            let mut o = vec![0.0; b.len()];
            let ctx =
                ProcessCtx { sample_rate: SR, frames: b.len(), events: &[], transport: Default::default() };
            f.process(&ctx, &[b.as_slice()], &p_refs, &mut [o.as_mut_slice()]);
            out.extend(o);
        }
        rms(&out[4800..])
    }

    #[test]
    fn lowpass_attenuates_highs_and_passes_lows() {
        let low = response(0.0, 1000.0, 100.0);
        let high = response(0.0, 1000.0, 10_000.0);
        assert!(low > 0.6, "passband {low}");
        assert!(high < 0.02, "stopband {high}");
    }

    #[test]
    fn highpass_is_the_mirror() {
        assert!(response(2.0, 1000.0, 100.0) < 0.02);
        assert!(response(2.0, 1000.0, 10_000.0) > 0.6);
    }

    #[test]
    fn full_resonance_stays_stable() {
        let mut f = Svf::new(SR);
        let input = vec![1.0; 512];
        let mut o = vec![0.0; 512];
        let p = [vec![0.0; 512], vec![5000.0; 512], vec![1.0; 512], vec![8.0; 512]];
        let p_refs: Vec<&[f32]> = p.iter().map(|v| v.as_slice()).collect();
        let ctx = ProcessCtx { sample_rate: SR, frames: 512, events: &[], transport: Default::default() };
        for _ in 0..200 {
            f.process(&ctx, &[input.as_slice()], &p_refs, &mut [o.as_mut_slice()]);
        }
        assert!(o.iter().all(|v| v.is_finite() && v.abs() < 100.0));
    }
}
