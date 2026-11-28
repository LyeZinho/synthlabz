//! Graph → [`Plan`] compiler: cycle breaking, topological ordering and buffer
//! assignment. Runs on the UI thread whenever the patch structure changes.

use crate::graph::{Graph, InPort, InTarget, NodeId, OutPort};
use crate::nodes::{INPUTS_KIND, OUTPUT_KIND, SUB_OUTPUT_KIND, TRACK_KIND, VOICE_KIND};
use crate::plan::MidiRoutes;

/// Event stream produced by a MIDI source node: a sequencer track's own stream,
/// otherwise the live input (MIDI In, a container's Sub Inputs).
fn route_of(source: &crate::graph::Node) -> MidiRoutes {
    match source.kind.as_str() {
        TRACK_KIND => {
            MidiRoutes::track(source.params.first().map_or(0, |t| (t.round() as usize).saturating_sub(1)))
        }
        _ => MidiRoutes::LIVE,
    }
}
use crate::plan::{NO_BUF, OutputTap, Plan, Span, Step, ZERO_BUF};
use crate::{MAX_BLOCK, MAX_PORTS, MIXER_CHANNELS};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CompileError {
    #[error("node {0:?} has an unknown type")]
    UnknownKind(NodeId),
    #[error("node {0:?} exceeds {MAX_PORTS} ports/params")]
    TooManyPorts(NodeId),
}

/// Result of compiling: the plan plus diagnostics for the UI.
#[derive(Debug)]
pub struct Compiled {
    pub plan: Plan,
    /// Cables that close a cycle and therefore carry a one-block delay.
    pub feedback_cables: Vec<crate::graph::Cable>,
    /// Execution order (excluding output nodes).
    pub order: Vec<NodeId>,
}

struct Builder {
    steps: Vec<Step>,
    indices: Vec<u32>,
    n_bufs: u32,
}

impl Builder {
    fn alloc(&mut self) -> u32 {
        let b = self.n_bufs;
        self.n_bufs += 1;
        b
    }

    fn span(&mut self, items: impl IntoIterator<Item = u32>) -> Span {
        let start = self.indices.len() as u32;
        self.indices.extend(items);
        Span { start, len: self.indices.len() as u32 - start }
    }
}

/// Finds cables that close cycles using an iterative DFS in deterministic order.
/// Removing them leaves a DAG.
fn find_back_edges(graph: &Graph, adj: &BTreeMap<NodeId, Vec<(NodeId, usize)>>) -> BTreeSet<usize> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Active,
        Done,
    }
    let mut mark: HashMap<NodeId, Mark> = graph.nodes.keys().map(|id| (*id, Mark::New)).collect();
    let mut back = BTreeSet::new();
    let empty = Vec::new();
    for &root in graph.nodes.keys() {
        if mark[&root] != Mark::New {
            continue;
        }
        // Stack of (node, next edge index).
        let mut stack = vec![(root, 0usize)];
        mark.insert(root, Mark::Active);
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            let edges = adj.get(&node).unwrap_or(&empty);
            if let Some(&(to, cable)) = edges.get(*next) {
                *next += 1;
                match mark[&to] {
                    Mark::Active => {
                        back.insert(cable);
                    }
                    Mark::New => {
                        mark.insert(to, Mark::Active);
                        stack.push((to, 0));
                    }
                    Mark::Done => {}
                }
            } else {
                mark.insert(node, Mark::Done);
                stack.pop();
            }
        }
    }
    back
}

