//! Named macros of containers.
//!
//! Each of a container's four `macro` knobs can drive any number of inner
//! parameters (Ableton-rack style): turning the macro moves every target
//! between its own `lo..hi` range (normalised). The definitions live on the
//! container [`Node`]; the engine gets a compiled, immutable [`MacroTable`]
//! that the container applies at block rate on the audio thread, so macros
//! follow cables (CV/LFO), MIDI Learn and automation alike.

use crate::graph::{Graph, Node, NodeId};
use crate::midimap;
use crate::types::ParamDesc;
use serde::{Deserialize, Serialize};

/// Macro knobs per container (parameters `0..MACROS` of the container).
pub const MACROS: usize = 4;
/// Upper bound on macro targets per container.
pub const MAX_TARGETS: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MacroTarget {
    pub node: NodeId,
    pub param: u16,
    /// Normalised range covered as the macro goes 0 → 1 (may be inverted).
    pub lo: f32,
    pub hi: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MacroDef {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<MacroTarget>,
}

/// Display name of macro `index` of `node` (its own name or `macro N`).
pub fn macro_name(node: &Node, index: usize) -> Option<&str> {
    node.macros.get(index).map(|m| m.name.as_str()).filter(|n| !n.trim().is_empty())
}

/// The macro (index) that drives inner `node.param`, if any.
pub fn macro_of(container: &Node, node: NodeId, param: u16) -> Option<usize> {
    container.macros.iter().position(|m| m.targets.iter().any(|t| t.node == node && t.param == param))
}

/// Value of target `t` for macro position `x` (0..1).
fn target_value(desc: &ParamDesc, t: &MacroTarget, x: f32) -> f32 {
    desc.from_norm(t.lo + (t.hi - t.lo) * x.clamp(0.0, 1.0))
}

fn target_desc(inner: &Graph, t: &MacroTarget) -> Option<ParamDesc> {
    let node = inner.nodes.get(&t.node)?;
    midimap::learnable(node, t.param as usize)
        .then(|| node.descriptor().map(|d| d.params[t.param as usize]))?
}

/// Drops targets that no longer resolve, clamps ranges, keeps ≤ 4 macros,
/// at most one macro per parameter and ≤ [`MAX_TARGETS`] targets.
pub fn sanitize(node: &mut Node) {
    let Some(inner) = node.subgraph.as_deref() else {
        node.macros.clear();
        return;
    };
    node.macros.truncate(MACROS);
    let mut seen = std::collections::BTreeSet::new();
    let mut budget = MAX_TARGETS;
    for m in node.macros.iter_mut() {
        m.targets.retain(|t| target_desc(inner, t).is_some() && seen.insert((t.node, t.param)));
        m.targets.truncate(budget);
        budget -= m.targets.len();
        for t in m.targets.iter_mut() {
            t.lo = t.lo.clamp(0.0, 1.0);
            t.hi = t.hi.clamp(0.0, 1.0);
        }
    }
    while node.macros.last().is_some_and(|m| *m == MacroDef::default()) {
        node.macros.pop();
    }
}

/// Assigns inner `target.param` to macro `index` (`None` = unassign). A
/// parameter belongs to at most one macro; re-assigning keeps its range.
pub fn assign(node: &mut Node, index: Option<usize>, inner: NodeId, param: u16) {
    let mut range = (0.0, 1.0);
    for m in node.macros.iter_mut() {
        if let Some(t) = m.targets.iter().find(|t| t.node == inner && t.param == param) {
            range = (t.lo, t.hi);
        }
        m.targets.retain(|t| !(t.node == inner && t.param == param));
    }
    if let Some(i) = index.filter(|i| *i < MACROS) {
        if node.macros.len() <= i {
            node.macros.resize(i + 1, MacroDef::default());
        }
        node.macros[i].targets.push(MacroTarget { node: inner, param, lo: range.0, hi: range.1 });
    }
    sanitize(node);
}

/// Writes the macro-driven values into the inner graph, so the inner knobs
/// show what the engine plays. UI thread only.
pub fn mirror(node: &mut Node) {
    let Node { macros, params, subgraph, .. } = node;
    let Some(inner) = subgraph.as_deref_mut() else { return };
    for (m, x) in macros.iter().zip(params.iter()) {
        for t in &m.targets {
            let Some(desc) = target_desc(inner, t) else { continue };
            let _ = inner.set_param(t.node, t.param as usize, target_value(&desc, t, *x));
        }
    }
}

/// One target resolved for the audio thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtMacro {
    pub(crate) index: u8,
    pub(crate) inner: u32,
    pub(crate) param: u16,
    pub(crate) target: (f32, f32),
    pub(crate) desc: ParamDesc,
    /// Last macro value applied (NaN = never).
    pub(crate) last: f32,
}

