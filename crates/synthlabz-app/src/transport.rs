//! Top bar: logo, pages, transport, tempo, position, scope, master meter, DSP
//! load and project/audio controls.

use crate::app::{App, Message, Page};
use crate::style::*;
use crate::widgets::{Meter, Scope};
use iced::widget::{button, canvas, column, container, pick_list, row, space, text, text_input, tooltip};
use iced::{Alignment, Element, Fill, Font};
use std::time::Duration;

fn icon_button<'a>(
    label: &'a str,
    tip: &'a str,
    msg: Option<Message>,
    on: Option<(bool, iced::Color)>,
) -> Element<'a, Message> {
    let b = button(text(label).size(14).center()).width(34).height(30).padding(0);
    let b = match on {
        Some((state, tint)) => b.style(toggle(state, tint)),
        None => b.style(tool),
    };
    let b = match msg {
        Some(m) => b.on_press(m),
        None => b,
    };
    tooltip(
        b,
        container(text(tip).size(12)).padding(6).style(crate::style::tooltip),
        tooltip::Position::Bottom,
    )
    .into()
}

fn position(beat: f64) -> String {
    let beat = beat.max(0.0);
    let bar = (beat / 4.0).floor() as u64 + 1;
    let b = (beat % 4.0).floor() as u64 + 1;
    let six = ((beat.fract()) * 4.0).floor() as u64 + 1;
    format!("{bar:>3}.{b}.{six}")
}

pub fn view(app: &App) -> Element<'_, Message> {
    let mono = Font::MONOSPACE;
    let playing = app.session.playing();
    let mix = app.session.mix();

    let logo = row![text("◆").size(18).color(ACCENT), text("SynthLabz").size(16)]
        .spacing(6)
        .align_y(Alignment::Center);

    let mut pages = row![].spacing(2);
    for p in Page::ALL {
        let mut b = button(text(p.label()).size(12)).padding([5, 10]).style(tab(app.page == p));
        b = b.on_press(Message::SelectPage(p));
        pages = pages.push(b);
    }

    let transport = row![
        icon_button("⏹", "Stop (volta ao início)", Some(Message::Stop), None),
        icon_button(
            if playing { "⏸" } else { "▶" },
            "Play / Pause (Espaço)",
            Some(Message::TogglePlay),
            Some((playing, OK))
        ),
        icon_button("●", "Gravar (em breve)", Some(Message::ToggleRecord), Some((app.recording, DANGER))),
        icon_button("𝅘𝅥", "Metrónomo", Some(Message::ToggleMetronome), Some((mix.metronome, WARN))),
    ]
    .spacing(4);

    let lcd_box = container(
        row![
            column![
                text(position(app.meters.beat)).size(16).font(mono).color(TEXT),
                text("BAR.BEAT.16").size(9).color(TEXT_FAINT),
            ]
            .align_x(Alignment::Center),
            column![
                row![
                    button(text("−").size(12)).padding([0, 6]).style(ghost).on_press(Message::BpmNudge(-1.0)),
                    text_input("120", &app.bpm_text)
                        .on_input(Message::BpmInput)
                        .size(15)
                        .width(46)
                        .padding([1, 4])
                        .font(mono)
                        .style(input),
                    button(text("+").size(12)).padding([0, 6]).style(ghost).on_press(Message::BpmNudge(1.0)),
                ]
                .align_y(Alignment::Center),
                text("BPM · 4/4").size(9).color(TEXT_FAINT),
            ]
            .align_x(Alignment::Center),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .padding([3, 12])
    .style(lcd);

    let scope = container(canvas(Scope { samples: &app.scope }).width(150).height(34)).padding(2).style(lcd);

    let cpu = app.meters.cpu * 100.0;
    let cpu_color = if cpu > 80.0 {
        DANGER
    } else if cpu > 50.0 {
        WARN
    } else {
        OK
    };
    let dsp = column![
        row![
            text("DSP").size(10).color(TEXT_FAINT),
            text(format!("{cpu:4.1}%")).size(12).font(mono).color(cpu_color),
            text(format!("pico {:.0}%", app.meters.cpu_peak * 100.0)).size(10).color(TEXT_FAINT),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
        row![
            canvas(Meter { levels: app.meters.master }).width(120).height(10),
            text(if app.meters.overloads > 0 {
                format!("xruns {}", app.meters.overloads)
            } else {
                "sem xruns".into()
            })
            .size(10)
            .color(if app.meters.overloads > 0 { DANGER } else { TEXT_FAINT }),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    ]
    .spacing(3);

    let midi_on = app.midi_activity.is_some_and(|t| t.elapsed() < Duration::from_millis(120));
    let midi_led = tooltip(
        text("MIDI").size(10).color(if midi_on {
            MIDI
        } else if app.midi_ports.is_empty() {
            TEXT_FAINT
        } else {
            TEXT_DIM
        }),
        container(
            text(if app.midi_ports.is_empty() {
                "Sem dispositivos".to_string()
            } else {
                app.midi_ports.join("\n")
            })
            .size(12),
        )
        .padding(6)
        .style(crate::style::tooltip),
        tooltip::Position::Bottom,
    );

    let device = pick_list(app.audio.device_choices(), Some(app.audio.device_label()), Message::SelectDevice)
        .text_size(11)
        .padding([4, 8])
        .width(180);

    let file = row![
        icon_button("↶", "Desfazer (Ctrl+Z)", app.session.can_undo().then_some(Message::Undo), None),
        icon_button("↷", "Refazer (Ctrl+Shift+Z)", app.session.can_redo().then_some(Message::Redo), None),
        icon_button("✚", "Novo (Ctrl+N)", Some(Message::NewProject), None),
        icon_button("📂", "Abrir (Ctrl+O)", Some(Message::OpenProject), None),
        icon_button("💾", "Guardar (Ctrl+S)", Some(Message::SaveProject), None),
        icon_button("⚠", "Pânico: silencia todas as vozes", Some(Message::Panic), None),
    ]
    .spacing(4);

    container(
        row![
            logo,
            pages,
            space::horizontal().width(8),
            transport,
            lcd_box,
            scope,
            dsp,
            space::horizontal(),
            file,
            midi_led,
            device,
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .height(Fill),
    )
    .padding([0, 12])
    .height(54)
    .width(Fill)
    .style(topbar)
    .into()
}

#[cfg(test)]
mod tests {
    use super::position;

    #[test]
    fn bar_beat_sixteenth() {
        assert_eq!(position(0.0), "  1.1.1");
        assert_eq!(position(5.5), "  2.2.3");
    }
}