/// Compiles `graph` into an executable plan.
pub fn compile(graph: &Graph, version: u64) -> Result<Compiled, CompileError> {
    // Validate node types up front.
    for (&id, node) in &graph.nodes {
        let desc = node.descriptor().ok_or(CompileError::UnknownKind(id))?;
        if desc.inputs.len() > MAX_PORTS || desc.outputs.len() > MAX_PORTS || desc.params.len() > MAX_PORTS {
            return Err(CompileError::TooManyPorts(id));
        }
    }

    // Only consider cables whose endpoints exist (the graph API guarantees this,
    // but plans must never index out of range).
    let cables: Vec<_> = graph
        .cables
        .iter()
        .copied()
        .filter(|c| graph.nodes.contains_key(&c.from.node) && graph.nodes.contains_key(&c.to.node))
        .collect();

    let mut adj: BTreeMap<NodeId, Vec<(NodeId, usize)>> = BTreeMap::new();
    for (i, c) in cables.iter().enumerate() {
        adj.entry(c.from.node).or_default().push((c.to.node, i));
    }
    for edges in adj.values_mut() {
        edges.sort();
    }
    let back = find_back_edges(graph, &adj);

    // Kahn's algorithm on the remaining DAG, lowest id first for determinism.
    let mut indegree: HashMap<NodeId, usize> = graph.nodes.keys().map(|id| (*id, 0)).collect();
    for (i, c) in cables.iter().enumerate() {
        if !back.contains(&i) {
            *indegree.get_mut(&c.to.node).expect("node exists") += 1;
        }
    }
    let mut ready: BinaryHeap<Reverse<NodeId>> =
        indegree.iter().filter(|(_, d)| **d == 0).map(|(id, _)| Reverse(*id)).collect();
    let mut order = Vec::with_capacity(graph.nodes.len());
    while let Some(Reverse(id)) = ready.pop() {
        order.push(id);
        for &(to, cable) in adj.get(&id).map(Vec::as_slice).unwrap_or(&[]) {
            if back.contains(&cable) {
                continue;
            }
            let d = indegree.get_mut(&to).expect("node exists");
            *d -= 1;
            if *d == 0 {
                ready.push(Reverse(to));
            }
        }
    }
    debug_assert_eq!(order.len(), graph.nodes.len(), "back edges must break every cycle");

    let mut b = Builder { steps: Vec::new(), indices: Vec::new(), n_bufs: 1 };

    // Constant buffers for unpatched inputs with a non-zero default.
    let mut consts: BTreeMap<u32, u32> = BTreeMap::new(); // f32 bits -> buffer
    for node in graph.nodes.values() {
        for port in node.descriptor().expect("checked").inputs {
            if port.ty.has_buffer() && port.default != 0.0 {
                let bits = port.default.to_bits();
                consts.entry(bits).or_insert_with(|| b.alloc());
            }
        }
    }
    let n_const = b.n_bufs;

    // One buffer per output port.
    let mut out_bufs: HashMap<OutPort, u32> = HashMap::new();
    for &id in &order {
        let desc = graph.nodes[&id].descriptor().expect("checked");
        for port in 0..desc.outputs.len() {
            out_bufs.insert(OutPort { node: id, port: port as u16 }, b.alloc());
        }
    }

    // Feedback buffers for sources of back edges.
    let mut fb_bufs: BTreeMap<OutPort, u32> = BTreeMap::new();
    for &i in &back {
        let from = cables[i].from;
        fb_bufs.entry(from).or_insert_with(|| b.alloc());
    }

    let mut sources: HashMap<InPort, Vec<usize>> = HashMap::new();
    for (i, c) in cables.iter().enumerate() {
        sources.entry(c.to).or_default().push(i);
    }
    for list in sources.values_mut() {
        list.sort_by_key(|&i| cables[i].from);
    }

    // Resolves the buffer feeding `to`: None when unpatched.
    let resolve = |b: &mut Builder, to: InPort| -> Option<u32> {
        let list = sources.get(&to)?;
        let bufs: Vec<u32> = list
            .iter()
            .map(|&i| if back.contains(&i) { fb_bufs[&cables[i].from] } else { out_bufs[&cables[i].from] })
            .collect();
        match bufs.as_slice() {
            [] => None,
            [single] => Some(*single),
            many => {
                let dst = b.alloc();
                let srcs = b.span(many.iter().copied());
                b.steps.push(Step::Mix { dst, srcs });
                Some(dst)
            }
        }
    };

    let mut taps = Vec::new();
    let mut externals = Vec::new();
    let mut exec_order = Vec::new();
    for &id in &order {
        let node = &graph.nodes[&id];
        let desc = node.descriptor().expect("checked");

        if desc.id == OUTPUT_KIND || desc.id == SUB_OUTPUT_KIND {
            let left = resolve(&mut b, InPort { node: id, target: InTarget::Port(0) });
            let right = resolve(&mut b, InPort { node: id, target: InTarget::Port(1) });
            let channel = (node.params.first().copied().unwrap_or(1.0).round() as i64 - 1)
                .clamp(0, MIXER_CHANNELS as i64 - 1) as u8;
            let left = left.or(right).unwrap_or(ZERO_BUF);
            let right = right.unwrap_or(left);
            taps.push(OutputTap { channel, left, right });
            continue;
        }

        // Voice In always receives the (per-voice) events.
        let mut midi = if desc.id == VOICE_KIND { MidiRoutes::LIVE } else { MidiRoutes::NONE };
        let mut inputs = Vec::with_capacity(desc.inputs.len());
        for (i, port) in desc.inputs.iter().enumerate() {
            let to = InPort { node: id, target: InTarget::Port(i as u16) };
            if !port.ty.has_buffer() {
                for &c in sources.get(&to).into_iter().flatten() {
                    midi = midi.union(route_of(&graph.nodes[&cables[c].from.node]));
                }
                inputs.push(ZERO_BUF);
                continue;
            }
            let buf = resolve(&mut b, to).unwrap_or_else(|| {
                if port.default == 0.0 { ZERO_BUF } else { consts[&port.default.to_bits()] }
            });
            inputs.push(buf);
        }
        let mut mods = Vec::with_capacity(desc.params.len());
        for i in 0..desc.params.len() {
            mods.push(
                resolve(&mut b, InPort { node: id, target: InTarget::Param(i as u16) }).unwrap_or(NO_BUF),
            );
        }
        let param_bufs: Vec<u32> = (0..desc.params.len()).map(|_| b.alloc()).collect();
        let outputs: Vec<u32> =
            (0..desc.outputs.len()).map(|p| out_bufs[&OutPort { node: id, port: p as u16 }]).collect();
        if desc.id == INPUTS_KIND && externals.is_empty() {
            externals.clone_from(&outputs);
        }

        let step = Step::Node {
            slot: id.0,
            inputs: b.span(inputs),
            outputs: b.span(outputs),
            params: b.span(param_bufs),
            mods: b.span(mods),
            midi,
        };
        b.steps.push(step);
        exec_order.push(id);
    }

    let feedback: Vec<(u32, u32)> = fb_bufs.iter().map(|(from, fb)| (out_bufs[from], *fb)).collect();

    let mut pool = vec![0.0; b.n_bufs as usize * MAX_BLOCK];
    for (bits, buf) in &consts {
        let start = *buf as usize * MAX_BLOCK;
        pool[start..start + MAX_BLOCK].fill(f32::from_bits(*bits));
    }

    let plan = Plan {
        steps: b.steps,
        indices: b.indices,
        pool,
        n_bufs: b.n_bufs,
        n_const,
        feedback,
        taps,
        externals,
        version,
    };
    debug_assert_eq!(plan.validate(), Ok(()));
    Ok(Compiled { plan, feedback_cables: back.iter().map(|&i| cables[i]).collect(), order: exec_order })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Graph, InPort, InTarget, OutPort};

    fn out(n: NodeId, p: u16) -> OutPort {
        OutPort { node: n, port: p }
    }
    fn inp(n: NodeId, p: u16) -> InPort {
        InPort { node: n, target: InTarget::Port(p) }
    }

    fn node_steps(plan: &Plan) -> Vec<u32> {
        plan.steps()
            .iter()
            .filter_map(|s| match s {
                Step::Node { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn chain_is_ordered_sources_first() {
        let mut g = Graph::new();
        let out_n = g.add_node(OUTPUT_KIND, [0.0; 2]).unwrap();
        let flt = g.add_node("flt.svf", [0.0; 2]).unwrap();
        let osc = g.add_node("osc.vco", [0.0; 2]).unwrap();
        g.connect(out(osc, 0), inp(flt, 0)).unwrap();
        g.connect(out(flt, 0), inp(out_n, 0)).unwrap();
        let c = compile(&g, 1).unwrap();
        assert_eq!(c.plan.validate(), Ok(()));
        assert_eq!(node_steps(&c.plan), vec![osc.0, flt.0]);
        assert!(c.feedback_cables.is_empty());
        let tap = c.plan.taps()[0];
        assert_eq!(tap.channel, 0);
        assert_eq!(tap.left, tap.right, "mono output mirrors left into right");
        assert_ne!(tap.left, ZERO_BUF);
    }

    #[test]
    fn cycles_get_a_feedback_buffer() {
        let mut g = Graph::new();
        let a = g.add_node("flt.svf", [0.0; 2]).unwrap();
        let bb = g.add_node("flt.svf", [0.0; 2]).unwrap();
        g.connect(out(a, 0), inp(bb, 0)).unwrap();
        g.connect(out(bb, 0), inp(a, 0)).unwrap();
        let c = compile(&g, 1).unwrap();
        assert_eq!(c.plan.validate(), Ok(()));
        assert_eq!(c.feedback_cables.len(), 1);
        assert_eq!(c.plan.feedback_count(), 1);
        assert_eq!(node_steps(&c.plan).len(), 2);
    }

    #[test]
    fn self_loop_compiles() {
        let mut g = Graph::new();
        let osc = g.add_node("osc.vco", [0.0; 2]).unwrap();
        // FM the oscillator with its own output.
        g.connect(out(osc, 0), inp(osc, 1)).unwrap();
        let c = compile(&g, 1).unwrap();
        assert_eq!(c.plan.validate(), Ok(()));
        assert_eq!(c.feedback_cables.len(), 1);
    }

    #[test]
    fn fan_in_is_summed_by_a_mix_step() {
        let mut g = Graph::new();
        let a = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let bb = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let f = g.add_node("flt.svf", [0.0; 2]).unwrap();
        g.connect(out(a, 0), inp(f, 0)).unwrap();
        g.connect(out(bb, 0), inp(f, 0)).unwrap();
        let c = compile(&g, 1).unwrap();
        assert_eq!(c.plan.validate(), Ok(()));
        let mixes = c.plan.steps().iter().filter(|s| matches!(s, Step::Mix { .. })).count();
        assert_eq!(mixes, 1);
    }

    #[test]
    fn unpatched_inputs_read_their_default_constant() {
        let mut g = Graph::new();
        let vca = g.add_node("util.vca", [0.0; 2]).unwrap();
        let c = compile(&g, 1).unwrap();
        let Step::Node { inputs, .. } = c.plan.steps()[0] else { panic!() };
        let cv_buf = c.plan.idx(inputs)[1];
        assert_ne!(cv_buf, ZERO_BUF);
        let start = cv_buf as usize * MAX_BLOCK;
        assert!(c.plan.pool[start..start + MAX_BLOCK].iter().all(|v| *v == 1.0));
        let _ = vca;
    }

    #[test]
    fn param_modulation_is_wired() {
        let mut g = Graph::new();
        let lfo = g.add_node("mod.lfo", [0.0; 2]).unwrap();
        let f = g.add_node("flt.svf", [0.0; 2]).unwrap();
        g.connect(out(lfo, 0), InPort { node: f, target: InTarget::Param(1) }).unwrap();
        let c = compile(&g, 1).unwrap();
        let Step::Node { mods, .. } = c.plan.steps()[1] else { panic!() };
        let mods = c.plan.idx(mods);
        assert_eq!(mods[0], NO_BUF);
        assert_ne!(mods[1], NO_BUF);
    }

    #[test]
    fn midi_input_flag_follows_cable() {
        let mut g = Graph::new();
        let m = g.add_node("midi.in", [0.0; 2]).unwrap();
        let cv = g.add_node("midi.cv", [0.0; 2]).unwrap();
        let routes = |g: &Graph, n: NodeId| {
            compile(g, 1).unwrap().plan.steps().iter().find_map(|s| match s {
                Step::Node { slot, midi, .. } if *slot == n.0 => Some(*midi),
                _ => None,
            })
        };
        assert_eq!(routes(&g, cv), Some(MidiRoutes::NONE));
        g.connect(out(m, 0), inp(cv, 0)).unwrap();
        assert_eq!(routes(&g, cv), Some(MidiRoutes::LIVE));
    }

    #[test]
    fn track_in_routes_its_own_stream() {
        let mut g = Graph::new();
        let m = g.add_node("midi.in", [0.0; 2]).unwrap();
        let t3 = g.add_node("seq.track", [0.0; 2]).unwrap();
        let a = g.add_node("midi.cv", [0.0; 2]).unwrap();
        let b = g.add_node("midi.cv", [0.0; 2]).unwrap();
        g.set_param(t3, 0, 3.0).unwrap();
        g.connect(out(t3, 0), inp(a, 0)).unwrap();
        g.connect(out(t3, 0), inp(b, 0)).unwrap();
        g.connect(out(m, 0), inp(b, 0)).unwrap();
        let c = compile(&g, 1).unwrap();
        let midi = |n: NodeId| {
            c.plan.steps().iter().find_map(|s| match s {
                Step::Node { slot, midi, .. } if *slot == n.0 => Some(*midi),
                _ => None,
            })
        };
        assert_eq!(midi(a), Some(MidiRoutes::track(2)));
        assert_eq!(midi(b), Some(MidiRoutes::track(2).union(MidiRoutes::LIVE)));
        assert_eq!(MidiRoutes::track(2).union(MidiRoutes::LIVE).streams().collect::<Vec<_>>(), vec![0, 3]);
    }

    #[test]
    fn output_channel_param_selects_tap_channel() {
        let mut g = Graph::new();
        let o = g.add_node(OUTPUT_KIND, [0.0; 2]).unwrap();
        g.set_param(o, 0, 3.0).unwrap();
        let c = compile(&g, 1).unwrap();
        assert_eq!(c.plan.taps()[0].channel, 2);
        assert_eq!(c.plan.taps()[0].left, ZERO_BUF);
    }

    /// Property test: random patches (with cycles, fan-in, modulation) always
    /// produce plans that satisfy every aliasing invariant.
    #[test]
    fn random_graphs_always_validate() {
        let kinds = ["osc.vco", "flt.svf", "util.vca", "mod.lfo", "fx.delay", "util.mixer4", OUTPUT_KIND];
        let mut seed = 0x1234_5678_u64;
        let mut rand = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as usize) % n
        };
        for _ in 0..200 {
            let mut g = Graph::new();
            let n = 1 + rand(12);
            let ids: Vec<_> =
                (0..n).map(|_| g.add_node(kinds[rand(kinds.len())], [0.0; 2]).unwrap()).collect();
            for _ in 0..rand(30) {
                let from = ids[rand(n)];
                let to = ids[rand(n)];
                let fd = g.descriptor(from).unwrap();
                let td = g.descriptor(to).unwrap();
                if fd.outputs.is_empty() {
                    continue;
                }
                let target = if rand(2) == 0 && !td.inputs.is_empty() {
                    InTarget::Port(rand(td.inputs.len()) as u16)
                } else if !td.params.is_empty() {
                    InTarget::Param(rand(td.params.len()) as u16)
                } else {
                    continue;
                };
                let _ = g.connect(out(from, rand(fd.outputs.len()) as u16), InPort { node: to, target });
            }
            let c = compile(&g, 1).unwrap();
            assert_eq!(c.plan.validate(), Ok(()), "graph: {g:?}");
        }
    }
}
