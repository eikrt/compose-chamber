//! Score → positioned glyphs, with hit-testing. No GUI dependencies.
//!
//! One segment is laid out as a single system that scrolls sideways. Coordinates are
//! in staff spaces (the distance between two staff lines), x to the right, y down.
//! Glyphs are SMuFL symbols; sizes assume the Bravura font, drawn with an em of four
//! staff spaces and the glyph origin on the baseline.

mod rhythm;

use cc_score::{Id, MeterMap, Segment, Tick, TimeSig};
use std::collections::{BTreeMap, HashMap};

pub use rhythm::{UNIT, split, ticks};

// Bravura metrics, in staff spaces.
const HEAD_W: f32 = 1.18;
const WHOLE_W: f32 = 1.69;
const STEM_W: f32 = 0.12;
const STAFF_LINE_W: f32 = 0.13;
const LEDGER_W: f32 = 0.16;
const LEDGER_EXT: f32 = 0.4;
const BAR_LINE_W: f32 = 0.16;
const BEAM_H: f32 = 0.5;
const BEAM_STEP: f32 = 0.75;
const STEM_LEN: f32 = 3.5;
const DIGIT_W: f32 = 1.7;
const ACC_COL_W: f32 = 1.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Clef {
    Treble,
    Bass,
}

impl Clef {
    /// Diatonic step (octave × 7 + step) of the bottom staff line: E4 or G2.
    fn bottom(self) -> i32 {
        match self {
            Clef::Treble => 30,
            Clef::Bass => 18,
        }
    }
}

/// A music symbol. Note values count from 0 = 32nd to 5 = whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sym {
    Clef(Clef),
    TimeDigit(u8),
    Head { value: u8 },
    Flag { value: u8, up: bool },
    Rest { value: u8 },
    Dot,
    /// Semitones of alteration, -2 to 2.
    Accidental(i8),
}

impl Sym {
    /// SMuFL code point.
    pub fn char(self) -> char {
        let code = match self {
            Sym::Clef(Clef::Treble) => 0xE050,
            Sym::Clef(Clef::Bass) => 0xE062,
            Sym::TimeDigit(d) => 0xE080 + d.min(9) as u32,
            Sym::Head { value: 5.. } => 0xE0A2,
            Sym::Head { value: 4 } => 0xE0A3,
            Sym::Head { .. } => 0xE0A4,
            // 8th up, 8th down, 16th up, … in pairs from U+E240.
            Sym::Flag { value, up } => 0xE240 + (2 - value.min(2) as u32) * 2 + !up as u32,
            // Whole rest at U+E4E3, shorter values follow.
            Sym::Rest { value } => 0xE4E3 + (5 - value.min(5) as u32),
            Sym::Dot => 0xE1E7,
            Sym::Accidental(-2) => 0xE264,
            Sym::Accidental(-1) => 0xE260,
            Sym::Accidental(1) => 0xE262,
            Sym::Accidental(2) => 0xE263,
            Sym::Accidental(_) => 0xE261,
        };
        char::from_u32(code).expect("SMuFL code points are valid")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub x: f32,
    pub y: f32,
    pub sym: Sym,
}

/// A straight stroke: staff line, ledger line, stem or bar line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub width: f32,
}

/// A filled rectangle: a beam.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// A tie between two heads of the same note, at `y`, bulging down if `below`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tie {
    pub x0: f32,
    pub x1: f32,
    pub y: f32,
    pub below: bool,
}

/// A note head, for hit-testing. A tied note has one per written head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Head {
    pub note: Id,
    /// Left edge and vertical centre.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    /// Note value of the head, 0 = 32nd … 5 = whole.
    pub value: u8,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub width: f32,
    pub height: f32,
    pub clefs: Vec<Clef>,
    /// Top line of each staff.
    pub tops: Vec<f32>,
    pub glyphs: Vec<Glyph>,
    pub lines: Vec<Line>,
    pub beams: Vec<Rect>,
    pub ties: Vec<Tie>,
    pub heads: Vec<Head>,
    /// `(tick on the track, x)`, both ascending.
    time: Vec<(Tick, f32)>,
}

