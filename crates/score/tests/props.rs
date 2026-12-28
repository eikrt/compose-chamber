use cc_score::*;
use proptest::prelude::*;

/// Abstract edit, turned into a concrete command against the current snapshot.
#[derive(Clone, Debug)]
enum Op {
    AddTrack,
    RemoveTrack(usize),
    AddSegment(usize, Tick, Tick),
    RemoveSegment(usize),
    MoveSegment(usize, Tick, usize),
    Split(usize, Tick),
    Join(usize, usize),
    AddNotes(usize, Vec<(Tick, Tick, u8, u8)>),
    RemoveNote(usize, usize),
    NudgeNote(usize, usize, Tick, i32),
    Quantize(usize, Tick, bool),
    Tempo(Tick, f64),
    Meter(i64, u8),
    Bogus,
}

fn op() -> impl Strategy<Value = Op> {
    let note = (0..8000i64, 1..2000i64, 0..128u8, 1..128u8);
    prop_oneof![
        Just(Op::AddTrack),
        (0..8usize).prop_map(Op::RemoveTrack),
        (0..8usize, 0..40_000i64, 1..20_000i64).prop_map(|(a, b, c)| Op::AddSegment(a, b, c)),
        (0..8usize).prop_map(Op::RemoveSegment),
        (0..8usize, 0..40_000i64, 0..8usize).prop_map(|(a, b, c)| Op::MoveSegment(a, b, c)),
        (0..8usize, 1..20_000i64).prop_map(|(a, b)| Op::Split(a, b)),
        (0..8usize, 0..8usize).prop_map(|(a, b)| Op::Join(a, b)),
        (0..8usize, prop::collection::vec(note, 1..12)).prop_map(|(a, b)| Op::AddNotes(a, b)),
        (0..8usize, 0..50usize).prop_map(|(a, b)| Op::RemoveNote(a, b)),
        (0..8usize, 0..50usize, -500..500i64, -13..13i32)
            .prop_map(|(a, b, c, d)| Op::NudgeNote(a, b, c, d)),
        (0..8usize, prop::sample::select(vec![60i64, 120, 240, 320, 480, 960]), any::<bool>())
            .prop_map(|(a, b, c)| Op::Quantize(a, b, c)),
        (0..40_000i64, 30.0..240.0f64).prop_map(|(a, b)| Op::Tempo(a, b)),
        (0..12i64, 1..9u8).prop_map(|(a, b)| Op::Meter(a, b)),
        Just(Op::Bogus),
    ]
}

fn segments(c: &Composition) -> Vec<Id> {
    c.tracks().iter().flat_map(|t| t.segments().iter().map(|s| s.id)).collect()
}

fn pick<T: Copy>(items: &[T], i: usize) -> Option<T> {
    if items.is_empty() { None } else { Some(items[i % items.len()]) }
}

