//! UI-side session: keeps the editable [`Graph`] in sync with the audio engine.
//!
//! Every edit is applied to a copy of the graph and then *committed*: the session
//! diffs old vs. new, instantiates new processors, recompiles the plan and queues
//! the commands in an order that guarantees the audio thread never runs a plan
//! that references a slot whose processor is missing or of the wrong type.

use crate::MIXER_CHANNELS;
use crate::compiler::{self, CompileError, Compiled};
use crate::engine::{Command, EngineHandle, MixerParam, MixerTarget, NodeInstance};
use crate::graph::{Cable, Graph, GraphError, InPort, NodeId, OutPort};
use crate::nodes::OUTPUT_KIND;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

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
}

pub struct Session {
    graph: Graph,
    engine: EngineHandle,
    pending: VecDeque<Command>,
    version: u64,
    feedback_cables: Vec<Cable>,
    undo: Vec<Graph>,
    redo: Vec<Graph>,
    mix: MixState,
    playing: bool,
}

impl Session {
    pub fn new(engine: EngineHandle) -> Self {
        Self {
            graph: Graph::new(),
            engine,
            pending: VecDeque::new(),
            version: 0,
            feedback_cables: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            mix: MixState::default(),
            playing: false,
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
        for (id, node) in &next.nodes {
            match self.graph.nodes.get(id) {
                Some(old) if old.kind == node.kind => {
                    for (i, (a, b)) in old.params.iter().zip(&node.params).enumerate() {
                        if a != b {
                            cmds.push(Command::SetParam { slot: id.0, param: i as u16, value: *b });
                        }
                    }
                }
                _ => {
                    let desc = node.descriptor().ok_or_else(|| GraphError::UnknownKind(node.kind.clone()))?;
                    let inst = NodeInstance::new(desc, &node.params, sr);
                    cmds.push(Command::InsertNode { slot: id.0, node: Box::new(inst) });
                }
            }
        }
        self.pending.extend(cmds);

        self.feedback_cables = compiled.feedback_cables;
        self.queue(Command::SwapPlan(Box::new(compiled.plan)));
        self.graph = next;
        self.tick();
        Ok(())
    }

    /// Applies an arbitrary structural edit (one undo step). The closure works
    /// on a copy; nothing changes if it fails.
    pub fn edit<T>(
        &mut self,
        f: impl FnOnce(&mut Graph) -> Result<T, GraphError>,
    ) -> Result<T, SessionError> {
        let mut next = self.graph.clone();
        let out = f(&mut next)?;
        let prev = self.graph.clone();
        self.commit(next)?;
        self.undo.push(prev);
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        Ok(out)
    }

    pub fn add_node(&mut self, kind: &str, pos: [f32; 2]) -> Result<NodeId, SessionError> {
        self.edit(|g| g.add_node(kind, pos))
    }

    /// Inserts a patch fragment (preset, clipboard, sub-patch) offset by `delta`.
    pub fn insert_graph(&mut self, fragment: &Graph, delta: [f32; 2]) -> Result<Vec<NodeId>, SessionError> {
        self.edit(|g| g.merge(fragment, delta))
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
        if let Some(n) = self.graph.nodes.get_mut(&id) {
            n.pos = pos;
        }
    }

    pub fn set_label(&mut self, id: NodeId, label: Option<String>) {
        if let Some(n) = self.graph.nodes.get_mut(&id) {
            n.label = label;
        }
    }

    /// Records the current graph for undo (start of a knob drag or node move).
    pub fn checkpoint(&mut self) {
        self.undo.push(self.graph.clone());
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Sets a parameter. Cheap: sends one command (recompiles only for the Output
    /// node's channel, which changes routing).
    pub fn set_param(&mut self, id: NodeId, param: usize, value: f32) -> Result<f32, SessionError> {
        let is_output = self.graph.nodes.get(&id).is_some_and(|n| n.kind == OUTPUT_KIND);
        let v = self.graph.set_param(id, param, value)?;
        if is_output {
            let compiled = self.compile(&self.graph.clone())?;
            self.queue(Command::SwapPlan(Box::new(compiled.plan)));
        } else {
            self.queue(Command::SetParam { slot: id.0, param: param as u16, value: v });
        }
        self.tick();
        Ok(v)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> Result<bool, SessionError> {
        let Some(prev) = self.undo.pop() else { return Ok(false) };
        let current = self.graph.clone();
        self.commit(prev)?;
        self.redo.push(current);
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool, SessionError> {
        let Some(next) = self.redo.pop() else { return Ok(false) };
        let current = self.graph.clone();
        self.commit(next)?;
        self.undo.push(current);
        Ok(true)
    }

    /// Loads a whole patch (project open). Clears history.
    pub fn load(&mut self, mut graph: Graph) -> Result<(), SessionError> {
        graph.sanitize();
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
