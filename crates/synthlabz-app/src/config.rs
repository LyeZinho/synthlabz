//! Per-user configuration and library, stored under `$XDG_CONFIG_HOME/synthlabz`
//! (`~/.config/synthlabz`): panel layout, favourites, audio device and the
//! user's saved sub-patches (`library/*.ron`).

use crate::app::PaneKind;
use iced::widget::pane_grid::{self, Axis, Configuration};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use synthlabz_engine::Node;

/// Serializable pane layout tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum LayoutNode {
    Split { vertical: bool, ratio: f32, a: Box<LayoutNode>, b: Box<LayoutNode> },
    Pane(PaneKind),
}

impl LayoutNode {
    pub fn from_state(state: &pane_grid::State<PaneKind>) -> Option<Self> {
        fn walk(node: &pane_grid::Node, state: &pane_grid::State<PaneKind>) -> Option<LayoutNode> {
            Some(match node {
                pane_grid::Node::Split { axis, ratio, a, b, .. } => LayoutNode::Split {
                    vertical: *axis == Axis::Vertical,
                    ratio: *ratio,
                    a: Box::new(walk(a, state)?),
                    b: Box::new(walk(b, state)?),
                },
                pane_grid::Node::Pane(p) => LayoutNode::Pane(*state.get(*p)?),
            })
        }
        walk(state.layout(), state)
    }

    pub fn to_configuration(&self) -> Configuration<PaneKind> {
        match self {
            LayoutNode::Split { vertical, ratio, a, b } => Configuration::Split {
                axis: if *vertical { Axis::Vertical } else { Axis::Horizontal },
                ratio: ratio.clamp(0.05, 0.95),
                a: Box::new(a.to_configuration()),
                b: Box::new(b.to_configuration()),
            },
            LayoutNode::Pane(k) => Configuration::Pane(*k),
        }
    }

    pub fn panes(&self) -> Vec<PaneKind> {
        match self {
            LayoutNode::Split { a, b, .. } => {
                let mut v = a.panes();
                v.extend(b.panes());
                v
            }
            LayoutNode::Pane(k) => vec![*k],
        }
    }

    /// A layout is usable if it contains the canvas and no pane twice.
    pub fn is_valid(&self) -> bool {
        let panes = self.panes();
        let mut unique = panes.clone();
        unique.sort_by_key(|k| *k as u8);
        unique.dedup();
        unique.len() == panes.len() && panes.contains(&PaneKind::Canvas)
    }
}

/// The default arrangement: library | (canvas | inspector) / (mixer / keyboard).
pub fn default_layout() -> LayoutNode {
    use LayoutNode::*;
    Split {
        vertical: true,
        ratio: 0.16,
        a: Box::new(Pane(PaneKind::Library)),
        b: Box::new(Split {
            vertical: false,
            ratio: 0.64,
            a: Box::new(Split {
                vertical: true,
                ratio: 0.79,
                a: Box::new(Pane(PaneKind::Canvas)),
                b: Box::new(Pane(PaneKind::Inspector)),
            }),
            b: Box::new(Split {
                vertical: false,
                ratio: 0.56,
                a: Box::new(Pane(PaneKind::Mixer)),
                b: Box::new(Pane(PaneKind::Keyboard)),
            }),
        }),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub favorites: Vec<String>,
    #[serde(default)]
    pub layout: Option<LayoutNode>,
    #[serde(default)]
    pub audio_device: Option<String>,
    /// Panels living in their own window (reopened at start-up).
    #[serde(default)]
    pub detached: Vec<PaneKind>,
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SYNTHLABZ_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("synthlabz")
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

impl AppConfig {
    pub fn load_from(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join("config.ron"))
            .ok()
            .and_then(|t| ron::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, dir: &Path) -> Result<(), String> {
        let text = ron::ser::to_string_pretty(self, Default::default()).map_err(|e| e.to_string())?;
        write_atomic(&dir.join("config.ron"), &text).map_err(|e| e.to_string())
    }
}

/// A sub-patch saved by the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserPreset {
    pub name: String,
    pub node: Node,
}

fn slug(name: &str) -> String {
    let s: String =
        name.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "sub-patch".into() } else { s }
}

pub fn load_library(dir: &Path) -> Vec<UserPreset> {
    let mut out: Vec<UserPreset> = std::fs::read_dir(dir.join("library"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "ron"))
        .filter_map(|e| ron::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

pub fn save_preset(dir: &Path, preset: &UserPreset) -> Result<PathBuf, String> {
    let path = dir.join("library").join(format!("{}.ron", slug(&preset.name)));
    let text = ron::ser::to_string_pretty(preset, Default::default()).map_err(|e| e.to_string())?;
    write_atomic(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("synthlabz-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn default_layout_roundtrips_through_pane_grid() {
        let layout = default_layout();
        assert!(layout.is_valid());
        let state = pane_grid::State::with_configuration(layout.to_configuration());
        assert_eq!(LayoutNode::from_state(&state), Some(layout));
    }

    #[test]
    fn invalid_layouts_are_detected() {
        assert!(!LayoutNode::Pane(PaneKind::Mixer).is_valid());
        let dup = LayoutNode::Split {
            vertical: true,
            ratio: 0.5,
            a: Box::new(LayoutNode::Pane(PaneKind::Canvas)),
            b: Box::new(LayoutNode::Pane(PaneKind::Canvas)),
        };
        assert!(!dup.is_valid());
    }

    #[test]
    fn config_and_library_persist() {
        let dir = tmpdir("cfg");
        let cfg = AppConfig {
            favorites: vec!["osc.vco".into()],
            layout: Some(default_layout()),
            audio_device: None,
            detached: vec![PaneKind::Mixer],
        };
        cfg.save_to(&dir).unwrap();
        assert_eq!(AppConfig::load_from(&dir), cfg);

        let mut g = synthlabz_engine::Graph::new();
        let id = g.add_node("sys.container", [0.0, 0.0]).unwrap();
        let preset = UserPreset { name: "My Pad!".into(), node: g.nodes[&id].clone() };
        let path = save_preset(&dir, &preset).unwrap();
        assert!(path.ends_with("library/my-pad.ron"));
        assert_eq!(load_library(&dir), vec![preset]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_config_is_default() {
        assert_eq!(AppConfig::load_from(Path::new("/nonexistent/synthlabz")), AppConfig::default());
    }
}
