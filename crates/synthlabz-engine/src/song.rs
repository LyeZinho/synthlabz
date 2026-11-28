//! Song model of the sequencer: tracks, reusable patterns placed as clips on a
//! linear timeline, notes and automation lanes. Pure data + pure edits; the
//! audio thread only ever sees a compiled snapshot (see `docs/plans/sequencer.md`).
//!
//! Time is in integer ticks ([`PPQ`] per quarter note) so quantisation is exact
//! and repeated edits never drift.

use crate::midimap::ParamRef;
use serde::{Deserialize, Serialize};

/// Ticks per quarter note.
pub const PPQ: u32 = 960;
pub const MAX_TRACKS: usize = 16;
pub const MAX_LANES: usize = 64;
pub type Tick = u64;

/// Track colours, picked by slot.
const PALETTE: [[u8; 3]; 8] = [
    [0x8b, 0x6c, 0xff],
    [0xff, 0x9f, 0x43],
    [0x3f, 0xb8, 0xff],
    [0x3d, 0xdc, 0x97],
    [0xe0, 0x56, 0xfd],
    [0xff, 0xd1, 0x66],
    [0xff, 0x6b, 0x81],
    [0x7e, 0xe0, 0xe0],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TrackId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PatternId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSig {
    pub num: u8,
    pub den: u8,
}

impl TimeSig {
    pub const fn four_four() -> Self {
        Self { num: 4, den: 4 }
    }

    /// Ticks in one bar.
    pub fn bar(self) -> Tick {
        PPQ as Tick * 4 * self.num.max(1) as Tick / self.den.max(1) as Tick
    }
}

impl Default for TimeSig {
    fn default() -> Self {
        Self::four_four()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Grid {
    Bar,
    Half,
    Quarter,
    Eighth,
    #[default]
    Sixteenth,
    ThirtySecond,
    Triplet8,
    Triplet16,
}

impl Grid {
    pub const ALL: [Grid; 8] = [
        Grid::Bar,
        Grid::Half,
        Grid::Quarter,
        Grid::Eighth,
        Grid::Sixteenth,
        Grid::ThirtySecond,
        Grid::Triplet8,
        Grid::Triplet16,
    ];

    /// Step length in ticks.
    pub const fn ticks(self) -> Tick {
        const P: Tick = PPQ as Tick;
        const T: [Tick; 8] = [4 * P, 2 * P, P, P / 2, P / 4, P / 8, P / 3, P / 6];
        T[self as usize]
    }

    pub const fn label(self) -> &'static str {
        const L: [&str; 8] = ["1/1", "1/2", "1/4", "1/8", "1/16", "1/32", "1/8T", "1/16T"];
        L[self as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRegion {
    pub start: Tick,
    pub end: Tick,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Note {
    pub start: Tick,
    pub key: u8,
    pub length: Tick,
    /// 1..=127.
    pub velocity: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clip {
    pub pattern: PatternId,
    /// Position in the song.
    pub start: Tick,
    /// Length in the song; longer than the pattern = the pattern loops.
    pub length: Tick,
    /// Start inside the pattern (left trim).
    #[serde(default)]
    pub offset: Tick,
}

impl Clip {
    pub fn end(&self) -> Tick {
        self.start + self.length
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pattern {
    pub id: PatternId,
    pub name: String,
    pub length: Tick,
    #[serde(default)]
    pub notes: Vec<Note>,
    /// 0 = straight, 1 = full swing (odd steps of `swing_grid` delayed by g/3).
    #[serde(default)]
    pub swing: f32,
    #[serde(default)]
    pub swing_grid: Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Curve {
    #[default]
    Linear,
    Hold,
    Smooth,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoPoint {
    pub tick: Tick,
    /// Normalised 0..1 (converted with `ParamDesc::from_norm`).
    pub value: f32,
    #[serde(default)]
    pub curve: Curve,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationLane {
    pub target: ParamRef,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub points: Vec<AutoPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    /// Real-time route (0..MAX_TRACKS); the `track` parameter of `seq.track`.
    pub slot: u8,
    pub name: String,
    pub color: [u8; 3],
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(default)]
    pub armed: bool,
    #[serde(default)]
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub automation: Vec<AutomationLane>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Song {
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub patterns: Vec<Pattern>,
    #[serde(default)]
    pub loop_region: Option<LoopRegion>,
    #[serde(default)]
    pub time_sig: TimeSig,
    /// Default edit / quantise grid.
    #[serde(default)]
    pub grid: Grid,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SongError {
    #[error("pista inexistente")]
    NoSuchTrack,
    #[error("padrão inexistente")]
    NoSuchPattern,
    #[error("clip inexistente")]
    NoSuchClip,
    #[error("máximo de {MAX_TRACKS} pistas")]
    TooManyTracks,
    #[error("máximo de {MAX_LANES} lanes de automação")]
    TooManyLanes,
    #[error("{0}")]
    Invalid(&'static str),
}

/// One undoable change to the song. Applied by [`Song::apply`].
#[derive(Debug, Clone, PartialEq)]
pub enum SongEdit {
    AddTrack {
        name: String,
    },
    RemoveTrack(TrackId),
    SetTrackFlags {
        track: TrackId,
        mute: bool,
        solo: bool,
        armed: bool,
    },
    AddPattern {
        name: String,
        length: Tick,
    },
    SetPatternLength {
        pattern: PatternId,
        length: Tick,
    },
    AddClip {
        track: TrackId,
        clip: Clip,
    },
    MoveClip {
        track: TrackId,
        index: usize,
        start: Tick,
    },
    ResizeClip {
        track: TrackId,
        index: usize,
        length: Tick,
    },
    RemoveClip {
        track: TrackId,
        index: usize,
    },
    AddNotes {
        pattern: PatternId,
        notes: Vec<Note>,
    },
    RemoveNotes {
        pattern: PatternId,
        indices: Vec<usize>,
    },
    MoveNotes {
        pattern: PatternId,
        indices: Vec<usize>,
        dt: i64,
        dkey: i16,
    },
    ResizeNotes {
        pattern: PatternId,
        indices: Vec<usize>,
        dlen: i64,
    },
    SetVelocity {
        pattern: PatternId,
        indices: Vec<usize>,
        velocity: u8,
    },
    /// Empty `indices` = every note. `strength` 0..1; `ends` also snaps note ends.
    Quantize {
        pattern: PatternId,
        indices: Vec<usize>,
        grid: Grid,
        strength: f32,
        ends: bool,
    },
    SetSwing {
        pattern: PatternId,
        swing: f32,
        grid: Grid,
    },
    SetLoop(Option<LoopRegion>),
    AddPoint {
        track: TrackId,
        target: ParamRef,
        point: AutoPoint,
    },
    RemovePoints {
        track: TrackId,
        lane: usize,
        indices: Vec<usize>,
    },
}

/// What an edit created or where touched notes ended up (for UI selection).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Track(TrackId),
    Pattern(PatternId),
    /// New indices of the added / edited notes after re-sorting.
    Notes(Vec<usize>),
}

fn shift(t: Tick, d: i64) -> Tick {
    t.saturating_add_signed(d)
}

/// `t` snapped towards the nearest multiple of `g` by `strength` (0..1).
pub fn quantize_tick(t: Tick, g: Tick, strength: f32) -> Tick {
    let g = g.max(1);
    let target = (t + g / 2) / g * g;
    let delta = target as f64 - t as f64;
    (t as f64 + delta * strength.clamp(0.0, 1.0) as f64).round().max(0.0) as Tick
}

/// Non-destructive swing: odd steps of `grid` are delayed by `swing · g / 3`.
pub fn swing_tick(t: Tick, swing: f32, grid: Grid) -> Tick {
    let g = grid.ticks();
    let odd = (t / g) % 2 == 1;
    let delay = (swing.clamp(0.0, 1.0) as f64 * g as f64 / 3.0).round() as Tick;
    if odd { t + delay } else { t }
}

impl Pattern {
    /// Re-sorts the notes and returns the new positions of those flagged.
    fn sort_tracking(&mut self, flagged: Vec<bool>) -> Vec<usize> {
        let mut tagged: Vec<(Note, bool)> = self.notes.drain(..).zip(flagged).collect();
        tagged.sort_by_key(|(n, _)| (n.start, n.key));
        // Notes on the same start + key collapse; an edited one wins and keeps its flag.
        let mut merged: Vec<(Note, bool)> = Vec::with_capacity(tagged.len());
        for (n, f) in tagged {
            match merged.last_mut() {
                Some((m, g)) if (m.start, m.key) == (n.start, n.key) => {
                    if f {
                        *m = n;
                    }
                    *g |= f;
                }
                _ => merged.push((n, f)),
            }
        }
        let picked = merged.iter().enumerate().filter(|(_, (_, f))| *f).map(|(i, _)| i).collect();
        self.notes = merged.into_iter().map(|(n, _)| n).collect();
        picked
    }

    /// Applies `f` to the notes at `indices` (all if empty) and re-sorts.
    fn edit_notes(&mut self, indices: &[usize], f: impl Fn(&mut Note)) -> Result<Vec<usize>, SongError> {
        if indices.iter().any(|i| *i >= self.notes.len()) {
            return Err(SongError::Invalid("nota inexistente"));
        }
        let all = indices.is_empty();
        let flagged: Vec<bool> = (0..self.notes.len()).map(|i| all || indices.contains(&i)).collect();
        for (n, _) in self.notes.iter_mut().zip(&flagged).filter(|(_, f)| **f) {
            f(n);
            *n = clamp_note(*n);
        }
        Ok(self.sort_tracking(flagged))
    }
}

fn clamp_note(n: Note) -> Note {
    Note { key: n.key.min(127), length: n.length.max(1), velocity: n.velocity.clamp(1, 127), ..n }
}

impl Song {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty() && self.patterns.is_empty()
    }

    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub fn pattern(&self, id: PatternId) -> Option<&Pattern> {
        self.patterns.iter().find(|p| p.id == id)
    }

    fn track_mut(&mut self, id: TrackId) -> Result<&mut Track, SongError> {
        self.tracks.iter_mut().find(|t| t.id == id).ok_or(SongError::NoSuchTrack)
    }

    fn pattern_mut(&mut self, id: PatternId) -> Result<&mut Pattern, SongError> {
        self.patterns.iter_mut().find(|p| p.id == id).ok_or(SongError::NoSuchPattern)
    }

    fn clip_mut(&mut self, track: TrackId, index: usize) -> Result<&mut Clip, SongError> {
        self.track_mut(track)?.clips.get_mut(index).ok_or(SongError::NoSuchClip)
    }

    /// The enabled loop region in beats, for the engine.
    pub fn active_loop_beats(&self) -> Option<(f64, f64)> {
        let l = self.loop_region.filter(|l| l.enabled)?;
        Some((l.start as f64 / PPQ as f64, l.end as f64 / PPQ as f64))
    }

    /// End of the last clip (or loop end), in ticks.
    pub fn end(&self) -> Tick {
        let clips = self.tracks.iter().flat_map(|t| &t.clips).map(Clip::end).max().unwrap_or(0);
        clips.max(self.loop_region.map_or(0, |l| l.end))
    }

    /// Applies one edit. On error the song is unchanged.
    pub fn apply(&mut self, edit: SongEdit) -> Result<Outcome, SongError> {
        let mut next = self.clone();
        let out = next.apply_in_place(edit)?;
        next.sanitize();
        *self = next;
        Ok(out)
    }

    fn apply_in_place(&mut self, edit: SongEdit) -> Result<Outcome, SongError> {
        use SongEdit::*;
        let done = |_| Outcome::Done;
        match edit {
            AddTrack { name } => self.add_track(name).map(Outcome::Track),
            RemoveTrack(id) => {
                let before = self.tracks.len();
                self.tracks.retain(|t| t.id != id);
                (self.tracks.len() < before).then_some(Outcome::Done).ok_or(SongError::NoSuchTrack)
            }
            SetTrackFlags { track, mute, solo, armed } => {
                let t = self.track_mut(track)?;
                (t.mute, t.solo, t.armed) = (mute, solo, armed);
                Ok(Outcome::Done)
            }
            AddPattern { name, length } => Ok(Outcome::Pattern(self.add_pattern(name, length))),
            SetPatternLength { pattern, length } => {
                self.pattern_mut(pattern)?.length = length.max(1);
                Ok(Outcome::Done)
            }
            AddClip { track, clip } => {
                self.pattern(clip.pattern).ok_or(SongError::NoSuchPattern)?;
                self.track_mut(track)?.clips.push(clip);
                Ok(Outcome::Done)
            }
            MoveClip { track, index, start } => {
                self.clip_mut(track, index).map(|c| c.start = start).map(done)
            }
            ResizeClip { track, index, length } => {
                self.clip_mut(track, index).map(|c| c.length = length.max(1)).map(done)
            }
            RemoveClip { track, index } => {
                let t = self.track_mut(track)?;
                (index < t.clips.len()).then(|| t.clips.remove(index)).ok_or(SongError::NoSuchClip)?;
                Ok(Outcome::Done)
            }
            AddNotes { pattern, notes } => {
                let p = self.pattern_mut(pattern)?;
                let mut flagged = vec![false; p.notes.len()];
                flagged.extend(notes.iter().map(|_| true));
                p.notes.extend(notes.into_iter().map(clamp_note));
                Ok(Outcome::Notes(p.sort_tracking(flagged)))
            }
            RemoveNotes { pattern, indices } => {
                let p = self.pattern_mut(pattern)?;
                let mut i = 0;
                p.notes.retain(|_| {
                    i += 1;
                    !indices.contains(&(i - 1))
                });
                Ok(Outcome::Done)
            }
            MoveNotes { pattern, indices, dt, dkey } => self
                .pattern_mut(pattern)?
                .edit_notes(&indices, |n| {
                    n.start = shift(n.start, dt);
                    n.key = (n.key as i16 + dkey).clamp(0, 127) as u8;
                })
                .map(Outcome::Notes),
            ResizeNotes { pattern, indices, dlen } => self
                .pattern_mut(pattern)?
                .edit_notes(&indices, |n| n.length = shift(n.length, dlen))
                .map(Outcome::Notes),
            SetVelocity { pattern, indices, velocity } => {
                self.pattern_mut(pattern)?.edit_notes(&indices, |n| n.velocity = velocity).map(Outcome::Notes)
            }
            Quantize { pattern, indices, grid, strength, ends } => self
                .pattern_mut(pattern)?
                .edit_notes(&indices, |n| {
                    let g = grid.ticks();
                    let end = n.start + n.length;
                    n.start = quantize_tick(n.start, g, strength);
                    if ends {
                        n.length = quantize_tick(end, g, strength).saturating_sub(n.start).max(g);
                    }
                })
                .map(Outcome::Notes),
            SetSwing { pattern, swing, grid } => {
                let p = self.pattern_mut(pattern)?;
                (p.swing, p.swing_grid) = (swing.clamp(0.0, 1.0), grid);
                Ok(Outcome::Done)
            }
            SetLoop(region) => {
                self.loop_region = region;
                Ok(Outcome::Done)
            }
            AddPoint { track, target, point } => {
                let t = self.track_mut(track)?;
                let lane = match t.automation.iter().position(|l| l.target == target) {
                    Some(i) => i,
                    None if t.automation.len() >= MAX_LANES => return Err(SongError::TooManyLanes),
                    None => {
                        t.automation.push(AutomationLane { target, enabled: true, points: Vec::new() });
                        t.automation.len() - 1
                    }
                };
                let points = &mut t.automation[lane].points;
                points.retain(|p| p.tick != point.tick);
                points.push(point);
                Ok(Outcome::Done)
            }
            RemovePoints { track, lane, indices } => {
                let lane = self
                    .track_mut(track)?
                    .automation
                    .get_mut(lane)
                    .ok_or(SongError::Invalid("lane inexistente"))?;
                let mut i = 0;
                lane.points.retain(|_| {
                    i += 1;
                    !indices.contains(&(i - 1))
                });
                Ok(Outcome::Done)
            }
        }
    }

    fn add_track(&mut self, name: String) -> Result<TrackId, SongError> {
        let slot = (0..MAX_TRACKS as u8)
            .find(|s| self.tracks.iter().all(|t| t.slot != *s))
            .ok_or(SongError::TooManyTracks)?;
        let id = TrackId(self.tracks.iter().map(|t| t.id.0 + 1).max().unwrap_or(0));
        self.tracks.push(Track {
            id,
            slot,
            name,
            color: PALETTE[slot as usize % PALETTE.len()],
            mute: false,
            solo: false,
            armed: false,
            clips: Vec::new(),
            automation: Vec::new(),
        });
        Ok(id)
    }

    fn add_pattern(&mut self, name: String, length: Tick) -> PatternId {
        let id = PatternId(self.patterns.iter().map(|p| p.id.0 + 1).max().unwrap_or(0));
        let length = length.max(1);
        self.patterns.push(Pattern {
            id,
            name,
            length,
            notes: Vec::new(),
            swing: 0.0,
            swing_grid: Grid::default(),
        });
        id
    }

    /// Restores the invariants (after loading or editing): positive lengths,
    /// sorted notes / clips / points, clamped values, unique slots, no clips of
    /// missing patterns, at most [`MAX_TRACKS`] / [`MAX_LANES`].
    pub fn sanitize(&mut self) {
        let mut slots = [false; MAX_TRACKS];
        self.tracks.retain(|t| {
            let s = t.slot as usize;
            s < MAX_TRACKS && !std::mem::replace(&mut slots[s], true)
        });
        for p in self.patterns.iter_mut() {
            p.length = p.length.max(1);
            p.swing = p.swing.clamp(0.0, 1.0);
            let flagged = vec![false; p.notes.len()];
            for n in p.notes.iter_mut() {
                *n = clamp_note(*n);
            }
            p.sort_tracking(flagged);
        }
        let patterns: Vec<PatternId> = self.patterns.iter().map(|p| p.id).collect();
        for t in self.tracks.iter_mut() {
            t.clips.retain(|c| patterns.contains(&c.pattern));
            for c in t.clips.iter_mut() {
                c.length = c.length.max(1);
            }
            t.clips.sort_by_key(|c| c.start);
            t.automation.truncate(MAX_LANES);
            for lane in t.automation.iter_mut() {
                for p in lane.points.iter_mut() {
                    p.value = p.value.clamp(0.0, 1.0);
                }
                lane.points.sort_by_key(|p| p.tick);
            }
        }
        if let Some(l) = self.loop_region.as_mut() {
            l.end = l.end.max(l.start + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::NodeId;

    const Q: Tick = PPQ as Tick;

    fn note(start: Tick, key: u8) -> Note {
        Note { start, key, length: Q / 4, velocity: 100 }
    }

    fn song_with_pattern() -> (Song, TrackId, PatternId) {
        let mut s = Song::default();
        let Outcome::Track(t) = s.apply(SongEdit::AddTrack { name: "Lead".into() }).unwrap() else {
            panic!()
        };
        let Outcome::Pattern(p) = s.apply(SongEdit::AddPattern { name: "A".into(), length: 4 * Q }).unwrap()
        else {
            panic!()
        };
        (s, t, p)
    }

    #[test]
    fn grid_table_matches_musical_values() {
        assert_eq!(Grid::Quarter.ticks(), Q);
        assert_eq!(Grid::Sixteenth.ticks(), Q / 4);
        assert_eq!(Grid::Triplet8.ticks() * 3, Q);
        assert_eq!(TimeSig::four_four().bar(), 4 * Q);
        assert_eq!(TimeSig { num: 6, den: 8 }.bar(), 3 * Q);
        assert!(Grid::ALL.iter().all(|g| !g.label().is_empty()));
    }

    #[test]
    fn tracks_get_unique_slots_and_colours_up_to_the_limit() {
        let mut s = Song::default();
        for i in 0..MAX_TRACKS {
            s.apply(SongEdit::AddTrack { name: format!("T{i}") }).unwrap();
        }
        assert_eq!(s.apply(SongEdit::AddTrack { name: "x".into() }), Err(SongError::TooManyTracks));
        let first = s.tracks[0].id;
        s.apply(SongEdit::RemoveTrack(first)).unwrap();
        let Outcome::Track(id) = s.apply(SongEdit::AddTrack { name: "again".into() }).unwrap() else {
            panic!()
        };
        assert_eq!(s.track(id).unwrap().slot, 0, "freed slot is reused");
    }

    #[test]
    fn notes_stay_sorted_and_edits_report_new_positions() {
        let (mut s, _, p) = song_with_pattern();
        let out = s.apply(SongEdit::AddNotes { pattern: p, notes: vec![note(Q, 64), note(0, 60)] }).unwrap();
        assert_eq!(out, Outcome::Notes(vec![0, 1]));
        // Move the first note (t=0) after the second one: it becomes index 1.
        let out =
            s.apply(SongEdit::MoveNotes { pattern: p, indices: vec![0], dt: 2 * Q as i64, dkey: 3 }).unwrap();
        assert_eq!(out, Outcome::Notes(vec![1]));
        assert_eq!(s.pattern(p).unwrap().notes[1], Note { start: 2 * Q, key: 63, ..note(0, 0) });
        // Moving before zero clamps; keys clamp to 0..127.
        let out = s
            .apply(SongEdit::MoveNotes { pattern: p, indices: vec![], dt: -10 * Q as i64, dkey: 200 })
            .unwrap();
        assert_eq!(out, Outcome::Notes(vec![0]), "indices stay valid after collapsing");
        assert!(s.pattern(p).unwrap().notes.iter().all(|n| n.start == 0 && n.key == 127));
        assert_eq!(s.pattern(p).unwrap().notes.len(), 1, "identical notes collapse");
    }

    #[test]
    fn failed_edits_leave_the_song_untouched() {
        let (mut s, t, p) = song_with_pattern();
        let before = s.clone();
        assert!(s.apply(SongEdit::MoveNotes { pattern: p, indices: vec![5], dt: 1, dkey: 0 }).is_err());
        assert!(s.apply(SongEdit::MoveClip { track: t, index: 0, start: 1 }).is_err());
        assert!(
            s.apply(SongEdit::AddClip {
                track: t,
                clip: Clip { pattern: PatternId(99), start: 0, length: Q, offset: 0 }
            })
            .is_err()
        );
        assert_eq!(s, before);
    }

    #[test]
    fn quantize_strength_and_ends() {
        assert_eq!(quantize_tick(250, 240, 1.0), 240);
        assert_eq!(quantize_tick(370, 240, 1.0), 480);
        assert_eq!(quantize_tick(300, 240, 0.5), 270);
        let (mut s, _, p) = song_with_pattern();
        let off = Note { start: 250, key: 60, length: 200, velocity: 90 };
        s.apply(SongEdit::AddNotes { pattern: p, notes: vec![off] }).unwrap();
        s.apply(SongEdit::Quantize {
            pattern: p,
            indices: vec![],
            grid: Grid::Sixteenth,
            strength: 1.0,
            ends: true,
        })
        .unwrap();
        let n = s.pattern(p).unwrap().notes[0];
        assert_eq!((n.start, n.length), (240, 240));
    }

    #[test]
    fn swing_delays_odd_steps_only() {
        let g = Grid::Sixteenth.ticks();
        assert_eq!(swing_tick(0, 1.0, Grid::Sixteenth), 0);
        assert_eq!(swing_tick(g, 1.0, Grid::Sixteenth), g + g / 3);
        assert_eq!(swing_tick(2 * g, 1.0, Grid::Sixteenth), 2 * g);
        assert_eq!(swing_tick(g, 0.0, Grid::Sixteenth), g);
    }

    #[test]
    fn clips_and_song_end() {
        let (mut s, t, p) = song_with_pattern();
        let clip = Clip { pattern: p, start: 8 * Q, length: 8 * Q, offset: 0 };
        s.apply(SongEdit::AddClip { track: t, clip }).unwrap();
        s.apply(SongEdit::AddClip { track: t, clip: Clip { start: 0, ..clip } }).unwrap();
        assert_eq!(s.track(t).unwrap().clips[0].start, 0, "clips sorted by start");
        assert_eq!(s.end(), 16 * Q);
        s.apply(SongEdit::ResizeClip { track: t, index: 1, length: 0 }).unwrap();
        assert_eq!(s.track(t).unwrap().clips[1].length, 1);
        s.apply(SongEdit::RemoveClip { track: t, index: 0 }).unwrap();
        assert_eq!(s.track(t).unwrap().clips.len(), 1);
    }

    #[test]
    fn automation_points_are_unique_per_tick_and_sorted() {
        let (mut s, t, _) = song_with_pattern();
        let target = ParamRef { path: vec![], node: NodeId(3), kind: "flt.svf".into(), param: 1 };
        for (tick, value) in [(Q, 0.5), (0, 0.2), (Q, 0.9), (2 * Q, 2.0)] {
            let point = AutoPoint { tick, value, curve: Curve::Linear };
            s.apply(SongEdit::AddPoint { track: t, target: target.clone(), point }).unwrap();
        }
        let pts: Vec<(Tick, f32)> =
            s.track(t).unwrap().automation[0].points.iter().map(|p| (p.tick, p.value)).collect();
        assert_eq!(pts, vec![(0, 0.2), (Q, 0.9), (2 * Q, 1.0)]);
        s.apply(SongEdit::RemovePoints { track: t, lane: 0, indices: vec![0, 2] }).unwrap();
        assert_eq!(s.track(t).unwrap().automation[0].points.len(), 1);
    }

    #[test]
    fn sanitize_repairs_loaded_songs_and_ron_roundtrips() {
        let (mut s, t, p) = song_with_pattern();
        s.apply(SongEdit::AddNotes { pattern: p, notes: vec![note(0, 60)] }).unwrap();
        s.apply(SongEdit::AddClip {
            track: t,
            clip: Clip { pattern: p, start: 0, length: 4 * Q, offset: 0 },
        })
        .unwrap();
        let text = ron::ser::to_string_pretty(&s, Default::default()).unwrap();
        let back: Song = ron::from_str(&text).unwrap();
        assert_eq!(back, s);

        let mut broken = s.clone();
        broken.tracks.push(Track { id: TrackId(7), slot: 0, ..broken.tracks[0].clone() }); // duplicate slot
        broken.patterns[0].notes.push(Note { start: 0, key: 200, length: 0, velocity: 0 });
        broken.tracks[0].clips.push(Clip { pattern: PatternId(42), start: 0, length: 1, offset: 0 });
        broken.sanitize();
        assert_eq!(broken.tracks.len(), 1);
        assert!(broken.patterns[0].notes.iter().all(|n| n.key <= 127 && n.length >= 1 && n.velocity >= 1));
        assert!(broken.tracks[0].clips.iter().all(|c| c.pattern == p));
    }
}
