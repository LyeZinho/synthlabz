//! Built-in node library.

pub mod container;
pub mod env;
mod filter;
mod fx;
mod io;
mod midi;
mod modulation;
mod osc;
mod seq;
mod util;

use crate::types::NodeDescriptor;

/// Descriptor id of the mixer output node (handled specially by the compiler).
pub const OUTPUT_KIND: &str = "io.output";
pub use container::{CONTAINER_KIND, INPUTS_KIND, SUB_OUTPUT_KIND, VOICE_KIND};
pub use seq::TRACK_KIND;

/// How changing a parameter affects the running patch beyond a value update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restructure {
    /// Routing changes: recompile the plan (output channel, sequencer track).
    Plan,
    /// The processor must be rebuilt (container voice count).
    Instance,
}

/// Parameters whose change restructures the patch. They are not MIDI-learnable.
pub fn restructures(kind: &str, param: usize) -> Option<Restructure> {
    const TABLE: &[(&str, Option<usize>, Restructure)] = &[
        (OUTPUT_KIND, None, Restructure::Plan),
        (TRACK_KIND, Some(0), Restructure::Plan),
        (CONTAINER_KIND, Some(container::PARAM_VOICES), Restructure::Instance),
    ];
    TABLE.iter().find(|(k, p, _)| *k == kind && p.is_none_or(|p| p == param)).map(|(_, _, r)| *r)
}

/// Whether a node type may be placed at the top level (`inside == false`) or
/// inside a container (`inside == true`).
pub fn allowed(kind: &str, inside: bool) -> bool {
    let sub_only = matches!(kind, VOICE_KIND | INPUTS_KIND | SUB_OUTPUT_KIND);
    let root_only = matches!(kind, CONTAINER_KIND | OUTPUT_KIND | "midi.in" | TRACK_KIND);
    if inside { !root_only } else { !sub_only }
}

static REGISTRY: &[NodeDescriptor] = &[
    osc::VCO,
    osc::NOISE,
    filter::SVF,
    env::ADSR,
    modulation::LFO,
    modulation::SAMPLE_HOLD,
    modulation::SLEW,
    fx::DRIVE,
    fx::DELAY,
    fx::REVERB,
    util::VCA,
    util::MIXER4,
    util::CONSTANT,
    util::ATTENUVERTER,
    midi::MIDI_IN,
    midi::MIDI_CV,
    seq::TRACK,
    seq::CLOCK,
    seq::STEPS,
    io::OUTPUT,
    container::CONTAINER,
    container::VOICE,
    container::INPUTS,
    container::SUB_OUTPUT,
];

/// Every node type available in the library drawer.
pub fn registry() -> &'static [NodeDescriptor] {
    REGISTRY
}

/// Looks up a node type by id.
pub fn find(id: &str) -> Option<&'static NodeDescriptor> {
    REGISTRY.iter().find(|d| d.id == id)
}

/// Rising-edge detector for gate/trigger inputs (threshold 0.5).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Edge {
    high: bool,
}

impl Edge {
    #[inline]
    pub fn rising(&mut self, v: f32) -> bool {
        let high = v >= 0.5;
        let rose = high && !self.high;
        self.high = high;
        rose
    }

    #[inline]
    pub fn is_high(&self) -> bool {
        self.high
    }
}

