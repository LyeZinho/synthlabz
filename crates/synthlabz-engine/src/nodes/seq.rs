//! Transport-synced sequencing nodes.

use super::Edge;
use crate::processor::{ProcessCtx, Processor};
use crate::types::{Category, NodeDescriptor, ParamDesc, PortDesc, SignalType};

pub const DIVISIONS: &[&str] = &["1/1", "1/2", "1/4", "1/8", "1/16", "1/32"];
const DIVISION_BEATS: [f64; 6] = [4.0, 2.0, 1.0, 0.5, 0.25, 0.125];

pub const TRACK_KIND: &str = "seq.track";

/// Notes of one sequencer track. Its processor does nothing: the engine routes
/// the track's events to whatever this node is cabled into.
pub const TRACK: NodeDescriptor = NodeDescriptor {
    id: TRACK_KIND,
    name: "Track In",
    category: Category::Midi,
    description: "Notes and controllers of one sequencer track (pick the track number). Cable it into an \
                  instrument's MIDI input.",
    inputs: &[],
    outputs: &[PortDesc::new("midi", SignalType::Midi)],
    params: &[ParamDesc::stepped("track", 1.0, crate::song::MAX_TRACKS as f32, 1.0)],
    factory: |_| Box::new(super::container::Silent),
};

pub const CLOCK: NodeDescriptor = NodeDescriptor {
    id: "seq.clock",
    name: "Clock",
    category: Category::Utilities,
    description: "Gate pulses locked to the transport tempo. Silent while stopped.",
    inputs: &[],
    outputs: &[PortDesc::new("gate", SignalType::Gate)],
    params: &[ParamDesc::choice("division", DIVISIONS, 2), ParamDesc::linear("length", 0.05, 0.95, 0.5, "")],
    factory: |_| Box::new(Clock),
};

pub struct Clock;

impl Processor for Clock {
    fn process(&mut self, ctx: &ProcessCtx<'_>, _: &[&[f32]], params: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let t = ctx.transport;
        if !t.playing {
            outputs[0][..ctx.frames].fill(0.0);
            return;
        }
        for i in 0..ctx.frames {
            let div = DIVISION_BEATS[(params[0][i] as usize).min(DIVISION_BEATS.len() - 1)];
            let beat = t.beat + t.beats_per_frame * i as f64;
            let phase = (beat / div).fract() as f32;
            outputs[0][i] = if phase < params[1][i] { 1.0 } else { 0.0 };
        }
    }
}

pub const STEPS: NodeDescriptor = NodeDescriptor {
    id: "seq.steps",
    name: "Step Sequencer",
    category: Category::Utilities,
    description: "8-step pitch sequencer. Advances on each rising clock edge.",
    inputs: &[PortDesc::new("clock", SignalType::Gate), PortDesc::new("reset", SignalType::Gate)],
    outputs: &[PortDesc::new("pitch", SignalType::Cv), PortDesc::new("gate", SignalType::Gate)],
    params: &[
        ParamDesc::stepped("step 1", -24.0, 24.0, 0.0),
        ParamDesc::stepped("step 2", -24.0, 24.0, 0.0),
        ParamDesc::stepped("step 3", -24.0, 24.0, 7.0),
        ParamDesc::stepped("step 4", -24.0, 24.0, 0.0),
        ParamDesc::stepped("step 5", -24.0, 24.0, 12.0),
        ParamDesc::stepped("step 6", -24.0, 24.0, 0.0),
        ParamDesc::stepped("step 7", -24.0, 24.0, 3.0),
        ParamDesc::stepped("step 8", -24.0, 24.0, 5.0),
        ParamDesc::stepped("length", 1.0, 8.0, 8.0),
    ],
    factory: |_| Box::new(Steps { step: NOT_STARTED, clock: Edge::default(), reset: Edge::default() }),
};

/// Sentinel: the next clock edge plays step 1.
const NOT_STARTED: usize = usize::MAX;

pub struct Steps {
    step: usize,
    clock: Edge,
    reset: Edge,
}

impl Processor for Steps {
    fn process(
        &mut self,
        ctx: &ProcessCtx<'_>,
        inputs: &[&[f32]],
        params: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) {
        for i in 0..ctx.frames {
            let len = (params[8][i] as usize).clamp(1, 8);
            if self.reset.rising(inputs[1][i]) {
                self.step = NOT_STARTED;
            }
            if self.clock.rising(inputs[0][i]) {
                self.step = if self.step >= len { 0 } else { (self.step + 1) % len };
            }
            let current = if self.step == NOT_STARTED { 0 } else { self.step.min(len - 1) };
            outputs[0][i] = params[current][i] / 12.0;
            outputs[1][i] = inputs[0][i];
        }
    }

    fn reset(&mut self) {
        self.step = NOT_STARTED;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::testutil::*;
    use crate::processor::TransportInfo;

    #[test]
    fn clock_is_silent_when_stopped_and_pulses_when_playing() {
        assert!(render(&CLOCK, &[], &[2.0, 0.5], 64, 1, 0).iter().all(|v| *v == 0.0));
        let mut c = (CLOCK.factory)(SR);
        // 120 bpm, quarter notes → one pulse every 24000 frames.
        let t = TransportInfo { playing: true, bpm: 120.0, beat: 0.0, beats_per_frame: 2.0 / SR as f64 };
        let out = render_with(c.as_mut(), &CLOCK, |_| vec![], &[2.0, 0.5], 48_000, 1, 0, &[], t);
        let rising = out.windows(2).filter(|w| w[0] < 0.5 && w[1] >= 0.5).count();
        assert_eq!(rising, 1, "pulse at frame 0 plus one at 24000");
        assert_eq!(out[0], 1.0);
        assert_eq!(out[12_001], 0.0);
    }

    #[test]
    fn sequencer_advances_on_clock_edges() {
        let mut s = (STEPS.factory)(SR);
        let params = [0.0, 12.0, 24.0, 0.0, 0.0, 0.0, 0.0, 0.0, 3.0];
        let mut pitches = Vec::new();
        for _ in 0..4 {
            let hi =
                render_with(s.as_mut(), &STEPS, |_| vec![1.0], &params, 4, 1, 0, &[], Default::default());
            pitches.push(hi[0]);
            render_with(s.as_mut(), &STEPS, |_| vec![0.0], &params, 4, 1, 0, &[], Default::default());
        }
        assert_eq!(pitches, vec![0.0, 1.0, 2.0, 0.0], "length 3 wraps");
    }
}
