//! The song lives in the `Session` next to the patch and shares its undo
//! history: Ctrl+Z walks back through patch and song edits in the order they
//! were made.

use synthlabz_engine::engine;
use synthlabz_engine::song::{Clip, Note, Outcome, PPQ, Song, SongEdit, TrackId};
use synthlabz_engine::{EngineConfig, Session};

const Q: u64 = PPQ as u64;

fn session() -> Session {
    let (handle, _engine) = engine::create(EngineConfig::new(48_000.0));
    Session::new(handle)
}

fn add_track(s: &mut Session, name: &str) -> TrackId {
    match s.edit_song(SongEdit::AddTrack { name: name.into() }).unwrap() {
        Outcome::Track(t) => t,
        other => panic!("{other:?}"),
    }
}

#[test]
fn song_edits_and_patch_edits_share_one_undo_history() {
    let mut s = session();
    let osc = s.add_node("osc.vco", [0.0; 2]).unwrap(); // 1: patch
    let lead = add_track(&mut s, "Lead"); // 2: song
    s.add_node("flt.svf", [0.0; 2]).unwrap(); // 3: patch
    add_track(&mut s, "Bass"); // 4: song

    assert!(s.undo().unwrap()); // undo 4
    assert_eq!(s.song().tracks.len(), 1);
    assert_eq!(s.graph().nodes.len(), 2);
    assert!(s.undo().unwrap()); // undo 3
    assert_eq!(s.graph().nodes.len(), 1);
    assert_eq!(s.song().tracks.len(), 1);
    assert!(s.undo().unwrap()); // undo 2
    assert!(s.song().tracks.is_empty());
    assert!(s.graph().nodes.contains_key(&osc));

    assert!(s.redo().unwrap()); // redo 2
    assert_eq!(s.song().track(lead).unwrap().name, "Lead");
    assert!(s.redo().unwrap()); // redo 3
    assert_eq!(s.graph().nodes.len(), 2);
}

#[test]
fn failed_song_edits_leave_no_history_and_bump_no_version() {
    let mut s = session();
    let v = s.song_version();
    let before = s.can_undo();
    let bad = SongEdit::MoveClip { track: TrackId(9), index: 0, start: 0 };
    assert!(s.edit_song(bad).is_err());
    assert_eq!(s.can_undo(), before);
    assert_eq!(s.song_version(), v);
    add_track(&mut s, "x");
    assert!(s.song_version() > v, "successful edits bump the version");
}

#[test]
fn gestures_are_one_undo_step() {
    let mut s = session();
    let t = add_track(&mut s, "Keys");
    let Outcome::Pattern(p) = s.edit_song(SongEdit::AddPattern { name: "A".into(), length: 4 * Q }).unwrap()
    else {
        panic!()
    };
    s.edit_song(SongEdit::AddClip {
        track: t,
        clip: Clip { pattern: p, start: 0, length: 4 * Q, offset: 0 },
    })
    .unwrap();
    let note = Note { start: 0, key: 60, length: Q, velocity: 100 };
    s.edit_song(SongEdit::AddNotes { pattern: p, notes: vec![note] }).unwrap();
    // A note drag: checkpoint once, then many untracked moves.
    s.song_checkpoint();
    for _ in 0..10 {
        s.edit_song_untracked(SongEdit::MoveNotes { pattern: p, indices: vec![0], dt: 48, dkey: 0 }).unwrap();
    }
    assert_eq!(s.song().pattern(p).unwrap().notes[0].start, 480);
    s.undo().unwrap();
    assert_eq!(s.song().pattern(p).unwrap().notes[0].start, 0, "whole drag undone at once");
}

#[test]
fn loading_a_song_sanitises_it_and_clears_history() {
    let mut s = session();
    add_track(&mut s, "old");
    let mut song = Song::default();
    song.apply(SongEdit::AddTrack { name: "loaded".into() }).unwrap();
    song.tracks.push(song.tracks[0].clone()); // duplicate slot: dropped by sanitize
    s.load_song(song);
    assert_eq!(s.song().tracks.len(), 1);
    assert_eq!(s.song().tracks[0].name, "loaded");
    assert!(!s.can_undo());
}
