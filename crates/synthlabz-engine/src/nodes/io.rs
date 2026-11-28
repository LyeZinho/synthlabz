//! I/O nodes.

use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const OUTPUT: NodeDescriptor = NodeDescriptor {
    id: super::OUTPUT_KIND,
    name: "Output",
    category: Category::Routing,
    description: "Sends a stereo signal to a mixer channel. Patch only `left` for mono.",
    inputs: &[PortDesc::new("left", SignalType::Audio), PortDesc::new("right", SignalType::Audio)],
    outputs: &[],
    params: &[ParamDesc::stepped("channel", 1.0, crate::MIXER_CHANNELS as f32, 1.0)],
    factory: |_| Box::new(Output),
};

/// Never executed: the compiler turns Output nodes into mixer taps.
pub struct Output;

impl Processor for Output {
    fn process(&mut self, _: &ProcessCtx<'_>, _: &[&[f32]], _: &[&[f32]], _: &mut [&mut [f32]]) {}
}
