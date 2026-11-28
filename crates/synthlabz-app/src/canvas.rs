//! The infinite node canvas: drawing, pan/zoom, selection, cable patching, knob
//! dragging and library drag-and-drop.

use crate::layout::{
    self, Camera, HEADER_H, Hit, KNOB_R, NODE_W, NodeLayout, PORT_R, Viz, cable_controls, cable_endpoints,
    hit_test,
};
use crate::style::{self, *};
use iced::alignment::Vertical;
use iced::mouse::{self, Cursor};
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke, Text, path::Arc, stroke::LineDash};
use iced::widget::text::Alignment;
use iced::{Color, Font, Pixels, Point, Radians, Rectangle, Renderer, Size, Theme, Vector, keyboard};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use synthlabz_engine::{
    Cable, Graph, InPort, InTarget, MIXER_CHANNELS, Node, NodeDescriptor, NodeId, OutPort, ParamDesc,
    SignalType, nodes,
};

/// Something that can be dragged out of the library drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryItem {
    Node(&'static str),
    Preset(&'static str),
    /// Index into the user's saved sub-patch library.
    User(usize),
}

impl LibraryItem {
    pub fn name(self) -> &'static str {
        match self {
            LibraryItem::Node(id) => nodes::find(id).map(|d| d.name).unwrap_or(id),
            LibraryItem::Preset(id) => synthlabz_engine::presets::find(id).map(|p| p.name).unwrap_or(id),
            LibraryItem::User(_) => "Sub-patch",
        }
    }
}

#[derive(Debug, Clone)]
pub enum CanvasMsg {
    Camera(Camera),
    Viewport(Size),
    Select {
        ids: Vec<NodeId>,
        additive: bool,
    },
    ClearSelection,
    SelectCable(Option<Cable>),
    BeginMove,
    MoveSelection(Vector),
    Connect(OutPort, InPort),
    Disconnect(Cable),
    Rewire {
        old: Cable,
        to: InPort,
    },
    BeginParam,
    Param(NodeId, u16, f32),
    ResetParam(NodeId, u16),
    Drop(LibraryItem, Point),
    Fit,
    /// Double-click on a container: edit its inner patch.
    Open(NodeId),
    /// Right-click on a knob: MIDI Learn.
    Learn(NodeId, u16),
}

/// Read-only view of the app state needed to draw and interact.
pub struct NodeCanvas<'a> {
    pub graph: &'a Graph,
    pub camera: Camera,
    pub selection: &'a BTreeSet<NodeId>,
    pub selected_cable: Option<Cable>,
    pub feedback: &'a [Cable],
    pub meters: &'a [[f32; 2]; MIXER_CHANNELS],
    pub library_drag: Option<LibraryItem>,
    pub viewport: Size,
    /// MIDI-learned knobs and the knob waiting for a controller.
    pub learned: Vec<(NodeId, u16)>,
    pub learning: Option<(NodeId, u16)>,
    /// Inner knobs driven by a macro of the open container.
    pub macro_marks: Vec<((NodeId, u16), u8)>,
}

#[derive(Debug, Default)]
pub enum Drag {
    #[default]
    None,
    Pan {
        last: Point,
    },
    Move {
        last: Point,
        started: bool,
    },
    Cable {
        from: OutPort,
        end: Point,
        detached: Option<Cable>,
    },
    Knob {
        node: NodeId,
        param: u16,
        start_y: f32,
        start_norm: f32,
    },
    Box {
        start: Point,
        end: Point,
    },
}

#[derive(Debug, Default)]
pub struct CanvasState {
    drag: Drag,
    hover: Option<Hit>,
    /// Cursor in canvas-local screen coordinates.
    cursor: Option<Point>,
    last_click: Option<(Instant, Hit)>,
    modifiers: keyboard::Modifiers,
}

const DOUBLE_CLICK: Duration = Duration::from_millis(350);
const KNOB_DRAG_PX: f32 = 220.0;

fn output_type(graph: &Graph, port: OutPort) -> SignalType {
    graph
        .descriptor(port.node)
        .ok()
        .and_then(|d| d.outputs.get(port.port as usize))
        .map(|p| p.ty)
        .unwrap_or(SignalType::Audio)
}

impl NodeCanvas<'_> {
    fn hit(&self, world: Point) -> Hit {
        hit_test(self.graph, world, 3.0 / self.camera.zoom)
    }

    fn param_desc(&self, node: NodeId, param: u16) -> Option<(&Node, &'static ParamDesc)> {
        let n = self.graph.nodes.get(&node)?;
        Some((n, n.descriptor()?.params.get(param as usize)?))
    }

    /// Where a dragged cable would land, if the target accepts it.
    fn drop_target(&self, from: OutPort, world: Point) -> Option<InPort> {
        let to = match self.hit(world) {
            Hit::Input(n, p) => InPort { node: n, target: InTarget::Port(p) },
            Hit::Knob(n, p) => InPort { node: n, target: InTarget::Param(p) },
            _ => return None,
        };
        self.graph.can_connect(from, to).ok().map(|_| to)
    }
}

