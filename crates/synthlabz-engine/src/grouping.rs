//! "Group": turns a selection into a sub-patch container.

use crate::graph::{Cable, Graph, GraphError, InPort, InTarget, NodeId, OutPort};
use crate::nodes::container::{EXTERNAL_INPUTS, PARAM_VOICES};
use crate::nodes::{self, CONTAINER_KIND, INPUTS_KIND, SUB_OUTPUT_KIND};
use crate::types::SignalType;
use std::collections::{BTreeMap, BTreeSet};

const MARGIN: f32 = 260.0;

fn out_type(g: &Graph, p: OutPort) -> Option<SignalType> {
    g.descriptor(p.node).ok()?.outputs.get(p.port as usize).map(|d| d.ty)
}

/// Replaces `ids` with a single mono container (voices = 1) holding them.
///
/// Cables crossing the selection boundary are rerouted through the container:
/// MIDI into its `midi` input, up to four distinct audio/CV sources into
/// `in L / in R / cv 1 / cv 2`, and up to two distinct outgoing sources through
/// `left / right`. Inside, the matching **Sub Inputs** / **Sub Output** ports
/// take their place. Returns the container id.
pub fn group(g: &mut Graph, ids: &[NodeId]) -> Result<NodeId, GraphError> {
    let sel: BTreeSet<NodeId> = ids.iter().copied().filter(|id| g.nodes.contains_key(id)).collect();
    if sel.is_empty() {
        return Err(GraphError::Invalid("nothing selected to group".into()));
    }
    for id in &sel {
        let kind = &g.nodes[id].kind;
        if !nodes::allowed(kind, true) {
            return Err(GraphError::NotAllowedHere(kind.clone()));
        }
    }

    let positions: Vec<[f32; 2]> = sel.iter().map(|id| g.nodes[id].pos).collect();
    let min = positions.iter().fold([f32::MAX; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
    let max = positions.iter().fold([f32::MIN; 2], |m, p| [m[0].max(p[0]), m[1].max(p[1])]);
    let centre = [(min[0] + max[0]) / 2.0, (min[1] + max[1]) / 2.0];

    // Inner graph: copies of the selection shifted right of Sub Inputs.
    let mut sub = Graph::new();
    let inputs = sub.add_node(INPUTS_KIND, [0.0, 0.0])?;
    let mut map = BTreeMap::new();
    for id in &sel {
        let n = &g.nodes[id];
        let new = sub.add_node(&n.kind, [n.pos[0] - min[0] + MARGIN, n.pos[1] - min[1]])?;
        let inner = sub.nodes.get_mut(&new).expect("just added");
        inner.params.clone_from(&n.params);
        inner.label.clone_from(&n.label);
        map.insert(*id, new);
    }
    let output = sub.add_node(SUB_OUTPUT_KIND, [max[0] - min[0] + 2.0 * MARGIN + 40.0, 0.0])?;

    let cables: Vec<Cable> = g.cables.clone();
    for c in cables.iter().filter(|c| sel.contains(&c.from.node) && sel.contains(&c.to.node)) {
        sub.connect(
            OutPort { node: map[&c.from.node], port: c.from.port },
            InPort { node: map[&c.to.node], target: c.to.target },
        )?;
    }

    // Boundary plan (computed before touching the outer graph).
    let mut in_slots: BTreeMap<OutPort, u16> = BTreeMap::new();
    let mut inbound = Vec::new(); // (outer source, container input port, inner sub-inputs port, inner target)
    for c in cables.iter().filter(|c| !sel.contains(&c.from.node) && sel.contains(&c.to.node)) {
        let inner_to = InPort { node: map[&c.to.node], target: c.to.target };
        if out_type(g, c.from) == Some(SignalType::Midi) {
            inbound.push((c.from, 0u16, 0u16, inner_to));
            continue;
        }
        let next = in_slots.len() as u16;
        let slot = *in_slots.entry(c.from).or_insert(next);
        if slot as usize >= EXTERNAL_INPUTS {
            return Err(GraphError::Invalid(format!(
                "a group accepts at most {EXTERNAL_INPUTS} incoming audio/CV sources"
            )));
        }
        inbound.push((c.from, 1 + slot, 1 + slot, inner_to));
    }
    let mut out_slots: BTreeMap<OutPort, u16> = BTreeMap::new();
    let mut outbound = Vec::new(); // (inner source, container output port, outer target)
    for c in cables.iter().filter(|c| sel.contains(&c.from.node) && !sel.contains(&c.to.node)) {
        if out_type(g, c.from) == Some(SignalType::Midi) {
            return Err(GraphError::Invalid("MIDI cannot leave a group".into()));
        }
        let next = out_slots.len() as u16;
        let slot = *out_slots.entry(c.from).or_insert(next);
        if slot >= 2 {
            return Err(GraphError::Invalid("a group has at most 2 outgoing sources (left/right)".into()));
        }
        outbound.push((OutPort { node: map[&c.from.node], port: c.from.port }, slot, c.to));
    }

    for (_, _, sub_port, inner_to) in &inbound {
        let _ = sub.connect(OutPort { node: inputs, port: *sub_port }, *inner_to);
    }
    for (inner_from, slot, _) in &outbound {
        let _ = sub.connect(*inner_from, InPort { node: output, target: InTarget::Port(*slot) });
    }

    // Outer graph: swap the selection for the container.
    for id in &sel {
        g.remove_node(*id);
    }
    let container = g.add_node(CONTAINER_KIND, centre)?;
    {
        let n = g.nodes.get_mut(&container).expect("just added");
        n.subgraph = Some(Box::new(sub));
        n.params[PARAM_VOICES] = 1.0;
        n.label = Some("Group".into());
    }
    for (from, port, _, _) in &inbound {
        let to = InPort { node: container, target: InTarget::Port(*port) };
        if !g.cables.contains(&Cable { from: *from, to }) {
            g.connect(*from, to)?;
        }
    }
    for (_, slot, to) in &outbound {
        let from = OutPort { node: container, port: *slot };
        if !g.cables.contains(&Cable { from, to: *to }) {
            g.connect(from, *to)?;
        }
    }
    Ok(container)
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
    fn grouping_reroutes_boundary_cables() {
        let mut g = Graph::new();
        let midi = g.add_node("midi.in", [0.0, 0.0]).unwrap();
        let cv = g.add_node("midi.cv", [200.0, 0.0]).unwrap();
        let vco = g.add_node("osc.vco", [400.0, 0.0]).unwrap();
        let lfo = g.add_node("mod.lfo", [400.0, 300.0]).unwrap();
        let flt = g.add_node("flt.svf", [600.0, 0.0]).unwrap();
        let o = g.add_node("io.output", [800.0, 0.0]).unwrap();
        g.connect(out(midi, 0), inp(cv, 0)).unwrap();
        g.connect(out(cv, 0), inp(vco, 0)).unwrap();
        g.connect(out(vco, 0), inp(flt, 0)).unwrap();
        g.connect(out(lfo, 0), InPort { node: flt, target: InTarget::Param(1) }).unwrap();
        g.connect(out(flt, 0), inp(o, 0)).unwrap();

        let c = group(&mut g, &[cv, vco, flt]).unwrap();
        // Outer: midi.in → container.midi, lfo → container.in L, container.left → output.
        assert!(g.cables.contains(&Cable { from: out(midi, 0), to: inp(c, 0) }));
        assert!(g.cables.contains(&Cable { from: out(lfo, 0), to: inp(c, 1) }));
        assert!(g.cables.contains(&Cable { from: out(c, 0), to: inp(o, 0) }));
        assert_eq!(g.nodes.len(), 4);
        // Inner: 3 nodes + Sub Inputs + Sub Output with 2 internal + 3 boundary cables.
        let sub = g.nodes[&c].subgraph.as_deref().unwrap();
        assert_eq!(sub.nodes.len(), 5);
        assert_eq!(sub.cables.len(), 5);
        // The modulation target survives: Sub Inputs in L → filter cutoff param.
        assert!(sub.cables.iter().any(|x| x.to.target == InTarget::Param(1)));
        // Whole thing compiles at both levels.
        crate::compiler::compile(&g, 1).unwrap();
        let inner = crate::compiler::compile(sub, 1).unwrap();
        assert_eq!(inner.plan.validate(), Ok(()));
    }

    #[test]
    fn root_only_nodes_cannot_be_grouped() {
        let mut g = Graph::new();
        let o = g.add_node("io.output", [0.0, 0.0]).unwrap();
        assert!(matches!(group(&mut g, &[o]), Err(GraphError::NotAllowedHere(_))));
    }

    #[test]
    fn too_many_inputs_is_an_error() {
        let mut g = Graph::new();
        let target = g.add_node("util.mixer4", [0.0, 0.0]).unwrap();
        let mixer2 = g.add_node("util.mixer4", [0.0, 0.0]).unwrap();
        for p in 0..4 {
            let s = g.add_node("osc.vco", [0.0, 0.0]).unwrap();
            g.connect(out(s, 0), inp(target, p)).unwrap();
        }
        let s = g.add_node("osc.noise", [0.0, 0.0]).unwrap();
        g.connect(out(s, 0), inp(mixer2, 0)).unwrap();
        assert!(matches!(group(&mut g, &[target, mixer2]), Err(GraphError::Invalid(_))));
    }
}
