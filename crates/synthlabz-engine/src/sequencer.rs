//! Song playback on the audio thread.
//!
//! The UI thread compiles the [`Song`] into an immutable [`SongSnapshot`]:
//! notes flattened per track slot in absolute beats, with clip repeats, trims,
//! swing and mute/solo already applied. The engine swaps it in with
//! `Command::SetSong` (old one retired through the garbage ring) and a
//! fixed-size [`SeqRuntime`] turns it into sample-accurate events per chunk.

use crate::event::{MidiEvent, TimedEvent};
use crate::graph::Graph;
use crate::midimap;
use crate::song::{Clip, Curve, MAX_TRACKS, PPQ, Pattern, Song, Tick, swing_tick};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtNote {
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) key: u8,
    pub(crate) velocity: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RtPoint {
    beat: f64,
    /// Normalised 0..1.
    value: f32,
    curve: Curve,
}

/// An automation lane resolved to an engine slot.
#[derive(Debug)]
pub struct RtLane {
    target: midimap::RtTarget,
    points: Box<[RtPoint]>,
    /// Last value sent (NaN = nothing sent yet, so the next evaluation applies).
    last: f32,
}

/// Smallest normalised change worth sending to the engine.
const LANE_EPSILON: f32 = 1e-4;
/// Upper bound on lanes in a snapshot (the model allows `MAX_LANES` per track).
const MAX_RT_LANES: usize = 256;

/// Value of a lane at `beat`: the first/last value outside the points, the
/// left point's curve between two.
fn eval_lane(points: &[RtPoint], beat: f64) -> Option<f32> {
    let i = points.partition_point(|p| p.beat <= beat);
    let (Some(a), b) = (i.checked_sub(1).map(|i| points[i]), points.get(i)) else {
        return points.first().map(|p| p.value);
    };
    let Some(b) = b else { return Some(a.value) };
    let t = ((beat - a.beat) / (b.beat - a.beat)) as f32;
    let shaped = match a.curve {
        Curve::Linear => t,
        Curve::Hold => 0.0,
        Curve::Smooth => t * t * (3.0 - 2.0 * t),
    };
    Some(a.value + (b.value - a.value) * shaped)
}

/// Immutable, flattened song for the audio thread.
#[derive(Debug, Default)]
pub struct SongSnapshot {
    pub(crate) lanes: Box<[RtLane]>,
    /// Notes per track slot, sorted by start (beats).
    pub(crate) tracks: [Box<[RtNote]>; MAX_TRACKS],
    pub(crate) end_beat: f64,
}

impl SongSnapshot {
    /// End of the song in beats (last clip or loop end).
    pub fn end_beat(&self) -> f64 {
        self.end_beat
    }

    pub fn note_count(&self) -> usize {
        self.tracks.iter().map(|t| t.len()).sum()
    }
}

fn beats(t: Tick) -> f64 {
    t as f64 / PPQ as f64
}

/// Notes of `pattern` played by `clip`, in absolute ticks: the pattern loops
/// for the clip's length, starting `clip.offset` into it; notes are cut at the
/// clip end. Swing shifts odd steps (non-destructive).
fn clip_notes<'a>(clip: &'a Clip, pattern: &'a Pattern) -> impl Iterator<Item = RtNote> + 'a {
    let len = pattern.length.max(1);
    let first = clip.offset / len;
    let last = (clip.offset + clip.length).div_ceil(len);
    (first..last).flat_map(move |rep| {
        pattern.notes.iter().filter_map(move |n| {
            let at = rep * len + swing_tick(n.start, pattern.swing, pattern.swing_grid).min(len - 1);
            let inside = at >= clip.offset && at < clip.offset + clip.length;
            inside.then(|| {
                let start = clip.start + at - clip.offset;
                let end = (start + n.length).min(clip.end());
                RtNote {
                    start: beats(start),
                    end: beats(end),
                    key: n.key,
                    velocity: n.velocity as f32 / 127.0,
                }
            })
        })
    })
}

