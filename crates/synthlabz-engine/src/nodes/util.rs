//! Utility nodes.

use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const VCA: NodeDescriptor = NodeDescriptor {
    id: "util.vca",
    name: "VCA",
    category: Category::Utilities,
    description: "Multiplies the input by a CV (defaults to 1 when unpatched) and a gain.",
    inputs: &[PortDesc::new("in", SignalType::Audio), PortDesc::new("cv", SignalType::Cv).with_default(1.0)],
    outputs: &[PortDesc::new("out", SignalType::Audio)],
    params: &[ParamDesc::linear("gain", 0.0, 1.0, 1.0, "")],
    factory: |_| Box::new(Vca),
};

pub struct Vca;

impl Processor for Vca {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            outputs[0][i] = inputs[0][i] * inputs[1][i] * params[0][i];
        }
    }
}

pub const MIXER4: NodeDescriptor = NodeDescriptor {
    id: "util.mixer4",
    name: "Mixer 4",
    category: Category::Utilities,
    description: "Four-input mixer.",
    inputs: &[
        PortDesc::new("in 1", SignalType::Audio),
        PortDesc::new("in 2", SignalType::Audio),
        PortDesc::new("in 3", SignalType::Audio),
        PortDesc::new("in 4", SignalType::Audio),
    ],
    outputs: &[PortDesc::new("out", SignalType::Audio)],
    params: &[
        ParamDesc::linear("level 1", 0.0, 1.0, 0.8, ""),
        ParamDesc::linear("level 2", 0.0, 1.0, 0.8, ""),
        ParamDesc::linear("level 3", 0.0, 1.0, 0.8, ""),
        ParamDesc::linear("level 4", 0.0, 1.0, 0.8, ""),
    ],
    factory: |_| Box::new(Mixer4),
};

pub struct Mixer4;

impl Processor for Mixer4 {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            outputs[0][i] = (0..4).map(|k| inputs[k][i] * params[k][i]).sum();
        }
    }
}

pub const CONSTANT: NodeDescriptor = NodeDescriptor {
    id: "util.const",
    name: "Macro Knob",
    category: Category::Utilities,
    description: "Constant CV source. Map it with MIDI learn and patch it anywhere.",
    inputs: &[],
    outputs: &[PortDesc::new("out", SignalType::Cv)],
    params: &[ParamDesc::linear("value", -1.0, 1.0, 0.0, "")],
    factory: |_| Box::new(Constant),
};

pub struct Constant;

impl Processor for Constant {
    fn process(&mut self, ctx: &ProcessCtx<'_>, _: &[&[f32]], params: &[&[f32]], outputs: &mut [&mut [f32]]) {
        outputs[0][..ctx.frames].copy_from_slice(&params[0][..ctx.frames]);
    }
}

pub const ATTENUVERTER: NodeDescriptor = NodeDescriptor {
    id: "util.atten",
    name: "Attenuverter",
    category: Category::Utilities,
    description: "out = in × scale + offset.",
    inputs: &[PortDesc::new("in", SignalType::Cv)],
    outputs: &[PortDesc::new("out", SignalType::Cv)],
    params: &[
        ParamDesc::linear("scale", -2.0, 2.0, 1.0, ""),
        ParamDesc::linear("offset", -1.0, 1.0, 0.0, ""),
    ],
    factory: |_| Box::new(Attenuverter),
};

pub struct Attenuverter;

impl Processor for Attenuverter {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            outputs[0][i] = inputs[0][i] * params[0][i] + params[1][i];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::testutil::*;

    #[test]
    fn vca_multiplies() {
        let out = render(&VCA, &[0.5, 0.5], &[0.5], 8, 1, 0);
        assert!(out.iter().all(|v| (*v - 0.125).abs() < 1e-6));
    }

    #[test]
    fn mixer_sums_weighted_inputs() {
        let out = render(&MIXER4, &[1.0, 1.0, 1.0, 1.0], &[0.1, 0.2, 0.3, 0.4], 8, 1, 0);
        assert!(out.iter().all(|v| (*v - 1.0).abs() < 1e-6));
    }

    #[test]
    fn attenuverter_scales_and_offsets() {
        let out = render(&ATTENUVERTER, &[0.5], &[-2.0, 0.25], 4, 1, 0);
        assert!(out.iter().all(|v| (*v + 0.75).abs() < 1e-6));
    }
}