fn concrete(op: &Op, c: &Composition) -> Option<Command> {
    let tracks: Vec<Id> = c.tracks().iter().map(|t| t.id).collect();
    let segs = segments(c);
    Some(match op {
        Op::AddTrack => Command::AddTrack {
            track: Track::new("t", Instrument::general_midi(0)),
            index: None,
        },
        Op::RemoveTrack(i) => Command::RemoveTrack { track: pick(&tracks, *i)? },
        Op::AddSegment(t, start, len) => Command::AddSegment {
            track: pick(&tracks, *t)?,
            segment: Segment::new("s", *start, *len),
        },
        Op::RemoveSegment(s) => Command::RemoveSegment { segment: pick(&segs, *s)? },
        Op::MoveSegment(s, start, t) => Command::MoveSegment {
            segment: pick(&segs, *s)?,
            start: *start,
            track: pick(&tracks, *t),
        },
        Op::Split(s, at) => {
            let id = pick(&segs, *s)?;
            let seg = c.segment(id)?;
            Command::SplitSegment { segment: id, at: seg.start + at % (seg.len + 1) }
        }
        Op::Join(a, b) => Command::JoinSegments { first: pick(&segs, *a)?, second: pick(&segs, *b)? },
        Op::AddNotes(s, notes) => Command::AddNotes {
            segment: pick(&segs, *s)?,
            notes: notes.iter().map(|&(a, b, p, v)| Note::new(a, b, p, v)).collect(),
        },
        Op::RemoveNote(s, n) => {
            let id = pick(&segs, *s)?;
            let note = pick(c.segment(id)?.notes(), *n)?;
            Command::RemoveNotes { segment: id, ids: vec![note.id] }
        }
        Op::NudgeNote(s, n, dt, dp) => {
            let id = pick(&segs, *s)?;
            let note = pick(c.segment(id)?.notes(), *n)?;
            Command::ChangeNotes { segment: id, notes: vec![note.shifted(*dt, *dp)] }
        }
        Op::Quantize(s, grid, durations) => Command::Quantize {
            segment: pick(&segs, *s)?,
            ids: vec![],
            settings: Quantize { durations: *durations, ..Quantize::grid(*grid) },
        },
        Op::Tempo(tick, bpm) => Command::SetTempo { tick: *tick, bpm: *bpm },
        Op::Meter(bar, num) => Command::SetTimeSig { bar: *bar, sig: TimeSig { num: *num, den: 4 } },
        Op::Bogus => Command::RemoveSegment { segment: Id(u64::MAX) },
    })
}

fn check_invariants(c: &Composition) {
    let mut ids = std::collections::HashSet::new();
    for t in c.tracks() {
        assert!(ids.insert(t.id), "duplicate id");
        assert!(t.segments().windows(2).all(|w| (w[0].start, w[0].id) <= (w[1].start, w[1].id)));
        for s in t.segments() {
            assert!(ids.insert(s.id), "duplicate id");
            assert!(s.len >= 1);
            let n = s.notes();
            assert!(n.windows(2).all(|w| (w[0].start, w[0].pitch, w[0].id) <= (w[1].start, w[1].pitch, w[1].id)));
            for note in n {
                assert!(ids.insert(note.id), "duplicate id");
                assert!(note.dur >= 1 && note.n_dur >= 1 && note.pitch < 128 && (1..128).contains(&note.vel));
                assert_eq!(note.spelling.pitch_class(), note.pitch % 12);
            }
        }
    }
    assert!(ids.iter().all(|id| *id < c.next_id() && *id != Id::NEW));
}

proptest! {
    #[test]
    fn undo_restores_exact_state(ops in prop::collection::vec(op(), 1..60)) {
        let mut h = History::new(Composition::default());
        let mut states = vec![h.current().clone()];
        for op in &ops {
            let Some(cmd) = concrete(op, h.current()) else { continue };
            let before = h.current().clone();
            match h.apply(&cmd) {
                Ok(()) => {
                    check_invariants(h.current());
                    states.push(h.current().clone());
                }
                // A failed command must leave no trace.
                Err(_) => prop_assert_eq!(h.current(), &before),
            }
        }
        for expected in states.iter().rev().skip(1) {
            prop_assert!(h.undo());
            prop_assert_eq!(h.current(), expected);
        }
        prop_assert!(!h.undo());
        for expected in states.iter().skip(1) {
            prop_assert!(h.redo());
            prop_assert_eq!(h.current(), expected);
        }
        prop_assert!(!h.redo());
    }

    #[test]
    fn quantize_keeps_notes(
        notes in prop::collection::vec((0..20_000i64, 1..3000i64, 0..128u8, 1..128u8), 0..80),
        grid in prop::sample::select(vec![1i64, 60, 120, 160, 240, 320, 480, 960]),
        strength in 0.0..=1.0f32,
        durations in any::<bool>(),
        notation_only in any::<bool>(),
    ) {
        let seg = Segment::new("s", 0, 30_000)
            .with_notes(notes.iter().map(|&(a, b, p, v)| Note::new(a, b, p, v)).collect());
        let c = Command::AddTrack { track: Track::new("t", Instrument::None).with_segment(seg), index: None }
            .apply(&Composition::default()).unwrap();
        let id = c.tracks()[0].segments()[0].id;
        let settings = Quantize { grid, strength, durations, notation_only };
        let q = Command::Quantize { segment: id, ids: vec![], settings }.apply(&c).unwrap();
        check_invariants(&q);
        let (before, after) = (c.segment(id).unwrap(), q.segment(id).unwrap());
        prop_assert_eq!(before.notes().len(), after.notes().len());
        for old in before.notes() {
            let new = after.note(old.id).unwrap();
            prop_assert_eq!((old.pitch, old.vel), (new.pitch, new.vel));
            prop_assert!((new.n_start - old.n_start).abs() <= grid / 2 + 1);
            if notation_only {
                prop_assert_eq!((old.start, old.dur), (new.start, new.dur));
            }
            if strength == 1.0 {
                prop_assert_eq!(new.n_start % grid, 0);
            }
        }
        // Full-strength quantize is idempotent.
        if strength == 1.0 {
            let again = Command::Quantize { segment: id, ids: vec![], settings }.apply(&q).unwrap();
            prop_assert_eq!(again.segment(id).unwrap().notes(), after.notes());
        }
    }
}

