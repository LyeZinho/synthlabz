//! Library drawer: searchable, categorised node list, favourites and sub-patch
//! presets. Items are dragged onto the canvas (or double-clicked to add).

use crate::app::{App, Message};
use crate::canvas::LibraryItem;
use crate::style::*;
use iced::widget::{
    Column, button, column, container, mouse_area, row, scrollable, space, text, text_input, tooltip,
};
use iced::{Alignment, Color, Element, Fill};
use synthlabz_engine::nodes::registry;
use synthlabz_engine::{Category, NodeDescriptor, presets};

fn matches(query: &str, haystack: &[&str]) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || haystack.iter().any(|h| h.to_lowercase().contains(&q))
}

pub fn node_matches(query: &str, d: &NodeDescriptor) -> bool {
    matches(query, &[d.name, d.id, d.description, d.category.label()])
}

fn item<'a>(
    item: LibraryItem,
    name: &'a str,
    description: &'a str,
    tint: Color,
    favorite: Option<bool>,
) -> Element<'a, Message> {
    let mut r = row![text("●").size(10).color(tint), text(name).size(13), space::horizontal(),]
        .spacing(8)
        .align_y(Alignment::Center);
    if let (Some(fav), LibraryItem::Node(id)) = (favorite, item) {
        r = r.push(
            button(text(if fav { "★" } else { "☆" }).size(12).color(if fav { WARN } else { TEXT_FAINT }))
                .padding([0, 4])
                .style(ghost)
                .on_press(Message::ToggleFavorite(id)),
        );
    }
    r = r.push(button(text("+").size(13)).padding([0, 6]).style(ghost).on_press(Message::LibraryAdd(item)));
    // Pressing starts a drag (buttons only fire on release, hence the mouse
    // area); releasing over the canvas drops the node there.
    let body = mouse_area(container(r).padding([5, 8]).width(Fill).style(library_card))
        .on_press(Message::LibraryDrag(item))
        .interaction(iced::mouse::Interaction::Grab);
    tooltip(
        body,
        container(text(description).size(12)).padding(8).max_width(260).style(crate::style::tooltip),
        tooltip::Position::Right,
    )
    .gap(6)
    .into()
}

fn section<'a>(title: String, collapsed: bool, toggle_msg: Option<Message>) -> Element<'a, Message> {
    let label = row![
        text(if collapsed { "▸" } else { "▾" }).size(11).color(TEXT_FAINT),
        text(title).size(11).color(TEXT_DIM),
    ]
    .spacing(6);
    match toggle_msg {
        Some(m) => button(label).padding([4, 2]).style(ghost).width(Fill).on_press(m).into(),
        None => container(label).padding([4, 2]).into(),
    }
}

pub fn view(app: &App) -> Element<'_, Message> {
    let search = text_input("Procurar nodes…", &app.search)
        .on_input(Message::Search)
        .padding([7, 10])
        .size(13)
        .style(input);

    let mut list = Column::new().spacing(3);
    let q = app.search.as_str();
    // Only what can be placed in the scope being edited.
    let inside = !app.session.scope().is_empty();
    let placeable = |d: &&NodeDescriptor| synthlabz_engine::nodes::allowed(d.id, inside);

    // Favourites.
    let favs: Vec<&NodeDescriptor> = registry()
        .iter()
        .filter(placeable)
        .filter(|d| app.favorites.contains(d.id) && node_matches(q, d))
        .collect();
    if !favs.is_empty() {
        list = list.push(section("★ FAVORITOS".into(), false, None));
        for d in favs {
            list = list.push(item(
                LibraryItem::Node(d.id),
                d.name,
                d.description,
                category(d.category),
                Some(true),
            ));
        }
    }

    // The user's saved sub-patches (top level only: containers do not nest).
    let mine: Vec<_> =
        app.user_library.iter().enumerate().filter(|(_, p)| !inside && matches(q, &[&p.name])).collect();
    if !mine.is_empty() {
        list = list.push(section("A MINHA BIBLIOTECA".into(), false, None));
        for (i, p) in mine {
            list = list.push(item(LibraryItem::User(i), &p.name, "Sub-patch guardado por si", GATE, None));
        }
    }

    // Sub-patch presets.
    let preset_hits: Vec<_> =
        presets::PRESETS.iter().filter(|p| !inside && matches(q, &[p.name, p.description])).collect();
    if !preset_hits.is_empty() {
        list = list.push(section("SUB-PATCHES".into(), false, None));
        for p in preset_hits {
            list = list.push(item(LibraryItem::Preset(p.id), p.name, p.description, ACCENT, None));
        }
    }

    for cat in Category::ALL {
        let nodes: Vec<&NodeDescriptor> =
            registry().iter().filter(placeable).filter(|d| d.category == cat && node_matches(q, d)).collect();
        if nodes.is_empty() {
            continue;
        }
        // While searching, always expand.
        let collapsed = q.trim().is_empty() && app.collapsed.contains(&cat);
        list = list.push(section(
            format!("{}  {}", cat.label().to_uppercase(), nodes.len()),
            collapsed,
            Some(Message::ToggleCategory(cat)),
        ));
        if !collapsed {
            for d in nodes {
                let fav = app.favorites.contains(d.id);
                list =
                    list.push(item(LibraryItem::Node(d.id), d.name, d.description, category(cat), Some(fav)));
            }
        }
    }

    let hint = text("Arraste para o canvas · + para adicionar ao centro").size(11).color(TEXT_FAINT);
    column![search, scrollable(list.padding([0, 6])).height(Fill), hint].spacing(8).padding(8).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_name_id_and_description_case_insensitively() {
        let vco = synthlabz_engine::nodes::find("osc.vco").unwrap();
        assert!(node_matches("", vco));
        assert!(node_matches("vco", vco));
        assert!(node_matches("POLYBLEP", vco));
        assert!(node_matches("oscill", vco));
        assert!(!node_matches("reverb", vco));
    }
}
