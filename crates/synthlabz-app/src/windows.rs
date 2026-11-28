//! Detachable panels: any pane except the patch canvas can live in its own OS
//! window (multi-monitor setups) and dock back into the grid when that window
//! is closed.

use crate::app::PaneKind;
use iced::widget::pane_grid::{self, Axis};
use iced::{Size, window};

/// Where a panel docks back, relative to the canvas: split axis and whether it
/// goes before (left / above) the canvas.
fn dock_spot(kind: PaneKind) -> (Axis, bool) {
    match kind {
        PaneKind::Library => (Axis::Vertical, true),
        PaneKind::Inspector => (Axis::Vertical, false),
        PaneKind::Mixer | PaneKind::Keyboard => (Axis::Horizontal, false),
        PaneKind::Canvas => (Axis::Vertical, false),
    }
}

/// Initial size of a detached window.
fn window_size(kind: PaneKind) -> Size {
    match kind {
        PaneKind::Library => Size::new(320.0, 820.0),
        PaneKind::Inspector => Size::new(380.0, 820.0),
        PaneKind::Mixer => Size::new(960.0, 400.0),
        PaneKind::Keyboard => Size::new(1100.0, 280.0),
        PaneKind::Canvas => Size::new(1200.0, 800.0),
    }
}

pub fn can_detach(kind: PaneKind) -> bool {
    kind != PaneKind::Canvas
}

pub fn settings(kind: PaneKind) -> window::Settings {
    window::Settings {
        size: window_size(kind),
        min_size: Some(Size::new(240.0, 160.0)),
        ..Default::default()
    }
}

pub fn main_settings() -> window::Settings {
    window::Settings { size: Size::new(1680.0, 1020.0), ..Default::default() }
}

fn find(panes: &pane_grid::State<PaneKind>, kind: PaneKind) -> Option<pane_grid::Pane> {
    panes.iter().find(|(_, k)| **k == kind).map(|(p, _)| *p)
}

/// Removes `pane` from the grid (never the canvas or the last pane).
pub fn undock(panes: &mut pane_grid::State<PaneKind>, pane: pane_grid::Pane) -> Option<PaneKind> {
    let kind = *panes.get(pane)?;
    if !can_detach(kind) || panes.len() < 2 {
        return None;
    }
    panes.close(pane).map(|(k, _)| k)
}

/// Puts `kind` back into the grid next to the canvas (no-op if present).
pub fn dock(panes: &mut pane_grid::State<PaneKind>, kind: PaneKind) {
    if find(panes, kind).is_some() {
        return;
    }
    let Some(canvas) = find(panes, PaneKind::Canvas) else { return };
    let (axis, before) = dock_spot(kind);
    if let Some((new, split)) = panes.split(axis, canvas, kind) {
        if before {
            panes.swap(new, canvas);
        }
        let ratio = if before { 0.2 } else { 0.78 };
        panes.resize(split, ratio);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LayoutNode, default_layout};

    fn grid() -> pane_grid::State<PaneKind> {
        pane_grid::State::with_configuration(default_layout().to_configuration())
    }

    #[test]
    fn every_panel_but_the_canvas_round_trips() {
        for kind in [PaneKind::Library, PaneKind::Inspector, PaneKind::Mixer, PaneKind::Keyboard] {
            let mut panes = grid();
            let pane = find(&panes, kind).unwrap();
            assert_eq!(undock(&mut panes, pane), Some(kind));
            assert!(find(&panes, kind).is_none());
            dock(&mut panes, kind);
            let layout = LayoutNode::from_state(&panes).unwrap();
            assert!(layout.is_valid() && layout.panes().contains(&kind), "{kind:?}");
            dock(&mut panes, kind);
            assert_eq!(panes.len(), 5, "docking twice is a no-op");
        }
    }

    #[test]
    fn canvas_stays_in_the_main_window() {
        let mut panes = grid();
        let canvas = find(&panes, PaneKind::Canvas).unwrap();
        assert_eq!(undock(&mut panes, canvas), None);
        assert_eq!(panes.len(), 5);
    }

    #[test]
    fn library_docks_left_of_the_canvas() {
        let mut panes = grid();
        let lib = find(&panes, PaneKind::Library).unwrap();
        undock(&mut panes, lib);
        dock(&mut panes, PaneKind::Library);
        let order = LayoutNode::from_state(&panes).unwrap().panes();
        let pos = |k| order.iter().position(|x| *x == k).unwrap();
        assert!(pos(PaneKind::Library) < pos(PaneKind::Canvas), "{order:?}");
    }
}