/// Compiles the song for playback. UI thread only.
pub fn compile_song(song: &Song, graph: &Graph) -> SongSnapshot {
    let soloing = song.tracks.iter().any(|t| t.solo);
    let mut snap = SongSnapshot { end_beat: beats(song.end()), ..Default::default() };
    for track in song.tracks.iter().filter(|t| !t.mute && (t.solo || !soloing)) {
        let mut notes: Vec<RtNote> = track
            .clips
            .iter()
            .filter_map(|c| Some((c, song.pattern(c.pattern)?)))
            .flat_map(|(c, p)| clip_notes(c, p))
            .collect();
        notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
        if let Some(slot) = snap.tracks.get_mut(track.slot as usize) {
            *slot = notes.into_boxed_slice();
        }
    }
    snap.lanes = song
        .tracks
        .iter()
        .flat_map(|t| &t.automation)
        .filter(|l| l.enabled && !l.points.is_empty())
        .filter_map(|l| {
            let target = midimap::rt_target(graph, &l.target)?;
            let points =
                l.points.iter().map(|p| RtPoint { beat: beats(p.tick), value: p.value, curve: p.curve });
            Some(RtLane { target, points: points.collect(), last: f32::NAN })
        })
        .take(MAX_RT_LANES)
        .collect();
    snap
}

/// Playback cursor. Fixed size: nothing in here allocates.
pub struct SeqRuntime {
    song: Option<Box<SongSnapshot>>,
    /// Index of the next note to start, per track.
    next: [usize; MAX_TRACKS],
    /// Keys currently sounding, per track (bitset) and when each one ends.
    sounding: [u128; MAX_TRACKS],
    ends: [[f64; 128]; MAX_TRACKS],
}

impl Default for SeqRuntime {
    fn default() -> Self {
        Self { song: None, next: [0; MAX_TRACKS], sounding: [0; MAX_TRACKS], ends: [[0.0; 128]; MAX_TRACKS] }
    }
}

/// Appends `ev` if there is room (never reallocates).
fn push(route: &mut Vec<TimedEvent>, ev: TimedEvent) -> bool {
    let room = route.len() < route.capacity();
    if room {
        route.push(ev);
    }
    room
}

/// Stable in-place insertion sort by offset (no allocation).
fn sort_by_offset(route: &mut [TimedEvent]) {
    for i in 1..route.len() {
        let mut j = i;
        while j > 0 && route[j - 1].offset > route[j].offset {
            route.swap(j - 1, j);
            j -= 1;
        }
    }
}

impl SeqRuntime {
    /// Installs a new snapshot, returning the old one (to be retired). Notes
    /// already sounding keep their old end and finish naturally.
    pub(crate) fn swap(&mut self, song: Box<SongSnapshot>, beat: f64) -> Option<Box<SongSnapshot>> {
        let old = self.song.replace(song);
        self.seek(beat);
        old
    }

    /// Moves the cursor: the next note of each track is the first starting at
    /// or after `beat` (binary search).
    pub(crate) fn seek(&mut self, beat: f64) {
        let Some(song) = self.song.as_deref_mut() else { return };
        // A jump re-applies every lane at the next chunk.
        song.lanes.iter_mut().for_each(|l| l.last = f32::NAN);
        for (next, notes) in self.next.iter_mut().zip(&song.tracks) {
            *next = notes.partition_point(|n| n.start < beat);
        }
    }

    /// Applies the lanes' values at `beat` to the patch (once per chunk). Only
    /// changes are sent; the parameter smoothing hides the block-rate steps.
    pub(crate) fn automate(&mut self, beat: f64, nodes: &mut [Option<Box<crate::engine::NodeInstance>>]) {
        let Some(song) = self.song.as_deref_mut() else { return };
        for lane in song.lanes.iter_mut() {
            let Some(v) = eval_lane(&lane.points, beat) else { continue };
            if lane.last.is_nan() || (v - lane.last).abs() > LANE_EPSILON {
                lane.last = v;
                let t = lane.target;
                crate::engine::apply_target(nodes, t.slot, t.inner, t.param, t.desc.from_norm(v));
            }
        }
    }

    /// Note-offs for everything sounding (stop / locate), at `offset`.
    pub(crate) fn release_all(&mut self, routes: &mut [Vec<TimedEvent>], offset: u32) -> usize {
        let mut dropped = 0;
        for (t, keys) in self.sounding.iter_mut().enumerate() {
            let Some(route) = routes.get_mut(1 + t) else { continue };
            for key in (0..128u8).filter(|k| *keys & (1u128 << k) != 0) {
                let ev = TimedEvent { offset, event: MidiEvent::NoteOff { channel: 0, note: key } };
                dropped += usize::from(!push(route, ev));
            }
            *keys = 0;
        }
        dropped
    }