#[test]
fn split_then_join_restores_notes() {
    let seg = Segment::new("s", 960, 3840).with_notes(vec![
        Note::new(0, 480, 60, 100),
        Note::new(1900, 480, 64, 100),
        Note::new(1920, 480, 67, 100),
    ]);
    let c = Command::AddTrack { track: Track::new("t", Instrument::None).with_segment(seg), index: None }
        .apply(&Composition::default())
        .unwrap();
    let id = c.tracks()[0].segments()[0].id;
    let tail = c.next_id();
    let split = Command::SplitSegment { segment: id, at: 960 + 1920 }.apply(&c).unwrap();
    assert_eq!(split.segment(id).unwrap().notes().len(), 2);
    let t = split.segment(tail).unwrap();
    assert_eq!((t.start, t.len, t.notes()[0].start), (2880, 1920, 0));
    let joined = Command::JoinSegments { first: id, second: tail }.apply(&split).unwrap();
    assert_eq!(joined.segment(id).unwrap().notes(), c.segment(id).unwrap().notes());
    assert_eq!(joined.segment(id).unwrap().len, 3840);
}

#[test]
fn restructuring_carries_segments_with_their_sections() {
    use cc_score::*;
    let bar = 4 * PPQ;
    let track = Track::new("t", Instrument::None)
        .with_segment(Segment::new("in intro", 0, 2 * bar))
        .with_segment(Segment::new("in a", 4 * bar + PPQ, bar))
        .with_segment(Segment::new("after the form", 40 * bar, bar));
    let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
    let form = vec![Section::new("Intro", 4), Section::new("A", 8), Section::new("B", 8)];
    let comp = Command::SetStructure { sections: form }.apply(&comp).unwrap();
    let spans: Vec<(String, Tick, Tick)> = comp.section_spans().iter().map(|s| (s.section.name.clone(), s.start, s.end)).collect();
    assert_eq!(spans, [("Intro".into(), 0, 4 * bar), ("A".into(), 4 * bar, 12 * bar), ("B".into(), 12 * bar, 20 * bar)]);
    assert_eq!(comp.section_at(5 * bar).unwrap().section.name, "A");
    assert!(comp.section_at(20 * bar).is_none());

    // B moves in front of A and the intro shrinks: A's segment follows A.
    let s = comp.sections().to_vec();
    let reordered = vec![Section { bars: 2, ..s[0].clone() }, s[2].clone(), s[1].clone()];
    let moved = Command::SetStructure { sections: reordered }.apply(&comp).unwrap();
    let starts: Vec<(String, Tick)> = moved.tracks()[0].segments().iter().map(|s| (s.name.clone(), s.start)).collect();
    assert_eq!(starts, [("in intro".into(), 0), ("in a".into(), 10 * bar + PPQ), ("after the form".into(), 40 * bar)]);
    // Dropping a section leaves what was in it where it is.
    let dropped = Command::SetStructure { sections: vec![s[0].clone()] }.apply(&comp).unwrap();
    assert_eq!(dropped.tracks()[0].segments()[1].start, 4 * bar + PPQ);
}

