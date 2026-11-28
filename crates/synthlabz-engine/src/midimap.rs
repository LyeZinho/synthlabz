//! MIDI Learn: bindings from controller sources (CC, pitch bend, channel
//! pressure) to any node parameter, including parameters inside containers.
//!
//! Bindings are edited on the UI thread ([`crate::Session`]) and compiled into
//! a flat [`BindingTable`] that the audio thread applies to every incoming
//! event — so learned controls respond with block accuracy even when the UI is
//! hidden or busy. The UI mirrors the same mapping into the graph so knobs move
//! on screen ([`crate::Session::mirror_midi`]).

use crate::event::MidiEvent;
use crate::graph::{Graph, Node, NodeId};
use crate::types::ParamDesc;
use serde::{Deserialize, Serialize};

/// Upper bound on simultaneously active bindings.
pub const MAX_BINDINGS: usize = 128;
/// `RtBinding::inner` value for top-level nodes.
pub(crate) const NO_INNER: u32 = u32::MAX;

/// A physical control on a MIDI controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MidiSource {
    Cc { channel: u8, controller: u8 },
    PitchBend { channel: u8 },
    Pressure { channel: u8 },
}

impl MidiSource {
    /// The source of `event` and its value normalised to 0..1, if it is a
    /// continuous controller.
    pub fn of(event: &MidiEvent) -> Option<(Self, f32)> {
        match *event {
            MidiEvent::ControlChange { channel, controller, value } => {
                Some((MidiSource::Cc { channel, controller }, value))
            }
            MidiEvent::PitchBend { channel, value } => {
                Some((MidiSource::PitchBend { channel }, (value + 1.0) * 0.5))
            }
            MidiEvent::Aftertouch { channel, value } => Some((MidiSource::Pressure { channel }, value)),
            _ => None,
        }
    }

    /// Short display name, e.g. `CC 74 · ch 1`.
    pub fn label(&self) -> String {
        match self {
            MidiSource::Cc { channel, controller } => format!("CC {controller} · ch {}", channel + 1),
            MidiSource::PitchBend { channel } => format!("Pitch bend · ch {}", channel + 1),
            MidiSource::Pressure { channel } => format!("Pressure · ch {}", channel + 1),
        }
    }
}

/// A parameter anywhere in the patch: `path` is the chain of container ids
/// (empty = top level). `kind` guards against recycled node ids.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ParamRef {
    pub path: Vec<NodeId>,
    pub node: NodeId,
    pub kind: String,
    pub param: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MidiBinding {
    pub source: MidiSource,
    pub target: ParamRef,
}

/// Whether parameter `param` of `node` may be driven by MIDI. Output nodes are
/// routed through the mixer and a container's voice count restructures the
/// patch, so neither is learnable.
pub fn learnable(node: &Node, param: usize) -> bool {
    let Some(desc) = node.descriptor() else { return false };
    param < desc.params.len() && crate::nodes::restructures(&node.kind, param).is_none()
}

/// Resolves `target` in `graph`: the node and its parameter descriptor.
pub fn resolve<'g>(graph: &'g Graph, target: &ParamRef) -> Option<(&'g Node, ParamDesc)> {
    let node = graph.scope(&target.path)?.nodes.get(&target.node)?;
    if node.kind != target.kind || !learnable(node, target.param as usize) {
        return None;
    }
    Some((node, node.descriptor()?.params[target.param as usize]))
}

/// One binding resolved to engine slots (opaque outside the engine).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtBinding {
    pub(crate) source: MidiSource,
    pub(crate) slot: u32,
    pub(crate) inner: u32,
    pub(crate) param: u16,
    pub(crate) desc: ParamDesc,
}

/// Immutable table handed to the audio thread.
pub type BindingTable = Box<[RtBinding]>;

