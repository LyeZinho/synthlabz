//! Application state, messages and the update loop.

use crate::audio_host::AudioHost;
use crate::canvas::{CanvasMsg, LibraryItem};
use crate::config::{self, AppConfig, LayoutNode, UserPreset};
use crate::keyboard::{KeyMsg, Keyboard};
use crate::layout::{Camera, graph_bounds};
use crate::project::{self, Project};
use crate::windows;
use iced::keyboard::{self as kb, key::Physical};
use iced::widget::pane_grid;
use iced::{Element, Point, Size, Subscription, Task, Theme, Vector, event, window};
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use synthlabz_engine::engine::{MixerParam, MixerTarget};
use synthlabz_engine::midimap::{self, MidiSource, ParamRef};
use synthlabz_engine::{Cable, Category, MIXER_CHANNELS, MidiEvent, NodeId, Session, presets};
use synthlabz_io::MidiNotice;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PaneKind {
    Library,
    Canvas,
    Inspector,
    Mixer,
    Keyboard,
}

impl PaneKind {
    pub const ALL: [PaneKind; 5] =
        [PaneKind::Library, PaneKind::Canvas, PaneKind::Inspector, PaneKind::Mixer, PaneKind::Keyboard];

    pub fn title(self) -> &'static str {
        match self {
            PaneKind::Library => "Biblioteca",
            PaneKind::Canvas => "Patch",
            PaneKind::Inspector => "Inspector",
            PaneKind::Mixer => "Mixer",
            PaneKind::Keyboard => "Teclado",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Patch,
    Sequencer,
    Perform,
    Samples,
}

impl Page {
    pub const ALL: [Page; 4] = [Page::Patch, Page::Sequencer, Page::Perform, Page::Samples];
    pub fn label(self) -> &'static str {
        match self {
            Page::Patch => "Patch",
            Page::Sequencer => "Sequencer",
            Page::Perform => "Perform",
            Page::Samples => "Samples",
        }
    }
}

/// Snapshot of the engine telemetry taken once per frame.
#[derive(Debug, Clone, Default)]
pub struct Meters {
    pub cpu: f32,
    pub cpu_peak: f32,
    pub overloads: u32,
    pub master: [f32; 2],
    pub channels: [[f32; 2]; MIXER_CHANNELS],
    pub beat: f64,
    pub playing: bool,
    pub block: u32,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub error: bool,
    pub until: Instant,
}

