//! Project files (`.slz`, RON): patch, mixer/transport state and view.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use synthlabz_engine::Graph;
use synthlabz_engine::midimap::MidiBinding;
use synthlabz_engine::session::MixState;

pub const FORMAT_VERSION: u32 = 1;
pub const EXTENSION: &str = "slz";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraState {
    pub pan: [f32; 2],
    pub zoom: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub version: u32,
    pub graph: Graph,
    #[serde(default)]
    pub mix: MixState,
    #[serde(default)]
    pub camera: Option<CameraState>,
    /// MIDI Learn bindings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub midi: Vec<MidiBinding>,
}

impl Project {
    pub fn new(graph: Graph, mix: MixState, camera: crate::layout::Camera) -> Self {
        Self { version: FORMAT_VERSION, graph, mix, camera: Some(camera.into()), midi: Vec::new() }
    }

    pub fn to_ron(&self) -> Result<String, String> {
        ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default()).map_err(|e| e.to_string())
    }

    pub fn from_ron(text: &str) -> Result<Self, String> {
        let p: Project = ron::from_str(text).map_err(|e| format!("Projeto inválido: {e}"))?;
        if p.version > FORMAT_VERSION {
            return Err(format!("Projeto criado por uma versão mais recente (formato {})", p.version));
        }
        Ok(p)
    }
}

/// Shows an open dialog and parses the chosen file. `Err("")` = cancelled.
pub async fn pick_and_load() -> Result<(PathBuf, Project), String> {
    let file = rfd::AsyncFileDialog::new()
        .add_filter("Projeto SynthLabz", &[EXTENSION])
        .set_title("Abrir projeto")
        .pick_file()
        .await
        .ok_or_else(String::new)?;
    let path = file.path().to_path_buf();
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((path, Project::from_ron(&text)?))
}

/// Saves to `path`, or asks for one. `Err("")` = cancelled.
pub async fn save(project: Project, path: Option<PathBuf>) -> Result<PathBuf, String> {
    let path = match path {
        Some(p) => p,
        None => {
            let file = rfd::AsyncFileDialog::new()
                .add_filter("Projeto SynthLabz", &[EXTENSION])
                .set_file_name(format!("patch.{EXTENSION}"))
                .set_title("Guardar projeto")
                .save_file()
                .await
                .ok_or_else(String::new)?;
            let mut p = file.path().to_path_buf();
            if p.extension().is_none() {
                p.set_extension(EXTENSION);
            }
            p
        }
    };
    let text = project.to_ron()?;
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_roundtrips() {
        let p = Project::new(
            synthlabz_engine::presets::subtractive_voice(),
            MixState::default(),
            Default::default(),
        );
        let back = Project::from_ron(&p.to_ron().unwrap()).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn newer_format_is_rejected() {
        let mut p = Project::new(Graph::new(), MixState::default(), Default::default());
        p.version = FORMAT_VERSION + 1;
        assert!(Project::from_ron(&p.to_ron().unwrap()).is_err());
    }
}
