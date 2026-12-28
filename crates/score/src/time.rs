//! Musical time: integer ticks, tempo map and time-signature map.

use serde::{Deserialize, Serialize};

/// Position or duration in ticks.
pub type Tick = i64;

/// Ticks per quarter note.
pub const PPQ: Tick = 960;

/// Tempo changes. There is always an entry at tick 0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoMap {
    /// `(tick, quarter notes per minute)`, sorted by tick, unique ticks.
    points: Vec<(Tick, f64)>,
}

impl Default for TempoMap {
    fn default() -> Self {
        TempoMap { points: vec![(0, 120.0)] }
    }
}

impl TempoMap {
    pub fn points(&self) -> &[(Tick, f64)] {
        &self.points
    }

    /// Set the tempo from `tick` onwards (until the next change).
    pub fn set(&mut self, tick: Tick, bpm: f64) {
        let tick = tick.max(0);
        let bpm = bpm.clamp(1.0, 1000.0);
        match self.points.binary_search_by_key(&tick, |p| p.0) {
            Ok(i) => self.points[i].1 = bpm,
            Err(i) => self.points.insert(i, (tick, bpm)),
        }
    }

    /// Remove the change at `tick`. The entry at tick 0 cannot be removed.
    pub fn remove(&mut self, tick: Tick) -> bool {
        if tick <= 0 {
            return false;
        }
        match self.points.binary_search_by_key(&tick, |p| p.0) {
            Ok(i) => {
                self.points.remove(i);
                true
            }
            Err(_) => false,
        }
    }

    pub fn bpm_at(&self, tick: Tick) -> f64 {
        let i = self.points.partition_point(|p| p.0 <= tick);
        self.points[i.saturating_sub(1)].1
    }

    pub fn tick_to_secs(&self, tick: Tick) -> f64 {
        let mut secs = 0.0;
        for (i, &(at, bpm)) in self.points.iter().enumerate() {
            let end = match self.points.get(i + 1) {
                Some(&(next, _)) if next < tick => next,
                _ => tick,
            };
            secs += (end - at) as f64 * 60.0 / (bpm * PPQ as f64);
            if end == tick {
                break;
            }
        }
        secs
    }

    pub fn secs_to_tick(&self, secs: f64) -> f64 {
        let mut t0 = 0.0;
        for (i, &(at, bpm)) in self.points.iter().enumerate() {
            let per_tick = 60.0 / (bpm * PPQ as f64);
            if let Some(&(next, _)) = self.points.get(i + 1) {
                let t1 = t0 + (next - at) as f64 * per_tick;
                if secs >= t1 {
                    t0 = t1;
                    continue;
                }
            }
            return at as f64 + (secs - t0) / per_tick;
        }
        unreachable!("tempo map is never empty")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSig {
    pub num: u8,
    /// Denominator as written: 2, 4, 8, 16.
    pub den: u8,
}

impl TimeSig {
    pub const COMMON: TimeSig = TimeSig { num: 4, den: 4 };

    pub fn beat_ticks(self) -> Tick {
        PPQ * 4 / self.den as Tick
    }

    pub fn bar_ticks(self) -> Tick {
        self.beat_ticks() * self.num as Tick
    }

    pub fn is_valid(self) -> bool {
        self.num >= 1 && self.num <= 64 && matches!(self.den, 1 | 2 | 4 | 8 | 16 | 32)
    }
}

/// Time-signature changes, each at the start of a bar. There is always an entry at bar 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeterMap {
    /// `(bar index, signature)`, sorted, unique bars.
    points: Vec<(i64, TimeSig)>,
}

impl Default for MeterMap {
    fn default() -> Self {
        MeterMap { points: vec![(0, TimeSig::COMMON)] }
    }
}

impl MeterMap {
    pub fn points(&self) -> &[(i64, TimeSig)] {
        &self.points
    }

    pub fn set(&mut self, bar: i64, sig: TimeSig) {
        let bar = bar.max(0);
        match self.points.binary_search_by_key(&bar, |p| p.0) {
            Ok(i) => self.points[i].1 = sig,
            Err(i) => self.points.insert(i, (bar, sig)),
        }
    }

    pub fn remove(&mut self, bar: i64) -> bool {
        if bar <= 0 {
            return false;
        }
        match self.points.binary_search_by_key(&bar, |p| p.0) {
            Ok(i) => {
                self.points.remove(i);
                true
            }
            Err(_) => false,
        }
    }

    /// Tick at which bar `bar` (0-based) starts.
    pub fn bar_start(&self, bar: i64) -> Tick {
        let mut tick = 0;
        for (i, &(at, sig)) in self.points.iter().enumerate() {
            let end = match self.points.get(i + 1) {
                Some(&(next, _)) if next < bar => next,
                _ => bar,
            };
            tick += (end - at) * sig.bar_ticks();
            if end == bar {
                break;
            }
        }
        tick
    }

    /// `(bar index, tick of that bar's start, signature in force)` for the bar containing `tick`.
    pub fn bar_at(&self, tick: Tick) -> (i64, Tick, TimeSig) {
        let mut start = 0;
        for (i, &(at, sig)) in self.points.iter().enumerate() {
            let len = sig.bar_ticks();
            if let Some(&(next, _)) = self.points.get(i + 1) {
                let end = start + (next - at) * len;
                if tick >= end {
                    start = end;
                    continue;
                }
            }
            let bars = (tick - start).div_euclid(len);
            return (at + bars, start + bars * len, sig);
        }
        unreachable!("meter map is never empty")
    }

    pub fn sig_at(&self, tick: Tick) -> TimeSig {
        self.bar_at(tick).2
    }

    /// Start of the first bar at or after `tick`.
    pub fn next_bar_start(&self, tick: Tick) -> Tick {
        let (bar, start, _) = self.bar_at(tick);
        if start == tick { start } else { self.bar_start(bar + 1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempo_conversions_invert() {
        let mut t = TempoMap::default();
        t.set(PPQ * 4, 60.0);
        t.set(PPQ * 8, 180.0);
        assert_eq!(t.tick_to_secs(PPQ * 4), 2.0);
        assert_eq!(t.tick_to_secs(PPQ * 8), 6.0);
        assert!((t.tick_to_secs(PPQ * 11) - 7.0).abs() < 1e-12);
        for tick in [0, 1, 959, 3840, 5000, 7680, 100_000] {
            let back = t.secs_to_tick(t.tick_to_secs(tick));
            assert!((back - tick as f64).abs() < 1e-6, "{tick} -> {back}");
        }
        assert_eq!(t.bpm_at(PPQ * 4 - 1), 120.0);
        assert_eq!(t.bpm_at(PPQ * 4), 60.0);
    }

    #[test]
    fn bars_follow_meter_changes() {
        let mut m = MeterMap::default();
        m.set(2, TimeSig { num: 3, den: 4 });
        m.set(4, TimeSig { num: 6, den: 8 });
        assert_eq!(m.bar_start(2), 7680);
        assert_eq!(m.bar_start(3), 7680 + 2880);
        assert_eq!(m.bar_start(5), 7680 + 5760 + 2880);
        for bar in 0..10 {
            let s = m.bar_start(bar);
            assert_eq!(m.bar_at(s).0, bar);
            assert_eq!(m.bar_at(s).1, s);
            assert_eq!(m.bar_at(s + 100).0, bar);
            assert_eq!(m.next_bar_start(s), s);
            assert_eq!(m.next_bar_start(s + 1), m.bar_start(bar + 1));
        }
    }
}
