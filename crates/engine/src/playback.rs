use cc_score::{Composition, Tick};

/// One scheduled MIDI message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayEvent {
    /// Frame from the start of the composition.
    pub frame: u64,
    /// Index into the graph's tracks.
    pub track: u16,
    pub msg: [u8; 3],
}

/// A metronome beat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Click {
    pub frame: u64,
    /// First beat of a bar.
    pub accent: bool,
}

/// Bars of metronome beats laid out after the end of the piece, for recording past it.
const CLICK_BARS_AFTER_END: i64 = 64;

/// The score flattened for the audio thread: time-sorted, in frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playback {
    pub events: Vec<PlayEvent>,
    /// Every beat of the metre, running on past the end of the composition.
    pub clicks: Vec<Click>,
    /// Frame at which the composition ends.
    pub length: u64,
}

pub fn tick_to_frame(comp: &Composition, tick: Tick, sample_rate: u32) -> u64 {
    (comp.tempo().tick_to_secs(tick.max(0)) * sample_rate as f64).round() as u64
}

pub fn frame_to_tick(comp: &Composition, frame: u64, sample_rate: u32) -> f64 {
    comp.tempo().secs_to_tick(frame as f64 / sample_rate as f64)
}

impl Playback {
    /// Compile a snapshot. Repeats are unrolled, notes are cut at the end of their
    /// segment, and at equal frames note-offs come before note-ons.
    pub fn compile(comp: &Composition, sample_rate: u32) -> Playback {
        let mut events = Vec::with_capacity(comp.note_count() * 2);
        for (ti, track) in comp.tracks().iter().enumerate() {
            let Ok(ti) = u16::try_from(ti) else { break };
            for seg in track.segments() {
                for pass in 0..=seg.repeats as Tick {
                    let base = seg.start + pass * seg.len;
                    for n in seg.notes() {
                        if n.start < 0 || n.start >= seg.len || base + n.start < 0 {
                            continue;
                        }
                        let on = tick_to_frame(comp, base + n.start, sample_rate);
                        let off = tick_to_frame(comp, base + n.end().min(seg.len), sample_rate);
                        events.push(PlayEvent { frame: on, track: ti, msg: [0x90, n.pitch, n.vel] });
                        events.push(PlayEvent {
                            frame: off.max(on + 1),
                            track: ti,
                            msg: [0x80, n.pitch, 0],
                        });
                    }
                }
            }
        }
        events.sort_by_key(|e| (e.frame, e.msg[0], e.track, e.msg[1]));
        let length = tick_to_frame(comp, comp.end(), sample_rate)
            .max(events.last().map_or(0, |e| e.frame));
        let meter = comp.meter();
        let last_bar = meter.bar_at(comp.end()).0 + CLICK_BARS_AFTER_END;
        let mut clicks = Vec::new();
        for bar in 0..=last_bar {
            let start = meter.bar_start(bar);
            let sig = meter.sig_at(start);
            for beat in 0..sig.num as Tick {
                let frame = tick_to_frame(comp, start + beat * sig.beat_ticks(), sample_rate);
                clicks.push(Click { frame, accent: beat == 0 });
            }
        }
        Playback { events, clicks, length }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::*;

    #[test]
    fn compiles_repeats_and_orders_offs_first() {
        let mut seg = Segment::new("s", 960, 1920).with_notes(vec![
            Note::new(0, 960, 60, 100),
            Note::new(960, 5000, 60, 90), // runs past the segment end: cut there
            Note::new(1920, 100, 72, 90), // starts at the end: not played
        ]);
        seg.repeats = 1;
        let c = Command::AddTrack {
            track: Track::new("t", Instrument::None).with_segment(seg),
            index: None,
        }
        .apply(&Composition::default())
        .unwrap();
        // 120 bpm, 48 kHz: one quarter = 24000 frames.
        let p = Playback::compile(&c, 48000);
        let got: Vec<(u64, u8)> = p.events.iter().map(|e| (e.frame, e.msg[0])).collect();
        assert_eq!(
            got,
            vec![
                (24000, 0x90),
                (48000, 0x80),
                (48000, 0x90),
                (72000, 0x80),
                (72000, 0x90),
                (96000, 0x80),
                (96000, 0x90),
                (120000, 0x80),
            ]
        );
        assert_eq!(p.length, 120000);
        assert_eq!(frame_to_tick(&c, 24000, 48000), 960.0);
    }
}