/// Tiny xorshift PRNG, allocation free and deterministic.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(seed.max(1))
    }

    /// Uniform in -1..1.
    #[inline]
    pub fn bipolar(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

#[cfg(test)]
pub mod testutil {
    use crate::event::TimedEvent;
    use crate::processor::{ProcessCtx, Processor, TransportInfo};
    use crate::types::NodeDescriptor;

    pub const SR: f32 = 48_000.0;

    /// Renders `blocks` blocks of `frames` with constant inputs/params and returns
    /// the concatenated output of port `port`.
    pub fn render(
        desc: &NodeDescriptor,
        inputs: &[f32],
        params: &[f32],
        frames: usize,
        blocks: usize,
        port: usize,
    ) -> Vec<f32> {
        let mut p = (desc.factory)(SR);
        render_with(
            p.as_mut(),
            desc,
            |_| inputs.to_vec(),
            params,
            frames,
            blocks,
            port,
            &[],
            TransportInfo::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_with(
        p: &mut dyn Processor,
        desc: &NodeDescriptor,
        mut inputs_at: impl FnMut(usize) -> Vec<f32>,
        params: &[f32],
        frames: usize,
        blocks: usize,
        port: usize,
        events: &[TimedEvent],
        transport: TransportInfo,
    ) -> Vec<f32> {
        let mut out = Vec::new();
        let param_bufs: Vec<Vec<f32>> = desc
            .params
            .iter()
            .enumerate()
            .map(|(i, d)| vec![params.get(i).copied().unwrap_or(d.default); frames])
            .collect();
        for block in 0..blocks {
            let ins = inputs_at(block);
            let in_bufs: Vec<Vec<f32>> = desc
                .inputs
                .iter()
                .enumerate()
                .map(|(i, d)| vec![ins.get(i).copied().unwrap_or(d.default); frames])
                .collect();
            let mut out_bufs: Vec<Vec<f32>> = desc.outputs.iter().map(|_| vec![0.0; frames]).collect();
            let in_refs: Vec<&[f32]> = in_bufs.iter().map(|v| v.as_slice()).collect();
            let p_refs: Vec<&[f32]> = param_bufs.iter().map(|v| v.as_slice()).collect();
            let mut o_refs: Vec<&mut [f32]> = out_bufs.iter_mut().map(|v| v.as_mut_slice()).collect();
            let ctx = ProcessCtx {
                sample_rate: SR,
                frames,
                events: if block == 0 { events } else { &[] },
                transport,
            };
            p.process(&ctx, &in_refs, &p_refs, &mut o_refs);
            out.extend_from_slice(&out_bufs[port]);
        }
        out
    }

    pub fn peak(buf: &[f32]) -> f32 {
        buf.iter().fold(0.0f32, |m, v| m.max(v.abs()))
    }

    pub fn rms(buf: &[f32]) -> f32 {
        (buf.iter().map(|v| v * v).sum::<f32>() / buf.len() as f32).sqrt()
    }

    /// Counts upward zero crossings → frequency estimate.
    pub fn freq(buf: &[f32]) -> f32 {
        let crossings = buf.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        crossings as f32 * SR / buf.len() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn registry_ids_are_unique_and_well_formed() {
        let mut seen = HashSet::new();
        for d in registry() {
            assert!(seen.insert(d.id), "duplicate id {}", d.id);
            assert!(d.inputs.len() <= crate::MAX_PORTS);
            assert!(d.outputs.len() <= crate::MAX_PORTS);
            assert!(d.params.len() <= crate::MAX_PORTS);
            for p in d.params {
                assert!(p.min < p.max, "{}.{}", d.id, p.name);
                assert!((p.min..=p.max).contains(&p.default), "{}.{} default", d.id, p.name);
                if p.curve == crate::types::ParamCurve::Exponential {
                    assert!(p.min > 0.0, "{}.{} exp needs min>0", d.id, p.name);
                }
            }
        }
        assert!(find(OUTPUT_KIND).is_some());
    }

    /// Every node must stay finite for every extreme parameter combination.
    #[test]
    fn every_node_is_stable_at_parameter_extremes() {
        for d in registry() {
            for corner in 0..3 {
                let params: Vec<f32> = d
                    .params
                    .iter()
                    .map(|p| match corner {
                        0 => p.min,
                        1 => p.max,
                        _ => p.default,
                    })
                    .collect();
                let out_count = d.outputs.len();
                for port in 0..out_count {
                    let inputs: Vec<f32> = d.inputs.iter().map(|_| 1.0).collect();
                    let buf = testutil::render(d, &inputs, &params, 256, 8, port);
                    assert!(buf.iter().all(|v| v.is_finite()), "{} port {port} corner {corner}", d.id);
                }
            }
        }
    }
}
