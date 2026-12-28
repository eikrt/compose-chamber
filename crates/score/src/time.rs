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

/// A swung feel: of each pair of grid steps the first is stretched and the second
/// squeezed. It changes when notes are played, not where they are written.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Swing {
    /// The swung step in ticks: `PPQ / 2` swings eighths, `PPQ / 4` sixteenths.
    pub grid: Tick,
    /// Share of a pair taken by its first step: 0.5 is straight, 2/3 a triplet feel.
    pub amount: f32,
}

impl Default for Swing {
    fn default() -> Self {
        Swing { grid: PPQ / 4, amount: Swing::STRAIGHT }
    }
}

impl Swing {
    pub const STRAIGHT: f32 = 0.5;
    /// The hardest swing: the off-beat a quarter of a pair before the next beat.
    pub const MAX: f32 = 0.75;

    pub fn is_straight(&self) -> bool {
        self.grid < 1 || self.amount <= Swing::STRAIGHT
    }

    pub(crate) fn sanitize(&mut self) {
        self.grid = self.grid.max(1);
        self.amount = if self.amount.is_finite() { self.amount.clamp(Swing::STRAIGHT, Swing::MAX) } else { Swing::STRAIGHT };
    }

    /// Where a tick counted from the start of a bar is played. Time is bent evenly
    /// within each step, so notes off the grid keep their order.
    pub fn warp(&self, tick: Tick) -> Tick {
        if self.is_straight() {
            return tick;
        }
        let pair = 2 * self.grid;
        let (base, p) = (tick.div_euclid(pair) * pair, tick.rem_euclid(pair));
        let split = (self.amount.min(Swing::MAX) as f64 * pair as f64).round() as Tick;
        base + if p < self.grid { p * split / self.grid } else { split + (p - self.grid) * (pair - split) / self.grid }
    }

    /// Where a tick of the piece is played. Pairs are counted from the bar line; a
    /// step left over at the end of a bar is played straight.
    pub fn at(&self, meter: &MeterMap, tick: Tick) -> Tick {
        if self.is_straight() {
            return tick;
        }
        let (_, start, sig) = meter.bar_at(tick);
        let pair = 2 * self.grid;
        let rel = tick - start;
        if rel.div_euclid(pair) * pair + pair > sig.bar_ticks() {
            return tick;
        }
        start + self.warp(rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swing_delays_the_off_beat_and_keeps_the_beat() {
        let s = Swing { grid: 240, amount: 2.0 / 3.0 };
        assert_eq!([0, 240, 480, 720, 960].map(|t| s.warp(t)), [0, 320, 480, 800, 960]);
        // Between steps time is bent evenly, and never runs backwards.
        assert_eq!(s.warp(120), 160);
        assert_eq!(s.warp(360), 400);
        assert!((0..2000).all(|t| s.warp(t) <= s.warp(t + 1)));
        assert_eq!(Swing::default().warp(240), 240);
    }

    #[test]
    fn swing_counts_from_the_bar_line() {
        let mut m = MeterMap::default();
        m.set(0, TimeSig { num: 3, den: 8 });
        let s = Swing { grid: 480, amount: 0.75 };
        // A 3/8 bar holds one pair of eighths and a step left over.
        assert_eq!(s.at(&m, 480), 720);
        assert_eq!(s.at(&m, 960), 960);
        assert_eq!(s.at(&m, 1200), 1200);
        assert_eq!(s.at(&m, 1440), 1440);
        assert_eq!(s.at(&m, 1440 + 480), 1440 + 720);
    }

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