#[derive(Debug, Clone)]
pub enum Message {
    Frame(Instant),
    // transport & project
    TogglePlay,
    Stop,
    ToggleRecord,
    ToggleMetronome,
    BpmInput(String),
    BpmNudge(f32),
    Panic,
    SelectPage(Page),
    Undo,
    Redo,
    NewProject,
    OpenProject,
    ProjectOpened(Result<(PathBuf, Box<Project>), String>),
    SaveProject,
    ProjectSaved(Result<PathBuf, String>),
    SelectDevice(String),
    // panes
    PaneResized(pane_grid::ResizeEvent),
    PaneDragged(pane_grid::DragEvent),
    PaneClicked(pane_grid::Pane),
    PaneMaximize(pane_grid::Pane),
    PaneRestore,
    // library
    Search(String),
    ToggleFavorite(&'static str),
    ToggleCategory(Category),
    LibraryDrag(LibraryItem),
    LibraryAdd(LibraryItem),
    CancelLibraryDrag,
    // canvas
    Canvas(CanvasMsg),
    FitView,
    DeleteSelection,
    DuplicateSelection,
    // inspector
    InspectorParam(NodeId, usize, f32),
    InspectorGestureEnd,
    Rename(NodeId, String),
    // containers
    OpenContainer(NodeId),
    ExitScope(usize),
    GroupSelection,
    SaveToLibrary(NodeId),
    // MIDI Learn (parameters of the scope being edited)
    Learn(NodeId, u16),
    Unlearn(NodeId, u16),
    /// A message from a hardware controller (already applied by the engine).
    MidiInput(MidiEvent),
    // container macros
    AssignMacro {
        container: NodeId,
        index: Option<usize>,
        inner: NodeId,
        param: u16,
    },
    RenameMacro(NodeId, usize, String),
    MacroRange {
        container: NodeId,
        index: usize,
        target: usize,
        lo: f32,
        hi: f32,
    },
    // mixer
    Mixer(MixerTarget, MixerParam, f32),
    QuickInsert(u8, &'static str),
    // keyboard
    Key(KeyMsg),
    KeyPressed(Physical, kb::Modifiers, bool),
    KeyReleased(Physical),
    WindowUnfocused,
    // windows
    Detach(pane_grid::Pane),
    /// "Acoplar" in a detached window: close it (docking follows).
    Dock(window::Id),
    WindowOpened,
    WindowClosed(window::Id),
}

pub struct App {
    pub session: Session,
    pub audio: AudioHost,
    pub panes: pane_grid::State<PaneKind>,
    pub focus: Option<pane_grid::Pane>,
    pub page: Page,
    pub camera: Camera,
    pub viewport: Size,
    pub selection: BTreeSet<NodeId>,
    pub selected_cable: Option<Cable>,
    pub library_drag: Option<LibraryItem>,
    pub search: String,
    pub favorites: BTreeSet<&'static str>,
    pub collapsed: BTreeSet<Category>,
    pub meters: Meters,
    pub scope: VecDeque<f32>,
    pub keyboard: Keyboard,
    pub bpm_text: String,
    pub recording: bool,
    pub project_path: Option<PathBuf>,
    pub dirty: bool,
    pub toasts: Vec<Toast>,
    pub midi_ports: Vec<String>,
    pub midi_activity: Option<Instant>,
    pub user_library: Vec<UserPreset>,
    pub main_window: Option<window::Id>,
    /// Panels in their own window.
    pub detached: Vec<(window::Id, PaneKind)>,
    /// Detached at the last exit; reopened by `boot`.
    restore_detached: Vec<PaneKind>,
    /// Parameter waiting for a controller to be moved (MIDI Learn).
    pub learning: Option<ParamRef>,
    config_dir: PathBuf,
    /// Config changed at this instant; written once it settles.
    config_dirty: Option<Instant>,
    inspector_gesture: bool,
    scratch: Vec<f32>,
}

pub const SCOPE_LEN: usize = 1024;

impl App {
    pub fn boot() -> (Self, Task<Message>) {
        let (session, audio) = AudioHost::boot();
        let mut app = Self::new(session, audio);
        let (id, open) = window::open(windows::main_settings());
        app.main_window = Some(id);
        let restore: Vec<Task<Message>> =
            std::mem::take(&mut app.restore_detached).into_iter().map(|k| app.open_detached(k)).collect();
        (app, Task::batch(std::iter::once(open.map(|_| Message::WindowOpened)).chain(restore)))
    }

    fn open_detached(&mut self, kind: PaneKind) -> Task<Message> {
        let (id, open) = window::open(windows::settings(kind));
        self.detached.push((id, kind));
        open.map(|_| Message::WindowOpened)
    }

    pub fn detached_kind(&self, window: window::Id) -> Option<PaneKind> {
        self.detached.iter().find(|(id, _)| *id == window).map(|(_, k)| *k)
    }

    pub fn window_title(&self, window: window::Id) -> String {
        match self.detached_kind(window) {
            Some(kind) => format!("{} — SynthLabz", kind.title()),
            None => self.title(),
        }
    }

    pub fn view_window(&self, window: window::Id) -> Element<'_, Message> {
        match self.detached_kind(window) {
            Some(kind) => crate::view::detached(self, window, kind),
            None => self.view(),
        }
    }

    fn on_window_closed(&mut self, id: window::Id) -> Task<Message> {
        if self.main_window == Some(id) {
            self.save_config();
            return iced::exit();
        }
        if let Some(kind) = self.detached_kind(id) {
            self.detached.retain(|(w, _)| *w != id);
            windows::dock(&mut self.panes, kind);
            self.mark_config();
        }
        Task::none()
    }

    /// Builds the app around an existing session (used by `boot` and by tests).
    pub fn new(session: Session, audio: AudioHost) -> Self {
        Self::with_config(session, audio, config::config_dir())
    }

    /// Builds the app with its user configuration stored in `config_dir`.
    pub fn with_config(session: Session, audio: AudioHost, config_dir: PathBuf) -> Self {
        let cfg = AppConfig::load_from(&config_dir);
        let layout = cfg.layout.filter(LayoutNode::is_valid).unwrap_or_else(config::default_layout);
        let mut panes = pane_grid::State::with_configuration(layout.to_configuration());
        // Panels missing from the grid either reopen detached or dock back.
        let missing: Vec<PaneKind> =
            PaneKind::ALL.into_iter().filter(|k| !layout.panes().contains(k)).collect();
        let (restore_detached, dock): (Vec<PaneKind>, Vec<PaneKind>) =
            missing.into_iter().partition(|k| cfg.detached.contains(k) && windows::can_detach(*k));
        for kind in dock {
            windows::dock(&mut panes, kind);
        }
        let favorites =
            cfg.favorites.iter().filter_map(|id| synthlabz_engine::nodes::find(id).map(|d| d.id)).collect();
        let user_library = config::load_library(&config_dir);
        let mut app = Self {
            session,
            audio,
            panes,
            focus: None,
            page: Page::Patch,
            camera: Camera::default(),
            viewport: Size::new(1200.0, 640.0),
            selection: BTreeSet::new(),
            selected_cable: None,
            library_drag: None,
            search: String::new(),
            favorites,
            collapsed: BTreeSet::new(),
            meters: Meters::default(),
            scope: VecDeque::with_capacity(SCOPE_LEN),
            keyboard: Keyboard::default(),
            bpm_text: "120".into(),
            recording: false,
            project_path: None,
            dirty: false,
            toasts: Vec::new(),
            midi_ports: Vec::new(),
            midi_activity: None,
            user_library,
            main_window: None,
            detached: Vec::new(),
            restore_detached,
            learning: None,
            config_dir,
            config_dirty: None,
            inspector_gesture: false,
            scratch: Vec::with_capacity(8192),
        };
        if let Err(e) = app.session.load(presets::poly_synth()) {
            app.toast(format!("Falha a carregar o patch inicial: {e}"), true);
        }
        app.fit_view();
        if let Some(err) = app.audio.error.clone() {
            app.toast(err, true);
        }
        app
    }

    pub fn title(&self) -> String {
        let name = self
            .project_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Sem título".into());
        format!("SynthLabz — {name}{}", if self.dirty { " •" } else { "" })
    }

    pub fn theme(&self) -> Theme {
        crate::style::theme()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            window::frames().map(Message::Frame),
            event::listen_with(|event, status, _| match event {
                iced::Event::Keyboard(kb::Event::KeyPressed { physical_key, modifiers, repeat, .. })
                    if status == event::Status::Ignored =>
                {
                    Some(Message::KeyPressed(physical_key, modifiers, repeat))
                }
                iced::Event::Keyboard(kb::Event::KeyReleased { physical_key, .. }) => {
                    Some(Message::KeyReleased(physical_key))
                }
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left))
                    if status == event::Status::Ignored =>
                {
                    Some(Message::CancelLibraryDrag)
                }
                iced::Event::Window(window::Event::Unfocused) => Some(Message::WindowUnfocused),
                _ => None,
            }),
            window::close_events().map(Message::WindowClosed),
        ])
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        let ttl = if error { 6 } else { 3 };
        self.toasts.push(Toast {
            text: text.into(),
            error,
            until: Instant::now() + Duration::from_secs(ttl),
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn report<T, E: std::fmt::Display>(&mut self, r: Result<T, E>) -> Option<T> {
        match r {
            Ok(v) => {
                self.dirty = true;
                Some(v)
            }
            Err(e) => {
                self.toast(e.to_string(), true);
                None
            }
        }
    }

    pub fn fit_view(&mut self) {
        if let Some(b) = graph_bounds(self.session.scoped_graph()) {
            self.camera = Camera::fit(b, self.viewport);
        }
    }

    fn mark_config(&mut self) {
        self.config_dirty = Some(Instant::now());
    }

    pub fn save_config(&mut self) {
        self.config_dirty = None;
        let cfg = AppConfig {
            favorites: self.favorites.iter().map(|s| s.to_string()).collect(),
            layout: LayoutNode::from_state(&self.panes),
            audio_device: self.audio.info.as_ref().map(|i| i.device_name.clone()),
            detached: self.detached.iter().map(|(_, k)| *k).collect(),
        };
        if let Err(e) = cfg.save_to(&self.config_dir) {
            self.toast(format!("Não foi possível guardar a configuração: {e}"), true);
        }
    }

    /// Display names of the open container path, outermost first.
    pub fn breadcrumb(&self) -> Vec<String> {
        let path = self.session.scope();
        (0..path.len())
            .map(|i| {
                let g = self.session.graph().scope(&path[..i]);
                let node = g.and_then(|g| g.nodes.get(&path[i]));
                node.and_then(|n| n.label.clone()).unwrap_or_else(|| "Container".into())
            })
            .collect()
    }

    fn change_scope(&mut self, f: impl FnOnce(&mut Session)) {
        f(&mut self.session);
        self.selection.clear();
        self.selected_cable = None;
        self.fit_view();
    }

    /// Reference to parameter `param` of `node` in the scope being edited.
    pub fn param_ref(&self, node: NodeId, param: u16) -> Option<ParamRef> {
        let kind = self.session.scoped_graph().nodes.get(&node)?.kind.clone();
        Some(ParamRef { path: self.session.scope().to_vec(), node, kind, param })
    }

    /// Learned `(node, param)` pairs of the scope being edited.
    pub fn learned_in_scope(&self) -> Vec<(NodeId, u16)> {
        let scope = self.session.scope();
        let bindings = self.session.midi_bindings().iter();
        bindings.filter(|b| b.target.path == scope).map(|b| (b.target.node, b.target.param)).collect()
    }

    /// Controller and target of the pending learn, in the scope being edited.
    pub fn learning_in_scope(&self) -> Option<(NodeId, u16)> {
        let t = self.learning.as_ref().filter(|t| t.path == self.session.scope())?;
        Some((t.node, t.param))
    }

    /// The container being edited (top-level node), if inside one.
    pub fn open_container(&self) -> Option<(NodeId, &synthlabz_engine::Node)> {
        let id = *self.session.scope().first()?;
        Some((id, self.session.graph().nodes.get(&id)?))
    }

    /// `((node, param), macro index)` of macro-driven knobs in the open container.
    pub fn macro_marks(&self) -> Vec<((NodeId, u16), u8)> {
        let Some((_, c)) = self.open_container() else { return Vec::new() };
        let indexed = c.macros.iter().enumerate();
        indexed.flat_map(|(i, m)| m.targets.iter().map(move |t| ((t.node, t.param), i as u8))).collect()
    }

    pub fn project(&self) -> Project {
        let mut p = Project::new(self.session.graph().clone(), self.session.mix().clone(), self.camera);
        p.midi = self.session.midi_bindings().to_vec();
        p.song = self.session.song().clone();
        p
    }

    fn param_name(&self, target: &ParamRef) -> String {
        midimap::resolve(self.session.graph(), target).map(|(_, d)| d.name.to_string()).unwrap_or_default()
    }

    fn on_midi_input(&mut self, event: MidiEvent) {
        if let (Some(target), Some((source, _))) = (self.learning.clone(), MidiSource::of(&event)) {
            self.learning = None;
            let name = self.param_name(&target);
            let r = self.session.bind(source, target);
            if self.report(r).is_some() {
                self.toast(format!("{} → {name}", source.label()), false);
            }
        }
        if self.session.mirror_midi(&event) {
            self.dirty = true;
        }
    }

    fn canvas_center_world(&self) -> Point {
        self.camera.to_world(Point::new(self.viewport.width / 2.0, self.viewport.height / 2.0))
    }

    fn add_item(&mut self, item: LibraryItem, at: Point) {
        match item {
            LibraryItem::Node(kind) => {
                let r = self.session.add_node(kind, [at.x, at.y]);
                if let Some(id) = self.report(r) {
                    self.selection = [id].into();
                }
            }
            LibraryItem::Preset(id) => {
                let Some(p) = presets::find(id) else { return };
                let frag = (p.build)();
                let origin = frag.bounds().map(|(lo, _)| lo).unwrap_or([0.0, 0.0]);
                let delta = [at.x - origin[0], at.y - origin[1]];
                let r = self.session.insert_graph(&frag, delta);
                if let Some(ids) = self.report(r) {
                    self.selection = ids.into_iter().collect();
                }
            }
            LibraryItem::User(i) => {
                let Some(p) = self.user_library.get(i) else { return };
                let node = p.node.clone();
                let r = self.session.insert_node(&node, [at.x, at.y]);
                if let Some(id) = self.report(r) {
                    self.selection = [id].into();
                }
            }
        }
    }

    fn send_note(&mut self, event: MidiEvent) {
        self.keyboard.observe(&event);
        if !self.session.engine().keyboard().send(event) {
            self.toast("Fila de eventos cheia", true);
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Frame(now) => self.on_frame(now),
            Message::TogglePlay => {
                let p = !self.session.playing();
                self.session.set_playing(p);
            }
            Message::Stop => {
                self.session.set_playing(false);
                self.session.locate(0.0);
            }
            Message::ToggleRecord => {
                self.recording = !self.recording;
                if self.recording {
                    self.toast("Gravação de automação chega com o Sequencer (página em breve)", false);
                }
            }
            Message::ToggleMetronome => {
                let m = !self.session.mix().metronome;
                self.session.set_metronome(m);
            }
            Message::BpmInput(text) => {
                if let Ok(v) = text.trim().replace(',', ".").parse::<f32>() {
                    self.session.set_bpm(v);
                }
                self.bpm_text = text;
            }
            Message::BpmNudge(d) => {
                let v = (self.session.mix().bpm + d).clamp(20.0, 400.0);
                self.session.set_bpm(v);
                self.bpm_text = format!("{v:.0}");
            }
            Message::Panic => {
                self.session.panic();
                self.keyboard.release_all();
            }
            Message::SelectPage(p) => {
                if p == Page::Patch {
                    self.page = p;
                } else {
                    self.toast(format!("A página {} está no roadmap", p.label()), false);
                }
            }
            Message::Undo => {
                let r = self.session.undo();
                self.report(r);
                self.prune_selection();
            }
            Message::Redo => {
                let r = self.session.redo();
                self.report(r);
                self.prune_selection();
            }
            Message::NewProject => {
                let r = self.session.load(synthlabz_engine::Graph::new());
                self.report(r);
                self.session.set_midi_bindings(Vec::new());
                self.session.load_song(Default::default());
                self.learning = None;
                self.selection.clear();
                self.project_path = None;
                self.dirty = false;
                self.camera = Camera::default();
            }
            Message::OpenProject => {
                let boxed = |r: Result<(PathBuf, Project), String>| r.map(|(path, p)| (path, Box::new(p)));
                return Task::perform(project::pick_and_load(), move |r| Message::ProjectOpened(boxed(r)));
            }
            Message::ProjectOpened(Ok((path, p))) => {
                let r = self.session.load(p.graph);
                if self.report(r).is_some() {
                    self.session.apply_mix(&p.mix);
                    self.session.set_midi_bindings(p.midi);
                    self.session.load_song(p.song);
                    self.learning = None;
                    self.bpm_text = format!("{:.0}", p.mix.bpm);
                    self.camera = p.camera.map(Into::into).unwrap_or_default();
                    self.toast(format!("Aberto {}", path.display()), false);
                    self.project_path = Some(path);
                    self.dirty = false;
                    self.selection.clear();
                }
            }
            Message::ProjectOpened(Err(e)) | Message::ProjectSaved(Err(e)) => {
                if !e.is_empty() {
                    self.toast(e, true);
                }
            }
            Message::SaveProject => {
                let p = self.project();
                return Task::perform(project::save(p, self.project_path.clone()), Message::ProjectSaved);
            }
            Message::ProjectSaved(Ok(path)) => {
                self.toast(format!("Guardado em {}", path.display()), false);
                self.project_path = Some(path);
                self.dirty = false;
            }
            Message::SelectDevice(name) => {
                let r = self.audio.switch_device(&mut self.session, Some(name));
                if let Err(e) = r {
                    self.toast(e, true);
                }
            }
            Message::PaneResized(pane_grid::ResizeEvent { split, ratio }) => {
                self.panes.resize(split, ratio);
                self.mark_config();
            }
            Message::PaneDragged(pane_grid::DragEvent::Dropped { pane, target }) => {
                self.panes.drop(pane, target);
                self.mark_config();
            }
            Message::PaneDragged(_) => {}
            Message::PaneClicked(p) => self.focus = Some(p),
            Message::PaneMaximize(p) => self.panes.maximize(p),
            Message::PaneRestore => self.panes.restore(),
            Message::Search(s) => self.search = s,
            Message::ToggleFavorite(id) => {
                if !self.favorites.remove(id) {
                    self.favorites.insert(id);
                }
                self.mark_config();
            }
            Message::ToggleCategory(c) => {
                if !self.collapsed.remove(&c) {
                    self.collapsed.insert(c);
                }
            }
            Message::LibraryDrag(item) => self.library_drag = Some(item),
            Message::CancelLibraryDrag => self.library_drag = None,
            Message::LibraryAdd(item) => {
                let c = self.canvas_center_world();
                self.add_item(item, Point::new(c.x - 100.0, c.y - 80.0));
            }
            Message::Canvas(msg) => return self.on_canvas(msg),
            Message::FitView => self.fit_view(),
            Message::DeleteSelection => {
                if let Some(c) = self.selected_cable.take() {
                    let r = self.session.disconnect(c);
                    self.report(r);
                } else if !self.selection.is_empty() {
                    let ids: Vec<NodeId> = self.selection.iter().copied().collect();
                    let r = self.session.remove_nodes(&ids);
                    self.report(r);
                    self.selection.clear();
                }
            }
            Message::DuplicateSelection => {
                let ids: Vec<NodeId> = self.selection.iter().copied().collect();
                if !ids.is_empty() {
                    let r = self.session.duplicate(&ids, [40.0, 40.0]);
                    if let Some(new) = self.report(r) {
                        self.selection = new.into_iter().collect();
                    }
                }
            }
            Message::InspectorParam(node, p, v) => {
                if !self.inspector_gesture {
                    self.inspector_gesture = true;
                    self.session.checkpoint();
                }
                let r = self.session.set_param(node, p, v);
                self.report(r);
            }
            Message::InspectorGestureEnd => self.inspector_gesture = false,
            Message::Rename(node, label) => {
                let label = if label.trim().is_empty() { None } else { Some(label) };
                self.session.set_label(node, label);
                self.dirty = true;
            }
            Message::OpenContainer(id) => {
                let r = self.session.enter(id);
                if let Err(e) = r {
                    self.toast(e.to_string(), true);
                } else {
                    self.change_scope(|_| {});
                }
            }
            Message::ExitScope(depth) => self.change_scope(|s| s.exit_to(depth)),
            Message::GroupSelection => {
                let ids: Vec<NodeId> = self.selection.iter().copied().collect();
                let r = self.session.group(&ids);
                if let Some(id) = self.report(r) {
                    self.selection = [id].into();
                    self.toast("Agrupado em sub-patch — duplo-clique para abrir", false);
                }
            }
            Message::SaveToLibrary(id) => {
                let Some(node) = self.session.scoped_graph().nodes.get(&id).cloned() else {
                    return Task::none();
                };
                let name = node.label.clone().unwrap_or_else(|| "Sub-patch".into());
                let preset = UserPreset { name: name.clone(), node };
                match config::save_preset(&self.config_dir, &preset) {
                    Ok(_) => {
                        self.user_library = config::load_library(&self.config_dir);
                        self.toast(format!("“{name}” guardado na biblioteca"), false);
                    }
                    Err(e) => self.toast(e, true),
                }
            }
            Message::Learn(node, param) => {
                let Some(target) = self.param_ref(node, param) else { return Task::none() };
                if self.learning.as_ref() == Some(&target) {
                    self.learning = None;
                } else if midimap::resolve(self.session.graph(), &target).is_none() {
                    self.toast("Este parâmetro não pode ser controlado por MIDI", true);
                } else {
                    self.toast(
                        format!("Mova um controlo MIDI para mapear «{}»", self.param_name(&target)),
                        false,
                    );
                    self.learning = Some(target);
                }
            }
            Message::Unlearn(node, param) => {
                if let Some(target) = self.param_ref(node, param) {
                    self.session.unbind(&target);
                    self.dirty = true;
                }
            }
            Message::MidiInput(event) => self.on_midi_input(event),
            Message::AssignMacro { container, index, inner, param } => {
                let r = self.session.assign_macro(container, index, inner, param);
                self.report(r);
            }
            Message::RenameMacro(container, index, name) => {
                self.session.set_macro_name(container, index, &name);
                self.dirty = true;
            }
            Message::MacroRange { container, index, target, lo, hi } => {
                self.session.set_macro_range(container, index, target, lo, hi);
                self.dirty = true;
            }
            Message::Mixer(target, param, value) => {
                self.session.set_mixer(target, param, value);
                self.dirty = true;
            }
            Message::QuickInsert(channel, kind) => {
                let r = crate::mixer::quick_insert(&mut self.session, channel, kind);
                if self.report(r).is_some() {
                    self.toast(format!("{kind} inserido no canal {}", channel + 1), false);
                }
            }
            Message::Key(k) => {
                for ev in self.keyboard.handle(k) {
                    self.send_note(ev);
                }
            }
            Message::KeyPressed(key, mods, repeat) => return self.on_key(key, mods, repeat),
            Message::KeyReleased(key) => {
                if let Some(ev) = self.keyboard.qwerty_release(key) {
                    self.send_note(ev);
                }
            }
            Message::Detach(pane) => {
                if let Some(kind) = windows::undock(&mut self.panes, pane) {
                    self.mark_config();
                    return self.open_detached(kind);
                }
            }
            Message::Dock(id) => return window::close(id),
            Message::WindowOpened => {}
            Message::WindowClosed(id) => return self.on_window_closed(id),
            Message::WindowUnfocused => {
                for ev in self.keyboard.release_qwerty() {
                    self.send_note(ev);
                }
            }
        }
        Task::none()
    }

    fn prune_selection(&mut self) {
        let g = self.session.scoped_graph();
        self.selection.retain(|id| g.nodes.contains_key(id));
        if self.selected_cable.is_some_and(|c| !g.cables.contains(&c)) {
            self.selected_cable = None;
        }
    }

    fn on_frame(&mut self, now: Instant) {
        self.session.tick();
        if let Some(e) = self.audio.poll(&mut self.session) {
            self.toast(e, true);
        }
        let notices: Vec<MidiNotice> = self.audio.midi_notices();
        for n in notices {
            match n {
                MidiNotice::Ports(p) => {
                    let msg = if p.is_empty() {
                        "Nenhum dispositivo MIDI".to_string()
                    } else {
                        format!("MIDI: {}", p.join(", "))
                    };
                    self.toast(msg, false);
                    self.midi_ports = p;
                }
                MidiNotice::Message { event, .. } => {
                    self.keyboard.observe(&event);
                    self.midi_activity = Some(now);
                    let _ = self.update(Message::MidiInput(event));
                }
                MidiNotice::Error(e) => self.toast(e, true),
            }
        }
        let t = &self.session.engine_ref().telemetry;
        use std::sync::atomic::Ordering::Relaxed;
        self.meters.cpu = t.cpu_load.load();
        self.meters.cpu_peak = t.cpu_peak.load();
        self.meters.overloads = t.overloads.load(Relaxed);
        self.meters.master = t.master.get();
        for (dst, src) in self.meters.channels.iter_mut().zip(&t.channels) {
            *dst = src.get();
        }
        self.meters.beat = t.beat.load();
        self.meters.playing = t.playing.load(Relaxed);
        self.meters.block = t.block_size.load(Relaxed);

        self.scratch.clear();
        self.session.engine().read_scope(&mut self.scratch);
        for v in self.scratch.iter().rev().take(SCOPE_LEN).rev() {
            if self.scope.len() == SCOPE_LEN {
                self.scope.pop_front();
            }
            self.scope.push_back(*v);
        }
        self.toasts.retain(|t| t.until > now);
        if self.config_dirty.is_some_and(|t| now.duration_since(t) > Duration::from_secs(1)) {
            self.save_config();
        }
    }

    fn on_canvas(&mut self, msg: CanvasMsg) -> Task<Message> {
        match msg {
            CanvasMsg::Camera(c) => self.camera = c,
            CanvasMsg::Viewport(s) => {
                let first = self.viewport == Size::new(1200.0, 640.0);
                self.viewport = s;
                if first {
                    self.fit_view();
                }
            }
            CanvasMsg::Fit => self.fit_view(),
            CanvasMsg::Select { ids, additive } => {
                self.selected_cable = None;
                if additive {
                    for id in ids {
                        if !self.selection.remove(&id) {
                            self.selection.insert(id);
                        }
                    }
                } else {
                    self.selection = ids.into_iter().collect();
                }
            }
            CanvasMsg::ClearSelection => {
                self.selection.clear();
                self.selected_cable = None;
            }
            CanvasMsg::SelectCable(c) => {
                self.selected_cable = c;
                self.selection.clear();
            }
            CanvasMsg::BeginMove => self.session.checkpoint(),
            CanvasMsg::MoveSelection(d) => {
                let ids: Vec<NodeId> = self.selection.iter().copied().collect();
                for id in ids {
                    if let Some(n) = self.session.scoped_graph().nodes.get(&id) {
                        let pos = [n.pos[0] + d.x, n.pos[1] + d.y];
                        self.session.move_node(id, pos);
                    }
                }
                self.dirty = true;
            }
            CanvasMsg::Connect(from, to) => {
                let r = self.session.connect(from, to);
                self.report(r);
            }
            CanvasMsg::Disconnect(c) => {
                let r = self.session.disconnect(c);
                self.report(r);
                if self.selected_cable == Some(c) {
                    self.selected_cable = None;
                }
            }
            CanvasMsg::Rewire { old, to } => {
                let r = self.session.disconnect(old).and_then(|_| self.session.connect(old.from, to));
                self.report(r);
            }
            CanvasMsg::BeginParam => self.session.checkpoint(),
            CanvasMsg::Param(n, p, v) => {
                let r = self.session.set_param(n, p as usize, v);
                self.report(r);
            }
            CanvasMsg::ResetParam(n, p) => {
                if let Ok(d) = self.session.scoped_graph().descriptor(n) {
                    let default = d.params[p as usize].default;
                    self.session.checkpoint();
                    let r = self.session.set_param(n, p as usize, default);
                    self.report(r);
                }
            }
            CanvasMsg::Drop(item, at) => {
                self.library_drag = None;
                self.add_item(item, at);
            }
            CanvasMsg::Open(id) => return self.update(Message::OpenContainer(id)),
            CanvasMsg::Learn(n, p) => return self.update(Message::Learn(n, p)),
        }
        Task::none()
    }

    fn on_key(&mut self, key: Physical, mods: kb::Modifiers, repeat: bool) -> Task<Message> {
        use kb::key::Code;
        let Physical::Code(code) = key else { return Task::none() };
        if mods.command() {
            return match code {
                Code::KeyZ if mods.shift() => self.update(Message::Redo),
                Code::KeyZ => self.update(Message::Undo),
                Code::KeyY => self.update(Message::Redo),
                Code::KeyS => self.update(Message::SaveProject),
                Code::KeyO => self.update(Message::OpenProject),
                Code::KeyN => self.update(Message::NewProject),
                Code::KeyD => self.update(Message::DuplicateSelection),
                Code::KeyG => self.update(Message::GroupSelection),
                Code::KeyA => {
                    self.selection = self.session.scoped_graph().nodes.keys().copied().collect();
                    Task::none()
                }
                _ => Task::none(),
            };
        }
        if repeat {
            return Task::none();
        }
        match code {
            Code::Space => return self.update(Message::TogglePlay),
            Code::Delete | Code::Backspace => return self.update(Message::DeleteSelection),
            Code::Escape if self.learning.is_some() => self.learning = None,
            Code::Escape if self.selection.is_empty() && !self.session.scope().is_empty() => {
                let depth = self.session.scope().len() - 1;
                return self.update(Message::ExitScope(depth));
            }
            Code::Escape => {
                self.selection.clear();
                self.selected_cable = None;
                self.library_drag = None;
            }
            Code::KeyF => self.fit_view(),
            Code::Home => self.session.locate(0.0),
            _ => {
                if let Some(ev) = self.keyboard.qwerty_press(key) {
                    self.send_note(ev);
                }
            }
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        crate::view::view(self)
    }
}

/// Serializable camera for projects.
impl From<Camera> for project::CameraState {
    fn from(c: Camera) -> Self {
        Self { pan: [c.pan.x, c.pan.y], zoom: c.zoom }
    }
}

impl From<project::CameraState> for Camera {
    fn from(c: project::CameraState) -> Self {
        Camera {
            pan: Vector::new(c.pan[0], c.pan[1]),
            zoom: c.zoom.clamp(Camera::MIN_ZOOM, Camera::MAX_ZOOM),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{CanvasMsg, LibraryItem};
    use iced::keyboard::key::Code;
    use synthlabz_engine::EngineConfig;
    use synthlabz_engine::engine::{self, AudioEngine};

    fn app() -> (App, AudioEngine) {
        let (handle, engine) = engine::create(EngineConfig::new(48_000.0));
        let dir = std::env::temp_dir().join(format!("synthlabz-app-test-{}", std::process::id()));
        (App::with_config(Session::new(handle), AudioHost::detached(), dir), engine)
    }

    fn render(engine: &mut AudioEngine, blocks: usize) -> f32 {
        let mut buf = vec![0.0f32; 512 * 2];
        let mut peak = 0.0f32;
        for _ in 0..blocks {
            engine.process(&mut buf, 2);
            peak = buf.iter().fold(peak, |m, v| m.max(v.abs()));
        }
        peak
    }

    fn key(code: Code) -> Message {
        Message::KeyPressed(Physical::Code(code), kb::Modifiers::default(), false)
    }

    #[test]
    fn default_patch_plays_from_the_computer_keyboard() {
        let (mut app, mut engine) = app();
        assert!(
            app.session.graph().nodes.values().any(|n| n.is_container()),
            "start-up patch (Poly Synth) loaded"
        );
        render(&mut engine, 4);
        assert!(render(&mut engine, 4) < 1e-3, "silent before a note");
        let _ = app.update(key(Code::KeyZ));
        assert!(app.keyboard.active[48], "on-screen keyboard shows the note");
        let peak = render(&mut engine, 40);
        assert!(peak > 0.02, "note is audible: {peak}");
        let _ = app.update(Message::KeyReleased(Physical::Code(Code::KeyZ)));
        assert!(!app.keyboard.active[48]);
    }

    #[test]
    fn drop_delete_undo_cycle() {
        let (mut app, _engine) = app();
        let before = app.session.graph().nodes.len();
        let _ = app.update(Message::LibraryDrag(LibraryItem::Node("fx.drive")));
        let _ = app
            .update(Message::Canvas(CanvasMsg::Drop(LibraryItem::Node("fx.drive"), Point::new(10.0, 900.0))));
        assert_eq!(app.session.graph().nodes.len(), before + 1);
        assert_eq!(app.selection.len(), 1, "dropped node is selected");
        assert!(app.library_drag.is_none());
        let _ = app.update(key(Code::Delete));
        assert_eq!(app.session.graph().nodes.len(), before);
        let _ = app.update(Message::KeyPressed(Physical::Code(Code::KeyZ), kb::Modifiers::CTRL, false));
        assert_eq!(app.session.graph().nodes.len(), before + 1, "Ctrl+Z restores");
    }

    #[test]
    fn presets_insert_as_a_group_and_quick_insert_adds_fx() {
        let (mut app, _engine) = app();
        let before = app.session.graph().nodes.len();
        let _ = app.update(Message::LibraryAdd(LibraryItem::Preset("preset.fm_pair")));
        let added = app.session.graph().nodes.len() - before;
        assert_eq!(added, 7);
        assert_eq!(app.selection.len(), 7);
        let _ = app.update(Message::QuickInsert(0, "fx.drive"));
        assert!(app.session.graph().nodes.values().any(|n| n.kind == "fx.drive"));
        assert!(app.toasts.iter().all(|t| !t.error), "{:?}", app.toasts);
    }

    #[test]
    fn invalid_connection_reports_a_toast_instead_of_panicking() {
        let (mut app, _engine) = app();
        let g = app.session.graph();
        let midi = *g.nodes.iter().find(|(_, n)| n.kind == "midi.in").unwrap().0;
        let delay = *g.nodes.iter().find(|(_, n)| n.kind == "fx.delay").unwrap().0;
        let msg = CanvasMsg::Connect(
            synthlabz_engine::OutPort { node: midi, port: 0 },
            synthlabz_engine::InPort { node: delay, target: synthlabz_engine::InTarget::Port(0) },
        );
        let _ = app.update(Message::Canvas(msg));
        assert!(app.toasts.iter().any(|t| t.error));
    }

    #[test]
    fn transport_and_mixer_messages_reach_the_engine() {
        let (mut app, mut engine) = app();
        let _ = app.update(Message::BpmInput("140".into()));
        let _ = app.update(Message::TogglePlay);
        render(&mut engine, 2);
        let t = &app.session.engine_ref().telemetry;
        assert!(t.playing.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(t.bpm.load(), 140.0);
        let _ = app.update(Message::Mixer(MixerTarget::Channel(0), MixerParam::Mute, 1.0));
        assert!(app.session.mix().channels[0].mute);
        assert!(app.dirty);
    }

    #[test]
    fn whole_view_renders_headless() {
        let (app, _engine) = app();
        let mut sim =
            iced_test::simulator::Simulator::with_size(Default::default(), (1600.0, 1000.0), app.view());
        let snap = sim.snapshot(&app.theme()).expect("snapshot");
        // The simulator appends the renderer name: `synthlabz_ui-<renderer>.png`.
        let dir = std::env::temp_dir().join("synthlabz_snapshots");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(snap.matches_image(dir.join("synthlabz_ui.png")).expect("write snapshot"));
        let written = std::fs::read_dir(&dir).expect("snapshot dir").count();
        assert_eq!(written, 1, "snapshot written to {}", dir.display());
    }

    #[test]
    fn midi_learn_view_renders_headless() {
        let (mut app, _engine) = app();
        let _ = app.update(Message::NewProject);
        let _ = app.update(Message::LibraryAdd(LibraryItem::Node("flt.svf")));
        let flt = *app.selection.iter().next().unwrap();
        let _ = app.update(Message::Learn(flt, 1));
        let _ = app.update(cc(74, 0.4));
        let _ = app.update(Message::Learn(flt, 2));
        app.fit_view();
        let mut sim =
            iced_test::simulator::Simulator::with_size(Default::default(), (1600.0, 1000.0), app.view());
        let snap = sim.snapshot(&app.theme()).expect("snapshot");
        let dir = std::env::temp_dir().join("synthlabz_snapshots_learn");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(snap.matches_image(dir.join("learn.png")).expect("write snapshot"));
    }

    #[test]
    fn container_view_renders_headless() {
        let (mut app, _engine) = app();
        let poly = poly_id(&app);
        app.selection = [poly].into();
        let _ = app.update(Message::OpenContainer(poly));
        let mut sim =
            iced_test::simulator::Simulator::with_size(Default::default(), (1600.0, 1000.0), app.view());
        let snap = sim.snapshot(&app.theme()).expect("snapshot");
        let dir = std::env::temp_dir().join("synthlabz_snapshots_container");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(snap.matches_image(dir.join("container.png")).expect("write snapshot"));
    }

    fn ctrl(code: Code) -> Message {
        Message::KeyPressed(Physical::Code(code), kb::Modifiers::CTRL, false)
    }

    fn poly_id(app: &App) -> NodeId {
        *app.session.graph().nodes.iter().find(|(_, n)| n.is_container()).unwrap().0
    }

    #[test]
    fn open_container_shows_its_inner_patch_and_escape_leaves() {
        let (mut app, _engine) = app();
        let poly = poly_id(&app);
        let _ = app.update(Message::Canvas(CanvasMsg::Open(poly)));
        assert_eq!(app.session.scope(), &[poly]);
        assert_eq!(app.breadcrumb(), vec!["Poly Synth".to_string()]);
        assert!(app.session.scoped_graph().nodes.values().any(|n| n.kind == "sub.voice"));
        // Inside, Ctrl+A selects inner nodes only.
        let _ = app.update(ctrl(Code::KeyA));
        assert_eq!(app.selection.len(), app.session.scoped_graph().nodes.len());
        let _ = app.update(key(Code::Escape)); // clears selection
        let _ = app.update(key(Code::Escape)); // leaves the container
        assert!(app.session.scope().is_empty());
        assert!(app.breadcrumb().is_empty());
    }

    #[test]
    fn ctrl_g_groups_the_selection_into_a_sub_patch() {
        let (mut app, mut engine) = app();
        let _ = app.update(Message::NewProject);
        let _ = app.update(Message::LibraryAdd(LibraryItem::Node("osc.vco")));
        let _ = app.update(Message::LibraryAdd(LibraryItem::Node("fx.drive")));
        app.selection = app.session.graph().nodes.keys().copied().collect();
        let _ = app.update(ctrl(Code::KeyG));
        render(&mut engine, 2);
        assert_eq!(app.session.graph().nodes.len(), 1);
        let id = *app.selection.iter().next().unwrap();
        assert!(app.session.graph().nodes[&id].is_container());
        let _ = app.update(ctrl(Code::KeyZ));
        assert_eq!(app.session.graph().nodes.len(), 2, "grouping is one undo step");
    }

    #[test]
    fn sub_patches_saved_to_the_library_can_be_reinserted() {
        let (mut app, _engine) = app();
        let _ = std::fs::remove_dir_all(app.config_dir.join("library"));
        let poly = poly_id(&app);
        let _ = app.update(Message::Rename(poly, "Lib Test Pad".into()));
        let _ = app.update(Message::SaveToLibrary(poly));
        let i = app.user_library.iter().position(|p| p.name == "Lib Test Pad").expect("saved");
        let before = app.session.graph().nodes.len();
        let _ = app.update(Message::LibraryAdd(LibraryItem::User(i)));
        assert_eq!(app.session.graph().nodes.len(), before + 1);
        let new = *app.selection.iter().next().unwrap();
        let n = &app.session.graph().nodes[&new];
        assert!(n.is_container() && n.subgraph.is_some());
    }

    #[test]
    fn favorites_and_layout_persist_across_restarts() {
        let dir = std::env::temp_dir().join(format!("synthlabz-cfg-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (handle, _engine) = engine::create(EngineConfig::new(48_000.0));
        let mut a = App::with_config(Session::new(handle), AudioHost::detached(), dir.clone());
        let _ = a.update(Message::ToggleFavorite("fx.reverb"));
        let split = *a.panes.layout().splits().next().unwrap();
        let _ = a.update(Message::PaneResized(pane_grid::ResizeEvent { split, ratio: 0.3 }));
        a.save_config();
        let (handle, _engine) = engine::create(EngineConfig::new(48_000.0));
        let b = App::with_config(Session::new(handle), AudioHost::detached(), dir.clone());
        assert!(b.favorites.contains("fx.reverb"));
        assert_eq!(LayoutNode::from_state(&b.panes), LayoutNode::from_state(&a.panes));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cc(controller: u8, value: f32) -> Message {
        Message::MidiInput(MidiEvent::ControlChange { channel: 0, controller, value })
    }

    #[test]
    fn right_click_learn_binds_the_next_controller_and_mirrors_it() {
        let (mut app, _engine) = app();
        let _ = app.update(Message::NewProject);
        let _ = app.update(Message::LibraryAdd(LibraryItem::Node("flt.svf")));
        let flt = *app.selection.iter().next().unwrap();
        let _ = app.update(Message::Canvas(CanvasMsg::Learn(flt, 1)));
        assert_eq!(app.learning.as_ref().map(|t| (t.node, t.param)), Some((flt, 1)));
        let _ = app.update(cc(74, 0.0));
        assert!(app.learning.is_none(), "first controller completes the learn");
        assert_eq!(app.learned_in_scope(), vec![(flt, 1)]);
        let _ = app.update(cc(74, 1.0));
        let max = synthlabz_engine::nodes::find("flt.svf").unwrap().params[1].max;
        assert_eq!(app.session.graph().nodes[&flt].params[1], max, "knob follows the controller");
        let _ = app.update(Message::Unlearn(flt, 1));
        assert!(app.learned_in_scope().is_empty());
    }

    #[test]
    fn escape_cancels_learning_and_unlearnable_params_are_refused() {
        let (mut app, _engine) = app();
        let out = *app.session.graph().nodes.iter().find(|(_, n)| n.kind == "io.output").unwrap().0;
        let _ = app.update(Message::Learn(out, 0));
        assert!(app.learning.is_none(), "output params are not learnable");
        let poly = poly_id(&app);
        let _ = app.update(Message::Learn(poly, 0));
        assert!(app.learning.is_some());
        app.selection = [poly].into();
        let _ = app.update(key(Code::Escape));
        assert!(app.learning.is_none());
        assert_eq!(app.selection.len(), 1, "first Escape only cancels the learn");
    }

    #[test]
    fn learned_controls_inside_containers_and_in_projects() {
        let (mut app, _engine) = app();
        let poly = poly_id(&app);
        let _ = app.update(Message::OpenContainer(poly));
        let vco = *app.session.scoped_graph().nodes.iter().find(|(_, n)| n.kind == "osc.vco").unwrap().0;
        let _ = app.update(Message::Learn(vco, 2));
        let _ = app.update(cc(20, 0.5));
        let _ = app.update(Message::ExitScope(0));
        assert!(app.learned_in_scope().is_empty(), "inner bindings are shown inside only");
        // Works while the container is closed.
        let _ = app.update(cc(20, 1.0));
        let tune = &app.session.graph().scope(&[poly]).unwrap().nodes[&vco].params[2];
        assert_eq!(*tune, synthlabz_engine::nodes::find("osc.vco").unwrap().params[2].max);
        let project = app.project();
        assert_eq!(project.midi.len(), 1);
        let back = Project::from_ron(&project.to_ron().unwrap()).unwrap();
        assert_eq!(back.midi, project.midi);
        let _ = app.update(Message::NewProject);
        assert!(app.session.midi_bindings().is_empty());
    }

    #[test]
    fn macros_are_assigned_renamed_and_ranged_from_the_ui() {
        let (mut app, _engine) = app();
        let poly = poly_id(&app);
        let _ = app.update(Message::OpenContainer(poly));
        let vco = *app.session.scoped_graph().nodes.iter().find(|(_, n)| n.kind == "osc.vco").unwrap().0;
        let _ = app.update(Message::AssignMacro { container: poly, index: Some(2), inner: vco, param: 2 });
        assert_eq!(app.macro_marks(), vec![((vco, 2), 2)]);
        let _ = app.update(Message::RenameMacro(poly, 2, "Detune".into()));
        let _ = app.update(Message::MacroRange { container: poly, index: 2, target: 0, lo: 0.5, hi: 0.6 });
        let c = &app.session.graph().nodes[&poly];
        assert_eq!(synthlabz_engine::macros::macro_name(c, 2), Some("Detune"));
        assert_eq!((c.macros[2].targets[0].lo, c.macros[2].targets[0].hi), (0.5, 0.6));
        // Outside, turning the macro moves the inner knob within its range.
        let _ = app.update(Message::ExitScope(0));
        let _ = app.update(Message::InspectorParam(poly, 2, 1.0));
        let tune = app.session.graph().scope(&[poly]).unwrap().nodes[&vco].params[2];
        let desc = synthlabz_engine::nodes::find("osc.vco").unwrap().params[2];
        assert!((tune - desc.from_norm(0.6)).abs() < 1e-4);
        // Saved with the project.
        let back = Project::from_ron(&app.project().to_ron().unwrap()).unwrap();
        assert_eq!(back.graph.nodes[&poly].macros, app.session.graph().nodes[&poly].macros);
        let _ = app.update(ctrl(Code::KeyZ));
    }

    #[test]
    fn macros_view_renders_headless() {
        let (mut app, _engine) = app();
        let poly = poly_id(&app);
        let _ = app.update(Message::OpenContainer(poly));
        let g = app.session.scoped_graph();
        let flt = *g.nodes.iter().find(|(_, n)| n.kind == "flt.svf").unwrap().0;
        let vca = *g.nodes.iter().find(|(_, n)| n.kind == "util.vca").unwrap().0;
        let _ = app.update(Message::AssignMacro { container: poly, index: Some(1), inner: flt, param: 2 });
        let _ = app.update(Message::AssignMacro { container: poly, index: Some(0), inner: vca, param: 0 });
        let _ = app.update(Message::RenameMacro(poly, 0, "Volume".into()));
        let _ = app.update(Message::RenameMacro(poly, 1, "Ressonância".into()));
        app.selection = [flt].into();
        let shot = |app: &App, name: &str| {
            let mut sim =
                iced_test::simulator::Simulator::with_size(Default::default(), (1600.0, 1000.0), app.view());
            let snap = sim.snapshot(&app.theme()).expect("snapshot");
            let dir = std::env::temp_dir().join("synthlabz_snapshots_macros");
            snap.matches_image(dir.join(name)).expect("write snapshot");
        };
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("synthlabz_snapshots_macros"));
        shot(&app, "inside.png");
        let _ = app.update(Message::ExitScope(0));
        app.selection = [poly].into();
        shot(&app, "outside.png");
    }

    fn pane_of(app: &App, kind: PaneKind) -> Option<pane_grid::Pane> {
        app.panes.iter().find(|(_, k)| **k == kind).map(|(p, _)| *p)
    }

    #[test]
    fn panels_detach_into_windows_and_dock_back_when_closed() {
        let (mut app, _engine) = app();
        let mixer = pane_of(&app, PaneKind::Mixer).unwrap();
        let _ = app.update(Message::Detach(mixer));
        assert!(pane_of(&app, PaneKind::Mixer).is_none());
        let (id, kind) = app.detached[0];
        assert_eq!(kind, PaneKind::Mixer);
        assert_eq!(app.window_title(id), "Mixer — SynthLabz");
        // The detached window renders the mixer on its own.
        {
            let mut sim = iced_test::simulator::Simulator::with_size(
                Default::default(),
                (900.0, 380.0),
                app.view_window(id),
            );
            assert!(sim.find("Acoplar ↙").is_ok());
            let snap = sim.snapshot(&app.theme()).expect("snapshot");
            let dir = std::env::temp_dir().join("synthlabz_snapshots_window");
            let _ = std::fs::remove_dir_all(&dir);
            snap.matches_image(dir.join("mixer.png")).expect("write snapshot");
        }
        let _ = app.update(Message::WindowClosed(id));
        assert!(app.detached.is_empty());
        assert!(pane_of(&app, PaneKind::Mixer).is_some(), "closing the window docks the panel");
        // The canvas never leaves the main window.
        let canvas = pane_of(&app, PaneKind::Canvas).unwrap();
        let _ = app.update(Message::Detach(canvas));
        assert!(app.detached.is_empty());
    }

    #[test]
    fn detached_panels_are_remembered_across_restarts() {
        let dir = std::env::temp_dir().join(format!("synthlabz-cfg-detach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (handle, _engine) = engine::create(EngineConfig::new(48_000.0));
        let mut a = App::with_config(Session::new(handle), AudioHost::detached(), dir.clone());
        let lib = pane_of(&a, PaneKind::Library).unwrap();
        let _ = a.update(Message::Detach(lib));
        a.save_config();
        let (handle, _engine) = engine::create(EngineConfig::new(48_000.0));
        let b = App::with_config(Session::new(handle), AudioHost::detached(), dir.clone());
        assert!(pane_of(&b, PaneKind::Library).is_none());
        assert_eq!(b.restore_detached, vec![PaneKind::Library], "boot reopens it as a window");
        // A layout missing a panel that was not detached docks it back.
        let cfg = AppConfig { detached: Vec::new(), ..AppConfig::load_from(&dir) };
        cfg.save_to(&dir).unwrap();
        let (handle, _engine) = engine::create(EngineConfig::new(48_000.0));
        let c = App::with_config(Session::new(handle), AudioHost::detached(), dir.clone());
        assert!(pane_of(&c, PaneKind::Library).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_song_travels_with_the_project_and_new_clears_it() {
        use synthlabz_engine::song::SongEdit;
        let (mut app, _engine) = app();
        app.session.edit_song(SongEdit::AddTrack { name: "Drums".into() }).unwrap();
        let project = app.project();
        assert_eq!(project.song.tracks[0].name, "Drums");
        let _ = app.update(Message::NewProject);
        assert!(app.session.song().is_empty());
        let _ = app.update(Message::ProjectOpened(Ok((PathBuf::from("/tmp/x.slz"), Box::new(project)))));
        assert_eq!(app.session.song().tracks[0].name, "Drums");
        // Ctrl+Z after a song edit undoes the song edit.
        app.session.edit_song(SongEdit::AddTrack { name: "Bass".into() }).unwrap();
        let _ = app.update(ctrl(Code::KeyZ));
        assert_eq!(app.session.song().tracks.len(), 1);
    }
}
