//! Pure geometry of the node canvas (world coordinates): node layout, port and
//! knob positions, cable curves and hit testing.

use iced::{Point, Rectangle, Size, Vector};
use synthlabz_engine::{Cable, Graph, InTarget, Node, NodeDescriptor, NodeId};

pub const NODE_W: f32 = 200.0;
pub const HEADER_H: f32 = 30.0;
pub const PORT_ROW: f32 = 20.0;
pub const PORT_R: f32 = 5.5;
pub const VIZ_H: f32 = 54.0;
pub const KNOB_COLS: usize = 4;
pub const KNOB_CELL_W: f32 = NODE_W / KNOB_COLS as f32;
pub const KNOB_CELL_H: f32 = 60.0;
pub const KNOB_R: f32 = 14.0;
pub const PAD: f32 = 8.0;

/// Kind of mini visualiser drawn inside a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Viz {
    Wave,
    Envelope,
    Filter,
    Meter,
    Steps,
}

pub fn viz_for(kind: &str) -> Option<Viz> {
    match kind {
        "osc.vco" | "mod.lfo" => Some(Viz::Wave),
        "env.adsr" => Some(Viz::Envelope),
        "flt.svf" => Some(Viz::Filter),
        "io.output" => Some(Viz::Meter),
        "seq.steps" => Some(Viz::Steps),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeLayout {
    pub rect: Rectangle,
    pub header: Rectangle,
    pub inputs: Vec<Point>,
    pub outputs: Vec<Point>,
    pub knobs: Vec<Point>,
    pub viz: Option<(Viz, Rectangle)>,
}

pub fn layout(node: &Node, desc: &NodeDescriptor) -> NodeLayout {
    let origin = Point::new(node.pos[0], node.pos[1]);
    let rows = desc.inputs.len().max(desc.outputs.len());
    let ports_top = origin.y + HEADER_H + if rows > 0 { PAD / 2.0 } else { 0.0 };
    let port_y = |i: usize| ports_top + i as f32 * PORT_ROW + PORT_ROW / 2.0;
    let inputs = (0..desc.inputs.len()).map(|i| Point::new(origin.x, port_y(i))).collect();
    let outputs = (0..desc.outputs.len()).map(|i| Point::new(origin.x + NODE_W, port_y(i))).collect();
    let mut y = ports_top + rows as f32 * PORT_ROW + if rows > 0 { PAD / 2.0 } else { 0.0 };

    let viz = viz_for(desc.id).map(|v| {
        let r =
            Rectangle::new(Point::new(origin.x + PAD, y + 2.0), Size::new(NODE_W - 2.0 * PAD, VIZ_H - 4.0));
        y += VIZ_H;
        (v, r)
    });

    let knobs: Vec<Point> = (0..desc.params.len())
        .map(|i| {
            let (col, row) = (i % KNOB_COLS, i / KNOB_COLS);
            Point::new(
                origin.x + col as f32 * KNOB_CELL_W + KNOB_CELL_W / 2.0,
                y + row as f32 * KNOB_CELL_H + PAD + KNOB_R,
            )
        })
        .collect();
    let knob_rows = desc.params.len().div_ceil(KNOB_COLS);
    y += knob_rows as f32 * KNOB_CELL_H + PAD;

    let rect = Rectangle::new(origin, Size::new(NODE_W, (y - origin.y).max(HEADER_H + PAD)));
    let header = Rectangle::new(origin, Size::new(NODE_W, HEADER_H));
    NodeLayout { rect, header, inputs, outputs, knobs, viz }
}

/// What lies under a point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hit {
    None,
    Header(NodeId),
    Body(NodeId),
    Input(NodeId, u16),
    Output(NodeId, u16),
    Knob(NodeId, u16),
    Cable(Cable),
}

fn near(a: Point, b: Point, r: f32) -> bool {
    a.distance(b) <= r
}

/// Topmost element under `p` (nodes drawn later are on top). `tolerance` grows the
/// grab areas (use `1/zoom` scaled values when zoomed out).
pub fn hit_test(graph: &Graph, p: Point, tolerance: f32) -> Hit {
    for (id, node) in graph.nodes.iter().rev() {
        let Some(desc) = node.descriptor() else { continue };
        let l = layout(node, desc);
        let grow = Rectangle {
            x: l.rect.x - PORT_R - tolerance,
            y: l.rect.y,
            width: l.rect.width + 2.0 * (PORT_R + tolerance),
            height: l.rect.height,
        };
        if !grow.contains(p) {
            continue;
        }
        for (i, pt) in l.inputs.iter().enumerate() {
            if near(p, *pt, PORT_R + 4.0 + tolerance) {
                return Hit::Input(*id, i as u16);
            }
        }
        for (i, pt) in l.outputs.iter().enumerate() {
            if near(p, *pt, PORT_R + 4.0 + tolerance) {
                return Hit::Output(*id, i as u16);
            }
        }
        if !l.rect.contains(p) {
            continue;
        }
        for (i, pt) in l.knobs.iter().enumerate() {
            if near(p, *pt, KNOB_R + 3.0) {
                return Hit::Knob(*id, i as u16);
            }
        }
        if l.header.contains(p) {
            return Hit::Header(*id);
        }
        return Hit::Body(*id);
    }
    for cable in graph.cables.iter().rev() {
        if let Some((a, b)) = cable_endpoints(graph, cable)
            && distance_to_cable(a, b, p) <= 5.0 + tolerance
        {
            return Hit::Cable(*cable);
        }
    }
    Hit::None
}

/// World positions of a cable's ends (output port → input port or knob).
pub fn cable_endpoints(graph: &Graph, cable: &Cable) -> Option<(Point, Point)> {
    let from = graph.nodes.get(&cable.from.node)?;
    let to = graph.nodes.get(&cable.to.node)?;
    let lf = layout(from, from.descriptor()?);
    let lt = layout(to, to.descriptor()?);
    let a = *lf.outputs.get(cable.from.port as usize)?;
    let b = match cable.to.target {
        InTarget::Port(i) => *lt.inputs.get(i as usize)?,
        InTarget::Param(i) => *lt.knobs.get(i as usize)?,
    };
    Some((a, b))
}

/// Bezier control points of a cable from `a` (output) to `b` (input).
pub fn cable_controls(a: Point, b: Point) -> (Point, Point) {
    let dx = ((b.x - a.x).abs() * 0.5).max(60.0);
    (Point::new(a.x + dx, a.y), Point::new(b.x - dx, b.y))
}

fn bezier(a: Point, c1: Point, c2: Point, b: Point, t: f32) -> Point {
    let u = 1.0 - t;
    let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    Point::new(w0 * a.x + w1 * c1.x + w2 * c2.x + w3 * b.x, w0 * a.y + w1 * c1.y + w2 * c2.y + w3 * b.y)
}

/// Approximate distance from `p` to the cable curve.
pub fn distance_to_cable(a: Point, b: Point, p: Point) -> f32 {
    let (c1, c2) = cable_controls(a, b);
    let mut best = f32::MAX;
    let mut prev = a;
    for i in 1..=32 {
        let cur = bezier(a, c1, c2, b, i as f32 / 32.0);
        best = best.min(segment_distance(prev, cur, p));
        prev = cur;
    }
    best
}

fn segment_distance(a: Point, b: Point, p: Point) -> f32 {
    let ab = Vector::new(b.x - a.x, b.y - a.y);
    let ap = Vector::new(p.x - a.x, p.y - a.y);
    let len2 = ab.x * ab.x + ab.y * ab.y;
    let t = if len2 > 0.0 { ((ap.x * ab.x + ap.y * ab.y) / len2).clamp(0.0, 1.0) } else { 0.0 };
    p.distance(Point::new(a.x + ab.x * t, a.y + ab.y * t))
}

/// Bounding rectangle of all nodes (world), for zoom-to-fit.
pub fn graph_bounds(graph: &Graph) -> Option<Rectangle> {
    let mut out: Option<Rectangle> = None;
    for node in graph.nodes.values() {
        let Some(desc) = node.descriptor() else { continue };
        let r = layout(node, desc).rect;
        out = Some(match out {
            None => r,
            Some(o) => o.union(&r),
        });
    }
    out
}

/// Camera transform: `screen = world * zoom + pan`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub pan: Vector,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self { pan: Vector::new(40.0, 40.0), zoom: 0.85 }
    }
}

