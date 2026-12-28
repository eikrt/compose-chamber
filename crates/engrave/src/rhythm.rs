//! Writing a stretch of time as note values.

use cc_score::{PPQ, Tick, TimeSig};

/// The shortest written value: a 32nd note.
pub const UNIT: Tick = PPQ / 8;

/// Length of a note value (0 = 32nd … 5 = whole), dotted or not.
pub fn ticks(value: u8, dotted: bool) -> Tick {
    let plain = UNIT << value;
    if dotted { plain * 3 / 2 } else { plain }
}

/// Split `[start, end)`, which lies within the bar starting at `bar_start`, into
/// `(start, value, dotted)` pieces that read well in the metre: long values start on
/// strong positions and nothing hides the beat more than it must.
///
/// With `strict` (used for rests) every piece starts on a multiple of its own length
/// and, outside compound metres, is undotted. Otherwise a final piece may be
/// syncopated, such as a quarter note on an off-beat.
/// `start` and `end` must be multiples of [`UNIT`].
pub fn split(start: Tick, end: Tick, bar_start: Tick, sig: TimeSig, strict: bool) -> Vec<(Tick, u8, bool)> {
    let beat = sig.beat_ticks();
    let compound = sig.den >= 8 && sig.num > 3 && sig.num % 3 == 0;
    let group = if compound { beat * 3 } else { beat };
    let mut out = Vec::new();
    let mut at = start;
    while at < end {
        let rest = end - at;
        let off = at - bar_start;
        let mut choice = (0u8, false);
        'search: for value in (0..=5u8).rev() {
            for dotted in [true, false] {
                if dotted && value == 0 {
                    continue;
                }
                let plain = ticks(value, false);
                let len = ticks(value, dotted);
                if len > rest {
                    continue;
                }
                let fits = if compound {
                    if len % group == 0 {
                        off % len == 0
                    } else if len < group {
                        let within = off % group;
                        within % plain == 0 && within + len <= group
                    } else {
                        false
                    }
                } else if strict {
                    // Rests: no dots, and each one on a multiple of its own length.
                    !dotted && off % plain == 0
                } else if dotted {
                    off % (plain * 2).min(group) == 0
                } else {
                    off % plain.min(group) == 0
                        || (!strict && len == rest && value > 0 && off % (plain / 2).min(group) == 0)
                };
                if fits {
                    choice = (value, dotted);
                    break 'search;
                }
            }
        }
        out.push((at, choice.0, choice.1));
        at += ticks(choice.0, choice.1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q: Tick = PPQ;

    fn values(start: Tick, end: Tick, sig: TimeSig, strict: bool) -> Vec<(u8, bool)> {
        let pieces = split(start, end, 0, sig, strict);
        let total: Tick = pieces.iter().map(|p| ticks(p.1, p.2)).sum();
        assert_eq!(total, end - start);
        pieces.into_iter().map(|p| (p.1, p.2)).collect()
    }

    #[test]
    fn simple_metre() {
        let c = TimeSig::COMMON;
        assert_eq!(values(0, 4 * Q, c, false), [(5, false)]);
        assert_eq!(values(0, 3 * Q, c, false), [(4, true)]);
        assert_eq!(values(0, Q * 3 / 2, c, false), [(3, true)]);
        // A half note on beat two is written as one.
        assert_eq!(values(Q, 3 * Q, c, false), [(4, false)]);
        // An off-beat quarter is one note, the same gap two eighth rests.
        assert_eq!(values(Q / 2, Q * 3 / 2, c, false), [(3, false)]);
        assert_eq!(values(Q / 2, Q * 3 / 2, c, true), [(2, false), (2, false)]);
        // Off-beat start running past the beat: eighth, then quarter on the beat.
        assert_eq!(values(Q / 2, 2 * Q, c, false), [(2, false), (3, false)]);
        // Rests from the second eighth to the end of the bar: eighth, quarter, half.
        assert_eq!(values(Q / 2, 4 * Q, c, true), [(2, false), (3, false), (4, false)]);
        // Five sixteenths.
        assert_eq!(values(0, Q * 5 / 4, c, false), [(3, false), (1, false)]);
    }

    #[test]
    fn compound_metre() {
        let six_eight = TimeSig { num: 6, den: 8 };
        let e = Q / 2;
        assert_eq!(values(0, 6 * e, six_eight, false), [(4, true)]);
        assert_eq!(values(3 * e, 6 * e, six_eight, false), [(3, true)]);
        assert_eq!(values(0, 2 * e, six_eight, false), [(3, false)]);
        // Four eighths do not hide the second beat.
        assert_eq!(values(0, 4 * e, six_eight, false), [(3, true), (2, false)]);
    }
}
