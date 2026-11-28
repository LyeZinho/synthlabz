//! Editable patch model (UI side). Serialisable; never touched by the audio thread.

use crate::MAX_NODES;
use crate::nodes;
use crate::types::{NodeDescriptor, SignalType};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Node identifier. Doubles as the node's slot index inside the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NodeId(pub u32);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// Descriptor id, e.g. `"osc.vco"`.
    pub kind: String,
    /// Canvas position (world coordinates).
    pub pos: [f32; 2],
    /// Plain parameter values, one per descriptor parameter.
    pub params: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Inner patch of a container node (poly voice / sub-patch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subgraph: Option<Box<Graph>>,
    /// Named macros of a container node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub macros: Vec<crate::macros::MacroDef>,
}

impl Node {
    pub fn is_container(&self) -> bool {
        self.kind == nodes::CONTAINER_KIND
    }

    pub fn descriptor(&self) -> Option<&'static NodeDescriptor> {
        nodes::find(&self.kind)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OutPort {
    pub node: NodeId,
    pub port: u16,
}

/// What a cable plugs into: a regular input port or a parameter's modulation input
/// ("modulate anything").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum InTarget {
    Port(u16),
    Param(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct InPort {
    pub node: NodeId,
    pub target: InTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Cable {
    pub from: OutPort,
    pub to: InPort,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum GraphError {
    #[error("unknown node type `{0}`")]
    UnknownKind(String),
    #[error("node {0:?} does not exist")]
    NoSuchNode(NodeId),
    #[error("port does not exist")]
    NoSuchPort,
    #[error("cannot connect {from:?} output to {to:?} input")]
    IncompatibleTypes { from: SignalType, to: SignalType },
    #[error("cable already exists")]
    DuplicateCable,
    #[error("patch is full ({MAX_NODES} nodes)")]
    Full,
    #[error("`{0}` cannot be placed here")]
    NotAllowedHere(String),
    #[error("{0}")]
    Invalid(String),
}

/// The patch: nodes plus cables.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Graph {
    pub nodes: BTreeMap<NodeId, Node>,
    pub cables: Vec<Cable>,
}

impl Graph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a node of type `kind` with default parameters at `pos`.
    pub fn add_node(&mut self, kind: &str, pos: [f32; 2]) -> Result<NodeId, GraphError> {
        let desc = nodes::find(kind).ok_or_else(|| GraphError::UnknownKind(kind.to_string()))?;
        let id = self.free_id().ok_or(GraphError::Full)?;
        let subgraph =
            (desc.id == nodes::CONTAINER_KIND).then(|| Box::new(nodes::container::default_subgraph()));
        self.nodes.insert(
            id,
            Node {
                kind: desc.id.to_string(),
                pos,
                params: desc.default_params(),
                label: None,
                subgraph,
                macros: Vec::new(),
            },
        );
        Ok(id)
    }

    /// Smallest unused id, so slots are recycled and stay below `MAX_NODES`.
    fn free_id(&self) -> Option<NodeId> {
        let mut expected = 0u32;
        for id in self.nodes.keys() {
            if id.0 != expected {
                break;
            }
            expected += 1;
        }
        ((expected as usize) < MAX_NODES).then_some(NodeId(expected))
    }

    /// Removes a node and every cable attached to it.
    pub fn remove_node(&mut self, id: NodeId) -> Option<Node> {
        let node = self.nodes.remove(&id)?;
        self.cables.retain(|c| c.from.node != id && c.to.node != id);
        Some(node)
    }

    fn output_type(&self, port: OutPort) -> Result<SignalType, GraphError> {
        let desc = self.descriptor(port.node)?;
        desc.outputs.get(port.port as usize).map(|p| p.ty).ok_or(GraphError::NoSuchPort)
    }

    fn input_type(&self, port: InPort) -> Result<SignalType, GraphError> {
        let desc = self.descriptor(port.node)?;
        match port.target {
            InTarget::Port(i) => desc.inputs.get(i as usize).map(|p| p.ty).ok_or(GraphError::NoSuchPort),
            InTarget::Param(i) => {
                desc.params.get(i as usize).map(|_| SignalType::Cv).ok_or(GraphError::NoSuchPort)
            }
        }
    }

    pub fn descriptor(&self, id: NodeId) -> Result<&'static NodeDescriptor, GraphError> {
        let node = self.nodes.get(&id).ok_or(GraphError::NoSuchNode(id))?;
        node.descriptor().ok_or_else(|| GraphError::UnknownKind(node.kind.clone()))
    }

    /// Checks whether a cable could be created, without creating it.
    pub fn can_connect(&self, from: OutPort, to: InPort) -> Result<(), GraphError> {
        let ft = self.output_type(from)?;
        let tt = self.input_type(to)?;
        if !ft.connects_to(tt) {
            return Err(GraphError::IncompatibleTypes { from: ft, to: tt });
        }
        if self.cables.contains(&Cable { from, to }) {
            return Err(GraphError::DuplicateCable);
        }
        Ok(())
    }

    /// Adds a cable. Multiple cables into the same input are summed. Cycles are
    /// allowed; the compiler resolves them with a one-block delay.
    pub fn connect(&mut self, from: OutPort, to: InPort) -> Result<(), GraphError> {
        self.can_connect(from, to)?;
        self.cables.push(Cable { from, to });
        Ok(())
    }

    pub fn disconnect(&mut self, cable: Cable) -> bool {
        let before = self.cables.len();
        self.cables.retain(|c| *c != cable);
        before != self.cables.len()
    }

    /// Sets a parameter (clamped to its range). Returns the stored value.
    pub fn set_param(&mut self, id: NodeId, param: usize, value: f32) -> Result<f32, GraphError> {
        let desc = self.descriptor(id)?;
        let pdesc = desc.params.get(param).ok_or(GraphError::NoSuchPort)?;
        let v = pdesc.clamp(value);
        let node = self.nodes.get_mut(&id).ok_or(GraphError::NoSuchNode(id))?;
        node.params[param] = v;
        Ok(v)
    }

    /// Copies every node and cable of `other` into this graph, offset by `delta`.
    /// Returns the new ids in `other`'s id order.
    pub fn merge(&mut self, other: &Graph, delta: [f32; 2]) -> Result<Vec<NodeId>, GraphError> {
        let mut map = BTreeMap::new();
        for (id, node) in &other.nodes {
            let new = self.add_node(&node.kind, [node.pos[0] + delta[0], node.pos[1] + delta[1]])?;
            let n = self.nodes.get_mut(&new).expect("just added");
            n.params.clone_from(&node.params);
            n.label.clone_from(&node.label);
            n.subgraph.clone_from(&node.subgraph);
            n.macros.clone_from(&node.macros);
            map.insert(*id, new);
        }
        for c in &other.cables {
            if let (Some(&from), Some(&to)) = (map.get(&c.from.node), map.get(&c.to.node)) {
                self.connect(
                    OutPort { node: from, port: c.from.port },
                    InPort { node: to, target: c.to.target },
                )?;
            }
        }
        Ok(map.into_values().collect())
    }

    /// The graph nested at `path` (a chain of container node ids), if any.
    pub fn scope(&self, path: &[NodeId]) -> Option<&Graph> {
        match path.split_first() {
            None => Some(self),
            Some((id, rest)) => self.nodes.get(id)?.subgraph.as_deref()?.scope(rest),
        }
    }

    pub fn scope_mut(&mut self, path: &[NodeId]) -> Option<&mut Graph> {
        match path.split_first() {
            None => Some(self),
            Some((id, rest)) => self.nodes.get_mut(id)?.subgraph.as_deref_mut()?.scope_mut(rest),
        }
    }

    /// Bounding box of all nodes' positions (min, max), if any.
    pub fn bounds(&self) -> Option<([f32; 2], [f32; 2])> {
        let mut it = self.nodes.values().map(|n| n.pos);
        let first = it.next()?;
        Some(it.fold((first, first), |(lo, hi), p| {
            ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])])
        }))
    }

    pub fn cables_into(&self, to: InPort) -> impl Iterator<Item = &Cable> {
        self.cables.iter().filter(move |c| c.to == to)
    }

    /// Repairs a deserialised graph: drops nodes of unknown types, cables pointing
    /// at missing ports, and pads/truncates parameter lists to the descriptor.
    pub fn sanitize(&mut self) {
        self.nodes.retain(|id, n| n.descriptor().is_some() && (id.0 as usize) < MAX_NODES);
        for node in self.nodes.values_mut() {
            let desc = node.descriptor().expect("retained above");
            if desc.id == nodes::CONTAINER_KIND {
                node.subgraph
                    .get_or_insert_with(|| Box::new(nodes::container::default_subgraph()))
                    .sanitize();
                crate::macros::sanitize(node);
            } else {
                node.subgraph = None;
                node.macros.clear();
            }
            node.params.resize(desc.params.len(), 0.0);
            for (v, p) in node.params.iter_mut().zip(desc.params) {
                *v = p.clamp(*v);
            }
        }
        let cables = std::mem::take(&mut self.cables);
        for c in cables {
            let _ = self.connect(c.from, c.to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(n: NodeId, p: u16) -> OutPort {
        OutPort { node: n, port: p }
    }
    fn inp(n: NodeId, p: u16) -> InPort {
        InPort { node: n, target: InTarget::Port(p) }
    }

    #[test]
    fn ids_are_recycled_from_the_lowest_free_slot() {
        let mut g = Graph::new();
        let a = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let b = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let c = g.add_node("osc.vco", [0.0; 2]).unwrap();
        assert_eq!((a.0, b.0, c.0), (0, 1, 2));
        g.remove_node(b);
        assert_eq!(g.add_node("osc.vco", [0.0; 2]).unwrap(), NodeId(1));
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert_eq!(Graph::new().add_node("nope", [0.0; 2]), Err(GraphError::UnknownKind("nope".into())));
    }

    #[test]
    fn midi_cannot_feed_audio_input() {
        let mut g = Graph::new();
        let midi = g.add_node("midi.in", [0.0; 2]).unwrap();
        let flt = g.add_node("flt.svf", [0.0; 2]).unwrap();
        assert!(matches!(g.connect(out(midi, 0), inp(flt, 0)), Err(GraphError::IncompatibleTypes { .. })));
    }

    #[test]
    fn duplicate_cables_are_rejected_and_removal_cleans_cables() {
        let mut g = Graph::new();
        let osc = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let flt = g.add_node("flt.svf", [0.0; 2]).unwrap();
        g.connect(out(osc, 0), inp(flt, 0)).unwrap();
        assert_eq!(g.connect(out(osc, 0), inp(flt, 0)), Err(GraphError::DuplicateCable));
        // Param modulation target.
        g.connect(out(osc, 0), InPort { node: flt, target: InTarget::Param(1) }).unwrap();
        assert_eq!(g.cables.len(), 2);
        g.remove_node(osc);
        assert!(g.cables.is_empty());
    }

    #[test]
    fn set_param_clamps() {
        let mut g = Graph::new();
        let flt = g.add_node("flt.svf", [0.0; 2]).unwrap();
        let v = g.set_param(flt, 1, 1e9).unwrap();
        assert_eq!(v, g.descriptor(flt).unwrap().params[1].max);
    }

    #[test]
    fn merge_remaps_ids_and_keeps_internal_cables() {
        let mut frag = Graph::new();
        let a = frag.add_node("osc.vco", [0.0, 0.0]).unwrap();
        let b = frag.add_node("flt.svf", [100.0, 0.0]).unwrap();
        frag.set_param(b, 1, 500.0).unwrap();
        frag.connect(out(a, 0), inp(b, 0)).unwrap();

        let mut g = Graph::new();
        g.add_node("mod.lfo", [0.0; 2]).unwrap();
        let ids = g.merge(&frag, [10.0, 20.0]).unwrap();
        assert_eq!(ids, vec![NodeId(1), NodeId(2)]);
        assert_eq!(g.nodes[&NodeId(2)].pos, [110.0, 20.0]);
        assert_eq!(g.nodes[&NodeId(2)].params[1], 500.0);
        assert_eq!(g.cables, vec![Cable { from: out(NodeId(1), 0), to: inp(NodeId(2), 0) }]);
        assert_eq!(g.bounds(), Some(([0.0, 0.0], [110.0, 20.0])));
    }

    #[test]
    fn roundtrips_through_ron_and_sanitizes() {
        let mut g = Graph::new();
        let osc = g.add_node("osc.vco", [10.0, 20.0]).unwrap();
        let flt = g.add_node("flt.svf", [0.0; 2]).unwrap();
        g.connect(out(osc, 0), inp(flt, 0)).unwrap();
        let text = ron::to_string(&g).unwrap();
        let mut back: Graph = ron::from_str(&text).unwrap();
        back.sanitize();
        assert_eq!(back, g);

        back.nodes.get_mut(&flt).unwrap().kind = "gone".into();
        back.sanitize();
        assert_eq!(back.nodes.len(), 1);
        assert!(back.cables.is_empty());
    }
}
