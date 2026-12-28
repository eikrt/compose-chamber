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