impl canvas::Program<CanvasMsg> for NodeCanvas<'_> {
    type State = CanvasState;

    fn update(
        &self,
        state: &mut CanvasState,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<canvas::Action<CanvasMsg>> {
        use canvas::Action;
        if bounds.size() != self.viewport {
            return Some(Action::publish(CanvasMsg::Viewport(bounds.size())));
        }
        if let canvas::Event::Keyboard(keyboard::Event::ModifiersChanged(m)) = event {
            state.modifiers = *m;
            return None;
        }
        let local = cursor.position_in(bounds);
        let canvas::Event::Mouse(mouse_event) = event else { return None };

        match *mouse_event {
            mouse::Event::CursorMoved { .. } => {
                let p = local.or(state.cursor)?;
                let prev = state.cursor.replace(p);
                let world = self.camera.to_world(p);
                state.hover = local.map(|_| self.hit(world));
                match &mut state.drag {
                    Drag::Pan { last } => {
                        let delta = p - *last;
                        *last = p;
                        let cam = Camera { pan: self.camera.pan + delta, ..self.camera };
                        return Some(Action::publish(CanvasMsg::Camera(cam)).and_capture());
                    }
                    Drag::Move { last, started } => {
                        let delta = world - *last;
                        *last = world;
                        if !*started {
                            *started = true;
                            return Some(Action::publish(CanvasMsg::BeginMove).and_capture());
                        }
                        return Some(Action::publish(CanvasMsg::MoveSelection(delta)).and_capture());
                    }
                    Drag::Cable { end, .. } | Drag::Box { end, .. } => {
                        *end = world;
                        return Some(Action::request_redraw().and_capture());
                    }
                    Drag::Knob { node, param, start_y, start_norm } => {
                        let (_, desc) = self.param_desc(*node, *param)?;
                        let mut scale = 1.0 / KNOB_DRAG_PX;
                        if state.modifiers.shift() {
                            scale *= 0.1;
                        }
                        let norm = (*start_norm + (*start_y - p.y) * scale).clamp(0.0, 1.0);
                        let value = desc.from_norm(norm);
                        return Some(Action::publish(CanvasMsg::Param(*node, *param, value)).and_capture());
                    }
                    Drag::None => {
                        if self.library_drag.is_some() || prev.is_none() || local.is_some() {
                            return Some(Action::request_redraw());
                        }
                    }
                }
                None
            }
            mouse::Event::CursorLeft => {
                state.hover = None;
                if matches!(state.drag, Drag::None) {
                    state.cursor = None;
                }
                Some(Action::request_redraw())
            }
            mouse::Event::ButtonPressed(button) => {
                let p = local?;
                state.cursor = Some(p);
                let world = self.camera.to_world(p);
                let hit = self.hit(world);

                if let (mouse::Button::Right, Hit::Knob(n, k)) = (button, hit) {
                    return Some(Action::publish(CanvasMsg::Learn(n, k)).and_capture());
                }
                if matches!(button, mouse::Button::Middle | mouse::Button::Right)
                    || (button == mouse::Button::Left && state.modifiers.alt())
                {
                    state.drag = Drag::Pan { last: p };
                    return Some(Action::capture());
                }
                if button != mouse::Button::Left {
                    return None;
                }

                let now = Instant::now();
                let double = matches!(state.last_click, Some((t, h)) if now - t < DOUBLE_CLICK && h == hit);
                state.last_click = Some((now, hit));
                if double {
                    state.last_click = None;
                    let msg = match hit {
                        Hit::Knob(n, p) => Some(CanvasMsg::ResetParam(n, p)),
                        Hit::Cable(c) => Some(CanvasMsg::Disconnect(c)),
                        Hit::Header(n) | Hit::Body(n)
                            if self.graph.nodes.get(&n).is_some_and(|x| x.is_container()) =>
                        {
                            Some(CanvasMsg::Open(n))
                        }
                        Hit::None => Some(CanvasMsg::Fit),
                        _ => None,
                    };
                    if let Some(m) = msg {
                        return Some(Action::publish(m).and_capture());
                    }
                }

                match hit {
                    Hit::Output(node, port) => {
                        state.drag = Drag::Cable { from: OutPort { node, port }, end: world, detached: None };
                        Some(Action::request_redraw().and_capture())
                    }
                    Hit::Input(node, port) => {
                        let to = InPort { node, target: InTarget::Port(port) };
                        let last = self.graph.cables_into(to).last().copied();
                        match last {
                            Some(c) => {
                                state.drag = Drag::Cable { from: c.from, end: world, detached: Some(c) };
                                Some(Action::request_redraw().and_capture())
                            }
                            None => Some(Action::capture()),
                        }
                    }
                    Hit::Knob(node, param) => {
                        let (n, desc) = self.param_desc(node, param)?;
                        let start_norm = desc.to_norm(n.params[param as usize]);
                        state.drag = Drag::Knob { node, param, start_y: p.y, start_norm };
                        Some(Action::publish(CanvasMsg::BeginParam).and_capture())
                    }
                    Hit::Header(node) | Hit::Body(node) => {
                        state.drag = Drag::Move { last: world, started: false };
                        let additive = state.modifiers.shift() || state.modifiers.command();
                        if additive || !self.selection.contains(&node) {
                            return Some(
                                Action::publish(CanvasMsg::Select { ids: vec![node], additive })
                                    .and_capture(),
                            );
                        }
                        Some(Action::capture())
                    }
                    Hit::Cable(c) => Some(Action::publish(CanvasMsg::SelectCable(Some(c))).and_capture()),
                    Hit::None => {
                        state.drag = Drag::Box { start: world, end: world };
                        if state.modifiers.shift() {
                            Some(Action::capture())
                        } else {
                            Some(Action::publish(CanvasMsg::ClearSelection).and_capture())
                        }
                    }
                }
            }
            mouse::Event::ButtonReleased(_) => {
                let drag = std::mem::take(&mut state.drag);
                let world = state.cursor.map(|p| self.camera.to_world(p));
                match drag {
                    Drag::Cable { from, end, detached } => {
                        let target = self.drop_target(from, end);
                        let msg = match (target, detached) {
                            (Some(to), Some(old)) if old.to == to => None,
                            (Some(to), Some(old)) => Some(CanvasMsg::Rewire { old, to }),
                            (Some(to), None) => Some(CanvasMsg::Connect(from, to)),
                            (None, Some(old)) => Some(CanvasMsg::Disconnect(old)),
                            (None, None) => None,
                        };
                        Some(msg.map_or_else(Action::request_redraw, Action::publish).and_capture())
                    }
                    Drag::Box { start, end } => {
                        let rect = Rectangle::new(
                            Point::new(start.x.min(end.x), start.y.min(end.y)),
                            Size::new((start.x - end.x).abs(), (start.y - end.y).abs()),
                        );
                        if rect.width < 2.0 && rect.height < 2.0 {
                            return Some(Action::request_redraw());
                        }
                        let ids: Vec<NodeId> = self
                            .graph
                            .nodes
                            .iter()
                            .filter(|(_, n)| {
                                n.descriptor().is_some_and(|d| layout::layout(n, d).rect.intersects(&rect))
                            })
                            .map(|(id, _)| *id)
                            .collect();
                        let additive = state.modifiers.shift();
                        Some(Action::publish(CanvasMsg::Select { ids, additive }).and_capture())
                    }
                    Drag::None => {
                        if let (Some(item), Some(w), true) = (self.library_drag, world, local.is_some()) {
                            return Some(Action::publish(CanvasMsg::Drop(item, w)).and_capture());
                        }
                        None
                    }
                    _ => Some(Action::request_redraw().and_capture()),
                }
            }
            mouse::Event::WheelScrolled { delta } => {
                let p = local?;
                let (factor, pan) = match delta {
                    mouse::ScrollDelta::Lines { x, y } => (1.12f32.powf(y), Vector::new(x * 30.0, y * 30.0)),
                    mouse::ScrollDelta::Pixels { x, y } => (1.0025f32.powf(y), Vector::new(x, y)),
                };
                let mut cam = self.camera;
                if state.modifiers.shift() || state.modifiers.command() {
                    cam.pan += pan;
                } else {
                    cam.zoom_at(factor, p);
                }
                Some(Action::publish(CanvasMsg::Camera(cam)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &CanvasState,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        frame.fill_rectangle(Point::ORIGIN, bounds.size(), BG0);
        draw_grid(&mut frame, self.camera, bounds.size());

        let cam = self.camera;
        frame.with_save(|f| {
            f.translate(cam.pan);
            f.scale(cam.zoom);

            for cable in &self.graph.cables {
                let Some((a, b)) = cable_endpoints(self.graph, cable) else { continue };
                if let Drag::Cable { detached: Some(d), .. } = &state.drag
                    && d == cable
                {
                    continue;
                }
                let color = signal(output_type(self.graph, cable.from));
                let selected = self.selected_cable == Some(*cable);
                let hovered = state.hover == Some(Hit::Cable(*cable));
                let feedback = self.feedback.contains(cable);
                draw_cable(f, a, b, color, selected || hovered, feedback);
            }

            for (id, node) in &self.graph.nodes {
                let Some(desc) = node.descriptor() else { continue };
                draw_node(f, self, state, *id, node, desc);
            }

            if let Drag::Cable { from, end, .. } = &state.drag
                && let Some(start) =
                    self.graph.nodes.get(&from.node).and_then(|n| {
                        layout::layout(n, n.descriptor()?).outputs.get(from.port as usize).copied()
                    })
            {
                let color = signal(output_type(self.graph, *from));
                let target = self.drop_target(*from, *end);
                draw_cable(f, start, *end, color, target.is_some(), false);
                if target.is_some() {
                    f.stroke(
                        &Path::circle(*end, PORT_R + 5.0),
                        Stroke::default().with_color(color).with_width(2.0),
                    );
                }
            }

            if let Drag::Box { start, end } = &state.drag {
                let tl = Point::new(start.x.min(end.x), start.y.min(end.y));
                let size = Size::new((start.x - end.x).abs(), (start.y - end.y).abs());
                f.fill_rectangle(tl, size, with_alpha(ACCENT, 0.08));
                f.stroke(
                    &Path::rectangle(tl, size),
                    Stroke::default().with_color(with_alpha(ACCENT, 0.7)).with_width(1.0 / cam.zoom),
                );
            }

            if let (Some(item), Some(p)) = (self.library_drag, state.cursor) {
                let w = cam.to_world(p);
                let size = Size::new(NODE_W, HEADER_H + 24.0);
                f.fill(&Path::rounded_rectangle(w, size, 8.0.into()), with_alpha(ACCENT, 0.25));
                f.stroke(
                    &Path::rounded_rectangle(w, size, 8.0.into()),
                    Stroke::default().with_color(ACCENT).with_width(1.5),
                );
                f.fill_text(Text {
                    content: format!("＋ {}", item.name()),
                    position: Point::new(w.x + 12.0, w.y + 18.0),
                    color: TEXT,
                    size: Pixels(14.0),
                    align_y: Vertical::Center,
                    ..Text::default()
                });
            }
        });

        draw_hud(&mut frame, self, state, bounds.size());
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &CanvasState,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        match state.drag {
            Drag::Pan { .. } => return mouse::Interaction::Grabbing,
            Drag::Move { .. } => return mouse::Interaction::Grabbing,
            Drag::Knob { .. } => return mouse::Interaction::ResizingVertically,
            Drag::Cable { .. } => return mouse::Interaction::Crosshair,
            _ => {}
        }
        if self.library_drag.is_some() && cursor.is_over(bounds) {
            return mouse::Interaction::Copy;
        }
        match state.hover {
            Some(Hit::Output(..) | Hit::Input(..)) => mouse::Interaction::Crosshair,
            Some(Hit::Knob(..)) => mouse::Interaction::ResizingVertically,
            Some(Hit::Header(_)) => mouse::Interaction::Grab,
            Some(Hit::Cable(_)) => mouse::Interaction::Pointer,
            _ => mouse::Interaction::default(),
        }
    }
}

fn draw_grid(frame: &mut Frame, cam: Camera, size: Size) {
    let step = 40.0 * cam.zoom;
    if step < 6.0 {
        return;
    }
    let minor = with_alpha(BORDER, if cam.zoom > 0.45 { 0.35 } else { 0.15 });
    let major = with_alpha(BORDER, 0.7);
    let start_x = cam.pan.x.rem_euclid(step);
    let start_y = cam.pan.y.rem_euclid(step);
    let idx0_x = ((start_x - cam.pan.x) / step).round() as i64;
    let idx0_y = ((start_y - cam.pan.y) / step).round() as i64;
    let mut x = start_x;
    let mut i = idx0_x;
    while x < size.width {
        let c = if i.rem_euclid(5) == 0 { major } else { minor };
        frame.fill_rectangle(Point::new(x, 0.0), Size::new(1.0, size.height), c);
        x += step;
        i += 1;
    }
    let mut y = start_y;
    let mut j = idx0_y;
    while y < size.height {
        let c = if j.rem_euclid(5) == 0 { major } else { minor };
        frame.fill_rectangle(Point::new(0.0, y), Size::new(size.width, 1.0), c);
        y += step;
        j += 1;
    }
}

fn draw_cable(f: &mut Frame, a: Point, b: Point, color: Color, highlight: bool, feedback: bool) {
    let (c1, c2) = cable_controls(a, b);
    let path = Path::new(|p| {
        p.move_to(a);
        p.bezier_curve_to(c1, c2, b);
    });
    f.stroke(&path, Stroke::default().with_color(with_alpha(Color::BLACK, 0.45)).with_width(6.0));
    let width = if highlight { 3.6 } else { 2.4 };
    let mut stroke =
        Stroke::default().with_color(if highlight { mix(color, Color::WHITE, 0.25) } else { color });
    stroke = stroke.with_width(width).with_line_cap(canvas::LineCap::Round);
    if feedback {
        stroke.line_dash = LineDash { segments: &[7.0, 5.0], offset: 0 };
    }
    f.stroke(&path, stroke);
}

fn text(content: impl Into<String>, position: Point, size: f32, color: Color) -> Text {
    Text {
        content: content.into(),
        position,
        size: Pixels(size),
        color,
        align_y: Vertical::Center,
        ..Text::default()
    }
}

/// "POLY ×N" for poly containers, "SUB" for sub-patches.
fn container_badge(node: &Node) -> Option<String> {
    let voices = node.params.get(synthlabz_engine::nodes::container::PARAM_VOICES)?.round();
    let badge = if voices > 1.0 { format!("POLY ×{voices}") } else { "SUB".into() };
    node.is_container().then_some(badge)
}

fn draw_node(
    f: &mut Frame,
    cv: &NodeCanvas<'_>,
    state: &CanvasState,
    id: NodeId,
    node: &Node,
    desc: &NodeDescriptor,
) {
    let l = layout::layout(node, desc);
    let cat = category(desc.category);
    let selected = cv.selection.contains(&id);
    let r = l.rect;

    // Containers look like a stack of cards.
    if node.is_container() {
        for k in [2.0, 1.0] {
            let o = 5.0 * k;
            f.fill(
                &Path::rounded_rectangle(Point::new(r.x + o, r.y - o), r.size(), 10.0.into()),
                mix(BG2, cat, 0.08 * k),
            );
            f.stroke(
                &Path::rounded_rectangle(Point::new(r.x + o, r.y - o), r.size(), 10.0.into()),
                Stroke::default().with_color(with_alpha(cat, 0.35)).with_width(1.0),
            );
        }
    }
    // Shadow + body.
    f.fill(
        &Path::rounded_rectangle(Point::new(r.x + 2.0, r.y + 6.0), r.size(), 10.0.into()),
        with_alpha(Color::BLACK, 0.35),
    );
    f.fill(&Path::rounded_rectangle(r.position(), r.size(), 10.0.into()), BG2);
    // Header.
    f.fill(
        &Path::rounded_rectangle(r.position(), Size::new(r.width, HEADER_H), iced::border::top(10.0)),
        mix(BG2, cat, 0.16),
    );
    f.fill_rectangle(Point::new(r.x, r.y + HEADER_H - 2.0), Size::new(r.width, 2.0), with_alpha(cat, 0.8));
    f.fill(&Path::circle(Point::new(r.x + 14.0, r.y + HEADER_H / 2.0 - 1.0), 4.0), cat);
    let title = node.label.clone().unwrap_or_else(|| desc.name.to_string());
    f.fill_text(Text {
        font: Font { weight: iced::font::Weight::Semibold, ..Font::DEFAULT },
        ..text(title, Point::new(r.x + 26.0, r.y + HEADER_H / 2.0 - 1.0), 13.5, TEXT)
    });
    f.fill_text(Text {
        align_x: Alignment::Right,
        ..text(
            container_badge(node).unwrap_or_else(|| format!("#{}", id.0)),
            Point::new(r.x + r.width - 10.0, r.y + HEADER_H / 2.0 - 1.0),
            10.5,
            TEXT_FAINT,
        )
    });
    let border = if selected {
        Stroke::default().with_color(ACCENT).with_width(2.0)
    } else {
        Stroke::default().with_color(BORDER).with_width(1.0)
    };
    f.stroke(&Path::rounded_rectangle(r.position(), r.size(), 10.0.into()), border);

    // Ports.
    let hovered_port = state.hover;
    for (i, (pt, port)) in l.inputs.iter().zip(desc.inputs).enumerate() {
        let to = InPort { node: id, target: InTarget::Port(i as u16) };
        let connected = cv.graph.cables_into(to).next().is_some();
        draw_port(f, *pt, port.ty, connected, hovered_port == Some(Hit::Input(id, i as u16)));
        f.fill_text(text(port.name, Point::new(pt.x + 12.0, pt.y), 11.0, TEXT_DIM));
    }
    for (i, (pt, port)) in l.outputs.iter().zip(desc.outputs).enumerate() {
        let connected = cv.graph.cables.iter().any(|c| c.from == OutPort { node: id, port: i as u16 });
        draw_port(f, *pt, port.ty, connected, hovered_port == Some(Hit::Output(id, i as u16)));
        f.fill_text(Text {
            align_x: Alignment::Right,
            ..text(port.name, Point::new(pt.x - 12.0, pt.y), 11.0, TEXT_DIM)
        });
    }

    if let Some((viz, rect)) = l.viz {
        draw_viz(f, viz, rect, node, desc, cv.meters, cat);
    }

    for (i, (center, pdesc)) in l.knobs.iter().zip(desc.params).enumerate() {
        let value = node.params.get(i).copied().unwrap_or(pdesc.default);
        let modulated =
            cv.graph.cables_into(InPort { node: id, target: InTarget::Param(i as u16) }).next().is_some();
        let active = matches!(state.drag, Drag::Knob { node, param, .. } if node == id && param == i as u16)
            || state.hover == Some(Hit::Knob(id, i as u16));
        let label = synthlabz_engine::macros::macro_name(node, i).unwrap_or(pdesc.name);
        draw_knob(f, *center, pdesc, label, value, cat, modulated, active);
        let key = (id, i as u16);
        draw_midi_mark(f, *center, cv.learned.contains(&key), cv.learning == Some(key));
        if let Some((_, m)) = cv.macro_marks.iter().find(|(k, _)| *k == key) {
            draw_macro_mark(f, *center, *m);
        }
    }
    let _ = &l as &NodeLayout;
}

/// MIDI badge on learned knobs; a MIDI-coloured ring while learning.
fn draw_midi_mark(f: &mut Frame, c: Point, learned: bool, learning: bool) {
    if learning {
        f.stroke(&Path::circle(c, KNOB_R + 5.0), Stroke::default().with_color(MIDI).with_width(2.0));
        f.fill_text(Text {
            align_x: Alignment::Center,
            ..text("MIDI?", Point::new(c.x, c.y - KNOB_R - 11.0), 10.0, MIDI)
        });
    }
    if learned {
        let p = Point::new(c.x - KNOB_R, c.y - KNOB_R + 2.0);
        f.fill(&Path::circle(p, 4.5), MIDI);
        f.fill(&Path::circle(p, 1.8), BG0);
    }
}

/// Knob captions fit the knob spacing; longer (user) names get an ellipsis.
fn short_label(label: &str) -> String {
    const MAX: usize = 9;
    match label.chars().count() > MAX {
        true => label.chars().take(MAX - 1).chain(std::iter::once('…')).collect(),
        false => label.to_string(),
    }
}

/// "M2"-style tag on knobs driven by a container macro.
fn draw_macro_mark(f: &mut Frame, c: Point, index: u8) {
    let p = Point::new(c.x + KNOB_R - 2.0, c.y + KNOB_R - 3.0);
    f.fill(
        &Path::rounded_rectangle(Point::new(p.x - 9.0, p.y - 6.0), Size::new(18.0, 12.0), 3.0.into()),
        ACCENT,
    );
    f.fill_text(Text { align_x: Alignment::Center, ..text(format!("M{}", index + 1), p, 9.0, TEXT) });
}

fn draw_port(f: &mut Frame, pt: Point, ty: SignalType, connected: bool, hovered: bool) {
    let color = signal(ty);
    let r = if hovered { PORT_R + 1.5 } else { PORT_R };
    f.fill(&Path::circle(pt, r + 2.0), BG2);
    if connected {
        f.fill(&Path::circle(pt, r), color);
        f.fill(&Path::circle(pt, r * 0.4), BG0);
    } else {
        f.fill(&Path::circle(pt, r), BG0);
        f.stroke(&Path::circle(pt, r), Stroke::default().with_color(color).with_width(1.8));
    }
    if ty == SignalType::Midi {
        f.stroke(
            &Path::circle(pt, r + 2.5),
            Stroke::default().with_color(with_alpha(color, 0.5)).with_width(1.0),
        );
    }
}

const KNOB_START: f32 = std::f32::consts::PI * 0.75;
const KNOB_SWEEP: f32 = std::f32::consts::PI * 1.5;

fn arc(center: Point, radius: f32, from: f32, to: f32) -> Path {
    Path::new(|p| {
        p.arc(Arc { center, radius, start_angle: Radians(from), end_angle: Radians(to) });
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_knob(
    f: &mut Frame,
    c: Point,
    desc: &ParamDesc,
    label: &str,
    value: f32,
    tint: Color,
    modulated: bool,
    active: bool,
) {
    let norm = desc.to_norm(value);
    let track = Stroke::default().with_color(BG0).with_width(4.0).with_line_cap(canvas::LineCap::Round);
    f.stroke(&arc(c, KNOB_R, KNOB_START, KNOB_START + KNOB_SWEEP), track);
    let zero = if desc.min < 0.0 && desc.max > 0.0 { desc.to_norm(0.0) } else { 0.0 };
    let (a, b) = if norm >= zero { (zero, norm) } else { (norm, zero) };
    if b - a > 0.001 {
        let color = if modulated { CV } else { tint };
        f.stroke(
            &arc(c, KNOB_R, KNOB_START + a * KNOB_SWEEP, KNOB_START + b * KNOB_SWEEP),
            Stroke::default().with_color(color).with_width(4.0).with_line_cap(canvas::LineCap::Round),
        );
    }
    f.fill(&Path::circle(c, KNOB_R - 5.0), if active { BG3 } else { mix(BG2, BG3, 0.6) });
    let angle = KNOB_START + norm * KNOB_SWEEP;
    let tip = Point::new(c.x + angle.cos() * (KNOB_R - 6.0), c.y + angle.sin() * (KNOB_R - 6.0));
    f.stroke(
        &Path::line(Point::new(c.x + angle.cos() * 2.0, c.y + angle.sin() * 2.0), tip),
        Stroke::default().with_color(TEXT).with_width(2.0).with_line_cap(canvas::LineCap::Round),
    );
    if modulated {
        f.fill(&Path::circle(Point::new(c.x + KNOB_R, c.y - KNOB_R + 2.0), 3.5), CV);
    }
    let label_y = c.y + KNOB_R + 9.0;
    f.fill_text(Text {
        align_x: Alignment::Center,
        ..text(short_label(label), Point::new(c.x, label_y), 10.0, TEXT_DIM)
    });
    let v = desc.format(value);
    let color = if active { TEXT } else { TEXT_FAINT };
    f.fill_text(Text { align_x: Alignment::Center, ..text(v, Point::new(c.x, label_y + 11.0), 10.0, color) });
}

fn draw_viz(
    f: &mut Frame,
    viz: Viz,
    rect: Rectangle,
    node: &Node,
    desc: &NodeDescriptor,
    meters: &[[f32; 2]; MIXER_CHANNELS],
    tint: Color,
) {
    f.fill(&Path::rounded_rectangle(rect.position(), rect.size(), 6.0.into()), color_lcd());
    let p = |i: usize| node.params.get(i).copied().unwrap_or_else(|| desc.params[i].default);
    let inner =
        Rectangle { x: rect.x + 6.0, y: rect.y + 6.0, width: rect.width - 12.0, height: rect.height - 12.0 };
    let line = |points: &[Point]| {
        Path::new(|b| {
            if let Some(first) = points.first() {
                b.move_to(*first);
                for pt in &points[1..] {
                    b.line_to(*pt);
                }
            }
        })
    };
    let stroke = Stroke::default().with_color(tint).with_width(1.8).with_line_join(canvas::LineJoin::Round);
    match viz {
        Viz::Wave => {
            let shape = p(0) as u32;
            let pw = if desc.id == "osc.vco" { p(3) } else { 0.5 };
            let n = 96;
            let pts: Vec<Point> = (0..=n)
                .map(|i| {
                    let t = (i as f32 / n as f32 * 2.0).fract();
                    let v = match shape {
                        0 => (t * std::f32::consts::TAU).sin(),
                        1 => 1.0 - 4.0 * (t - 0.5).abs(),
                        2 => 2.0 * t - 1.0,
                        3 => {
                            if t < pw {
                                1.0
                            } else {
                                -1.0
                            }
                        }
                        _ => [0.3, -0.7, 0.9, -0.2][((i * 4) / (n + 1)).min(3)],
                    };
                    Point::new(
                        inner.x + inner.width * i as f32 / n as f32,
                        inner.center_y() - v * inner.height * 0.45,
                    )
                })
                .collect();
            f.stroke(&line(&pts), stroke);
        }
        Viz::Envelope => {
            let env =
                nodes::env::preview(&[p(0), p(1), p(2), p(3)], (p(0) + p(1) + p(3)).max(0.05) * 0.6, 96);
            let pts: Vec<Point> = env
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    Point::new(inner.x + inner.width * i as f32 / 95.0, inner.y + inner.height * (1.0 - v))
                })
                .collect();
            let mut fill_pts = pts.clone();
            fill_pts.push(Point::new(inner.x + inner.width, inner.y + inner.height));
            fill_pts.push(Point::new(inner.x, inner.y + inner.height));
            f.fill(&line(&fill_pts), with_alpha(tint, 0.15));
            f.stroke(&line(&pts), stroke);
        }
        Viz::Filter => {
            let (mode, fc, res) = (p(0) as u32, p(1), p(2));
            let q_inv = 2.0 - 1.98 * res;
            let n = 96;
            let pts: Vec<Point> = (0..=n)
                .map(|i| {
                    let freq = 20.0 * 1000f32.powf(i as f32 / n as f32);
                    let w = freq / fc;
                    let den = ((1.0 - w * w).powi(2) + (w * q_inv).powi(2)).sqrt().max(1e-6);
                    let mag = match mode {
                        0 => 1.0 / den,
                        1 => w * q_inv / den,
                        2 => w * w / den,
                        _ => (1.0 - w * w).abs() / den,
                    };
                    let db = (20.0 * mag.max(1e-5).log10()).clamp(-36.0, 18.0);
                    let y = inner.y + inner.height * (1.0 - (db + 36.0) / 54.0);
                    Point::new(inner.x + inner.width * i as f32 / n as f32, y)
                })
                .collect();
            let zero_db = inner.y + inner.height * (1.0 - 36.0 / 54.0);
            f.fill_rectangle(
                Point::new(inner.x, zero_db),
                Size::new(inner.width, 1.0),
                with_alpha(TEXT_FAINT, 0.4),
            );
            f.stroke(&line(&pts), stroke);
        }
        Viz::Meter => {
            let ch = ((p(0).round() as usize).max(1) - 1).min(MIXER_CHANNELS - 1);
            for (side, level) in meters[ch].iter().enumerate() {
                let y = inner.y + side as f32 * (inner.height / 2.0) + 2.0;
                let h = inner.height / 2.0 - 4.0;
                f.fill_rectangle(Point::new(inner.x, y), Size::new(inner.width, h), BG2);
                let db = 20.0 * level.max(1e-5).log10();
                let norm = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
                let color = if db > -1.0 {
                    DANGER
                } else if db > -9.0 {
                    WARN
                } else {
                    OK
                };
                f.fill_rectangle(Point::new(inner.x, y), Size::new(inner.width * norm, h), color);
            }
            f.fill_text(text(
                format!("CH {}", ch + 1),
                Point::new(inner.x + 4.0, inner.center_y()),
                10.0,
                with_alpha(TEXT, 0.8),
            ));
        }
        Viz::Steps => {
            let len = p(8).round().clamp(1.0, 8.0) as usize;
            let w = inner.width / 8.0;
            for i in 0..8 {
                let v = (p(i) + 24.0) / 48.0;
                let h = (inner.height * v).max(2.0);
                let color = if i < len { tint } else { with_alpha(TEXT_FAINT, 0.4) };
                f.fill_rectangle(
                    Point::new(inner.x + i as f32 * w + 2.0, inner.y + inner.height - h),
                    Size::new(w - 4.0, h),
                    color,
                );
            }
        }
    }
}

fn color_lcd() -> Color {
    iced::color!(0x07090d)
}

fn draw_hud(frame: &mut Frame, cv: &NodeCanvas<'_>, state: &CanvasState, size: Size) {
    // Zoom indicator.
    frame.fill_text(text(
        format!("{:.0}%", cv.camera.zoom * 100.0),
        Point::new(12.0, size.height - 14.0),
        11.0,
        TEXT_FAINT,
    ));
    if cv.graph.nodes.is_empty() {
        let c = Point::new(size.width / 2.0, size.height / 2.0);
        frame.fill_text(Text {
            align_x: Alignment::Center,
            ..text("Arraste nodes da biblioteca para começar", c, 16.0, TEXT_DIM)
        });
        frame.fill_text(Text {
            align_x: Alignment::Center,
            ..text(
                "ou escolha um preset — Subtractive Voice, FM Pair…",
                Point::new(c.x, c.y + 24.0),
                12.0,
                TEXT_FAINT,
            )
        });
    }
    // Tooltip for ports / knobs.
    let (Some(hit), Some(cursor)) = (state.hover, state.cursor) else { return };
    if !matches!(state.drag, Drag::None) {
        return;
    }
    let tip = match hit {
        Hit::Input(n, p) => cv
            .graph
            .descriptor(n)
            .ok()
            .and_then(|d| d.inputs.get(p as usize))
            .map(|port| format!("in · {} · {:?}", port.name, port.ty)),
        Hit::Output(n, p) => cv
            .graph
            .descriptor(n)
            .ok()
            .and_then(|d| d.outputs.get(p as usize))
            .map(|port| format!("out · {} · {:?}", port.name, port.ty)),
        Hit::Knob(n, p) => cv.param_desc(n, p).map(|(node, d)| {
            format!(
                "{} = {}  · arraste ↕ (Shift = fino) · duplo-clique = reset",
                d.name,
                d.format(node.params[p as usize])
            )
        }),
        Hit::Cable(_) => Some("cabo · clique para selecionar · duplo-clique ou Del para remover".into()),
        _ => None,
    };
    if let Some(tip) = tip {
        let w = tip.chars().count() as f32 * 6.4 + 16.0;
        let pos = Point::new((cursor.x + 14.0).min(size.width - w - 4.0), cursor.y + 18.0);
        frame.fill(
            &Path::rounded_rectangle(pos, Size::new(w, 22.0), 6.0.into()),
            with_alpha(style::BG3, 0.96),
        );
        frame.stroke(
            &Path::rounded_rectangle(pos, Size::new(w, 22.0), 6.0.into()),
            Stroke::default().with_color(BORDER).with_width(1.0),
        );
        frame.fill_text(text(tip, Point::new(pos.x + 8.0, pos.y + 11.0), 11.5, TEXT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::{Event, mouse};
    use iced_test::simulator::Simulator;

    const SIZE: Size = Size::new(1200.0, 700.0);

    fn graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let osc = g.add_node("osc.vco", [40.0, 40.0]).unwrap();
        let flt = g.add_node("flt.svf", [500.0, 40.0]).unwrap();
        (g, osc, flt)
    }

    fn port_points(g: &Graph, osc: NodeId, flt: NodeId) -> (Point, Point, Point) {
        let lo = layout::layout(&g.nodes[&osc], g.nodes[&osc].descriptor().unwrap());
        let lf = layout::layout(&g.nodes[&flt], g.nodes[&flt].descriptor().unwrap());
        (lo.outputs[0], lf.inputs[0], lf.knobs[1])
    }

    /// Runs `events` against a canvas over `g` with an identity camera. The
    /// simulator does not track `CursorMoved`, so the cursor is pointed at every
    /// move explicitly and kept for the following events.
    fn run(
        g: &Graph,
        selection: &BTreeSet<NodeId>,
        drag: Option<LibraryItem>,
        events: Vec<Event>,
    ) -> Vec<CanvasMsg> {
        let meters = [[0.0; 2]; MIXER_CHANNELS];
        let program = NodeCanvas {
            graph: g,
            camera: Camera { pan: Vector::new(0.0, 0.0), zoom: 1.0 },
            selection,
            selected_cable: None,
            feedback: &[],
            meters: &meters,
            library_drag: drag,
            viewport: SIZE,
            learned: Vec::new(),
            learning: None,
            macro_marks: Vec::new(),
        };
        let element: iced::Element<'_, CanvasMsg> =
            iced::widget::canvas(program).width(iced::Fill).height(iced::Fill).into();
        let mut sim = Simulator::with_size(Default::default(), SIZE, element);
        for e in events {
            if let Event::Mouse(mouse::Event::CursorMoved { position }) = e {
                sim.point_at(position);
            }
            sim.simulate([e]);
        }
        sim.into_messages().collect()
    }

    fn moved(p: Point) -> Event {
        Event::Mouse(mouse::Event::CursorMoved { position: p })
    }
    fn press() -> Event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
    }
    fn release() -> Event {
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
    }

    #[test]
    fn dragging_from_output_to_input_connects() {
        let (g, osc, flt) = graph();
        let (out_pt, in_pt, _) = port_points(&g, osc, flt);
        let msgs = run(&g, &BTreeSet::new(), None, vec![moved(out_pt), press(), moved(in_pt), release()]);
        let expected = (OutPort { node: osc, port: 0 }, InPort { node: flt, target: InTarget::Port(0) });
        assert!(
            msgs.iter().any(|m| matches!(m, CanvasMsg::Connect(a, b) if (*a, *b) == expected)),
            "{msgs:?}"
        );
    }

    #[test]
    fn dropping_a_cable_on_a_knob_modulates_the_parameter() {
        let (g, osc, flt) = graph();
        let (out_pt, _, knob) = port_points(&g, osc, flt);
        let msgs = run(&g, &BTreeSet::new(), None, vec![moved(out_pt), press(), moved(knob), release()]);
        assert!(
            msgs.iter()
                .any(|m| matches!(m, CanvasMsg::Connect(_, InPort { target: InTarget::Param(1), .. }))),
            "{msgs:?}"
        );
    }

    #[test]
    fn dragging_a_connected_input_away_disconnects() {
        let (mut g, osc, flt) = graph();
        let (out_pt, in_pt, _) = port_points(&g, osc, flt);
        g.connect(OutPort { node: osc, port: 0 }, InPort { node: flt, target: InTarget::Port(0) }).unwrap();
        let empty = Point::new(400.0, 650.0);
        let msgs = run(&g, &BTreeSet::new(), None, vec![moved(in_pt), press(), moved(empty), release()]);
        assert!(msgs.iter().any(|m| matches!(m, CanvasMsg::Disconnect(_))), "{msgs:?}");
        let _ = out_pt;
    }

    #[test]
    fn long_knob_labels_are_shortened() {
        assert_eq!(short_label("cutoff"), "cutoff");
        assert_eq!(short_label("Ressonância"), "Ressonân…");
    }

    #[test]
    fn right_click_on_a_knob_starts_midi_learn_and_elsewhere_pans() {
        let (g, osc, flt) = graph();
        let (_, _, knob) = port_points(&g, osc, flt);
        let right = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right));
        let msgs = run(&g, &BTreeSet::new(), None, vec![moved(knob), right.clone()]);
        assert!(matches!(msgs.as_slice(), [CanvasMsg::Learn(n, 1)] if *n == flt), "{msgs:?}");
        let empty = Point::new(400.0, 650.0);
        let msgs =
            run(&g, &BTreeSet::new(), None, vec![moved(empty), right, moved(Point::new(420.0, 660.0))]);
        assert!(msgs.iter().any(|m| matches!(m, CanvasMsg::Camera(_))), "{msgs:?}");
    }

    #[test]
    fn knob_drag_up_increases_the_value() {
        let (g, osc, flt) = graph();
        let (_, _, knob) = port_points(&g, osc, flt);
        let up = Point::new(knob.x, knob.y - 60.0);
        let msgs = run(&g, &BTreeSet::new(), None, vec![moved(knob), press(), moved(up), release()]);
        assert!(matches!(msgs.first(), Some(CanvasMsg::BeginParam)), "{msgs:?}");
        let before = g.nodes[&flt].params[1];
        let value = msgs.iter().find_map(|m| match m {
            CanvasMsg::Param(n, 1, v) if *n == flt => Some(*v),
            _ => None,
        });
        assert!(value.is_some_and(|v| v > before), "{msgs:?}");
    }

    #[test]
    fn header_drag_selects_and_moves() {
        let (g, osc, _) = graph();
        let header = Point::new(120.0, 52.0);
        let msgs = run(
            &g,
            &BTreeSet::new(),
            None,
            vec![
                moved(header),
                press(),
                moved(Point::new(130.0, 60.0)),
                moved(Point::new(150.0, 80.0)),
                release(),
            ],
        );
        assert!(
            matches!(&msgs[0], CanvasMsg::Select { ids, additive: false } if ids == &vec![osc]),
            "{msgs:?}"
        );
        assert!(msgs.iter().any(|m| matches!(m, CanvasMsg::BeginMove)));
        assert!(msgs.iter().any(|m| matches!(m, CanvasMsg::MoveSelection(d) if d.x > 0.0 && d.y > 0.0)));
    }

    #[test]
    fn box_selection_selects_intersecting_nodes() {
        let (g, osc, flt) = graph();
        let msgs = run(
            &g,
            &BTreeSet::new(),
            None,
            vec![moved(Point::new(5.0, 5.0)), press(), moved(Point::new(1100.0, 120.0)), release()],
        );
        assert!(
            msgs.iter().any(
                |m| matches!(m, CanvasMsg::Select { ids, .. } if ids.contains(&osc) && ids.contains(&flt))
            ),
            "{msgs:?}"
        );
    }

    #[test]
    fn releasing_a_library_drag_over_the_canvas_drops_the_node() {
        let (g, ..) = graph();
        let at = Point::new(300.0, 500.0);
        let msgs = run(&g, &BTreeSet::new(), Some(LibraryItem::Node("fx.delay")), vec![moved(at), release()]);
        assert!(
            msgs.iter().any(|m| matches!(m, CanvasMsg::Drop(LibraryItem::Node("fx.delay"), p) if *p == at)),
            "{msgs:?}"
        );
    }

    #[test]
    fn wheel_zooms_around_the_cursor() {
        let (g, ..) = graph();
        let at = Point::new(600.0, 300.0);
        let wheel =
            Event::Mouse(mouse::Event::WheelScrolled { delta: mouse::ScrollDelta::Lines { x: 0.0, y: 2.0 } });
        let msgs = run(&g, &BTreeSet::new(), None, vec![moved(at), wheel]);
        let cam = msgs.iter().find_map(|m| match m {
            CanvasMsg::Camera(c) => Some(*c),
            _ => None,
        });
        let cam = cam.expect("camera message");
        assert!(cam.zoom > 1.0);
        assert!(cam.to_world(at).distance(at) < 1e-3, "anchor stays put");
    }
}
