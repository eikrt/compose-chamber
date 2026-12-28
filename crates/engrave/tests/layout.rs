use cc_engrave::{Clef, Layout, Sym, layout};
use cc_score::{MeterMap, Note, PPQ, Segment, Spelling};

const Q: i64 = PPQ;

fn engrave(len: i64, notes: Vec<Note>) -> Layout {
    layout(&Segment::new("test", 0, len).with_notes(notes), &MeterMap::default())
}

fn count(l: &Layout, pred: impl Fn(Sym) -> bool) -> usize {
    l.glyphs.iter().filter(|g| pred(g.sym)).count()
}

fn bar_lines(l: &Layout) -> usize {
    l.lines.iter().filter(|line| line.x0 == line.x1 && line.y1 - line.y0 == 4.0).count()
}

#[test]
fn scale_climbs_half_a_space_per_step() {
    let pitches = [60, 62, 64, 65, 67, 69, 71, 72];
    let notes = pitches.iter().enumerate().map(|(i, &p)| Note::new(i as i64 * Q, Q, p, 100)).collect();
    let l = engrave(8 * Q, notes);
    assert_eq!(l.clefs, [Clef::Treble]);
    assert_eq!(l.heads.len(), 8);
    assert_eq!(count(&l, |s| matches!(s, Sym::Head { value: 3 })), 8);
    assert_eq!(count(&l, |s| matches!(s, Sym::Rest { .. } | Sym::Accidental(_) | Sym::Flag { .. })), 0);
    for pair in l.heads.windows(2) {
        assert!(pair[1].x > pair[0].x);
        assert_eq!(pair[0].y - pair[1].y, 0.5);
    }
    // One bar line between the two bars and one at the end.
    assert_eq!(bar_lines(&l), 2);
    // Middle C sits on a ledger line.
    assert_eq!(l.lines.iter().filter(|line| line.y0 == l.heads[0].y && line.x1 < l.width).count(), 1);
    assert_eq!(count(&l, |s| matches!(s, Sym::TimeDigit(4))), 2);
}

#[test]
fn empty_bars_get_whole_rests() {
    let l = engrave(8 * Q, Vec::new());
    assert_eq!(count(&l, |s| s == Sym::Rest { value: 5 }), 2);
    assert!(l.heads.is_empty());
}

#[test]
fn long_note_is_tied_over_the_bar_line() {
    let l = engrave(8 * Q, vec![Note::new(0, 6 * Q, 67, 100)]);
    assert_eq!(count(&l, |s| s == Sym::Head { value: 5 }), 1);
    assert_eq!(count(&l, |s| s == Sym::Head { value: 4 }), 1);
    assert_eq!(l.ties.len(), 1);
    assert!(l.ties[0].x0 < l.ties[0].x1);
    // Both heads belong to the same note; the rest of bar two is a half rest.
    assert_eq!(l.heads[0].note, l.heads[1].note);
    assert_eq!(count(&l, |s| s == Sym::Rest { value: 4 }), 1);
}

#[test]
fn eighths_are_beamed_by_the_beat() {
    let notes = (0..4).map(|i| Note::new(i * Q / 2, Q / 2, 72, 100)).collect();
    let l = engrave(4 * Q, notes);
    assert_eq!(l.beams.len(), 2);
    assert_eq!(count(&l, |s| matches!(s, Sym::Flag { .. })), 0);
    // A lone eighth keeps its flag.
    let l = engrave(4 * Q, vec![Note::new(0, Q / 2, 72, 100)]);
    assert!(l.beams.is_empty());
    assert_eq!(count(&l, |s| s == Sym::Flag { value: 2, up: false }), 1);
}

#[test]
fn accidentals_last_for_the_bar() {
    let sharp = |start| Note::new(start, Q, 61, 100);
    let l = engrave(8 * Q, vec![sharp(0), sharp(Q), Note::new(2 * Q, Q, 60, 100), sharp(4 * Q)]);
    assert_eq!(count(&l, |s| s == Sym::Accidental(1)), 2);
    assert_eq!(count(&l, |s| s == Sym::Accidental(0)), 1);
    // The spelling decides the line: D flat is a step above C sharp.
    let mut flat = Note::new(0, Q, 61, 100);
    flat.spelling = Spelling { step: 1, alter: -1 };
    let m = engrave(4 * Q, vec![flat]);
    assert_eq!(count(&m, |s| s == Sym::Accidental(-1)), 1);
    assert_eq!(l.heads[0].y - m.heads[0].y, 0.5);
}

#[test]
fn clefs_follow_the_range() {
    assert_eq!(engrave(4 * Q, vec![Note::new(0, Q, 40, 100)]).clefs, [Clef::Bass]);
    let grand = engrave(4 * Q, vec![Note::new(0, Q, 40, 100), Note::new(0, Q, 76, 100)]);
    assert_eq!(grand.clefs, [Clef::Treble, Clef::Bass]);
    assert_eq!(grand.heads.len(), 2);
    assert_eq!(grand.heads[0].x, grand.heads[1].x);
}

#[test]
fn ticks_and_positions_convert_both_ways() {
    let notes = (0..8).map(|i| Note::new(i * Q, Q, 60 + i as u8, 100)).collect();
    let l = engrave(8 * Q, notes);
    assert_eq!(l.span(), Some((0, 8 * Q)));
    let mut last = f32::MIN;
    for tick in (0..=8 * Q).step_by(120) {
        let x = l.x_at(tick as f64);
        assert!(x >= last);
        last = x;
        assert!((l.tick_at(x) - tick as f64).abs() < 1.0);
    }
    let head = l.heads[3];
    assert_eq!(l.head_at(head.x + 0.5, head.y).map(|h| h.note), Some(head.note));
    assert!(l.head_at(head.x + 0.5, head.y + 3.0).is_none());
}

#[test]
fn off_grid_times_are_rounded() {
    // A performance a few ticks off the beat still reads as quarter notes.
    let l = engrave(4 * Q, vec![Note::new(7, Q - 20, 60, 100), Note::new(Q - 9, Q + 14, 62, 100)]);
    assert_eq!(count(&l, |s| s == Sym::Head { value: 3 }), 2);
    assert_eq!(l.ties.len(), 0);
}
