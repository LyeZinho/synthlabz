//! Inspector: parameters and connections of the selection, or a patch overview.

use crate::app::{App, Message};
use crate::style::*;
use iced::widget::{
    Column, button, column, container, mouse_area, pick_list, row, rule, scrollable, slider, space, text,
    text_input,
};
use iced::{Alignment, Element, Fill};
use synthlabz_engine::macros::{self, MACROS};
use synthlabz_engine::{Graph, InPort, InTarget, NodeId};

fn node_name(graph: &Graph, id: NodeId) -> String {
    graph
        .nodes
        .get(&id)
        .map(|n| n.label.clone().or_else(|| n.descriptor().map(|d| d.name.to_string())).unwrap_or_default())
        .map(|n| format!("{n} #{}", id.0))
        .unwrap_or_else(|| format!("#{}", id.0))
}

/// MIDI Learn control of one parameter: mapped source (click to remove),
/// "learning" state, or a small button to start learning.
fn midi_badge(app: &App, id: NodeId, param: u16) -> Element<'_, Message> {
    let target = app.param_ref(id, param);
    let source = target.as_ref().and_then(|t| app.session.binding_for(t));
    let (label, color, msg) = match (app.learning_in_scope() == Some((id, param)), source) {
        (true, _) => ("a aprender… mova um controlo".to_string(), MIDI, Message::Learn(id, param)),
        (false, Some(src)) => (format!("{}  ×", src.label()), MIDI, Message::Unlearn(id, param)),
        (false, None) => ("MIDI".to_string(), TEXT_FAINT, Message::Learn(id, param)),
    };
    button(text(label).size(10).color(color)).padding([0, 5]).style(ghost).on_press(msg).into()
}

/// Entry of the per-parameter macro picker.
#[derive(Debug, Clone, PartialEq)]
struct MacroChoice {
    index: Option<usize>,
    label: String,
}

impl std::fmt::Display for MacroChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

fn macro_label(container: &synthlabz_engine::Node, i: usize) -> String {
    macros::macro_name(container, i).map_or_else(|| format!("Macro {}", i + 1), str::to_string)
}

/// Inside a container: which macro drives inner `id.param`.
fn macro_picker(app: &App, id: NodeId, param: u16) -> Option<Element<'_, Message>> {
    let (cid, c) = app.open_container()?;
    let none = MacroChoice { index: None, label: "sem macro".into() };
    let choices: Vec<MacroChoice> = std::iter::once(none.clone())
        .chain((0..MACROS).map(|i| MacroChoice { index: Some(i), label: macro_label(c, i) }))
        .collect();
    let current = macros::macro_of(c, id, param);
    let selected = choices.iter().find(|m| m.index == current).cloned().unwrap_or(none);
    let picker = pick_list(choices, Some(selected), move |m: MacroChoice| Message::AssignMacro {
        container: cid,
        index: m.index,
        inner: id,
        param,
    })
    .text_size(10)
    .padding([1, 6]);
    Some(picker.into())
}

