//! UI-side session: keeps the editable [`Graph`] in sync with the audio engine.
//!
//! Every edit is applied to a copy of the graph and then *committed*: the session
//! diffs old vs. new, instantiates new processors, recompiles the plan and queues
//! the commands in an order that guarantees the audio thread never runs a plan
//! that references a slot whose processor is missing or of the wrong type.

use crate::MIXER_CHANNELS;
use crate::compiler::{self, CompileError, Compiled};
use crate::engine::{Command, EngineHandle, MixerParam, MixerTarget, instantiate};
use crate::graph::{Cable, Graph, GraphError, InPort, Node, NodeId, OutPort};
use crate::macros::{self, MACROS};
use crate::midimap::{self, MAX_BINDINGS, MidiBinding, MidiSource, ParamRef};
use crate::nodes::container::{BuildError, PARAM_VOICES, VoiceMonitor};
use crate::nodes::{self, Restructure};
use crate::song::{Outcome, Song, SongEdit, SongError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;

const HISTORY_LIMIT: usize = 200;

/// UI-visible state of one mixer strip (mirrors what the engine applies).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StripState {
    pub gain: f32,
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
}

impl Default for StripState {
    fn default() -> Self {
        Self { gain: 1.0, pan: 0.0, mute: false, solo: false }
    }
}

/// Mixer + transport settings (saved with projects).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MixState {
    pub channels: [StripState; MIXER_CHANNELS],
    pub master: StripState,
    pub bpm: f32,
    pub metronome: bool,
}