/// Compiles the bindings that currently resolve in `graph` (at most
/// [`MAX_BINDINGS`]; containers do not nest, so paths have length 0 or 1).
pub(crate) fn compile(graph: &Graph, bindings: &[MidiBinding]) -> BindingTable {
    bindings
        .iter()
        .filter_map(|b| {
            let t = rt_target(graph, &b.target)?;
            Some(RtBinding { source: b.source, slot: t.slot, inner: t.inner, param: t.param, desc: t.desc })
        })
        .take(MAX_BINDINGS)
        .collect()
}

/// A parameter resolved to engine slots: shared by MIDI Learn and automation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RtTarget {
    pub(crate) slot: u32,
    pub(crate) inner: u32,
    pub(crate) param: u16,
    pub(crate) desc: ParamDesc,
}

/// Resolves `target` to engine slots, if it still exists in `graph`.
pub(crate) fn rt_target(graph: &Graph, target: &ParamRef) -> Option<RtTarget> {
    let (_, desc) = resolve(graph, target)?;
    let (slot, inner) = match target.path.as_slice() {
        [] => (target.node.0, NO_INNER),
        [container] => (container.0, target.node.0),
        _ => return None,
    };
    Some(RtTarget { slot, inner, param: target.param, desc })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cc(controller: u8, value: f32) -> MidiEvent {
        MidiEvent::ControlChange { channel: 0, controller, value }
    }

    #[test]
    fn sources_normalise_their_values() {
        assert_eq!(MidiSource::of(&cc(74, 0.5)), Some((MidiSource::Cc { channel: 0, controller: 74 }, 0.5)));
        let bend = MidiEvent::PitchBend { channel: 2, value: -1.0 };
        assert_eq!(MidiSource::of(&bend), Some((MidiSource::PitchBend { channel: 2 }, 0.0)));
        let at = MidiEvent::Aftertouch { channel: 0, value: 0.25 };
        assert_eq!(MidiSource::of(&at), Some((MidiSource::Pressure { channel: 0 }, 0.25)));
        assert_eq!(MidiSource::of(&MidiEvent::NoteOn { channel: 0, note: 60, velocity: 1.0 }), None);
        assert_eq!(MidiSource::Cc { channel: 0, controller: 74 }.label(), "CC 74 · ch 1");
    }

    #[test]
    fn learnable_excludes_outputs_and_voice_count() {
        let mut g = Graph::new();
        let vco = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let out = g.add_node("io.output", [0.0; 2]).unwrap();
        let poly = g.add_node("sys.container", [0.0; 2]).unwrap();
        assert!(learnable(&g.nodes[&vco], 0));
        assert!(!learnable(&g.nodes[&vco], 99));
        assert!(!learnable(&g.nodes[&out], 0));
        assert!(learnable(&g.nodes[&poly], 0), "macro 1");
        assert!(!learnable(&g.nodes[&poly], crate::nodes::container::PARAM_VOICES));
    }

    #[test]
    fn compile_resolves_top_level_and_container_targets() {
        let mut g = Graph::new();
        let vco = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let poly = g.add_node("sys.container", [0.0; 2]).unwrap();
        let inner = g.scope(&[poly]).unwrap();
        let (flt, _) = inner.nodes.iter().find(|(_, n)| n.kind == "flt.svf").unwrap();
        let src = MidiSource::Cc { channel: 0, controller: 1 };
        let bindings = vec![
            MidiBinding {
                source: src,
                target: ParamRef { path: vec![], node: vco, kind: "osc.vco".into(), param: 5 },
            },
            MidiBinding {
                source: src,
                target: ParamRef { path: vec![poly], node: *flt, kind: "flt.svf".into(), param: 1 },
            },
            // Stale: the id now holds a different kind.
            MidiBinding {
                source: src,
                target: ParamRef { path: vec![], node: vco, kind: "fx.delay".into(), param: 0 },
            },
        ];
        let table = compile(&g, &bindings);
        assert_eq!(table.len(), 2);
        assert_eq!((table[0].slot, table[0].inner, table[0].param), (vco.0, NO_INNER, 5));
        assert_eq!((table[1].slot, table[1].inner, table[1].param), (poly.0, flt.0, 1));
        assert_eq!(table[1].desc.name, "cutoff");
    }
}
