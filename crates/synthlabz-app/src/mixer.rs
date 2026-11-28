//! Mixer: channel strips fed by Output nodes, plus the master bus.

use crate::app::{Message, Meters};
use crate::style::*;
use crate::widgets::{Meter, db_label};
use iced::widget::{
    button, canvas, column, container, pick_list, row, scrollable, slider, text, vertical_slider,
};
use iced::{Alignment, Element, Fill, Length};
use synthlabz_engine::engine::{MixerParam, MixerTarget};
use synthlabz_engine::nodes::OUTPUT_KIND;
use synthlabz_engine::session::{MixState, StripState};
use synthlabz_engine::{Graph, GraphError, InPort, InTarget, MIXER_CHANNELS, NodeId, OutPort, Session};

/// Effects offered by the quick-insert menu.
pub const INSERTS: &[(&str, &str)] =
    &[("Drive", "fx.drive"), ("Filter", "flt.svf"), ("Delay", "fx.delay"), ("Reverb", "fx.reverb")];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertChoice(&'static str, &'static str);

impl std::fmt::Display for InsertChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

fn output_nodes(graph: &Graph, channel: u8) -> Vec<NodeId> {
    graph
        .nodes
        .iter()
        .filter(|(_, n)| {
            n.kind == OUTPUT_KIND && n.params.first().map(|v| v.round() as u8) == Some(channel + 1)
        })
        .map(|(id, _)| *id)
        .collect()
}

/// Names of the nodes directly feeding the channel's Output node(s).
fn sources(graph: &Graph, channel: u8) -> Vec<String> {
    let mut out = Vec::new();
    for o in output_nodes(graph, channel) {
        for c in graph.cables.iter().filter(|c| c.to.node == o) {
            if let Some(n) = graph.nodes.get(&c.from.node) {
                let name = n
                    .label
                    .clone()
                    .or_else(|| n.descriptor().map(|d| d.name.to_string()))
                    .unwrap_or_default();
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
    }
    out
}

/// Inserts an effect between the channel's sources and its Output node.
pub fn quick_insert(session: &mut Session, channel: u8, kind: &'static str) -> Result<NodeId, String> {
    let out = *output_nodes(session.graph(), channel)
        .first()
        .ok_or_else(|| format!("O canal {} não tem nenhum node Output", channel + 1))?;
    session
        .edit(|g| {
            let left = InPort { node: out, target: InTarget::Port(0) };
            let right = InPort { node: out, target: InTarget::Port(1) };
            let l: Vec<_> = g.cables_into(left).copied().collect();
            let r: Vec<_> = g.cables_into(right).copied().collect();
            if l.is_empty() {
                return Err(GraphError::NoSuchPort);
            }
            let pos = g.nodes[&out].pos;
            let fx = g.add_node(kind, [pos[0], pos[1]])?;
            g.nodes.get_mut(&out).expect("exists").pos = [pos[0] + 260.0, pos[1]];
            let stereo = g.descriptor(fx)?.outputs.len() >= 2;
            let same_sources = !r.is_empty() && l.iter().map(|c| c.from).eq(r.iter().map(|c| c.from));
            for c in &l {
                g.disconnect(*c);
                let _ = g.connect(c.from, InPort { node: fx, target: InTarget::Port(0) });
            }
            g.connect(OutPort { node: fx, port: 0 }, left)?;
            if stereo || same_sources || r.is_empty() {
                for c in &r {
                    g.disconnect(*c);
                }
                let port = if stereo { 1 } else { 0 };
                g.connect(OutPort { node: fx, port }, right)?;
            }
            Ok(fx)
        })
        .map_err(|e| match e {
            synthlabz_engine::session::SessionError::Graph(GraphError::NoSuchPort) => {
                format!("O canal {} não tem sinal ligado", channel + 1)
            }
            other => other.to_string(),
        })
}

fn strip<'a>(
    label: String,
    target: MixerTarget,
    state: StripState,
    levels: [f32; 2],
    active: bool,
    detail: Element<'a, Message>,
    is_master: bool,
) -> Element<'a, Message> {
    let mixer = move |param, value| Message::Mixer(target, param, value);
    // Left: meter + fader using the full strip height.
    let meter = canvas(Meter { levels }).width(12).height(Fill);
    let fader = vertical_slider(0.0f32..=2.0, state.gain, move |v| mixer(MixerParam::Gain, v))
        .step(0.005)
        .default(1.0f32)
        .width(18)
        .height(Fill);
    let left = column![
        row![meter, fader].spacing(4).height(Fill),
        text(db_label(state.gain)).size(9).color(TEXT_DIM)
    ]
    .spacing(4)
    .align_x(Alignment::Center)
    .width(52)
    .height(Fill);

    // Right: name, routing, pan, mute/solo.
    let head_color = if active { TEXT } else { TEXT_FAINT };
    let mut right = column![
        row![
            text("●").size(9).color(if active { OK } else { TEXT_FAINT }),
            text(label).size(12).color(head_color)
        ]
        .spacing(4)
        .align_y(Alignment::Center),
        detail,
    ]
    .spacing(6)
    .width(Fill);
    if is_master {
        right = right.push(text("Main 1/2").size(10).color(TEXT_DIM));
    } else {
        right = right.push(
            column![
                text(match state.pan {
                    p if p.abs() < 0.01 => "C".to_string(),
                    p if p < 0.0 => format!("L{:.0}", -p * 100.0),
                    p => format!("R{:.0}", p * 100.0),
                })
                .size(9)
                .color(TEXT_DIM),
                slider(-1.0f32..=1.0, state.pan, move |v| mixer(MixerParam::Pan, v))
                    .step(0.01f32)
                    .default(0.0f32),
            ]
            .spacing(2),
        );
        right = right.push(
            row![
                button(text("M").size(11))
                    .padding([2, 8])
                    .style(toggle(state.mute, WARN))
                    .on_press(mixer(MixerParam::Mute, if state.mute { 0.0 } else { 1.0 })),
                button(text("S").size(11))
                    .padding([2, 8])
                    .style(toggle(state.solo, OK))
                    .on_press(mixer(MixerParam::Solo, if state.solo { 0.0 } else { 1.0 })),
            ]
            .spacing(4),
        );
    }
    container(row![left, right].spacing(8).height(Fill))
        .padding(8)
        .style(card)
        .width(Length::Fixed(if is_master { 150.0 } else { 172.0 }))
        .height(Fill)
        .into()
}