impl Layout {
    /// Horizontal position of a tick on the track.
    pub fn x_at(&self, tick: f64) -> f32 {
        let i = self.time.partition_point(|p| (p.0 as f64) <= tick);
        match (i.checked_sub(1).map(|i| self.time[i]), self.time.get(i)) {
            (Some(a), Some(b)) => a.1 + (b.1 - a.1) * ((tick - a.0 as f64) / (b.0 - a.0) as f64) as f32,
            (Some(a), None) => a.1,
            (None, Some(b)) => b.1,
            (None, None) => 0.0,
        }
    }

    /// Tick on the track at a horizontal position.
    pub fn tick_at(&self, x: f32) -> f64 {
        let i = self.time.partition_point(|p| p.1 <= x);
        match (i.checked_sub(1).map(|i| self.time[i]), self.time.get(i)) {
            (Some(a), Some(b)) => a.0 as f64 + (b.0 - a.0) as f64 * ((x - a.1) / (b.1 - a.1)) as f64,
            (Some(a), None) => a.0 as f64,
            (None, Some(b)) => b.0 as f64,
            (None, None) => 0.0,
        }
    }

    /// First and last tick on the track that the layout covers.
    pub fn span(&self) -> Option<(Tick, Tick)> {
        Some((self.time.first()?.0, self.time.last()?.0))
    }

    /// The staff nearest to a height and the diatonic step (octave × 7 + step, so
    /// middle C is 28) of the line or space there.
    pub fn step_at(&self, y: f32) -> (usize, i32) {
        let staff = (0..self.tops.len())
            .min_by(|&a, &b| (y - self.tops[a] - 2.0).abs().total_cmp(&(y - self.tops[b] - 2.0).abs()))
            .unwrap_or(0);
        let Some(&top) = self.tops.get(staff) else { return (0, 28) };
        let pos = ((top + 4.0 - y) / 0.5).round() as i32;
        (staff, pos + self.clefs[staff].bottom())
    }

    /// Height of a diatonic step on a staff.
    pub fn y_of(&self, staff: usize, step: i32) -> f32 {
        let top = self.tops.get(staff).copied().unwrap_or(0.0);
        let bottom = self.clefs.get(staff).map_or(30, |c| c.bottom());
        top + 4.0 - (step - bottom) as f32 * 0.5
    }

    /// The note head under a point.
    pub fn head_at(&self, x: f32, y: f32) -> Option<&Head> {
        self.heads.iter().find(|h| x >= h.x && x <= h.x + h.width && (y - h.y).abs() <= 0.5)
    }
}

struct Bar {
    start: Tick,
    end: Tick,
    sig: TimeSig,
    show_sig: bool,
    /// Where the bar's content starts and where its closing bar line stands.
    x0: f32,
    x1: f32,
}

struct PNote {
    id: Id,
    /// Staff position: 0 is the bottom line, 1 the space above it.
    pos: i32,
    alter: i8,
    /// Drawn on the other side of the stem, next to a neighbour a second away.
    displaced: bool,
    /// Accidental column, 0 nearest the head.
    acc: Option<usize>,
}

/// One written chord or rest.
struct Piece {
    start: Tick,
    len: Tick,
    value: u8,
    dotted: bool,
    bar: usize,
    /// Lowest first. Empty for a rest.
    notes: Vec<PNote>,
    tie_out: bool,
    tie_in: bool,
    /// A rest that fills its bar.
    full_bar: bool,
    up: bool,
    beam: Option<usize>,
}

impl Piece {
    fn head_w(&self) -> f32 {
        if self.value >= 5 { WHOLE_W } else { HEAD_W }
    }

    fn lo(&self) -> i32 {
        self.notes.first().map_or(4, |n| n.pos)
    }

    fn hi(&self) -> i32 {
        self.notes.last().map_or(4, |n| n.pos)
    }

    fn flags(&self) -> u8 {
        3u8.saturating_sub(self.value)
    }
}

fn is_compound(sig: TimeSig) -> bool {
    sig.den >= 8 && sig.num > 3 && sig.num % 3 == 0
}