impl Camera {
    pub const MIN_ZOOM: f32 = 0.2;
    pub const MAX_ZOOM: f32 = 2.5;

    pub fn to_world(self, screen: Point) -> Point {
        Point::new((screen.x - self.pan.x) / self.zoom, (screen.y - self.pan.y) / self.zoom)
    }

    pub fn to_screen(self, world: Point) -> Point {
        Point::new(world.x * self.zoom + self.pan.x, world.y * self.zoom + self.pan.y)
    }

    /// Zooms by `factor` keeping `anchor` (screen) fixed.
    pub fn zoom_at(&mut self, factor: f32, anchor: Point) {
        let world = self.to_world(anchor);
        self.zoom = (self.zoom * factor).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        let s = self.to_screen(world);
        self.pan += Vector::new(anchor.x - s.x, anchor.y - s.y);
    }

    /// Frames `world` inside a viewport of `size` with a margin.
    pub fn fit(world: Rectangle, size: Size) -> Self {
        let margin = 60.0;
        let zx = (size.width - 2.0 * margin) / world.width.max(1.0);
        let zy = (size.height - 2.0 * margin) / world.height.max(1.0);
        let zoom = zx.min(zy).clamp(Self::MIN_ZOOM, 1.2);
        let pan = Vector::new(
            (size.width - world.width * zoom) / 2.0 - world.x * zoom,
            (size.height - world.height * zoom) / 2.0 - world.y * zoom,
        );
        Self { pan, zoom }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthlabz_engine::{InPort, OutPort};

    fn graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let a = g.add_node("osc.vco", [0.0, 0.0]).unwrap();
        let b = g.add_node("flt.svf", [400.0, 0.0]).unwrap();
        g.connect(OutPort { node: a, port: 0 }, InPort { node: b, target: InTarget::Port(0) }).unwrap();
        (g, a, b)
    }