pub fn view<'a>(graph: &'a Graph, mix: &'a MixState, meters: &'a Meters) -> Element<'a, Message> {
    let mut strips = row![].spacing(8).height(Fill);
    for ch in 0..MIXER_CHANNELS as u8 {
        let outs = output_nodes(graph, ch);
        let active = !outs.is_empty();
        let label = outs
            .first()
            .and_then(|id| graph.nodes[id].label.clone())
            .unwrap_or_else(|| format!("CH {}", ch + 1));
        let src = sources(graph, ch);
        let detail: Element<'a, Message> = column![
            text(if src.is_empty() { "—".to_string() } else { src.join(" + ") }).size(10).color(TEXT_DIM),
            pick_list(
                INSERTS.iter().map(|(n, k)| InsertChoice(n, k)).collect::<Vec<_>>(),
                None::<InsertChoice>,
                move |c: InsertChoice| Message::QuickInsert(ch, c.1),
            )
            .placeholder("＋ insert")
            .text_size(11)
            .padding([2, 6])
            .width(Fill),
        ]
        .spacing(4)
        .into();
        strips = strips.push(strip(
            label,
            MixerTarget::Channel(ch),
            mix.channels[ch as usize],
            meters.channels[ch as usize],
            active,
            detail,
            false,
        ));
    }
    strips = strips.push(strip(
        "MASTER".into(),
        MixerTarget::Master,
        mix.master,
        meters.master,
        true,
        text("").size(1).into(),
        true,
    ));
    scrollable(container(strips).padding(8).height(Fill))
        .direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new().width(6).scroller_width(6)))
        .height(Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthlabz_engine::{EngineConfig, engine};

    fn session() -> Session {
        let (h, _e) = engine::create(EngineConfig::new(48_000.0));
        // The audio half is dropped: commands simply queue up, which is fine for
        // testing graph edits.
        Session::new(h)
    }

    #[test]
    fn quick_insert_places_effect_between_source_and_output() {
        let mut s = session();
        let osc = s.add_node("osc.vco", [0.0, 0.0]).unwrap();
        let out = s.add_node(OUTPUT_KIND, [300.0, 0.0]).unwrap();
        s.connect(OutPort { node: osc, port: 0 }, InPort { node: out, target: InTarget::Port(0) }).unwrap();
        let fx = quick_insert(&mut s, 0, "fx.reverb").unwrap();
        let g = s.graph();
        assert!(g.cables.iter().any(|c| c.from.node == osc && c.to.node == fx));
        assert!(g.cables.iter().any(|c| c.from == OutPort { node: fx, port: 0 } && c.to.node == out));
        assert!(g.cables.iter().any(|c| c.from == OutPort { node: fx, port: 1 } && c.to.node == out));
        assert!(!g.cables.iter().any(|c| c.from.node == osc && c.to.node == out));
        assert!(s.can_undo());
    }

    #[test]
    fn quick_insert_requires_a_connected_output() {
        let mut s = session();
        assert!(quick_insert(&mut s, 0, "fx.drive").unwrap_err().contains("Output"));
        s.add_node(OUTPUT_KIND, [0.0, 0.0]).unwrap();
        assert!(quick_insert(&mut s, 0, "fx.drive").unwrap_err().contains("sinal"));
        assert_eq!(s.graph().nodes.len(), 1, "failed edit leaves the graph untouched");
    }
}