    /// Emits the note events of beats `[b0, b0 + bpf·frames)` into the track
    /// routes (`routes[1 + slot]`), sample-accurate. Returns events dropped for
    /// lack of room.
    pub(crate) fn render(
        &mut self,
        b0: f64,
        bpf: f64,
        frames: usize,
        limit: f64,
        routes: &mut [Vec<TimedEvent>],
    ) -> usize {
        let Some(song) = self.song.as_deref() else { return 0 };
        if bpf <= 0.0 || frames == 0 {
            return 0;
        }
        let b1 = b0 + bpf * frames as f64;
        // First frame at or after beat `b` (tolerant to float error on exact hits).
        let offset = |b: f64| ((((b - b0) / bpf) - 1e-6).ceil().max(0.0) as u32).min(frames as u32 - 1);
        let mut dropped = 0;
        for (t, notes) in song.tracks.iter().enumerate() {
            let Some(route) = routes.get_mut(1 + t) else { continue };
            let before = route.len();
            let (keys, ends) = (&mut self.sounding[t], &mut self.ends[t]);
            // Note-offs due in this chunk.
            for key in 0..128u8 {
                if *keys & (1u128 << key) != 0 && ends[key as usize] < b1 {
                    let ev = TimedEvent {
                        offset: offset(ends[key as usize]),
                        event: MidiEvent::NoteOff { channel: 0, note: key },
                    };
                    dropped += usize::from(!push(route, ev));
                    *keys &= !(1u128 << key);
                }
            }
            // Note-ons starting in this chunk (retrigger if the key still sounds).
            while let Some(n) = notes.get(self.next[t]).filter(|n| n.start < b1.min(limit)) {
                self.next[t] += 1;
                let at = offset(n.start);
                let bit = 1u128 << n.key;
                if *keys & bit != 0 {
                    let off =
                        TimedEvent { offset: at, event: MidiEvent::NoteOff { channel: 0, note: n.key } };
                    dropped += usize::from(!push(route, off));
                }
                let on = MidiEvent::NoteOn { channel: 0, note: n.key, velocity: n.velocity };
                dropped += usize::from(!push(route, TimedEvent { offset: at, event: on }));
                *keys |= bit;
                ends[n.key as usize] = n.end;
                // A note shorter than the rest of the chunk also ends in it.
                if n.end < b1 {
                    let off = TimedEvent {
                        offset: offset(n.end).max(at),
                        event: MidiEvent::NoteOff { channel: 0, note: n.key },
                    };
                    dropped += usize::from(!push(route, off));
                    *keys &= !bit;
                }
            }
            if route.len() > before {
                sort_by_offset(route);
            }
        }
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midimap::ParamRef;
    use crate::song::{AutoPoint, Grid, Note, Outcome, SongEdit};

    const Q: Tick = PPQ as Tick;

    fn song(notes: &[Note], clip: Clip) -> Song {
        let mut s = Song::default();
        s.apply(SongEdit::AddTrack { name: "t".into() }).unwrap();
        let Ok(Outcome::Pattern(p)) = s.apply(SongEdit::AddPattern { name: "p".into(), length: 4 * Q })
        else {
            panic!()
        };
        s.apply(SongEdit::AddNotes { pattern: p, notes: notes.to_vec() }).unwrap();
        let t = s.tracks[0].id;
        s.apply(SongEdit::AddClip { track: t, clip: Clip { pattern: p, ..clip } }).unwrap();
        s
    }

    fn n(start: Tick, key: u8, length: Tick) -> Note {
        Note { start, key, length, velocity: 127 }
    }

    fn clip(start: Tick, length: Tick, offset: Tick) -> Clip {
        Clip { pattern: crate::song::PatternId(0), start, length, offset }
    }

    fn starts(snap: &SongSnapshot) -> Vec<(f64, u8)> {
        snap.tracks[0].iter().map(|n| (n.start, n.key)).collect()
    }

    #[test]
    fn clips_loop_trim_and_cut_their_pattern() {
        let notes = [n(0, 60, Q), n(3 * Q, 64, 2 * Q)];
        // 2.5 repeats of a 4-beat pattern starting at beat 8.
        let snap = compile_song(&song(&notes, clip(8 * Q, 10 * Q, 0)), &Graph::new());
        assert_eq!(starts(&snap), vec![(8.0, 60), (11.0, 64), (12.0, 60), (15.0, 64), (16.0, 60)]);
        assert_eq!(snap.tracks[0][1].end, 13.0);
        // Left trim by 2 beats: the first note is skipped.
        let snap = compile_song(&song(&notes, clip(0, 4 * Q, 2 * Q)), &Graph::new());
        assert_eq!(starts(&snap), vec![(1.0, 64), (2.0, 60)]);
        assert_eq!(snap.tracks[0][0].end, 3.0, "a 2-beat note from beat 1");
        assert_eq!(snap.end_beat, 4.0);
    }

    #[test]
    fn mute_solo_and_swing_are_baked_in() {
        let mut s = song(&[n(Q / 4, 60, 10)], clip(0, 4 * Q, 0));
        let p = s.patterns[0].id;
        s.apply(SongEdit::SetSwing { pattern: p, swing: 1.0, grid: Grid::Sixteenth }).unwrap();
        let snap = compile_song(&s, &Graph::new());
        assert!((snap.tracks[0][0].start - (0.25 + 0.25 / 3.0)).abs() < 1e-3, "odd 16th delayed");
        let t = s.tracks[0].id;
        s.apply(SongEdit::SetTrackFlags { track: t, mute: true, solo: false, armed: false }).unwrap();
        assert_eq!(compile_song(&s, &Graph::new()).note_count(), 0);
        s.apply(SongEdit::AddTrack { name: "b".into() }).unwrap();
        let b = s.tracks[1].id;
        s.apply(SongEdit::SetTrackFlags { track: t, mute: false, solo: false, armed: false }).unwrap();
        s.apply(SongEdit::SetTrackFlags { track: b, mute: false, solo: true, armed: false }).unwrap();
        assert_eq!(compile_song(&s, &Graph::new()).note_count(), 0, "another track soloed silences this one");
    }

    fn routes() -> Vec<Vec<TimedEvent>> {
        (0..1 + MAX_TRACKS).map(|_| Vec::with_capacity(64)).collect()
    }

    fn kinds(route: &[TimedEvent]) -> Vec<(u32, &'static str, u8)> {
        route
            .iter()
            .map(|e| match e.event {
                MidiEvent::NoteOn { note, .. } => (e.offset, "on", note),
                MidiEvent::NoteOff { note, .. } => (e.offset, "off", note),
                _ => (e.offset, "?", 0),
            })
            .collect()
    }

    #[test]
    fn runtime_emits_sample_accurate_ons_and_offs_across_chunks() {
        // Note at beat 1.0 lasting half a beat. 1 beat = 100 frames here.
        let snap = compile_song(&song(&[n(Q, 60, Q / 2)], clip(0, 4 * Q, 0)), &Graph::new());
        let mut rt = SeqRuntime::default();
        rt.swap(Box::new(snap), 0.0);
        let bpf = 0.01;
        let mut r = routes();
        rt.render(0.0, bpf, 64, f64::INFINITY, &mut r); // beats 0..0.64
        assert!(r[1].is_empty());
        rt.render(0.64, bpf, 64, f64::INFINITY, &mut r); // 0.64..1.28 → on at frame 36
        assert_eq!(kinds(&r[1]), vec![(36, "on", 60)]);
        r[1].clear();
        rt.render(1.28, bpf, 64, f64::INFINITY, &mut r); // off at 1.5 → frame 22
        assert_eq!(kinds(&r[1]), vec![(22, "off", 60)]);
    }

    #[test]
    fn short_notes_retriggers_and_release_all() {
        let snap = compile_song(&song(&[n(0, 60, 5), n(Q / 2, 62, 4 * Q)], clip(0, 4 * Q, 0)), &Graph::new());
        let mut rt = SeqRuntime::default();
        rt.swap(Box::new(snap), 0.0);
        let mut r = routes();
        rt.render(0.0, 0.01, 128, f64::INFINITY, &mut r);
        // A 5-tick note (0.52 frames here) still sounds for at least one frame.
        assert_eq!(kinds(&r[1]), vec![(0, "on", 60), (1, "off", 60), (50, "on", 62)]);
        r[1].clear();
        rt.release_all(&mut r, 3);
        assert_eq!(kinds(&r[1]), vec![(3, "off", 62)]);
        // Seeking back replays from there.
        r[1].clear();
        rt.seek(0.0);
        rt.render(0.0, 0.01, 10, f64::INFINITY, &mut r);
        assert_eq!(kinds(&r[1]).first(), Some(&(0, "on", 60)));
    }

    #[test]
    fn notes_at_or_past_the_limit_wait_for_the_next_lap() {
        let snap = compile_song(&song(&[n(Q, 60, Q / 2)], clip(0, 4 * Q, 0)), &Graph::new());
        let mut rt = SeqRuntime::default();
        rt.swap(Box::new(snap), 0.0);
        let mut r = routes();
        // The chunk overshoots a loop end at beat 1.0 by a fraction of a frame.
        rt.render(0.5, 0.01, 51, 1.0, &mut r);
        assert!(r[1].is_empty(), "the note at the loop end belongs to the next lap");
        rt.seek(0.0);
        rt.render(0.995, 0.01, 4, f64::INFINITY, &mut r);
        assert_eq!(kinds(&r[1]).len(), 1, "without a limit it plays");
    }

    fn lane_song(points: &[(Tick, f32, Curve)]) -> (Song, Graph) {
        let mut g = Graph::new();
        let vco = g.add_node("osc.vco", [0.0; 2]).unwrap();
        let mut s = Song::default();
        s.apply(SongEdit::AddTrack { name: "t".into() }).unwrap();
        let t = s.tracks[0].id;
        let target = ParamRef { path: vec![], node: vco, kind: "osc.vco".into(), param: 5 };
        for &(tick, value, curve) in points {
            let point = AutoPoint { tick, value, curve };
            s.apply(SongEdit::AddPoint { track: t, target: target.clone(), point }).unwrap();
        }
        (s, g)
    }

    #[test]
    fn lanes_interpolate_by_curve_and_hold_at_the_ends() {
        let (s, g) =
            lane_song(&[(Q, 0.0, Curve::Linear), (3 * Q, 1.0, Curve::Hold), (5 * Q, 0.0, Curve::Smooth)]);
        let snap = compile_song(&s, &g);
        let pts = &snap.lanes[0].points;
        let at = |b: f64| eval_lane(pts, b).unwrap();
        assert_eq!(at(0.0), 0.0, "before the first point: its value");
        assert!((at(2.0) - 0.5).abs() < 1e-6, "linear midpoint");
        assert_eq!(at(3.0), 1.0);
        assert_eq!(at(4.0), 1.0, "hold keeps the left value until the next point");
        assert_eq!(at(9.0), 0.0, "after the last point: its value");
        let s_curve = |t: f32| t * t * (3.0 - 2.0 * t);
        assert!((at(3.0) - 1.0).abs() < 1e-6 && (eval_lane(pts, 4.0).unwrap() - 1.0).abs() < 1e-6);
        let (s2, g2) = lane_song(&[(0, 0.0, Curve::Smooth), (4 * Q, 1.0, Curve::Linear)]);
        let p2 = &compile_song(&s2, &g2).lanes[0].points;
        assert!((eval_lane(p2, 1.0).unwrap() - s_curve(0.25)).abs() < 1e-6);
        assert!(eval_lane(&[], 1.0).is_none());
    }

    #[test]
    fn stale_disabled_and_unresolvable_lanes_are_left_out() {
        let (mut s, g) = lane_song(&[(0, 0.5, Curve::Linear)]);
        assert_eq!(compile_song(&s, &g).lanes.len(), 1);
        s.tracks[0].automation[0].enabled = false;
        assert!(compile_song(&s, &g).lanes.is_empty());
        s.tracks[0].automation[0].enabled = true;
        s.tracks[0].automation[0].target.kind = "fx.delay".into();
        assert!(compile_song(&s, &g).lanes.is_empty(), "id now holds another kind");
    }

    #[test]
    fn full_routes_drop_instead_of_allocating() {
        let notes: Vec<Note> = (0..40).map(|k| n(0, 40 + k, Q)).collect();
        let snap = compile_song(&song(&notes, clip(0, 4 * Q, 0)), &Graph::new());
        let mut rt = SeqRuntime::default();
        rt.swap(Box::new(snap), 0.0);
        let mut r: Vec<Vec<TimedEvent>> = (0..1 + MAX_TRACKS).map(|_| Vec::with_capacity(16)).collect();
        let dropped = rt.render(0.0, 0.01, 64, f64::INFINITY, &mut r);
        assert_eq!((r[1].len(), r[1].capacity(), dropped), (16, 16, 24));
    }
}