    #[test]
    fn vco_layout_has_ports_viz_and_two_knob_rows() {
        let (g, a, _) = graph();
        let n = &g.nodes[&a];
        let l = layout(n, n.descriptor().unwrap());
        assert_eq!(l.inputs.len(), 3);
        assert_eq!(l.outputs.len(), 1);
        assert_eq!(l.knobs.len(), 6);
        assert!(l.viz.is_some());
        let expected = HEADER_H + PAD + 3.0 * PORT_ROW + VIZ_H + 2.0 * KNOB_CELL_H + PAD;
        assert!((l.rect.height - expected).abs() < 1e-3, "{} vs {expected}", l.rect.height);
        assert_eq!(l.outputs[0].x, NODE_W);
        assert!(l.knobs[4].y > l.knobs[0].y, "fifth knob wraps to the second row");
    }

    #[test]
    fn hit_test_finds_ports_knobs_header_and_cables() {
        let (g, a, b) = graph();
        let la = layout(&g.nodes[&a], g.nodes[&a].descriptor().unwrap());
        assert_eq!(hit_test(&g, la.outputs[0], 0.0), Hit::Output(a, 0));
        assert_eq!(hit_test(&g, la.inputs[1], 0.0), Hit::Input(a, 1));
        assert_eq!(hit_test(&g, la.knobs[2], 0.0), Hit::Knob(a, 2));
        assert_eq!(hit_test(&g, Point::new(100.0, 10.0), 0.0), Hit::Header(a));
        let lb = layout(&g.nodes[&b], g.nodes[&b].descriptor().unwrap());
        assert_eq!(hit_test(&g, lb.inputs[0], 0.0), Hit::Input(b, 0));
        let mid = Point::new((la.outputs[0].x + lb.inputs[0].x) / 2.0, la.outputs[0].y);
        assert!(matches!(hit_test(&g, mid, 0.0), Hit::Cable(_)));
        assert_eq!(hit_test(&g, Point::new(300.0, 600.0), 0.0), Hit::None);
    }

    #[test]
    fn camera_zoom_keeps_anchor_fixed() {
        let mut c = Camera::default();
        let anchor = Point::new(300.0, 200.0);
        let before = c.to_world(anchor);
        c.zoom_at(1.7, anchor);
        let after = c.to_world(anchor);
        assert!(before.distance(after) < 1e-3);
        assert!(c.zoom > Camera::default().zoom);
    }

    #[test]
    fn fit_contains_the_graph() {
        let (g, ..) = graph();
        let b = graph_bounds(&g).unwrap();
        let size = Size::new(1200.0, 700.0);
        let c = Camera::fit(b, size);
        let tl = c.to_screen(Point::new(b.x, b.y));
        let br = c.to_screen(Point::new(b.x + b.width, b.y + b.height));
        assert!(tl.x >= 0.0 && tl.y >= 0.0 && br.x <= size.width && br.y <= size.height);
    }
}
