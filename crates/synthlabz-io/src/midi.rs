//! MIDI input through `midir`, with hot-plugging.
//!
//! A control thread owns the engine's MIDI [`EventSender`] (the single producer
//! of that SPSC ring). Port callbacks — which `midir` may run on several threads —
//! timestamp each message with the engine clock and hand it to the control thread
//! over a channel; the control thread forwards it to the audio thread and to the
//! UI. Every [`SCAN_INTERVAL`] the thread rescans the port list, connecting new
//! devices and dropping vanished ones without touching the audio engine.

use midir::{MidiInput, MidiInputConnection};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use synthlabz_engine::engine::{EngineClock, EventSender};
use synthlabz_engine::{InputEvent, MidiEvent};

pub const SCAN_INTERVAL: Duration = Duration::from_millis(750);
const CLIENT_NAME: &str = "SynthLabz";

/// Notifications for the UI thread.
#[derive(Debug, Clone, PartialEq)]
pub enum MidiNotice {
    /// Currently connected input ports (names).
    Ports(Vec<String>),
    /// An incoming message (for the on-screen keyboard, activity LEDs, MIDI learn).
    Message { port: String, event: MidiEvent },
    /// Backend unavailable or a port failed to open.
    Error(String),
}

/// Decides which ports to open and which to close given the currently open set
/// and the ports now present. Ports are keyed by their stable id.
pub fn diff_ports(open: &BTreeSet<String>, present: &BTreeMap<String, String>) -> (Vec<String>, Vec<String>) {
    let connect = present
        .iter()
        .filter(|(id, name)| !open.contains(*id) && !is_ignored(name))
        .map(|(id, _)| id.clone())
        .collect();
    let disconnect = open.iter().filter(|id| !present.contains_key(*id)).cloned().collect();
    (connect, disconnect)
}

/// Our own ports and the ALSA loopback are never auto-connected.
fn is_ignored(name: &str) -> bool {
    name.contains(CLIENT_NAME) || name.contains("Midi Through")
}

struct Incoming {
    port: String,
    event: InputEvent,
}

/// Handle to the MIDI control thread. Dropping it stops the thread and closes
/// every connection.
pub struct MidiManager {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    notices: Receiver<MidiNotice>,
}

impl MidiManager {
    pub fn start(sender: EventSender, clock: EngineClock) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (notice_tx, notices) = mpsc::channel();
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("synthlabz-midi".into())
            .spawn(move || control_loop(sender, clock, stop2, notice_tx))
            .expect("spawn MIDI thread");
        Self { stop, thread: Some(thread), notices }
    }

    /// Non-blocking: pending notices for the UI.
    pub fn poll(&self) -> impl Iterator<Item = MidiNotice> + '_ {
        self.notices.try_iter()
    }
}

impl Drop for MidiManager {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn list_ports(scanner: &MidiInput) -> BTreeMap<String, String> {
    scanner.ports().iter().filter_map(|p| Some((p.id(), scanner.port_name(p).ok()?))).collect()
}

fn control_loop(
    mut sender: EventSender,
    clock: EngineClock,
    stop: Arc<AtomicBool>,
    notices: Sender<MidiNotice>,
) {
    let scanner = match MidiInput::new(&format!("{CLIENT_NAME} scanner")) {
        Ok(s) => s,
        Err(e) => {
            let _ = notices.send(MidiNotice::Error(format!("MIDI unavailable: {e}")));
            return;
        }
    };
    let (in_tx, in_rx) = mpsc::channel::<Incoming>();
    let mut connections: BTreeMap<String, (String, MidiInputConnection<()>)> = BTreeMap::new();
    let mut next_scan = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= next_scan {
            next_scan = Instant::now() + SCAN_INTERVAL;
            let present = list_ports(&scanner);
            let open: BTreeSet<String> = connections.keys().cloned().collect();
            let (connect, disconnect) = diff_ports(&open, &present);
            let changed = !connect.is_empty() || !disconnect.is_empty();
            for id in disconnect {
                connections.remove(&id); // dropping closes the connection
            }
            for id in connect {
                let name = present[&id].clone();
                match open_port(&id, &name, in_tx.clone(), clock) {
                    Ok(conn) => {
                        connections.insert(id, (name, conn));
                    }
                    Err(e) => {
                        let _ = notices.send(MidiNotice::Error(format!("{name}: {e}")));
                    }
                }
            }
            if changed {
                let names = connections.values().map(|(n, _)| n.clone()).collect();
                let _ = notices.send(MidiNotice::Ports(names));
            }
        }
        let wait = next_scan.saturating_duration_since(Instant::now()).min(Duration::from_millis(50));
        match in_rx.recv_timeout(wait) {
            Ok(msg) => {
                // Forward everything queued right now.
                for m in std::iter::once(msg).chain(in_rx.try_iter()) {
                    sender.send_at(m.event);
                    let _ = notices.send(MidiNotice::Message { port: m.port, event: m.event.event });
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn open_port(
    id: &str,
    name: &str,
    tx: Sender<Incoming>,
    clock: EngineClock,
) -> Result<MidiInputConnection<()>, String> {
    let mut input = MidiInput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    input.ignore(midir::Ignore::All);
    let port = input.find_port_by_id(id).ok_or("port vanished")?;
    let port_name = name.to_string();
    input
        .connect(
            &port,
            "SynthLabz In",
            move |_, bytes, _| {
                if let Some(event) = MidiEvent::from_bytes(bytes) {
                    let time_ns = clock.now_ns();
                    let _ =
                        tx.send(Incoming { port: port_name.clone(), event: InputEvent { time_ns, event } });
                }
            },
            (),
        )
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(items: &[(&str, &str)]) -> BTreeMap<String, String> {
        items.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn new_ports_are_connected_and_vanished_ones_dropped() {
        let open: BTreeSet<String> = ["a".to_string(), "gone".to_string()].into();
        let (c, d) = diff_ports(&open, &present(&[("a", "Keystep"), ("b", "Launchkey")]));
        assert_eq!(c, vec!["b".to_string()]);
        assert_eq!(d, vec!["gone".to_string()]);
    }

    #[test]
    fn loopback_and_own_ports_are_ignored() {
        let (c, _) = diff_ports(
            &BTreeSet::new(),
            &present(&[("1", "Midi Through Port-0"), ("2", "SynthLabz In"), ("3", "Arturia")]),
        );
        assert_eq!(c, vec!["3".to_string()]);
    }

    #[test]
    fn replug_reconnects() {
        let mut open = BTreeSet::new();
        let ports = present(&[("x", "Keys")]);
        let (c, _) = diff_ports(&open, &ports);
        open.extend(c);
        let (_, d) = diff_ports(&open, &present(&[]));
        assert_eq!(d, vec!["x".to_string()]);
        open.clear();
        let (c, _) = diff_ports(&open, &ports);
        assert_eq!(c, vec!["x".to_string()]);
    }
}