#[test]
fn linked_segments_change_together() {
    use cc_score::*;
    let bar = 4 * PPQ;
    let a = Segment::new("a", 0, bar).with_notes(vec![Note::new(0, PPQ, 60, 100)]);
    let track = Track::new("t", Instrument::None).with_segment(a).with_segment(Segment::new("other", 4 * bar, 2 * bar));
    let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
    let (first, other) = (comp.tracks()[0].segments()[0].id, comp.tracks()[0].segments()[1].id);

    // Link the first, add a linked copy elsewhere, and pull an existing segment in.
    let mut copy = Segment::new("a again", 8 * bar, 3 * bar);
    copy.link = Some(first);
    let comp = Command::Batch {
        label: "link".into(),
        commands: vec![
            Command::SetLink { segment: first, link: Some(first) },
            Command::AddSegment { track: comp.tracks()[0].id, segment: copy },
            Command::SetLink { segment: other, link: Some(first) },
        ],
    }
    .apply(&comp)
    .unwrap();
    let shape = |c: &Composition| -> Vec<(Tick, Tick, Vec<(Tick, u8)>)> {
        c.tracks()[0].segments().iter().map(|s| (s.start, s.len, s.notes().iter().map(|n| (n.start, n.pitch)).collect())).collect()
    };
    assert_eq!(shape(&comp), [(0, bar, vec![(0, 60)]), (4 * bar, bar, vec![(0, 60)]), (8 * bar, bar, vec![(0, 60)])]);
    assert_eq!(comp.linked(first).len(), 2);

    // Editing any one of them edits all: notes through the middle one, length through the last.
    let last = comp.tracks()[0].segments()[2].id;
    let edited = Command::AddNotes { segment: other, notes: vec![Note::new(PPQ, PPQ, 64, 100)] }.apply(&comp).unwrap();
    let edited = Command::SetSegment { segment: last, name: Some("renamed".into()), len: Some(2 * bar), repeats: None }.apply(&edited).unwrap();
    let both = vec![(0, 60), (PPQ, 64)];
    assert_eq!(shape(&edited), [(0, 2 * bar, both.clone()), (4 * bar, 2 * bar, both.clone()), (8 * bar, 2 * bar, both.clone())]);
    assert_eq!(edited.tracks()[0].segments()[0].name, "a", "names stay each segment's own");
    // The snapshot before the edit is untouched (undo).
    assert_eq!(shape(&comp)[1].2, [(0, 60)]);

    // Unlinked, a segment goes its own way; two linked ones can be joined.
    let free = Command::SetLink { segment: other, link: None }.apply(&edited).unwrap();
    let free = Command::RemoveNotes { segment: first, ids: vec![free.tracks()[0].segments()[0].notes()[0].id] }.apply(&free).unwrap();
    assert_eq!(shape(&free), [(0, 2 * bar, vec![(PPQ, 64)]), (4 * bar, 2 * bar, both.clone()), (8 * bar, 2 * bar, vec![(PPQ, 64)])]);
    let joined = Command::JoinSegments { first, second: last }.apply(&free).unwrap();
    let ids: std::collections::HashSet<Id> = joined.tracks()[0].segments()[0].notes().iter().map(|n| n.id).collect();
    assert_eq!(ids.len(), 2, "joined notes have ids of their own");
    assert!(joined.tracks()[0].segments()[0].link.is_none());
}