impl Default for MixState {
    fn default() -> Self {
        Self {
            channels: [StripState::default(); MIXER_CHANNELS],
            master: StripState::default(),
            bpm: 120.0,
            metronome: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error(transparent)]
    Compile(#[from] CompileError),
    #[error(transparent)]
    Build(#[from] BuildError),
    #[error(transparent)]
    Song(#[from] SongError),
}

/// Whether two containers need a fresh processor (inner structure or voice
/// count changed) rather than parameter updates.
fn container_restructured(old: &Node, new: &Node) -> bool {
    let voices = |n: &Node| n.params.get(PARAM_VOICES).copied();
    if voices(old) != voices(new) {
        return true;
    }
    match (old.subgraph.as_deref(), new.subgraph.as_deref()) {
        (Some(a), Some(b)) => {
            a.cables != b.cables
                || a.nodes.len() != b.nodes.len()
                || a.nodes.iter().zip(&b.nodes).any(|((ia, na), (ib, nb))| ia != ib || na.kind != nb.kind)
        }
        (a, b) => a.is_some() != b.is_some(),
    }
}

/// One entry of the shared undo / redo history: the state before an edit of
/// either the patch or the song.
enum Revision {
    Graph(Graph),
    Song(Song),
}

pub struct Session {
    graph: Graph,
    song: Song,
    /// Bumped on every song change (snapshot recompiles key off it).
    song_version: u64,
    engine: EngineHandle,
    pending: VecDeque<Command>,
    version: u64,
    feedback_cables: Vec<Cable>,
    undo: Vec<Revision>,
    redo: Vec<Revision>,
    mix: MixState,
    playing: bool,
    /// Path of container ids the editor is currently inside (empty = top level).
    scope: Vec<NodeId>,
    monitors: HashMap<NodeId, Arc<VoiceMonitor>>,
    bindings: Vec<MidiBinding>,
}

impl Session {
    pub fn new(engine: EngineHandle) -> Self {
        Self {
            graph: Graph::new(),
            song: Song::default(),
            song_version: 0,
            engine,
            pending: VecDeque::new(),
            version: 0,
            feedback_cables: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            mix: MixState::default(),
            playing: false,
            scope: Vec::new(),
            monitors: HashMap::new(),
            bindings: Vec::new(),
        }
    }

    // ---- container macros --------------------------------------------------

    /// Assigns inner `inner.param` of top-level container `container` to macro
    /// `index` (`None` = unassign). One undo step.
    pub fn assign_macro(
        &mut self,
        container: NodeId,
        index: Option<usize>,
        inner: NodeId,
        param: u16,
    ) -> Result<(), SessionError> {
        self.edit_at(&[], |g| {
            let node = g.nodes.get_mut(&container).filter(|n| n.is_container());
            let node = node.ok_or(GraphError::NoSuchNode(container))?;
            let target = node.subgraph.as_deref().and_then(|s| s.nodes.get(&inner));
            if !target.is_some_and(|n| midimap::learnable(n, param as usize)) {
                return Err(GraphError::Invalid("este parâmetro não pode ser ligado a uma macro".into()));
            }
            macros::assign(node, index, inner, param);
            macros::mirror(node);
            Ok(())
        })
    }

    fn container_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.graph.nodes.get_mut(&id).filter(|n| n.is_container())
    }

    /// Renames macro `index` (display only; empty = default name).
    pub fn set_macro_name(&mut self, container: NodeId, index: usize, name: &str) {
        let Some(node) = self.container_mut(container).filter(|_| index < MACROS) else { return };
        if node.macros.len() <= index {
            node.macros.resize(index + 1, Default::default());
        }
        node.macros[index].name = name.to_string();
    }

    /// Sets the normalised range of target `target` of macro `index`. Swapped
    /// into the running container without rebuilding it.
    pub fn set_macro_range(&mut self, container: NodeId, index: usize, target: usize, lo: f32, hi: f32) {
        let Some(node) = self.container_mut(container) else { return };
        let Some(t) = node.macros.get_mut(index).and_then(|m| m.targets.get_mut(target)) else { return };
        (t.lo, t.hi) = (lo.clamp(0.0, 1.0), hi.clamp(0.0, 1.0));
        macros::mirror(node);
        let table = macros::compile(node);
        self.queue(Command::SetMacros { slot: container.0, table });
        self.tick();
    }

    // ---- MIDI Learn --------------------------------------------------------

    pub fn midi_bindings(&self) -> &[MidiBinding] {
        &self.bindings
    }

    /// Replaces every binding (project load / new project).
    pub fn set_midi_bindings(&mut self, bindings: Vec<MidiBinding>) {
        self.bindings = bindings;
        self.sync_bindings();
        self.tick();
    }

    /// Binds `source` to `target`, replacing any previous source of `target`.
    pub fn bind(&mut self, source: MidiSource, target: ParamRef) -> Result<(), SessionError> {
        if midimap::resolve(&self.graph, &target).is_none() {
            return Err(GraphError::Invalid("este parâmetro não pode ser controlado por MIDI".into()).into());
        }
        self.bindings.retain(|b| b.target != target);
        if self.bindings.len() >= MAX_BINDINGS {
            return Err(GraphError::Invalid(format!("máximo de {MAX_BINDINGS} mapeamentos MIDI")).into());
        }
        self.bindings.push(MidiBinding { source, target });
        self.sync_bindings();
        self.tick();
        Ok(())
    }

    pub fn unbind(&mut self, target: &ParamRef) {
        self.bindings.retain(|b| &b.target != target);
        self.sync_bindings();
        self.tick();
    }

    pub fn binding_for(&self, target: &ParamRef) -> Option<MidiSource> {
        self.bindings.iter().find(|b| &b.target == target).map(|b| b.source)
    }

    /// Mirrors a controller event into the graph so learned knobs move on
    /// screen. The audio thread already applied it; nothing is sent. Returns
    /// whether any parameter changed.
    pub fn mirror_midi(&mut self, event: &crate::event::MidiEvent) -> bool {
        let Some((source, norm)) = MidiSource::of(event) else { return false };
        let mut changed = false;
        for b in self.bindings.iter().filter(|b| b.source == source) {
            let Some((_, desc)) = midimap::resolve(&self.graph, &b.target) else { continue };
            let Some(g) = self.graph.scope_mut(&b.target.path) else { continue };
            changed |= g.set_param(b.target.node, b.target.param as usize, desc.from_norm(norm)).is_ok();
            if let Some(n) = g.nodes.get_mut(&b.target.node).filter(|n| n.is_container()) {
                macros::mirror(n);
            }
        }
        changed
    }

    /// Recompiles the binding table for the current graph and queues it.
    fn sync_bindings(&mut self) {
        let table = midimap::compile(&self.graph, &self.bindings);
        self.queue(Command::SetBindings(table));
    }

    // ---- scope (editing inside containers) ---------------------------------

    pub fn scope(&self) -> &[NodeId] {
        &self.scope
    }

    /// The graph being edited (top level or the open container).
    pub fn scoped_graph(&self) -> &Graph {
        self.graph.scope(&self.scope).unwrap_or(&self.graph)
    }

    /// Opens container `id` of the current scope for editing.
    pub fn enter(&mut self, id: NodeId) -> Result<(), SessionError> {
        let node = self.scoped_graph().nodes.get(&id).ok_or(GraphError::NoSuchNode(id))?;
        if !node.is_container() {
            return Err(GraphError::Invalid("only containers can be opened".into()).into());
        }
        self.scope.push(id);
        Ok(())
    }

    /// Leaves to `depth` levels (0 = top level).
    pub fn exit_to(&mut self, depth: usize) {
        self.scope.truncate(depth);
    }

    fn fix_scope(&mut self) {
        while self.graph.scope(&self.scope).is_none() {
            self.scope.pop();
        }
    }

    /// Live voice activity of a top-level container.
    pub fn voice_monitor(&self, id: NodeId) -> Option<&Arc<VoiceMonitor>> {
        self.monitors.get(&id)
    }

    fn check_allowed(&self, kind: &str) -> Result<(), GraphError> {
        if nodes::allowed(kind, !self.scope.is_empty()) {
            Ok(())
        } else {
            Err(GraphError::NotAllowedHere(kind.to_string()))
        }
    }

    /// Re-attaches the session to a fresh engine (audio device changed or was
    /// lost): every processor is re-instantiated and the mixer/transport state is
    /// replayed. Returns the old handle.
    pub fn rebind(&mut self, engine: EngineHandle) -> Result<EngineHandle, SessionError> {
        let old = std::mem::replace(&mut self.engine, engine);
        self.pending.clear();
        let graph = std::mem::take(&mut self.graph);
        self.commit(graph)?;
        let mix = self.mix.clone();
        self.apply_mix(&mix);
        let playing = self.playing;
        self.set_playing(playing);
        self.song_changed();
        Ok(old)
    }

    pub fn mix(&self) -> &MixState {
        &self.mix
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Applies a whole mixer/transport state (project load, rebind).
    pub fn apply_mix(&mut self, mix: &MixState) {
        for (i, s) in mix.channels.iter().enumerate() {
            self.apply_strip(MixerTarget::Channel(i as u8), *s);
        }
        self.apply_strip(MixerTarget::Master, mix.master);
        self.set_bpm(mix.bpm);
        self.set_metronome(mix.metronome);
    }

    fn apply_strip(&mut self, target: MixerTarget, s: StripState) {
        self.set_mixer(target, MixerParam::Gain, s.gain);
        self.set_mixer(target, MixerParam::Pan, s.pan);
        self.set_mixer(target, MixerParam::Mute, if s.mute { 1.0 } else { 0.0 });
        self.set_mixer(target, MixerParam::Solo, if s.solo { 1.0 } else { 0.0 });
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    pub fn engine(&mut self) -> &mut EngineHandle {
        &mut self.engine
    }

    pub fn engine_ref(&self) -> &EngineHandle {
        &self.engine
    }

    /// Cables currently resolved with a one-block feedback delay.
    pub fn feedback_cables(&self) -> &[Cable] {
        &self.feedback_cables
    }

    /// Commands waiting for room in the command ring.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Version of the last compiled plan (bumped on every recompile).
    pub fn plan_version(&self) -> u64 {
        self.version
    }

    fn queue(&mut self, cmd: Command) {
        self.pending.push_back(cmd);
    }

    /// Pushes queued commands to the engine and drops retired objects. Call every
    /// UI frame (and after edits).
    pub fn tick(&mut self) {
        while let Some(cmd) = self.pending.pop_front() {
            if let Err(cmd) = self.engine.send(cmd) {
                self.pending.push_front(cmd);
                break;
            }
        }
        self.engine.collect_garbage();
    }

    fn compile(&mut self, graph: &Graph) -> Result<Compiled, CompileError> {
        self.version += 1;
        compiler::compile(graph, self.version)
    }

    /// Replaces the graph with `next`, synchronising the engine incrementally:
    /// unchanged nodes keep their processors (and their state: phases, delay
    /// lines…), changed parameters are sent as `SetParam`.
    fn commit(&mut self, next: Graph) -> Result<(), SessionError> {
        let sr = self.engine.sample_rate();
        let compiled = self.compile(&next)?;

        let replaced: Vec<NodeId> = self
            .graph
            .nodes
            .iter()
            .filter(|(id, old)| next.nodes.get(id).is_none_or(|n| n.kind != old.kind))
            .map(|(id, _)| *id)
            .collect();

        if !replaced.is_empty() {
            // Stop referencing the slots before their processors go away.
            let mut interim = self.graph.clone();
            for id in &replaced {
                interim.remove_node(*id);
            }
            let plan = self.compile(&interim)?.plan;
            self.queue(Command::SwapPlan(Box::new(plan)));
            for id in &replaced {
                self.queue(Command::RemoveNode { slot: id.0 });
            }
        }

        let mut cmds = Vec::new();
        let param_diffs = |slot: u32, old: &Node, new: &Node, cmds: &mut Vec<Command>| {
            for (i, (a, b)) in old.params.iter().zip(&new.params).enumerate() {
                if a != b {
                    cmds.push(Command::SetParam { slot, param: i as u16, value: *b });
                }
            }
        };
        for (id, node) in &next.nodes {
            let old = self.graph.nodes.get(id).filter(|old| old.kind == node.kind);
            match old {
                Some(old) if !node.is_container() => param_diffs(id.0, old, node, &mut cmds),
                Some(old) if !container_restructured(old, node) => {
                    param_diffs(id.0, old, node, &mut cmds);
                    if old.macros != node.macros {
                        cmds.push(Command::SetMacros { slot: id.0, table: macros::compile(node) });
                    }
                    let (Some(a), Some(b)) = (old.subgraph.as_deref(), node.subgraph.as_deref()) else {
                        continue;
                    };
                    for ((inner, na), nb) in a.nodes.iter().zip(b.nodes.values()) {
                        for (i, (x, y)) in na.params.iter().zip(&nb.params).enumerate() {
                            if x != y {
                                cmds.push(Command::SetInnerParam {
                                    slot: id.0,
                                    inner: inner.0,
                                    param: i as u16,
                                    value: *y,
                                });
                            }
                        }
                    }
                }
                // New node, different type, or restructured container: fresh
                // instance. Replacing a container in place is safe because its
                // port layout never changes.
                _ => {
                    let monitor = node.is_container().then(|| Arc::new(VoiceMonitor::default()));
                    let inst = instantiate(node, sr, monitor.clone())?;
                    if let Some(m) = monitor {
                        self.monitors.insert(*id, m);
                    }
                    cmds.push(Command::InsertNode { slot: id.0, node: Box::new(inst) });
                }
            }
        }
        self.monitors.retain(|id, _| next.nodes.get(id).is_some_and(Node::is_container));
        self.pending.extend(cmds);

        self.feedback_cables = compiled.feedback_cables;
        self.queue(Command::SwapPlan(Box::new(compiled.plan)));
        self.graph = next;
        self.fix_scope();
        if !self.bindings.is_empty() {
            self.sync_bindings();
        }
        if self.song.tracks.iter().any(|t| !t.automation.is_empty()) {
            self.sync_song();
        }
        self.tick();
        Ok(())
    }

    /// Applies an arbitrary structural edit (one undo step). The closure works
    /// on a copy; nothing changes if it fails.
    pub fn edit<T>(
        &mut self,
        f: impl FnOnce(&mut Graph) -> Result<T, GraphError>,
    ) -> Result<T, SessionError> {
        let scope = self.scope.clone();
        self.edit_at(&scope, f)
    }

    /// Like [`edit`](Self::edit) on the graph at `path` (one undo step).
    pub fn edit_at<T>(
        &mut self,
        path: &[NodeId],
        f: impl FnOnce(&mut Graph) -> Result<T, GraphError>,
    ) -> Result<T, SessionError> {
        let mut next = self.graph.clone();
        let scoped = next.scope_mut(path).ok_or(GraphError::Invalid("scope no longer exists".into()))?;
        let out = f(scoped)?;
        let prev = self.graph.clone();
        self.commit(next)?;
        self.record(Revision::Graph(prev));
        Ok(out)
    }

    pub fn add_node(&mut self, kind: &str, pos: [f32; 2]) -> Result<NodeId, SessionError> {
        self.check_allowed(kind)?;
        self.edit(|g| g.add_node(kind, pos))
    }

    /// Inserts a patch fragment (preset, clipboard, sub-patch) offset by `delta`.
    pub fn insert_graph(&mut self, fragment: &Graph, delta: [f32; 2]) -> Result<Vec<NodeId>, SessionError> {
        for n in fragment.nodes.values() {
            self.check_allowed(&n.kind)?;
        }
        self.edit(|g| g.merge(fragment, delta))
    }

    /// Inserts a single node (with its inner patch, if a container).
    pub fn insert_node(&mut self, node: &Node, pos: [f32; 2]) -> Result<NodeId, SessionError> {
        let mut frag = Graph::new();
        frag.nodes.insert(NodeId(0), Node { pos, ..node.clone() });
        Ok(self.insert_graph(&frag, [0.0, 0.0])?[0])
    }

    /// Moves `ids` into a new sub-patch container (one undo step).
    pub fn group(&mut self, ids: &[NodeId]) -> Result<NodeId, SessionError> {
        if !self.scope.is_empty() {
            return Err(GraphError::Invalid("containers cannot be nested".into()).into());
        }
        self.edit(|g| crate::grouping::group(g, ids))
    }

    pub fn remove_node(&mut self, id: NodeId) -> Result<(), SessionError> {
        self.edit(|g| g.remove_node(id).map(|_| ()).ok_or(GraphError::NoSuchNode(id)))
    }

    pub fn remove_nodes(&mut self, ids: &[NodeId]) -> Result<(), SessionError> {
        self.edit(|g| {
            for id in ids {
                g.remove_node(*id);
            }
            Ok(())
        })
    }

    pub fn connect(&mut self, from: OutPort, to: InPort) -> Result<(), SessionError> {
        self.edit(|g| g.connect(from, to))
    }

    pub fn disconnect(&mut self, cable: Cable) -> Result<(), SessionError> {
        self.edit(|g| {
            g.disconnect(cable);
            Ok(())
        })
    }

    /// Duplicates nodes (and the cables between them), offset by `delta`.
    pub fn duplicate(&mut self, ids: &[NodeId], delta: [f32; 2]) -> Result<Vec<NodeId>, SessionError> {
        self.edit(|g| {
            let mut map = std::collections::HashMap::new();
            for id in ids {
                let Some(src) = g.nodes.get(id).cloned() else { continue };
                let new = g.add_node(&src.kind, [src.pos[0] + delta[0], src.pos[1] + delta[1]])?;
                if let Some(n) = g.nodes.get_mut(&new) {
                    n.params = src.params.clone();
                    n.label = src.label.clone();
                    n.subgraph = src.subgraph.clone();
                    n.macros = src.macros.clone();
                }
                map.insert(*id, new);
            }
            let internal: Vec<Cable> = g
                .cables
                .iter()
                .filter(|c| map.contains_key(&c.from.node) && map.contains_key(&c.to.node))
                .copied()
                .collect();
            for c in internal {
                let from = OutPort { node: map[&c.from.node], port: c.from.port };
                let to = InPort { node: map[&c.to.node], target: c.to.target };
                g.connect(from, to)?;
            }
            Ok(ids.iter().filter_map(|id| map.get(id).copied()).collect())
        })
    }

    /// Moves a node on the canvas (no engine traffic, no undo entry per frame —
    /// call [`checkpoint`](Self::checkpoint) when the drag starts).
    pub fn move_node(&mut self, id: NodeId, pos: [f32; 2]) {
        if let Some(n) = self.graph.scope_mut(&self.scope).and_then(|g| g.nodes.get_mut(&id)) {
            n.pos = pos;
        }
    }

    pub fn set_label(&mut self, id: NodeId, label: Option<String>) {
        if let Some(n) = self.graph.scope_mut(&self.scope).and_then(|g| g.nodes.get_mut(&id)) {
            n.label = label;
        }
    }

    /// Records the current graph for undo (start of a knob drag or node move).
    pub fn checkpoint(&mut self) {
        self.record(Revision::Graph(self.graph.clone()));
    }

    /// Pushes the state before an edit onto the shared history.
    fn record(&mut self, revision: Revision) {
        self.undo.push(revision);
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Restores `revision` and returns the state it replaced (for the
    /// opposite stack).
    fn restore(&mut self, revision: Revision) -> Result<Revision, SessionError> {
        Ok(match revision {
            Revision::Graph(g) => {
                let current = self.graph.clone();
                self.commit(g)?;
                Revision::Graph(current)
            }
            Revision::Song(s) => Revision::Song(self.replace_song(s)),
        })
    }

    // ---- song (sequencer) --------------------------------------------------

    pub fn song(&self) -> &Song {
        &self.song
    }

    pub fn song_version(&self) -> u64 {
        self.song_version
    }

    fn replace_song(&mut self, song: Song) -> Song {
        let old = std::mem::replace(&mut self.song, song);
        self.song_changed();
        old
    }

    /// Bumps the version and sends the recompiled song to the engine.
    fn song_changed(&mut self) {
        self.song_version += 1;
        self.sync_song();
    }

    /// Recompiles the song against the current patch (lanes resolve to slots)
    /// and queues it.
    fn sync_song(&mut self) {
        let snapshot = crate::sequencer::compile_song(&self.song, &self.graph);
        self.queue(Command::SetSong(Box::new(snapshot)));
        self.queue(Command::SetLoop(self.song.active_loop_beats()));
        self.tick();
    }

    /// Applies one song edit as its own undo step.
    pub fn edit_song(&mut self, edit: SongEdit) -> Result<Outcome, SessionError> {
        let prev = self.song.clone();
        let out = self.edit_song_untracked(edit)?;
        self.record(Revision::Song(prev));
        Ok(out)
    }

    /// Applies a song edit without a history entry (continuous gestures, after
    /// [`song_checkpoint`](Self::song_checkpoint)).
    pub fn edit_song_untracked(&mut self, edit: SongEdit) -> Result<Outcome, SessionError> {
        let out = self.song.apply(edit)?;
        self.song_changed();
        Ok(out)
    }

    /// Records the current song for undo (start of a note / clip drag).
    pub fn song_checkpoint(&mut self) {
        self.record(Revision::Song(self.song.clone()));
    }

    /// Replaces the whole song (project open / new). Clears history.
    pub fn load_song(&mut self, mut song: Song) {
        song.sanitize();
        self.replace_song(song);
        self.undo.clear();
        self.redo.clear();
    }

    /// Sets a parameter. Cheap: sends one command (recompiles only for the Output
    /// node's channel, which changes routing).
    pub fn set_param(&mut self, id: NodeId, param: usize, value: f32) -> Result<f32, SessionError> {
        if let Some(&container) = self.scope.first() {
            let g = self.graph.scope_mut(&self.scope).ok_or(GraphError::NoSuchNode(container))?;
            let v = g.set_param(id, param, value)?;
            self.queue(Command::SetInnerParam {
                slot: container.0,
                inner: id.0,
                param: param as u16,
                value: v,
            });
            self.tick();
            return Ok(v);
        }
        let kind = self.graph.nodes.get(&id).map(|n| n.kind.clone()).unwrap_or_default();
        let v = self.graph.set_param(id, param, value)?;
        if let Some(n) = self.graph.nodes.get_mut(&id).filter(|n| n.is_container() && param < MACROS) {
            macros::mirror(n);
        }
        match nodes::restructures(&kind, param) {
            Some(Restructure::Instance) => {
                let node = self.graph.nodes[&id].clone();
                let monitor = Arc::new(VoiceMonitor::default());
                let inst = instantiate(&node, self.engine.sample_rate(), Some(monitor.clone()))?;
                self.monitors.insert(id, monitor);
                self.queue(Command::InsertNode { slot: id.0, node: Box::new(inst) });
            }
            Some(Restructure::Plan) => {
                let compiled = self.compile(&self.graph.clone())?;
                self.queue(Command::SwapPlan(Box::new(compiled.plan)));
            }
            None => self.queue(Command::SetParam { slot: id.0, param: param as u16, value: v }),
        }
        self.tick();
        Ok(v)
    }

    /// Like [`set_param`](Self::set_param) for a node at any scope `path`
    /// (MIDI-learned controls keep working while another scope is open).
    pub fn set_param_at(
        &mut self,
        path: &[NodeId],
        id: NodeId,
        param: usize,
        value: f32,
    ) -> Result<f32, SessionError> {
        if self.graph.scope(path).is_none() {
            return Err(GraphError::Invalid("scope no longer exists".into()).into());
        }
        let saved = std::mem::replace(&mut self.scope, path.to_vec());
        let r = self.set_param(id, param, value);
        self.scope = saved;
        r
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> Result<bool, SessionError> {
        let Some(prev) = self.undo.pop() else { return Ok(false) };
        let current = self.restore(prev)?;
        self.redo.push(current);
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool, SessionError> {
        let Some(next) = self.redo.pop() else { return Ok(false) };
        let current = self.restore(next)?;
        self.undo.push(current);
        Ok(true)
    }

    /// Loads a whole patch (project open). Clears history.
    pub fn load(&mut self, mut graph: Graph) -> Result<(), SessionError> {
        graph.sanitize();
        self.scope.clear();
        // Fresh instances for everything: drop the old patch entirely first.
        self.commit(Graph::new())?;
        self.commit(graph)?;
        self.undo.clear();
        self.redo.clear();
        Ok(())
    }

    // ---- transport & mixer -------------------------------------------------

    pub fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        self.queue(Command::SetPlaying(playing));
        self.tick();
    }

    pub fn set_bpm(&mut self, bpm: f32) {
        self.mix.bpm = bpm.clamp(20.0, 400.0);
        self.queue(Command::SetBpm(bpm));
        self.tick();
    }

    pub fn locate(&mut self, beat: f64) {
        self.queue(Command::Locate(beat));
        self.tick();
    }

    pub fn set_metronome(&mut self, on: bool) {
        self.mix.metronome = on;
        self.queue(Command::SetMetronome(on));
        self.tick();
    }

    pub fn set_mixer(&mut self, target: MixerTarget, param: MixerParam, value: f32) {
        let strip = match target {
            MixerTarget::Master => Some(&mut self.mix.master),
            MixerTarget::Channel(c) => self.mix.channels.get_mut(c as usize),
        };
        if let Some(s) = strip {
            match param {
                MixerParam::Gain => s.gain = value.clamp(0.0, 2.0),
                MixerParam::Pan => s.pan = value.clamp(-1.0, 1.0),
                MixerParam::Mute => s.mute = value >= 0.5,
                MixerParam::Solo => s.solo = value >= 0.5,
            }
        }
        self.queue(Command::Mixer { target, param, value });
        self.tick();
    }

    pub fn panic(&mut self) {
        self.queue(Command::Panic);
        self.tick();
    }
}