/// Span within which short notes are beamed together.
fn beam_group(sig: TimeSig) -> Tick {
    if is_compound(sig) {
        sig.beat_ticks() * 3
    } else if sig.den >= 8 {
        sig.bar_ticks()
    } else {
        sig.beat_ticks()
    }
}

fn round_to_unit(tick: Tick) -> Tick {
    (tick + UNIT / 2).div_euclid(UNIT) * UNIT
}

fn accidental_width(alter: i8) -> f32 {
    match alter {
        -2 => 1.65,
        -1 => 0.9,
        0 => 0.7,
        _ => 1.0,
    }
}

fn spacing(dur: Tick) -> f32 {
    2.0 * (dur.max(UNIT) as f32 / UNIT as f32).powf(0.45)
}

/// Stems go up when the notes lie mostly below the middle line.
fn stem_up(lo: i32, hi: i32) -> bool {
    (lo - 4) + (hi - 4) < 0
}

struct Source {
    id: Id,
    start: Tick,
    end: Tick,
    pitch: u8,
    diat: i32,
    alter: i8,
}

/// Turn the notes of one staff into chords, tied pieces and rests.
fn pieces(mut notes: Vec<Source>, clef: Clef, bars: &[Bar]) -> Vec<Piece> {
    let range_start = bars[0].start;
    let range_end = bars[bars.len() - 1].end;
    let bar_of = |tick: Tick| bars.partition_point(|b| b.end <= tick).min(bars.len() - 1);
    notes.sort_by_key(|n| (n.start, n.diat, n.pitch));
    let mut chords: BTreeMap<Tick, Vec<Source>> = BTreeMap::new();
    for n in notes {
        chords.entry(n.start).or_default().push(n);
    }

    let mut out: Vec<Piece> = Vec::new();
    let rests = |out: &mut Vec<Piece>, from: Tick, to: Tick| {
        let mut at = from;
        while at < to {
            let bi = bar_of(at);
            let bar = &bars[bi];
            let end = to.min(bar.end);
            let blank = Piece {
                start: at,
                len: end - at,
                value: 5,
                dotted: false,
                bar: bi,
                notes: Vec::new(),
                tie_out: false,
                tie_in: false,
                full_bar: true,
                up: true,
                beam: None,
            };
            if at == bar.start && end == bar.end {
                out.push(blank);
            } else {
                for (start, value, dotted) in split(at, end, bar.start, bar.sig, true) {
                    let len = rhythm::ticks(value, dotted);
                    out.push(Piece { start, len, value, dotted, full_bar: false, ..blank_like(&blank) });
                }
            }
            at = end;
        }
    };

    let onsets: Vec<Tick> = chords.keys().copied().collect();
    let mut cursor = range_start;
    for (i, (onset, chord)) in chords.into_iter().enumerate() {
        let mut end = chord.iter().map(|n| n.end).max().unwrap_or(onset).max(onset + UNIT).min(range_end);
        if let Some(&next) = onsets.get(i + 1) {
            end = end.min(next);
        }
        rests(&mut out, cursor, onset);
        let first = out.len();
        let mut at = onset;
        while at < end {
            let bi = bar_of(at);
            let bar = &bars[bi];
            let stop = end.min(bar.end);
            for (start, value, dotted) in split(at, stop, bar.start, bar.sig, false) {
                let mut seen = Vec::new();
                let mut notes: Vec<PNote> = Vec::new();
                for n in &chord {
                    // Two notes on the same line with the same accidental are one head.
                    if seen.contains(&(n.diat, n.alter)) {
                        continue;
                    }
                    seen.push((n.diat, n.alter));
                    notes.push(PNote { id: n.id, pos: n.diat - clef.bottom(), alter: n.alter, displaced: false, acc: None });
                }
                out.push(Piece {
                    start,
                    len: rhythm::ticks(value, dotted),
                    value,
                    dotted,
                    bar: bi,
                    notes,
                    tie_out: true,
                    tie_in: true,
                    full_bar: false,
                    up: true,
                    beam: None,
                });
            }
            at = stop;
        }
        if let Some(p) = out.get_mut(first) {
            p.tie_in = false;
        }
        if let Some(p) = out.last_mut() {
            p.tie_out = false;
        }
        cursor = end;
    }
    rests(&mut out, cursor, range_end);
    out
}

