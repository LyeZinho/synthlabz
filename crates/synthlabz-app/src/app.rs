//! Application state, messages and the update loop.

use crate::audio_host::AudioHost;
use crate::canvas::{CanvasMsg, LibraryItem};
use crate::keyboard::{KeyMsg, Keyboard};
use crate::layout::{Camera, graph_bounds};
use crate::project::{self, Project};
use iced::keyboard::{self as kb, key::Physical};
use iced::widget::pane_grid::{self, Axis, Configuration};
use iced::{Element, Point, Size, Subscription, Task, Theme, Vector, event, window};
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use synthlabz_engine::engine::{MixerParam, MixerTarget};
use synthlabz_engine::{Cable, Category, MIXER_CHANNELS, MidiEvent, NodeId, Session, presets};
use synthlabz_io::MidiNotice;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneKind {
    Library,
    Canvas,
    Inspector,
    Mixer,
    Keyboard,
}

impl PaneKind {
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
    ProjectOpened(Result<(PathBuf, Project), String>),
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
    // mixer
    Mixer(MixerTarget, MixerParam, f32),
    QuickInsert(u8, &'static str),
    // keyboard
    Key(KeyMsg),
    KeyPressed(Physical, kb::Modifiers, bool),
    KeyReleased(Physical),
    WindowUnfocused,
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
    inspector_gesture: bool,
    scratch: Vec<f32>,
}

pub const SCOPE_LEN: usize = 1024;

impl App {
    pub fn boot() -> (Self, Task<Message>) {
        let (session, audio) = AudioHost::boot();
        (Self::new(session, audio), Task::none())
    }

    /// Builds the app around an existing session (used by `boot` and by tests).
    pub fn new(session: Session, audio: AudioHost) -> Self {
        let panes = pane_grid::State::with_configuration(Configuration::Split {
            axis: Axis::Vertical,
            ratio: 0.16,
            a: Box::new(Configuration::Pane(PaneKind::Library)),
            b: Box::new(Configuration::Split {
                axis: Axis::Horizontal,
                ratio: 0.64,
                a: Box::new(Configuration::Split {
                    axis: Axis::Vertical,
                    ratio: 0.79,
                    a: Box::new(Configuration::Pane(PaneKind::Canvas)),
                    b: Box::new(Configuration::Pane(PaneKind::Inspector)),
                }),
                b: Box::new(Configuration::Split {
                    axis: Axis::Horizontal,
                    ratio: 0.56,
                    a: Box::new(Configuration::Pane(PaneKind::Mixer)),
                    b: Box::new(Configuration::Pane(PaneKind::Keyboard)),
                }),
            }),
        });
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
            favorites: BTreeSet::new(),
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
        if let Some(b) = graph_bounds(self.session.graph()) {
            self.camera = Camera::fit(b, self.viewport);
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
                self.selection.clear();
                self.project_path = None;
                self.dirty = false;
                self.camera = Camera::default();
            }
            Message::OpenProject => return Task::perform(project::pick_and_load(), Message::ProjectOpened),
            Message::ProjectOpened(Ok((path, p))) => {
                let r = self.session.load(p.graph);
                if self.report(r).is_some() {
                    self.session.apply_mix(&p.mix);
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
                let p = Project::new(self.session.graph().clone(), self.session.mix().clone(), self.camera);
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
            Message::PaneResized(pane_grid::ResizeEvent { split, ratio }) => self.panes.resize(split, ratio),
            Message::PaneDragged(pane_grid::DragEvent::Dropped { pane, target }) => {
                self.panes.drop(pane, target)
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
            Message::WindowUnfocused => {
                for ev in self.keyboard.release_qwerty() {
                    self.send_note(ev);
                }
            }
        }
        Task::none()
    }

    fn prune_selection(&mut self) {
        let g = self.session.graph();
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
                    if let Some(n) = self.session.graph().nodes.get(&id) {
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
                if let Ok(d) = self.session.graph().descriptor(n) {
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
                Code::KeyA => {
                    self.selection = self.session.graph().nodes.keys().copied().collect();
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
        (App::new(Session::new(handle), AudioHost::detached()), engine)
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
}