impl RtMacro {
    pub(crate) fn value(&self, x: f32) -> f32 {
        let (lo, hi) = self.target;
        self.desc.from_norm(lo + (hi - lo) * x.clamp(0.0, 1.0))
    }
}

/// Immutable (per swap) table handed to a container processor.
pub type MacroTable = Box<[RtMacro]>;

/// Compiles the macro definitions of a container node. UI thread only.
pub fn compile(node: &Node) -> MacroTable {
    let Some(inner) = node.subgraph.as_deref() else { return Box::new([]) };
    node.macros
        .iter()
        .enumerate()
        .flat_map(|(index, m)| m.targets.iter().map(move |t| (index, t)))
        .filter_map(|(index, t)| {
            Some(RtMacro {
                index: index as u8,
                inner: t.node.0,
                param: t.param,
                target: (t.lo, t.hi),
                desc: target_desc(inner, t)?,
                last: f32::NAN,
            })
        })
        .take(MAX_TARGETS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container() -> (Node, NodeId, NodeId) {
        let mut g = Graph::new();
        let id = g.add_node(crate::nodes::CONTAINER_KIND, [0.0; 2]).unwrap();
        let node = g.nodes.remove(&id).unwrap();
        let inner = node.subgraph.as_deref().unwrap();
        let find = |k: &str| *inner.nodes.iter().find(|(_, n)| n.kind == k).unwrap().0;
        let (flt, vca) = (find("flt.svf"), find("util.vca"));
        (node, flt, vca)
    }

    #[test]
    fn assign_moves_a_parameter_between_macros_keeping_its_range() {
        let (mut c, flt, _) = container();
        assign(&mut c, Some(0), flt, 1);
        c.macros[0].targets[0].hi = 0.5;
        assign(&mut c, Some(2), flt, 1);
        assert!(c.macros[0].targets.is_empty());
        assert_eq!(c.macros[2].targets, vec![MacroTarget { node: flt, param: 1, lo: 0.0, hi: 0.5 }]);
        assert_eq!(macro_of(&c, flt, 1), Some(2));
        assign(&mut c, None, flt, 1);
        assert_eq!(macro_of(&c, flt, 1), None);
        assert!(c.macros.is_empty(), "empty trailing macros are trimmed");
    }

    #[test]
    fn sanitize_drops_dangling_and_duplicate_targets() {
        let (mut c, flt, _) = container();
        let t = |node, param| MacroTarget { node, param, lo: -1.0, hi: 3.0 };
        c.macros = vec![
            MacroDef { name: "A".into(), targets: vec![t(flt, 1), t(NodeId(999), 0), t(flt, 99)] },
            MacroDef { name: "B".into(), targets: vec![t(flt, 1)] },
        ];
        sanitize(&mut c);
        assert_eq!(c.macros[0].targets, vec![MacroTarget { node: flt, param: 1, lo: 0.0, hi: 1.0 }]);
        assert!(c.macros[1].targets.is_empty());
        assert_eq!(macro_name(&c, 1), Some("B"));
        assert_eq!(macro_name(&c, 3), None);
    }

    #[test]
    fn compile_and_mirror_agree_on_values() {
        let (mut c, flt, vca) = container();
        assign(&mut c, Some(0), flt, 1);
        assign(&mut c, Some(0), vca, 0);
        c.macros[0].targets[1].lo = 1.0; // inverted: macro up → gain down
        c.macros[0].targets[1].hi = 0.0;
        c.params[0] = 0.25;
        let table = compile(&c);
        assert_eq!(table.len(), 2);
        mirror(&mut c);
        let inner = c.subgraph.as_deref().unwrap();
        for rt in table.iter() {
            let shown = inner.nodes[&NodeId(rt.inner)].params[rt.param as usize];
            assert!((rt.value(0.25) - shown).abs() < 1e-4, "{} vs {shown}", rt.value(0.25));
        }
        let gain = table.iter().find(|r| r.inner == vca.0).unwrap().value(0.25);
        assert!(gain > 0.7, "inverted range: {gain}");
    }
}