/// Name field and targets (with their ranges) of each macro of a container.
fn macros_panel(app: &App, id: NodeId) -> Element<'_, Message> {
    let Some(c) = app.session.graph().nodes.get(&id) else { return space::vertical().height(0).into() };
    let inner = c.subgraph.as_deref();
    let mut col = Column::new().spacing(8).push(text("MACROS").size(11).color(TEXT_FAINT));
    for i in 0..MACROS {
        let name = c.macros.get(i).map(|m| m.name.clone()).unwrap_or_default();
        let field = text_input(&format!("Macro {}", i + 1), &name)
            .on_input(move |s| Message::RenameMacro(id, i, s))
            .size(12)
            .padding([4, 8])
            .style(input);
        let mut block = column![field].spacing(4);
        let targets = c.macros.get(i).map(|m| m.targets.as_slice()).unwrap_or_default();
        for (t_idx, t) in targets.iter().enumerate() {
            let pname = inner
                .and_then(|g| g.descriptor(t.node).ok())
                .and_then(|d| d.params.get(t.param as usize))
                .map_or("?", |p| p.name);
            let who = inner.map_or_else(String::new, |g| node_name(g, t.node));
            let (lo, hi) = (t.lo, t.hi);
            let range = move |lo: f32, hi: f32| Message::MacroRange {
                container: id,
                index: i,
                target: t_idx,
                lo,
                hi,
            };
            block = block.push(
                column![
                    row![
                        text(format!("{who} · {pname}")).size(11).color(TEXT_DIM),
                        space::horizontal(),
                        button(text("×").size(11)).padding([0, 6]).style(ghost).on_press(
                            Message::AssignMacro {
                                container: id,
                                index: None,
                                inner: t.node,
                                param: t.param
                            }
                        ),
                    ]
                    .align_y(Alignment::Center),
                    row![
                        text("de").size(10).color(TEXT_FAINT),
                        slider(0.0f32..=1.0, lo, move |v| range(v, hi)).step(0.01f32),
                        text("a").size(10).color(TEXT_FAINT),
                        slider(0.0f32..=1.0, hi, move |v| range(lo, v)).step(0.01f32),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(2),
            );
        }
        if targets.is_empty() {
            block = block.push(text("sem alvos").size(10).color(TEXT_FAINT));
        }
        col = col.push(block);
    }
    col.push(
        text("Abra o container e escolha a macro em cada parâmetro (seletor no inspector).")
            .size(11)
            .color(TEXT_FAINT),
    )
    .into()
}

fn kv<'a>(k: &'a str, v: String) -> Element<'a, Message> {
    row![text(k).size(12).color(TEXT_DIM), space::horizontal(), text(v).size(12)].into()
}

/// Voices, open / save actions of a container node.
fn container_panel(app: &App, id: NodeId) -> Element<'_, Message> {
    use std::sync::atomic::Ordering::Relaxed;
    let mut lanes = row![].spacing(3);
    if let Some(m) = app.session.voice_monitor(id).filter(|_| app.session.scope().is_empty()) {
        let voices = m.voices.load(Relaxed) as usize;
        for v in 0..voices {
            let note = m.notes[v].load(Relaxed);
            let awake = m.awake[v].load(Relaxed) != 0;
            let (label, color) = match (note, awake) {
                (0, false) => ("·".to_string(), TEXT_FAINT),
                (0, true) => ("~".to_string(), TEXT_DIM),
                (n, _) => (crate::keyboard::note_name(n - 1), GATE),
            };
            lanes = lanes.push(container(text(label).size(10).color(color)).padding([3, 4]).style(lcd));
        }
    }
    column![
        text("VOZES").size(11).color(TEXT_FAINT),
        scrollable(lanes).direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new().width(2).scroller_width(2)
        )),
        row![
            button(text("Abrir").size(12)).style(tool).padding([4, 10]).on_press(Message::OpenContainer(id)),
            button(text("Guardar na biblioteca").size(12))
                .style(tool)
                .padding([4, 10])
                .on_press(Message::SaveToLibrary(id)),
        ]
        .spacing(6),
        text("voices = 1 → sub-patch (sempre ativo); >1 → polifonia com roubo de vozes.")
            .size(11)
            .color(TEXT_FAINT),
        rule::horizontal(1),
        macros_panel(app, id),
    ]
    .spacing(6)
    .into()
}