fn blank_like(p: &Piece) -> Piece {
    Piece { notes: Vec::new(), ..*p }
}

/// Group short notes under beams, then settle stem directions, head displacement
/// and accidentals. Returns the pieces of each beam.
fn decorate(pieces: &mut [Piece], bars: &[Bar]) -> Vec<Vec<usize>> {
    // Beams: runs of flagged chords that touch and share a beat.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    let key = |p: &Piece| {
        let bar = &bars[p.bar];
        (p.bar, (p.start - bar.start) / beam_group(bar.sig))
    };
    for i in 0..pieces.len() {
        let p = &pieces[i];
        let beamable = !p.notes.is_empty() && p.value <= 2;
        let joins = run.last().is_some_and(|&j| {
            let q = &pieces[j];
            q.start + q.len == p.start && key(q) == key(p)
        });
        if !(beamable && joins) {
            if run.len() > 1 {
                groups.push(std::mem::take(&mut run));
            }
            run.clear();
        }
        if beamable {
            run.push(i);
        }
    }
    if run.len() > 1 {
        groups.push(run);
    }

    for p in pieces.iter_mut() {
        p.up = stem_up(p.lo(), p.hi());
    }
    for (g, members) in groups.iter().enumerate() {
        let lo = members.iter().map(|&i| pieces[i].lo()).min().unwrap_or(4);
        let hi = members.iter().map(|&i| pieces[i].hi()).max().unwrap_or(4);
        for &i in members {
            pieces[i].up = stem_up(lo, hi);
            pieces[i].beam = Some(g);
        }
    }

    let mut bar = usize::MAX;
    let mut altered: HashMap<i32, i8> = HashMap::new();
    for p in pieces.iter_mut() {
        // Seconds: every other head of a cluster moves across the stem.
        let up = p.up || p.value >= 5;
        let n = p.notes.len();
        let mut last: Option<(i32, bool)> = None;
        for k in 0..n {
            let note = &mut p.notes[if up { k } else { n - 1 - k }];
            let clash = last.is_some_and(|(pos, moved)| (note.pos - pos).abs() <= 1 && !moved);
            note.displaced = clash;
            last = Some((note.pos, clash));
        }

        // Accidentals hold until the bar line. No key signature yet: C major.
        if p.bar != bar {
            bar = p.bar;
            altered.clear();
        }
        if p.tie_in {
            continue;
        }
        let mut columns: Vec<i32> = Vec::new();
        for note in p.notes.iter_mut().rev() {
            if altered.get(&note.pos).copied().unwrap_or(0) == note.alter {
                continue;
            }
            altered.insert(note.pos, note.alter);
            // Stack accidentals that would collide in columns leftwards.
            let col = columns.iter().position(|&above| above - note.pos >= 6).unwrap_or(columns.len());
            if col == columns.len() {
                columns.push(note.pos);
            } else {
                columns[col] = note.pos;
            }
            note.acc = Some(col);
        }
    }
    groups
}

/// Room a piece needs to the left and right of its column.
fn extents(p: &Piece) -> (f32, f32) {
    if p.notes.is_empty() {
        return (0.0, if p.dotted { 0.8 } else { 0.0 });
    }
    let up = p.up || p.value >= 5;
    let shifted = p.notes.iter().any(|n| n.displaced);
    let columns = p.notes.iter().filter_map(|n| n.acc).max().map_or(0, |c| c + 1);
    let mut left = if columns > 0 { columns as f32 * ACC_COL_W + 0.3 } else { 0.0 };
    let mut right = if p.dotted { 0.8 } else { 0.0 };
    if shifted && up {
        right += p.head_w();
    } else if shifted {
        left += p.head_w();
    }
    if p.beam.is_none() && p.flags() > 0 && p.up {
        right += 0.7;
    }
    (left, right)
}

