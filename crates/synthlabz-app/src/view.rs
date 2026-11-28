//! Root layout: top bar + dockable pane grid + toast overlay.

use crate::app::{App, Message, PaneKind};
use crate::canvas::NodeCanvas;
use crate::style::*;
use iced::widget::{button, canvas, column, container, pane_grid, row, space, stack, text};
use iced::{Alignment, Element, Fill};

/// A panel in its own window: slim header with "Acoplar" + the panel itself.
pub fn detached(app: &App, window: iced::window::Id, kind: PaneKind) -> Element<'_, Message> {
    let header = row![
        text(kind.title()).size(12).color(TEXT_DIM),
        space::horizontal(),
        button(text("Acoplar ↙").size(11)).padding([2, 8]).style(ghost).on_press(Message::Dock(window)),
    ]
    .align_y(Alignment::Center)
    .padding([5, 10]);
    let body = container(pane_body(app, kind)).style(crate::style::pane).width(Fill).height(Fill);
    container(column![container(header).style(title_bar), body]).style(app_bg).width(Fill).height(Fill).into()
}

fn pane_body(app: &App, kind: PaneKind) -> Element<'_, Message> {
    match kind {
        PaneKind::Library => crate::drawer::view(app),
        PaneKind::Canvas => {
            let program = NodeCanvas {
                graph: app.session.scoped_graph(),
                camera: app.camera,
                selection: &app.selection,
                selected_cable: app.selected_cable,
                // Feedback analysis is for the top level only.
                feedback: if app.session.scope().is_empty() { app.session.feedback_cables() } else { &[] },
                meters: &app.meters.channels,
                library_drag: app.library_drag,
                viewport: app.viewport,
                learned: app.learned_in_scope(),
                learning: app.learning_in_scope(),
                macro_marks: app.macro_marks(),
            };
            let c: Element<'_, crate::canvas::CanvasMsg> = canvas(program).width(Fill).height(Fill).into();
            container(c.map(Message::Canvas)).padding(1).into()
        }
        PaneKind::Inspector => crate::inspector::view(app),
        PaneKind::Mixer => crate::mixer::view(app.session.graph(), app.session.mix(), &app.meters),
        PaneKind::Keyboard => crate::keyboard::view(&app.keyboard, &app.midi_ports),
    }
}

/// "Patch › Poly Synth" — each crumb jumps back to that level.
fn breadcrumb(app: &App) -> Element<'_, Message> {
    let names = app.breadcrumb();
    if names.is_empty() {
        return space::horizontal().width(0).into();
    }
    let depth = names.len();
    let crumb = |label: String, level: usize| -> Element<'_, Message> {
        let current = level == depth;
        let t = text(label).size(11).color(if current { ACCENT } else { TEXT_DIM });
        let b = button(t).padding([2, 6]).style(ghost);
        if current { b.into() } else { b.on_press(Message::ExitScope(level)).into() }
    };
    let mut r = row![crumb("Patch".into(), 0)].spacing(2).align_y(Alignment::Center);
    for (i, name) in names.into_iter().enumerate() {
        r = r.push(text("›").size(11).color(TEXT_FAINT)).push(crumb(name, i + 1));
    }
    container(r).padding([0, 4]).style(lcd).into()
}

fn title_extra(app: &App, kind: PaneKind) -> Element<'_, Message> {
    match kind {
        PaneKind::Canvas => row![
            breadcrumb(app),
            text(format!(
                "{} nodes · {} cabos",
                app.session.scoped_graph().nodes.len(),
                app.session.scoped_graph().cables.len()
            ))
            .size(11)
            .color(TEXT_FAINT),
            button(text("Enquadrar").size(11)).padding([2, 8]).style(ghost).on_press(Message::FitView),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into(),
        _ => space::horizontal().width(0).into(),
    }
}

pub fn view(app: &App) -> Element<'_, Message> {
    let grid = pane_grid::PaneGrid::new(&app.panes, |pane, kind, maximized| {
        let focused = app.focus == Some(pane);
        let detach: Element<'_, Message> = if crate::windows::can_detach(*kind) {
            button(text("↗").size(12)).padding([1, 7]).style(ghost).on_press(Message::Detach(pane)).into()
        } else {
            space::horizontal().width(0).into()
        };
        let toggle_max = if maximized {
            button(text("⤡").size(12)).padding([1, 7]).style(ghost).on_press(Message::PaneRestore)
        } else {
            button(text("⤢").size(12)).padding([1, 7]).style(ghost).on_press(Message::PaneMaximize(pane))
        };
        let title = row![
            text("⋮⋮").size(11).color(TEXT_FAINT),
            text(kind.title()).size(12).color(if focused { TEXT } else { TEXT_DIM }),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let bar = pane_grid::TitleBar::new(title)
            .controls(pane_grid::Controls::new(row![title_extra(app, *kind), detach, toggle_max].spacing(6)))
            .always_show_controls()
            .padding([5, 10])
            .style(title_bar);
        pane_grid::Content::new(pane_body(app, *kind)).title_bar(bar).style(if focused {
            crate::style::pane_focused
        } else {
            crate::style::pane
        })
    })
    .width(Fill)
    .height(Fill)
    .spacing(6)
    .on_click(Message::PaneClicked)
    .on_drag(Message::PaneDragged)
    .on_resize(8, Message::PaneResized)
    .style(crate::style::grid_style);

    let main = column![crate::transport::view(app), container(grid).padding(6).width(Fill).height(Fill)];

    let mut toasts = column![].spacing(8).align_x(Alignment::End);
    for t in &app.toasts {
        toasts = toasts.push(
            container(
                row![
                    text(if t.error { "⚠" } else { "✓" }).color(if t.error { WARN } else { OK }),
                    text(&t.text).size(13)
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([10, 14])
            .max_width(460)
            .style(toast),
        );
    }
    let overlay = container(toasts).width(Fill).height(Fill).padding(20).align_right(Fill).align_bottom(Fill);

    container(stack![main, overlay]).style(app_bg).width(Fill).height(Fill).into()
}