fn node_view(app: &App, id: NodeId) -> Element<'_, Message> {
    let graph = app.session.scoped_graph();
    let Some(node) = graph.nodes.get(&id) else { return text("").into() };
    let Some(desc) = node.descriptor() else { return text("Tipo desconhecido").into() };

    let mut params = Column::new().spacing(10);
    for (i, p) in desc.params.iter().enumerate() {
        let value = node.params[i];
        let norm = p.to_norm(value);
        let mods: Vec<String> = graph
            .cables_into(InPort { node: id, target: InTarget::Param(i as u16) })
            .map(|c| node_name(graph, c.from.node))
            .collect();
        let pdesc = *p;
        let learnable = synthlabz_engine::midimap::learnable(node, i);
        let badge: Element<'_, Message> =
            if learnable { midi_badge(app, id, i as u16) } else { space::horizontal().width(0).into() };
        let slider = slider(0.0f32..=1.0, norm, move |n| Message::InspectorParam(id, i, pdesc.from_norm(n)))
            .step(0.001f32)
            .default(p.to_norm(p.default))
            .on_release(Message::InspectorGestureEnd);
        let slider: Element<'_, Message> = if learnable {
            mouse_area(slider).on_right_press(Message::Learn(id, i as u16)).into()
        } else {
            slider.into()
        };
        let picker = learnable.then(|| macro_picker(app, id, i as u16)).flatten();
        let picker = picker.unwrap_or_else(|| space::horizontal().width(0).into());
        let label = macros::macro_name(node, i).unwrap_or(p.name);
        let mut col = column![
            row![
                text(label).size(12).color(TEXT_DIM),
                badge,
                picker,
                space::horizontal(),
                text(p.format(value)).size(12)
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            slider,
        ]
        .spacing(4);
        if !mods.is_empty() {
            col = col.push(text(format!("∿ modulado por {}", mods.join(", "))).size(11).color(CV));
        }
        params = params.push(col);
    }
    if desc.params.is_empty() {
        params = params.push(text("Sem parâmetros").size(12).color(TEXT_FAINT));
    }

    let mut wiring = Column::new().spacing(4);
    for (i, port) in desc.inputs.iter().enumerate() {
        let srcs: Vec<String> = graph
            .cables_into(InPort { node: id, target: InTarget::Port(i as u16) })
            .map(|c| node_name(graph, c.from.node))
            .collect();
        let v = if srcs.is_empty() { "—".to_string() } else { srcs.join(", ") };
        wiring = wiring.push(
            row![
                text("●").size(9).color(signal(port.ty)),
                text(format!("{} ← {v}", port.name)).size(11).color(TEXT_DIM)
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
    }
    for (i, port) in desc.outputs.iter().enumerate() {
        let dsts: Vec<String> = graph
            .cables
            .iter()
            .filter(|c| c.from.node == id && c.from.port == i as u16)
            .map(|c| node_name(graph, c.to.node))
            .collect();
        let v = if dsts.is_empty() { "—".to_string() } else { dsts.join(", ") };
        wiring = wiring.push(
            row![
                text("●").size(9).color(signal(port.ty)),
                text(format!("{} → {v}", port.name)).size(11).color(TEXT_DIM)
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
    }

    let label = node.label.clone().unwrap_or_default();
    column![
        row![
            text("●").size(12).color(category(desc.category)),
            text(desc.name).size(16),
            space::horizontal(),
            text(format!("#{}", id.0)).size(12).color(TEXT_FAINT),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        text(desc.description).size(12).color(TEXT_DIM),
        text_input(desc.name, &label)
            .on_input(move |s| Message::Rename(id, s))
            .size(12)
            .padding([5, 8])
            .style(input),
        rule::horizontal(1),
        if node.is_container() { container_panel(app, id) } else { space::vertical().height(0).into() },
        params,
        rule::horizontal(1),
        text("LIGAÇÕES").size(11).color(TEXT_FAINT),
        wiring,
        row![
            button(text("Duplicar").size(12))
                .style(tool)
                .padding([4, 10])
                .on_press(Message::DuplicateSelection),
            button(text("Apagar").size(12)).style(tool).padding([4, 10]).on_press(Message::DeleteSelection),
        ]
        .spacing(6),
    ]
    .spacing(10)
    .into()
}

fn overview(app: &App) -> Element<'_, Message> {
    let g = app.session.scoped_graph();
    let fb = app.session.feedback_cables().len();
    let audio = match &app.audio.info {
        Some(i) => format!("{} · {} Hz · {}ch", i.device_name, i.sample_rate, i.channels),
        None => "modo silencioso".into(),
    };
    let shortcuts = [
        ("Espaço", "play / pause"),
        ("Z S X D C … / Q 2 W 3 E …", "tocar notas (2 oitavas)"),
        ("← →  /  ↓ ↑", "oitava / velocity"),
        ("Del", "apagar seleção"),
        ("Ctrl+D", "duplicar"),
        ("Ctrl+G", "agrupar em sub-patch"),
        ("Duplo-clique / Esc", "abrir / sair do container"),
        ("Ctrl+Z / Ctrl+Shift+Z", "desfazer / refazer"),
        ("Ctrl+S / Ctrl+O", "guardar / abrir"),
        ("F  ·  duplo-clique vazio", "enquadrar patch"),
        ("Botão direito num knob", "MIDI Learn"),
        ("Botão direito / meio / Alt", "arrastar o canvas"),
        ("Roda", "zoom"),
        ("Cabo → knob", "modular parâmetro"),
    ];
    let mut keys = Column::new().spacing(4);
    for (k, v) in shortcuts {
        keys = keys.push(
            row![
                container(text(k).size(11)).padding([2, 6]).style(lcd),
                space::horizontal(),
                text(v).size(11).color(TEXT_DIM)
            ]
            .align_y(Alignment::Center),
        );
    }
    column![
        text("Patch").size(16),
        kv("Nodes", g.nodes.len().to_string()),
        kv("Cabos", g.cables.len().to_string()),
        kv("Loops de feedback", if fb == 0 { "0".into() } else { format!("{fb} (atraso de 1 bloco)") }),
        kv("Bloco do host", format!("{} frames", app.meters.block)),
        kv("Saída", audio),
        rule::horizontal(1),
        text("ATALHOS").size(11).color(TEXT_FAINT),
        keys,
    ]
    .spacing(8)
    .into()
}

pub fn view(app: &App) -> Element<'_, Message> {
    let body: Element<'_, Message> = if let Some(c) = app.selected_cable {
        let g = app.session.scoped_graph();
        let target = match c.to.target {
            InTarget::Port(p) => g
                .descriptor(c.to.node)
                .ok()
                .and_then(|d| d.inputs.get(p as usize))
                .map(|p| p.name.to_string())
                .unwrap_or_default(),
            InTarget::Param(p) => g
                .descriptor(c.to.node)
                .ok()
                .and_then(|d| d.params.get(p as usize))
                .map(|p| format!("∿ {}", p.name))
                .unwrap_or_default(),
        };
        let feedback = app.session.feedback_cables().contains(&c);
        column![
            text("Cabo").size(16),
            kv("De", node_name(g, c.from.node)),
            kv("Para", format!("{} · {target}", node_name(g, c.to.node))),
            text(if feedback {
                "Fecha um ciclo: o compilador insere um atraso de 1 bloco (permite feedback/FM)."
            } else {
                "Ligação direta."
            })
            .size(12)
            .color(TEXT_DIM),
            button(text("Remover cabo").size(12))
                .style(tool)
                .padding([4, 10])
                .on_press(Message::DeleteSelection),
        ]
        .spacing(8)
        .into()
    } else if app.selection.len() == 1 {
        node_view(app, *app.selection.iter().next().expect("len 1"))
    } else if app.selection.len() > 1 {
        column![
            text(format!("{} nodes selecionados", app.selection.len())).size(16),
            row![
                button(text("Duplicar").size(12))
                    .style(tool)
                    .padding([4, 10])
                    .on_press(Message::DuplicateSelection),
                button(text("Apagar").size(12))
                    .style(tool)
                    .padding([4, 10])
                    .on_press(Message::DeleteSelection),
            ]
            .spacing(6),
            button(text("Agrupar em sub-patch  (Ctrl+G)").size(12))
                .style(tool)
                .padding([4, 10])
                .on_press(Message::GroupSelection),
            text("Os cabos que atravessam a seleção passam pelas entradas/saídas do container; os 4 macros ficam disponíveis no node Sub Inputs.")
                .size(11)
                .color(TEXT_FAINT),
        ]
        .spacing(10)
        .into()
    } else {
        overview(app)
    };
    scrollable(container(body).padding(12).width(Fill)).height(Fill).into()
}