#[test]
fn the_piece_lasts_as_long_as_its_form() {
    use cc_score::*;
    let bar = 4 * PPQ;
    let track = Track::new("t", Instrument::None).with_segment(Segment::new("a", 0, 2 * bar));
    let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
    assert_eq!(comp.end(), 2 * bar);
    let form = vec![Section::new("Intro", 4), Section::new("A", 8)];
    let comp = Command::SetStructure { sections: form }.apply(&comp).unwrap();
    assert_eq!(comp.end(), 12 * bar);
}

#[test]
fn a_duplicated_track_is_the_same_music_on_its_own() {
    use cc_score::*;
    let bar = 4 * PPQ;
    let track = Track::new("Bass", Instrument::general_midi(33))
        .with_segment(Segment::new("a", 0, bar).with_notes(vec![Note::new(0, PPQ, 40, 100), Note::new(PPQ, PPQ, 43, 90)]))
        .with_segment(Segment::new("a", 2 * bar, bar))
        .with_segment(Segment::new("b", bar, bar).with_notes(vec![Note::new(0, PPQ, 45, 100)]));
    let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
    let comp = Command::AddTrack { track: Track::new("Last", Instrument::None), index: None }.apply(&comp).unwrap();
    let id = comp.tracks()[0].id;
    let (first, third) = (comp.tracks()[0].segments()[0].id, comp.tracks()[0].segments()[2].id);
    let link = |segment| Command::SetLink { segment, link: Some(first) };
    let comp = Command::Batch { label: "link".into(), commands: vec![link(first), link(third)] }.apply(&comp).unwrap();
    let comp = Command::AddEffect { track: id, effect: Effect::new(EffectKind::Reverb), index: None }.apply(&comp).unwrap();
    let comp = Command::SetTrack { track: id, name: None, instrument: None, gain: Some(0.5), pan: Some(-0.25), mute: None, solo: None }.apply(&comp).unwrap();

    let both = Command::DuplicateTrack { track: id }.apply(&comp).unwrap();
    let names: Vec<&str> = both.tracks().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Bass", "Bass copy", "Last"]);
    let (old, new) = (&both.tracks()[0], &both.tracks()[1]);
    assert_eq!(**old, *comp.tracks()[0]);
    assert_eq!((new.instrument.clone(), new.gain, new.pan), (old.instrument.clone(), 0.5, -0.25));
    assert_eq!(new.effects().len(), 1);
    assert_eq!(new.effects()[0].params, old.effects()[0].params);
    let shape = |t: &Track| -> Vec<(String, Tick, Tick, Vec<(Tick, u8)>)> {
        t.segments().iter().map(|s| (s.name.clone(), s.start, s.len, s.notes().iter().map(|n| (n.start, n.pitch)).collect())).collect()
    };
    assert_eq!(shape(new), shape(old));
    // No id is used twice.
    let mut ids: Vec<Id> = both.tracks().iter().flat_map(|t| {
        let inner = t.segments().iter().flat_map(|s| std::iter::once(s.id).chain(s.notes().iter().map(|n| n.id)));
        std::iter::once(t.id).chain(t.effects().iter().map(|e| e.id)).chain(inner).collect::<Vec<_>>()
    }).collect();
    // Linked segments share their notes, ids and all: the two pairs count once each.
    ids.sort();
    let all = ids.len();
    ids.dedup();
    assert_eq!(all - ids.len(), 4);
    // An edit to the copy changes its linked pair, and nothing on the track it came from.
    let copied = new.segments()[0].id;
    assert_eq!(new.segments()[2].link, Some(copied));
    let edited = Command::AddNotes { segment: copied, notes: vec![Note::new(2 * PPQ, PPQ, 47, 100)] }.apply(&both).unwrap();
    let counts = |t: &Track| -> Vec<usize> { t.segments().iter().map(|s| s.notes().len()).collect() };
    assert_eq!(counts(&edited.tracks()[1]), [3, 1, 3]);
    assert_eq!(counts(&edited.tracks()[0]), [2, 1, 2]);
    assert!(Command::DuplicateTrack { track: Id(u64::MAX) }.apply(&both).is_err());
}
