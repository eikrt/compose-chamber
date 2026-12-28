use crate::model::Note;
use crate::time::Tick;
use serde::{Deserialize, Serialize};

/// Quantize settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quantize {
    /// Grid size in ticks.
    pub grid: Tick,
    /// 0 leaves notes alone, 1 moves them fully onto the grid.
    pub strength: f32,
    /// Also snap note ends to the grid (never shorter than one grid step).
    pub durations: bool,
    /// Change only the notated time, leaving the performance as played.
    pub notation_only: bool,
}

impl Quantize {
    pub fn grid(grid: Tick) -> Quantize {
        Quantize { grid, strength: 1.0, durations: false, notation_only: false }
    }
}

/// Nearest multiple of `grid` (ties round up).
pub fn quantize_tick(tick: Tick, grid: Tick) -> Tick {
    if grid <= 1 {
        return tick;
    }
    (tick + grid / 2).div_euclid(grid) * grid
}

fn pull(tick: Tick, grid: Tick, strength: f32) -> Tick {
    let target = quantize_tick(tick, grid);
    tick + ((target - tick) as f64 * strength.clamp(0.0, 1.0) as f64).round() as Tick
}

impl Quantize {
    pub(crate) fn apply(&self, note: &mut Note) {
        let (start, dur) = if self.notation_only {
            (note.n_start, note.n_dur)
        } else {
            (note.start, note.dur)
        };
        let new_start = pull(start, self.grid, self.strength).max(0);
        let new_dur = if self.durations {
            (pull(start + dur, self.grid, self.strength) - new_start).max(self.grid.max(1))
        } else {
            dur
        };
        note.n_start = new_start;
        note.n_dur = new_dur;
        if !self.notation_only {
            note.start = new_start;
            note.dur = new_dur;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_to_nearest() {
        assert_eq!(quantize_tick(119, 240), 0);
        assert_eq!(quantize_tick(120, 240), 240);
        assert_eq!(quantize_tick(-119, 240), 0);
        assert_eq!(quantize_tick(-121, 240), -240);
        assert_eq!(quantize_tick(7, 1), 7);
    }

    #[test]
    fn notation_only_keeps_performance() {
        let mut n = Note::new(250, 200, 60, 90);
        Quantize { notation_only: true, durations: true, ..Quantize::grid(240) }.apply(&mut n);
        assert_eq!((n.start, n.dur), (250, 200));
        assert_eq!((n.n_start, n.n_dur), (240, 240));
    }
}