/// Lay out one segment against the composition's metre.
pub fn layout(segment: &Segment, meter: &MeterMap) -> Layout {
    // Whole bars around the segment.
    let seg_end = segment.start + segment.len;
    let mut bars: Vec<Bar> = Vec::new();
    let (_, mut at, _) = meter.bar_at(segment.start);
    while at < seg_end {
        let (_, start, sig) = meter.bar_at(at);
        let show_sig = bars.last().is_none_or(|b| b.sig != sig);
        bars.push(Bar { start, end: start + sig.bar_ticks(), sig, show_sig, x0: 0.0, x1: 0.0 });
        at = start + sig.bar_ticks();
    }
    let range_end = bars[bars.len() - 1].end;

    // Notes at their written times, snapped to 32nds.
    let sources: Vec<Source> = segment
        .notes()
        .iter()
        .filter(|n| n.start < segment.len)
        .filter_map(|n| {
            let start = round_to_unit(segment.start + n.n_start).max(bars[0].start);
            let end = round_to_unit(segment.start + n.n_start + n.n_dur).max(start + UNIT).min(range_end);
            let diat = n.spelling.octave(n.pitch) as i32 * 7 + n.spelling.step as i32;
            (start < range_end).then_some(Source { id: n.id, start, end, pitch: n.pitch, diat, alter: n.spelling.alter })
        })
        .collect();

    // One staff if the notes fit a clef, otherwise a grand staff split at middle C.
    let lowest = sources.iter().map(|n| n.pitch).min().unwrap_or(60);
    let highest = sources.iter().map(|n| n.pitch).max().unwrap_or(72);
    let clefs = if lowest >= 55 {
        vec![Clef::Treble]
    } else if highest <= 64 {
        vec![Clef::Bass]
    } else {
        vec![Clef::Treble, Clef::Bass]
    };
    let mut per_staff: Vec<Vec<Source>> = clefs.iter().map(|_| Vec::new()).collect();
    for n in sources {
        let staff = if clefs.len() == 2 && n.pitch < 60 { 1 } else { 0 };
        per_staff[staff].push(n);
    }
    let mut staves: Vec<(Vec<Piece>, Vec<Vec<usize>>)> = per_staff
        .into_iter()
        .zip(&clefs)
        .map(|(notes, &clef)| {
            let mut pieces = pieces(notes, clef, &bars);
            let groups = decorate(&mut pieces, &bars);
            (pieces, groups)
        })
        .collect();

    // Vertical: leave room for notes above and below each staff.
    let reach: Vec<(i32, i32)> = staves
        .iter()
        .map(|(pieces, _)| {
            let lo = pieces.iter().map(Piece::lo).min().unwrap_or(4).min(0);
            let hi = pieces.iter().map(Piece::hi).max().unwrap_or(4).max(8);
            (lo, hi)
        })
        .collect();
    let mut tops: Vec<f32> = Vec::new();
    let mut y = 0.0;
    for (i, &(lo, hi)) in reach.iter().enumerate() {
        y += if i == 0 { 5.5 } else { 3.0 } + (hi - 8) as f32 * 0.5;
        tops.push(y);
        y += 4.0 + 3.0 - lo as f32 * 0.5;
    }
    let height = y + 2.5;
    let top = tops[0];
    let bottom = tops[tops.len() - 1] + 4.0;

    // Horizontal: one column per onset on any staff.
    let mut columns: BTreeMap<Tick, (f32, f32)> = BTreeMap::new();
    for (pieces, _) in &staves {
        for p in pieces {
            let (left, right) = extents(p);
            let c = columns.entry(p.start).or_insert((0.0, 0.0));
            *c = (c.0.max(left), c.1.max(right));
        }
    }
    let mut out = Layout { height, clefs: clefs.clone(), tops: tops.clone(), ..Layout::default() };
    let mut bar_lines: Vec<f32> = Vec::new();
    let mut xs: HashMap<Tick, f32> = HashMap::new();
    let mut x = 4.2;
    for (bi, bar) in bars.iter_mut().enumerate() {
        if bi > 0 {
            bar_lines.push(x);
            x += 1.0;
        }
        if bar.show_sig {
            for (&staff_top, _) in tops.iter().zip(&clefs) {
                for (number, y) in [(bar.sig.num, staff_top + 1.0), (bar.sig.den, staff_top + 3.0)] {
                    let digits: Vec<u8> = number.to_string().bytes().map(|b| b - b'0').collect();
                    let wide = if bar.sig.num >= 10 || bar.sig.den >= 10 { 2.0 } else { 1.0 };
                    let mut dx = x + (wide - digits.len() as f32) * DIGIT_W / 2.0;
                    for d in digits {
                        out.glyphs.push(Glyph { x: dx, y, sym: Sym::TimeDigit(d) });
                        dx += DIGIT_W;
                    }
                }
            }
            x += if bar.sig.num >= 10 || bar.sig.den >= 10 { 2.0 * DIGIT_W } else { DIGIT_W } + 1.0;
        }
        bar.x0 = x;
        let inside: Vec<(Tick, (f32, f32))> = columns.range(bar.start..bar.end).map(|(t, c)| (*t, *c)).collect();
        for (i, &(tick, (left, right))) in inside.iter().enumerate() {
            x += left;
            xs.insert(tick, x);
            out.time.push((tick, x));
            let next = inside.get(i + 1).map_or(bar.end, |c| c.0);
            x += spacing(next - tick).max(HEAD_W + right + 0.6);
        }
        bar.x1 = x;
    }
    bar_lines.push(x);
    out.time.push((range_end, x));
    out.width = x + BAR_LINE_W;

    // Staves, clefs and bar lines.
    for (&staff_top, &clef) in tops.iter().zip(&clefs) {
        for line in 0..5 {
            let y = staff_top + line as f32;
            out.lines.push(Line { x0: 0.0, y0: y, x1: out.width, y1: y, width: STAFF_LINE_W });
        }
        let y = staff_top + if clef == Clef::Treble { 3.0 } else { 1.0 };
        out.glyphs.push(Glyph { x: 1.0, y, sym: Sym::Clef(clef) });
    }
    if tops.len() > 1 {
        bar_lines.push(BAR_LINE_W / 2.0);
    }
    for x in bar_lines {
        out.lines.push(Line { x0: x, y0: top, x1: x, y1: bottom, width: BAR_LINE_W });
    }

    for ((pieces, groups), &staff_top) in staves.iter_mut().zip(&tops) {
        let y_of = |pos: i32| staff_top + 4.0 - pos as f32 * 0.5;
        // Where a stem would end on its own.
        let natural = |p: &Piece| {
            let extra = BEAM_STEP * p.flags().saturating_sub(2) as f32;
            if p.up {
                (y_of(p.hi()) - STEM_LEN - extra).min(y_of(4))
            } else {
                (y_of(p.lo()) + STEM_LEN + extra).max(y_of(4))
            }
        };
        let stem_x = |p: &Piece| xs[&p.start] + if p.up { p.head_w() - STEM_W / 2.0 } else { STEM_W / 2.0 };

        // Flat beams, far enough out for every stem in the group.
        let mut beam_y: Vec<f32> = Vec::new();
        for members in groups.iter() {
            let up = pieces[members[0]].up;
            let ends = members.iter().map(|&i| natural(&pieces[i]));
            let y = if up { ends.fold(f32::MAX, f32::min) } else { ends.fold(f32::MIN, f32::max) };
            beam_y.push(y);
            let dir = if up { 1.0 } else { -1.0 };
            let mut bar = |x0: f32, x1: f32, level: u8| {
                let y0 = y + dir * BEAM_STEP * level as f32;
                let y1 = y0 + dir * BEAM_H;
                out.beams.push(Rect { x0, y0: y0.min(y1), x1, y1: y0.max(y1) });
            };
            let sx: Vec<f32> = members.iter().map(|&i| stem_x(&pieces[i])).collect();
            let count: Vec<u8> = members.iter().map(|&i| pieces[i].flags()).collect();
            bar(sx[0] - STEM_W / 2.0, sx[sx.len() - 1] + STEM_W / 2.0, 0);
            for level in 1..3u8 {
                for i in 0..sx.len() {
                    if count[i] <= level {
                        continue;
                    }
                    let joins_next = i + 1 < sx.len() && count[i + 1] > level;
                    let joins_prev = i > 0 && count[i - 1] > level;
                    if joins_next {
                        bar(sx[i] - STEM_W / 2.0, sx[i + 1] + STEM_W / 2.0, level);
                    } else if !joins_prev && i + 1 < sx.len() {
                        bar(sx[i] - STEM_W / 2.0, sx[i] + 1.1, level);
                    } else if !joins_prev {
                        bar(sx[i] - 1.1, sx[i] + STEM_W / 2.0, level);
                    }
                }
            }
        }

        for (i, p) in pieces.iter().enumerate() {
            let cx = xs[&p.start];
            if p.notes.is_empty() {
                let (x, y) = if p.full_bar {
                    let bar = &bars[p.bar];
                    ((bar.x0 + bar.x1 - 1.0) / 2.0 - 0.56, y_of(6))
                } else {
                    (cx, y_of(if p.value == 5 { 6 } else { 4 }))
                };
                out.glyphs.push(Glyph { x, y, sym: Sym::Rest { value: p.value } });
                if p.dotted {
                    out.glyphs.push(Glyph { x: x + 1.5, y: y_of(5), sym: Sym::Dot });
                }
                continue;
            }

            let w = p.head_w();
            let up = p.up || p.value >= 5;
            let shift = if up { w - STEM_W } else { -(w - STEM_W) };
            let head_x = |n: &PNote| cx + if n.displaced { shift } else { 0.0 };
            let shifted = p.notes.iter().any(|n| n.displaced);
            let left_edge = if shifted && !up { cx + shift } else { cx };
            let right_edge = if shifted && up { cx + shift + w } else { cx + w };

            for n in &p.notes {
                let (x, y) = (head_x(n), y_of(n.pos));
                out.glyphs.push(Glyph { x, y, sym: Sym::Head { value: p.value } });
                out.heads.push(Head { note: n.id, x, y, width: w, value: p.value });
                if let Some(col) = n.acc {
                    let right = left_edge - 0.25 - col as f32 * ACC_COL_W;
                    out.glyphs.push(Glyph { x: right - accidental_width(n.alter), y, sym: Sym::Accidental(n.alter) });
                }
            }

            // Ledger lines, wide enough for heads on either side of the stem.
            let mut ledger = |pos: i32, wide: bool| {
                let (x0, x1) = if wide { (left_edge, right_edge) } else { (cx, cx + w) };
                let y = y_of(pos);
                out.lines.push(Line { x0: x0 - LEDGER_EXT, y0: y, x1: x1 + LEDGER_EXT, y1: y, width: LEDGER_W });
            };
            for pos in (p.lo()..=-2).filter(|pos| pos % 2 == 0) {
                ledger(pos, p.notes.iter().any(|n| n.displaced && n.pos <= pos));
            }
            for pos in (10..=p.hi()).filter(|pos| pos % 2 == 0) {
                ledger(pos, p.notes.iter().any(|n| n.displaced && n.pos >= pos));
            }

            if p.value < 5 {
                let sx = stem_x(p);
                let from = if p.up { y_of(p.lo()) - 0.17 } else { y_of(p.hi()) + 0.17 };
                let to = p.beam.map_or_else(|| natural(p), |g| beam_y[g]);
                out.lines.push(Line { x0: sx, y0: from, x1: sx, y1: to, width: STEM_W });
                if p.beam.is_none() && p.flags() > 0 {
                    out.glyphs.push(Glyph { x: sx - STEM_W / 2.0, y: to, sym: Sym::Flag { value: p.value, up: p.up } });
                }
            }

            if p.dotted {
                let flag = p.beam.is_none() && p.flags() > 0 && p.up;
                let x = right_edge + 0.4 + if flag { 0.6 } else { 0.0 };
                let mut rows: Vec<i32> = p.notes.iter().map(|n| n.pos | 1).collect();
                rows.dedup();
                for pos in rows {
                    out.glyphs.push(Glyph { x, y: y_of(pos), sym: Sym::Dot });
                }
            }

            if p.tie_out {
                if let Some(next) = pieces.get(i + 1) {
                    let nx = xs[&next.start] + if shifted && !up { shift } else { 0.0 };
                    for n in &p.notes {
                        let y = y_of(n.pos) + if p.up { 0.55 } else { -0.55 };
                        out.ties.push(Tie { x0: head_x(n) + w + 0.1, x1: nx - 0.1, y, below: p.up });
                    }
                }
            }
        }
    }
    out
}
