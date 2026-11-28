//! SynthLabz real-time engine.
#![allow(clippy::excessive_precision, clippy::needless_range_loop)]
//!
//! Threading model
//! ---------------
//! * **UI / control side** owns a [`Graph`](graph::Graph) (the editable patch) and a
//!   [`Session`](session::Session). Every structural edit recompiles the graph into a
//!   flat, topologically ordered [`Plan`](plan::Plan) *on the UI thread* (allocations
//!   are fine there).
//! * **Audio side** owns an [`AudioEngine`](engine::AudioEngine). It receives new
//!   plans, node instances and parameter changes through an SPSC `rtrb` ring buffer
//!   and hands every retired object back through a second "garbage" ring, so the
//!   audio callback never allocates, frees or locks.
//!
//! The plan hand-off through the ring (instead of `arc-swap`) is deliberate: with an
//! `ArcSwap` the audio thread may end up holding the last reference to an old plan
//! and would then run its destructor inside the callback.

pub mod compiler;
pub mod engine;
pub mod event;
pub mod graph;
pub mod grouping;
pub mod macros;
pub mod midimap;
pub mod nodes;
pub mod param;
pub mod plan;
pub mod presets;
pub mod processor;
pub mod sequencer;
pub mod session;
pub mod song;
pub mod telemetry;
pub mod types;

/// Largest block (in frames) processed in one pass. Host callbacks larger than this
/// are split into chunks.
pub const MAX_BLOCK: usize = 512;
/// Maximum number of input ports, output ports and parameters of a single node.
pub const MAX_PORTS: usize = 16;
/// Number of node slots in the engine. Node ids are slot indices.
pub const MAX_NODES: usize = 1024;
/// Number of mixer channels.
pub const MIXER_CHANNELS: usize = 8;

pub use engine::{AudioEngine, EngineConfig, EngineHandle};
pub use event::{InputEvent, MidiEvent, TimedEvent};
pub use graph::{Cable, Graph, GraphError, InPort, InTarget, Node, NodeId, OutPort};
pub use session::Session;
pub use types::{Category, NodeDescriptor, ParamCurve, ParamDesc, PortDesc, SignalType};
