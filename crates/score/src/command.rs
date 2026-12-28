//! Edit commands. Each is a pure function from one snapshot to the next.

use crate::model::{Composition, Id, Instrument, Note, Segment, Track};
use crate::quantize::Quantize;
use crate::time::{Tick, TimeSig};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    NoSuchTrack(Id),
    NoSuchSegment(Id),
    NoSuchNote(Id),
    Invalid(&'static str),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::NoSuchTrack(id) => write!(f, "no track with id {}", id.0),
            EditError::NoSuchSegment(id) => write!(f, "no segment with id {}", id.0),
            EditError::NoSuchNote(id) => write!(f, "no note with id {}", id.0),
            EditError::Invalid(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for EditError {}

/// An edit to a composition.
///
/// New objects carrying `Id::NEW` get ids counted up from [`Composition::next_id`], in
/// the order they appear in the command (a segment before its notes).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    AddTrack { track: Track, index: Option<usize> },
    RemoveTrack { track: Id },
    MoveTrack { track: Id, index: usize },
    SetTrack {
        track: Id,
        name: Option<String>,
        instrument: Option<Instrument>,
        gain: Option<f32>,
        pan: Option<f32>,
        mute: Option<bool>,
        solo: Option<bool>,
    },

    AddSegment { track: Id, segment: Segment },
    RemoveSegment { segment: Id },
    /// Move to a new start, and to another track if `track` is given.
    MoveSegment { segment: Id, start: Tick, track: Option<Id> },
    SetSegment { segment: Id, name: Option<String>, len: Option<Tick>, repeats: Option<u32> },
    /// Split at an absolute tick inside the first pass. Repeats are dropped.
    SplitSegment { segment: Id, at: Tick },
    /// Merge `second` into `first` (same track). Repeats are dropped.
    JoinSegments { first: Id, second: Id },

    AddNotes { segment: Id, notes: Vec<Note> },
    RemoveNotes { segment: Id, ids: Vec<Id> },
    /// Replace existing notes, matched by id.
    ChangeNotes { segment: Id, notes: Vec<Note> },
    /// Quantize the given notes, or the whole segment if `ids` is empty.
    Quantize { segment: Id, ids: Vec<Id>, settings: Quantize },

    SetTempo { tick: Tick, bpm: f64 },
    RemoveTempo { tick: Tick },
    SetTimeSig { bar: i64, sig: TimeSig },
    RemoveTimeSig { bar: i64 },

    /// Several commands as one undo step. Fails as a whole if any part fails.
    Batch { label: String, commands: Vec<Command> },
}

impl Composition {
    /// The id the next created object will receive.
    pub fn next_id(&self) -> Id {
        Id(self.next_id)
    }

    fn track_mut(&mut self, id: Id) -> Result<&mut Track, EditError> {
        let t = self.tracks.iter_mut().find(|t| t.id == id).ok_or(EditError::NoSuchTrack(id))?;
        Ok(Arc::make_mut(t))
    }

    fn segment_mut(&mut self, id: Id) -> Result<&mut Segment, EditError> {
        let (ti, si) = self.locate_segment(id).ok_or(EditError::NoSuchSegment(id))?;
        let track = Arc::make_mut(&mut self.tracks[ti]);
        Ok(Arc::make_mut(&mut track.segments[si]))
    }

    fn take_segment(&mut self, id: Id) -> Result<(usize, Arc<Segment>), EditError> {
        let (ti, si) = self.locate_segment(id).ok_or(EditError::NoSuchSegment(id))?;
        Ok((ti, Arc::make_mut(&mut self.tracks[ti]).segments.remove(si)))
    }

    fn put_segment(&mut self, track_index: usize, seg: Arc<Segment>) {
        let track = Arc::make_mut(&mut self.tracks[track_index]);
        let key = (seg.start, seg.id);
        let at = track.segments.partition_point(|s| (s.start, s.id) < key);
        track.segments.insert(at, seg);
    }
}

/// The ids as a set, after checking that each names a note of the segment.
fn checked_ids(seg: &Segment, ids: &[Id]) -> Result<HashSet<Id>, EditError> {
    let present: HashSet<Id> = seg.notes.iter().map(|n| n.id).collect();
    match ids.iter().find(|id| !present.contains(id)) {
        Some(missing) => Err(EditError::NoSuchNote(*missing)),
        None => Ok(ids.iter().copied().collect()),
    }
}

impl Command {
    /// Short description for the Undo menu.
    pub fn label(&self) -> String {
        match self {
            Command::AddTrack { .. } => "Add track",
            Command::RemoveTrack { .. } => "Remove track",
            Command::MoveTrack { .. } => "Move track",
            Command::SetTrack { .. } => "Change track",
            Command::AddSegment { .. } => "Add segment",
            Command::RemoveSegment { .. } => "Remove segment",
            Command::MoveSegment { .. } => "Move segment",
            Command::SetSegment { .. } => "Change segment",
            Command::SplitSegment { .. } => "Split segment",
            Command::JoinSegments { .. } => "Join segments",
            Command::AddNotes { .. } => "Add notes",
            Command::RemoveNotes { .. } => "Delete notes",
            Command::ChangeNotes { .. } => "Change notes",
            Command::Quantize { .. } => "Quantize",
            Command::SetTempo { .. } => "Set tempo",
            Command::RemoveTempo { .. } => "Remove tempo change",
            Command::SetTimeSig { .. } => "Set time signature",
            Command::RemoveTimeSig { .. } => "Remove time signature",
            Command::Batch { label, .. } => label,
        }
        .to_string()
    }

    /// Produce the next snapshot. `comp` is untouched, also on error.
    pub fn apply(&self, comp: &Composition) -> Result<Composition, EditError> {
        let mut next = comp.clone();
        self.apply_in_place(&mut next)?;
        Ok(next)
    }

    fn apply_in_place(&self, c: &mut Composition) -> Result<(), EditError> {
        match self {
            Command::AddTrack { track, index } => {
                let mut track = track.clone();
                if track.id == Id::NEW {
                    track.id = c.fresh_id();
                } else if c.track(track.id).is_some() {
                    return Err(EditError::Invalid("track id already in use"));
                }
                for seg in &mut track.segments {
                    c.adopt_segment(Arc::make_mut(seg));
                }
                track.segments.sort_by_key(|s| (s.start, s.id));
                let at = index.unwrap_or(c.tracks.len()).min(c.tracks.len());
                c.tracks.insert(at, Arc::new(track));
            }
            Command::RemoveTrack { track } => {
                let i = c.track_index(*track).ok_or(EditError::NoSuchTrack(*track))?;
                c.tracks.remove(i);
            }
            Command::MoveTrack { track, index } => {
                let i = c.track_index(*track).ok_or(EditError::NoSuchTrack(*track))?;
                let t = c.tracks.remove(i);
                c.tracks.insert((*index).min(c.tracks.len()), t);
            }
            Command::SetTrack { track, name, instrument, gain, pan, mute, solo } => {
                let t = c.track_mut(*track)?;
                if let Some(v) = name {
                    t.name = v.clone();
                }
                if let Some(v) = instrument {
                    t.instrument = v.clone();
                }
                if let Some(v) = gain {
                    t.gain = if v.is_finite() { v.clamp(0.0, 4.0) } else { 1.0 };
                }
                if let Some(v) = pan {
                    t.pan = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
                }
                if let Some(v) = mute {
                    t.mute = *v;
                }
                if let Some(v) = solo {
                    t.solo = *v;
                }
            }

            Command::AddSegment { track, segment } => {
                let ti = c.track_index(*track).ok_or(EditError::NoSuchTrack(*track))?;
                if segment.id != Id::NEW && c.segment(segment.id).is_some() {
                    return Err(EditError::Invalid("segment id already in use"));
                }
                let mut seg = segment.clone();
                seg.len = seg.len.max(1);
                c.adopt_segment(&mut seg);
                c.put_segment(ti, Arc::new(seg));
            }
            Command::RemoveSegment { segment } => {
                c.take_segment(*segment)?;
            }
            Command::MoveSegment { segment, start, track } => {
                let dest = match track {
                    Some(id) => Some(c.track_index(*id).ok_or(EditError::NoSuchTrack(*id))?),
                    None => None,
                };
                let (ti, mut seg) = c.take_segment(*segment)?;
                Arc::make_mut(&mut seg).start = *start;
                c.put_segment(dest.unwrap_or(ti), seg);
            }
            Command::SetSegment { segment, name, len, repeats } => {
                let s = c.segment_mut(*segment)?;
                if let Some(v) = name {
                    s.name = v.clone();
                }
                if let Some(v) = len {
                    if *v < 1 {
                        return Err(EditError::Invalid("segment length must be positive"));
                    }
                    s.len = *v;
                }
                if let Some(v) = repeats {
                    s.repeats = (*v).min(10_000);
                }
            }
            Command::SplitSegment { segment, at } => {
                let (ti, seg) = c.take_segment(*segment)?;
                let offset = at - seg.start;
                if offset <= 0 || offset >= seg.len {
                    return Err(EditError::Invalid("split point is outside the segment"));
                }
                let mut head = (*seg).clone();
                let mut tail = Segment::new(seg.name.clone(), *at, seg.len - offset);
                tail.id = c.fresh_id();
                head.len = offset;
                head.repeats = 0;
                let cut = seg.notes.partition_point(|n| n.start < offset);
                tail.notes = Arc::new(
                    seg.notes[cut..].iter().map(|n| n.shifted(-offset, 0)).collect(),
                );
                head.notes_mut().truncate(cut);
                c.put_segment(ti, Arc::new(head));
                c.put_segment(ti, Arc::new(tail));
            }
            Command::JoinSegments { first, second } => {
                let (ta, _) = c.locate_segment(*first).ok_or(EditError::NoSuchSegment(*first))?;
                let (tb, _) = c.locate_segment(*second).ok_or(EditError::NoSuchSegment(*second))?;
                if ta != tb || first == second {
                    return Err(EditError::Invalid("segments to join must be two on one track"));
                }
                let (_, a) = c.take_segment(*first)?;
                let (_, b) = c.take_segment(*second)?;
                let start = a.start.min(b.start);
                let end = (a.start + a.len).max(b.start + b.len);
                let mut joined = (*a).clone();
                joined.start = start;
                joined.len = end - start;
                joined.repeats = 0;
                let notes = joined.notes_mut();
                for n in notes.iter_mut() {
                    *n = n.shifted(a.start - start, 0);
                }
                notes.extend(b.notes.iter().map(|n| n.shifted(b.start - start, 0)));
                joined.sort();
                c.put_segment(ta, Arc::new(joined));
            }

            Command::AddNotes { segment, notes } => {
                let mut fresh = notes.clone();
                let mut given = HashSet::new();
                for n in &mut fresh {
                    n.sanitize();
                    if n.id == Id::NEW {
                        n.id = c.fresh_id();
                    } else if !given.insert(n.id) {
                        return Err(EditError::Invalid("note id already in use"));
                    }
                }
                let s = c.segment_mut(*segment)?;
                if !given.is_empty() && s.notes.iter().any(|n| given.contains(&n.id)) {
                    return Err(EditError::Invalid("note id already in use"));
                }
                s.notes_mut().extend(fresh);
                s.sort();
            }
            Command::RemoveNotes { segment, ids } => {
                let s = c.segment_mut(*segment)?;
                let ids = checked_ids(s, ids)?;
                s.notes_mut().retain(|n| !ids.contains(&n.id));
            }
            Command::ChangeNotes { segment, notes } => {
                let s = c.segment_mut(*segment)?;
                let index: HashMap<Id, usize> =
                    s.notes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
                if let Some(missing) = notes.iter().find(|n| !index.contains_key(&n.id)) {
                    return Err(EditError::NoSuchNote(missing.id));
                }
                let all = s.notes_mut();
                for new in notes {
                    let mut new = *new;
                    new.sanitize();
                    all[index[&new.id]] = new;
                }
                s.sort();
            }
            Command::Quantize { segment, ids, settings } => {
                if settings.grid < 1 {
                    return Err(EditError::Invalid("quantize grid must be positive"));
                }
                let s = c.segment_mut(*segment)?;
                let ids = checked_ids(s, ids)?;
                for n in s.notes_mut() {
                    if ids.is_empty() || ids.contains(&n.id) {
                        settings.apply(n);
                    }
                }
                s.sort();
            }

            Command::SetTempo { tick, bpm } => {
                if !bpm.is_finite() || *bpm <= 0.0 {
                    return Err(EditError::Invalid("tempo must be positive"));
                }
                Arc::make_mut(&mut c.tempo).set(*tick, *bpm);
            }
            Command::RemoveTempo { tick } => {
                if !Arc::make_mut(&mut c.tempo).remove(*tick) {
                    return Err(EditError::Invalid("no removable tempo change there"));
                }
            }
            Command::SetTimeSig { bar, sig } => {
                if !sig.is_valid() {
                    return Err(EditError::Invalid("unsupported time signature"));
                }
                Arc::make_mut(&mut c.meter).set(*bar, *sig);
            }
            Command::RemoveTimeSig { bar } => {
                if !Arc::make_mut(&mut c.meter).remove(*bar) {
                    return Err(EditError::Invalid("no removable time signature there"));
                }
            }

            Command::Batch { commands, .. } => {
                for cmd in commands {
                    cmd.apply_in_place(c)?;
                }
            }
        }
        Ok(())
    }
}
