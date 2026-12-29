//! Edit commands. Each is a pure function from one snapshot to the next.

use crate::effect::Effect;
use crate::model::{Channels, Composition, Id, Instrument, Note, Section, Segment, Track, Tuned};
use crate::quantize::Quantize;
use crate::time::{Swing, Tick, TimeSig};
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
    /// Put a copy of a track straight after it: the same sound, settings, effects and
    /// music, under ids of its own. The copy's segments are linked among themselves
    /// as the track's are, and not with the track's.
    DuplicateTrack { track: Id },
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

    /// Put an effect in a track's chain, at the end unless `index` is given.
    AddEffect { track: Id, effect: Effect, index: Option<usize> },
    RemoveEffect { track: Id, effect: Id },
    MoveEffect { track: Id, effect: Id, index: usize },
    /// Switch an effect off or on, or change one setting (index, value).
    SetEffect { track: Id, effect: Id, bypass: Option<bool>, param: Option<(usize, f32)> },
    /// Make a key of a track play another key's sound, `tune` semitones from where
    /// that sound is (`Some((sound, tune))`), or give the key its own sound back.
    SetTuned { track: Id, key: u8, tuned: Option<(u8, i8)> },
    /// Swing a track's notes, or play them straight again (`Swing::default()`).
    SetSwing { track: Id, swing: Swing },
    /// Choose which sides of a track's recorded sound are heard.
    SetChannels { track: Id, channels: Channels },
    /// Gain on the mix of all tracks.
    SetMaster { gain: f32 },
    /// Replace the form of the piece. A section that is kept (same id) takes the
    /// segments that start in it along to its new place.
    SetStructure { sections: Vec<Section> },

    AddSegment { track: Id, segment: Segment },
    RemoveSegment { segment: Id },
    /// Move to a new start, and to another track if `track` is given.
    MoveSegment { segment: Id, start: Tick, track: Option<Id> },
    SetSegment { segment: Id, name: Option<String>, len: Option<Tick>, repeats: Option<u32> },
    /// Link a segment into a group (segments with the same link share notes and
    /// length), or unlink it with `None`. Joining a group takes over its music.
    SetLink { segment: Id, link: Option<Id> },
    /// Cut a segment loose from the form, or let the form place it again.
    SetFree { segment: Id, free: bool },
    /// How long a segment's recorded sound fades in from its start and out to its
    /// end, in ticks. Each is kept within the segment.
    SetFade { segment: Id, fade_in: Option<Tick>, fade_out: Option<Tick> },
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
            Command::DuplicateTrack { .. } => "Duplicate track",
            Command::MoveTrack { .. } => "Move track",
            Command::SetTrack { .. } => "Change track",
            Command::AddEffect { .. } => "Add effect",
            Command::RemoveEffect { .. } => "Remove effect",
            Command::MoveEffect { .. } => "Move effect",
            Command::SetEffect { .. } => "Change effect",
            Command::SetTuned { tuned: Some(_), .. } => "Tune drum",
            Command::SetTuned { tuned: None, .. } => "Remove tuned drum",
            Command::SetSwing { .. } => "Change swing",
            Command::SetChannels { .. } => "Change channels",
            Command::SetMaster { .. } => "Change master volume",
            Command::SetStructure { .. } => "Change structure",
            Command::AddSegment { .. } => "Add segment",
            Command::RemoveSegment { .. } => "Remove segment",
            Command::MoveSegment { .. } => "Move segment",
            Command::SetSegment { .. } => "Change segment",
            Command::SetLink { link: Some(_), .. } => "Link segment",
            Command::SetLink { link: None, .. } => "Unlink segment",
            Command::SetFree { free: true, .. } => "Unlink segment",
            Command::SetFree { free: false, .. } => "Relink segment",
            Command::SetFade { fade_out: None, .. } => "Change fade in",
            Command::SetFade { fade_in: None, .. } => "Change fade out",
            Command::SetFade { .. } => "Change fades",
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
            Command::DuplicateTrack { track } => {
                let i = c.track_index(*track).ok_or(EditError::NoSuchTrack(*track))?;
                let mut copy = (*c.tracks[i]).clone();
                copy.id = c.fresh_id();
                copy.name = format!("{} copy", copy.name.trim_end());
                for effect in &mut copy.effects {
                    effect.id = c.fresh_id();
                }
                // Each group of linked segments becomes a group of the copy's own,
                // sharing one new list of notes.
                let mut groups: Vec<(Id, Id, Arc<Vec<Note>>)> = Vec::new();
                for seg in &mut copy.segments {
                    let seg = Arc::make_mut(seg);
                    seg.id = c.fresh_id();
                    let group = seg.link.and_then(|link| groups.iter().find(|(old, ..)| *old == link));
                    match group {
                        Some((_, link, notes)) => {
                            seg.link = Some(*link);
                            seg.notes = notes.clone();
                        }
                        None => {
                            let notes: Vec<Note> = seg.notes.iter().map(|n| Note { id: c.fresh_id(), ..*n }).collect();
                            seg.notes = Arc::new(notes);
                            if let Some(old) = seg.link {
                                seg.link = Some(seg.id);
                                groups.push((old, seg.id, seg.notes.clone()));
                            }
                        }
                    }
                }
                c.tracks.insert(i + 1, Arc::new(copy));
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

            Command::SetSwing { track, swing } => {
                let t = c.track_mut(*track)?;
                t.swing = *swing;
                t.swing.sanitize();
            }

            Command::SetChannels { track, channels } => {
                c.track_mut(*track)?.channels = *channels;
            }

            Command::AddEffect { track, effect, index } => {
                let mut effect = effect.clone();
                effect.sanitize();
                if effect.id == Id::NEW {
                    effect.id = c.fresh_id();
                } else if c.tracks.iter().any(|t| t.effects.iter().any(|e| e.id == effect.id)) {
                    return Err(EditError::Invalid("effect id already in use"));
                }
                let t = c.track_mut(*track)?;
                let at = index.unwrap_or(t.effects.len()).min(t.effects.len());
                t.effects.insert(at, effect);
            }
            Command::RemoveEffect { track, effect } => {
                let t = c.track_mut(*track)?;
                let i = t.effects.iter().position(|e| e.id == *effect).ok_or(EditError::Invalid("no such effect"))?;
                t.effects.remove(i);
            }
            Command::MoveEffect { track, effect, index } => {
                let t = c.track_mut(*track)?;
                let i = t.effects.iter().position(|e| e.id == *effect).ok_or(EditError::Invalid("no such effect"))?;
                let e = t.effects.remove(i);
                t.effects.insert((*index).min(t.effects.len()), e);
            }
            Command::SetEffect { track, effect, bypass, param } => {
                let t = c.track_mut(*track)?;
                let e = t.effects.iter_mut().find(|e| e.id == *effect).ok_or(EditError::Invalid("no such effect"))?;
                if let Some(v) = bypass {
                    e.bypass = *v;
                }
                if let Some((index, value)) = param {
                    let spec = e.kind.params().get(*index).ok_or(EditError::Invalid("no such effect setting"))?;
                    e.params.resize(e.kind.params().len(), 0.0);
                    e.params[*index] = if value.is_finite() { value.clamp(spec.min, spec.max) } else { spec.default };
                }
            }
            Command::SetTuned { track, key, tuned } => {
                if *key > 127 || tuned.is_some_and(|(sound, _)| sound > 127 || sound == *key) {
                    return Err(EditError::Invalid("no such drum to tune"));
                }
                let t = c.track_mut(*track)?;
                // A key can only stand for a sound that is a key's own.
                if tuned.is_some_and(|(sound, _)| t.tuned.iter().any(|o| o.key == sound)) || (tuned.is_some() && t.tuned.iter().any(|o| o.sound == *key)) {
                    return Err(EditError::Invalid("a tuned drum cannot be tuned again"));
                }
                t.tuned.retain(|o| o.key != *key);
                if let Some((sound, tune)) = tuned {
                    t.tuned.push(Tuned { key: *key, sound: *sound, tune: (*tune).clamp(-Tuned::RANGE, Tuned::RANGE) });
                    t.tuned.sort_by_key(|o| o.key);
                }
            }
            Command::SetMaster { gain } => {
                c.master = if gain.is_finite() { gain.clamp(0.0, 4.0) } else { 1.0 };
            }
            Command::SetStructure { sections } => {
                let old: Vec<(Id, Tick, Tick)> = c.section_spans().iter().map(|s| (s.section.id, s.start, s.end)).collect();
                let mut sections = sections.clone();
                let mut seen = HashSet::new();
                for s in &mut sections {
                    s.bars = s.bars.clamp(1, 999);
                    s.times = s.times.clamp(1, 999);
                    if s.id == Id::NEW {
                        s.id = c.fresh_id();
                    }
                    if !seen.insert(s.id) {
                        return Err(EditError::Invalid("section id used twice"));
                    }
                }
                c.sections = Arc::new(sections);
                let new: HashMap<Id, Tick> = c.section_spans().iter().map(|s| (s.section.id, s.start)).collect();
                for track in &mut c.tracks {
                    let target = |seg: &Segment| {
                        let (id, start, _) = old.iter().find(|(_, a, b)| (*a..*b).contains(&seg.start))?;
                        Some(new.get(id)? + (seg.start - start)).filter(|t| *t != seg.start)
                    };
                    if track.segments.iter().any(|s| target(s).is_some()) {
                        let track = Arc::make_mut(track);
                        for seg in &mut track.segments {
                            if let Some(start) = target(seg) {
                                Arc::make_mut(seg).start = start;
                            }
                        }
                        track.segments.sort_by_key(|s| (s.start, s.id));
                    }
                }
            }

            Command::AddSegment { track, segment } => {
                let ti = c.track_index(*track).ok_or(EditError::NoSuchTrack(*track))?;
                if segment.id != Id::NEW && c.segment(segment.id).is_some() {
                    return Err(EditError::Invalid("segment id already in use"));
                }
                let mut seg = segment.clone();
                seg.len = seg.len.max(1);
                if let Some(a) = &mut seg.audio {
                    a.offset = if a.offset.is_finite() { a.offset.max(0.0) } else { 0.0 };
                }
                c.adopt_segment(&mut seg);
                // A segment added into a link group takes on the group's music.
                let group = c.tracks.iter().flat_map(|t| t.segments.iter()).find(|s| s.link.is_some() && s.link == seg.link);
                if let Some(other) = group {
                    seg.notes = other.notes.clone();
                    seg.audio = other.audio.clone();
                    seg.len = other.len;
                }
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
            Command::SetLink { segment, link } => {
                let group = c.tracks.iter().flat_map(|t| t.segments.iter()).find(|s| link.is_some() && s.link == *link && s.id != *segment).cloned();
                let s = c.segment_mut(*segment)?;
                s.link = *link;
                if let Some(other) = group {
                    s.notes = other.notes.clone();
                    s.audio = other.audio.clone();
                    s.len = other.len;
                }
            }
            Command::SetFree { segment, free } => {
                c.segment_mut(*segment)?.free = *free;
            }
            Command::SetFade { segment, fade_in, fade_out } => {
                let s = c.segment_mut(*segment)?;
                if let Some(v) = fade_in {
                    s.fade_in = (*v).clamp(0, s.span());
                }
                if let Some(v) = fade_out {
                    s.fade_out = (*v).clamp(0, s.span());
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
                // The sound goes on in the tail from where the head leaves it.
                tail.audio = seg.audio.clone().map(|mut a| {
                    a.offset += c.tempo.tick_to_secs(*at) - c.tempo.tick_to_secs(seg.start);
                    a
                });
                // The head keeps the way in, the tail the way out.
                tail.fade_out = seg.fade_out.min(tail.len);
                head.fade_out = 0;
                head.len = offset;
                head.fade_in = head.fade_in.min(offset);
                head.repeats = 0;
                // The halves are no longer what the linked segments are.
                head.link = None;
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
                if [first, second].iter().any(|id| c.segment(**id).is_some_and(|s| s.audio.is_some())) {
                    return Err(EditError::Invalid("recorded sound cannot be joined"));
                }
                let (_, a) = c.take_segment(*first)?;
                let (_, b) = c.take_segment(*second)?;
                let start = a.start.min(b.start);
                let end = (a.start + a.len).max(b.start + b.len);
                let mut joined = (*a).clone();
                joined.start = start;
                joined.len = end - start;
                joined.repeats = 0;
                joined.link = None;
                // Linked segments share note ids: renumber the second half's clashes.
                let taken: HashSet<Id> = a.notes.iter().map(|n| n.id).collect();
                let second: Vec<Note> = b
                    .notes
                    .iter()
                    .map(|n| {
                        let mut n = n.shifted(b.start - start, 0);
                        if taken.contains(&n.id) {
                            n.id = c.fresh_id();
                        }
                        n
                    })
                    .collect();
                let notes = joined.notes_mut();
                for n in notes.iter_mut() {
                    *n = n.shifted(a.start - start, 0);
                }
                notes.extend(second);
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
        // What changed in one linked segment changes in all of them.
        match self {
            Command::AddNotes { segment, .. }
            | Command::RemoveNotes { segment, .. }
            | Command::ChangeNotes { segment, .. }
            | Command::Quantize { segment, .. }
            | Command::SetSegment { segment, .. } => c.spread_link(*segment),
            _ => {}
        }
        Ok(())
    }
}
