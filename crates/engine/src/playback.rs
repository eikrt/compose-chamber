use crate::clips::{AudioData, AudioPool};
use crate::processor::Transport;
use cc_score::{Channels, Composition, PPQ, Tick, fade_curve};
use std::sync::Arc;

/// One scheduled MIDI message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayEvent {
    /// Frame from the start of the composition.
    pub frame: u64,
    /// Index into the graph's tracks.
    pub track: u16,
    pub msg: [u8; 3],
}

/// A stretch of recorded sound on a track.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayClip {
    /// Index into the graph's tracks.
    pub track: u16,
    /// Frames of the composition between which it sounds.
    pub start: u64,
    pub end: u64,
    /// Frame of `audio` heard at `start`.
    pub offset: u64,
    /// At the engine's sample rate.
    pub audio: Arc<AudioData>,
    /// Which sides of it are heard.
    pub channels: Channels,
    /// Frames of the composition between which it comes up from silence, and
    /// between which it dies away. Empty where there is no fade.
    pub fade_in: (u64, u64),
    pub fade_out: (u64, u64),
}

impl PlayClip {
    /// Whether a fade touches the frames from `from` up to `to`.
    pub fn fades_between(&self, from: u64, to: u64) -> bool {
        let touches = |(a, b): (u64, u64)| b > a && a < to && b > from;
        touches(self.fade_in) || touches(self.fade_out)
    }

    /// How loud the fades leave it at a frame of the composition.
    pub fn fade_gain(&self, frame: u64) -> f32 {
        let mut gain = 1.0;
        let (a, b) = self.fade_in;
        if frame < b && b > a {
            gain *= fade_curve(frame.saturating_sub(a) as f32 / (b - a) as f32);
        }
        let (a, b) = self.fade_out;
        if frame >= a && b > a {
            gain *= fade_curve(b.saturating_sub(frame) as f32 / (b - a) as f32);
        }
        gain
    }
}

/// A metronome beat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Click {
    pub frame: u64,
    /// First beat of a bar.
    pub accent: bool,
}

/// A tempo taking hold: from `frame`, which is `beat` quarter notes in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TempoPoint {
    pub frame: u64,
    pub beat: f64,
    pub bpm: f64,
}

/// A time signature taking hold at a bar line, `beat` quarter notes in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeterPoint {
    pub beat: f64,
    pub num: u8,
    pub den: u8,
}

/// Bars of metronome beats laid out after the end of the piece, for recording past it.
const CLICK_BARS_AFTER_END: i64 = 64;

/// The score flattened for the audio thread: time-sorted, in frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playback {
    pub events: Vec<PlayEvent>,
    /// Recorded sound, in no particular order.
    pub clips: Vec<PlayClip>,
    /// Every beat of the metre, running on past the end of the composition.
    pub clicks: Vec<Click>,
    /// Frame at which the composition ends.
    pub length: u64,
    /// The tempo changes, in order.
    pub tempo: Vec<TempoPoint>,
    /// The changes of time signature, in order.
    pub meter: Vec<MeterPoint>,
}

pub fn tick_to_frame(comp: &Composition, tick: Tick, sample_rate: u32) -> u64 {
    (comp.tempo().tick_to_secs(tick.max(0)) * sample_rate as f64).round() as u64
}

pub fn frame_to_tick(comp: &Composition, frame: u64, sample_rate: u32) -> f64 {
    comp.tempo().secs_to_tick(frame as f64 / sample_rate as f64)
}

impl Playback {
    /// Compile a snapshot. Repeats are unrolled, notes are cut at the end of their
    /// segment and swung as their track says, and at equal frames note-offs come
    /// before note-ons.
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
                        let swung = |tick| track.swing.at(comp.meter(), tick);
                        let on = tick_to_frame(comp, swung(base + n.start), sample_rate);
                        let off = tick_to_frame(comp, swung(base + n.end().min(seg.len)), sample_rate);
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
        let beat = |tick: Tick| tick as f64 / PPQ as f64;
        let tempo = comp
            .tempo()
            .points()
            .iter()
            .map(|(tick, bpm)| TempoPoint { frame: tick_to_frame(comp, *tick, sample_rate), beat: beat(*tick), bpm: *bpm })
            .collect();
        let meter = meter.points().iter().map(|(bar, sig)| MeterPoint { beat: beat(meter.bar_start(*bar)), num: sig.num, den: sig.den }).collect();
        Playback { events, clips: Vec::new(), clicks, length, tempo, meter }
    }

    /// Where the music is at a frame.
    pub fn transport(&self, frame: u64, playing: bool, sample_rate: u32) -> Transport {
        let mut out = Transport { playing, frame, ..Transport::default() };
        let at = self.tempo.partition_point(|p| p.frame <= frame);
        let Some(tempo) = self.tempo.get(at.saturating_sub(1)) else {
            out.beats = frame as f64 / sample_rate.max(1) as f64 * out.tempo / 60.0;
            out.bar_beats = (out.beats / 4.0).floor() * 4.0;
            return out;
        };
        out.tempo = tempo.bpm;
        out.beats = tempo.beat + frame.saturating_sub(tempo.frame) as f64 / sample_rate.max(1) as f64 * tempo.bpm / 60.0;
        let at = self.meter.partition_point(|p| p.beat <= out.beats);
        let (start, num, den) = self.meter.get(at.saturating_sub(1)).map_or((0.0, 4, 4), |m| (m.beat, m.num, m.den));
        let bar = num as f64 * 4.0 / den.max(1) as f64;
        out.time_sig = (num, den);
        out.bar_beats = if bar > 0.0 { start + ((out.beats - start) / bar).floor() * bar } else { start };
        out
    }

    /// Compile a snapshot together with its recorded sound. Returns the audio files
    /// the pool does not have; their segments stay silent.
    pub fn compile_with_audio(comp: &Composition, sample_rate: u32, pool: &mut AudioPool) -> (Playback, Vec<String>) {
        let mut playback = Playback::compile(comp, sample_rate);
        let mut missing = Vec::new();
        for (ti, track) in comp.tracks().iter().enumerate() {
            let Ok(ti) = u16::try_from(ti) else { break };
            for seg in track.segments() {
                let Some(clip) = &seg.audio else { continue };
                let Some(audio) = pool.at_rate(&clip.file, sample_rate) else {
                    if !missing.contains(&clip.file) {
                        missing.push(clip.file.clone());
                    }
                    continue;
                };
                let offset = (clip.offset.max(0.0) * sample_rate as f64).round() as u64;
                let frames = (audio.frames() as u64).saturating_sub(offset);
                let (fade_in, fade_out) = seg.fades();
                let at = |tick: Tick| tick_to_frame(comp, tick, sample_rate);
                let fade_in = (at(seg.start), at(seg.start + fade_in));
                let fade_out = (at(seg.end() - fade_out), at(seg.end()));
                for pass in 0..=seg.repeats as Tick {
                    let base = seg.start + pass * seg.len;
                    if base + seg.len <= 0 || frames == 0 {
                        continue;
                    }
                    // A pass that begins before the piece does is heard from tick 0 on.
                    let lead = if base < 0 { tick_to_frame(comp, -base, sample_rate) } else { 0 };
                    let start = tick_to_frame(comp, base, sample_rate);
                    let end = tick_to_frame(comp, base + seg.len, sample_rate).min(start + frames.saturating_sub(lead));
                    if end > start {
                        playback.clips.push(PlayClip { track: ti, start, end, offset: offset + lead, audio: audio.clone(), channels: track.channels, fade_in, fade_out });
                    }
                }
            }
        }
        (playback, missing)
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

    #[test]
    fn a_swung_track_plays_its_off_beats_late() {
        let seg = Segment::new("s", 0, 960).with_notes((0..4).map(|i| Note::new(i * 240, 240, 42, 100)).collect());
        let track = Track::new("t", Instrument::drums()).with_segment(seg);
        let c = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
        let id = c.tracks()[0].id;
        let c = Command::SetSwing { track: id, swing: Swing { grid: 240, amount: 2.0 / 3.0 } }.apply(&c).unwrap();
        // 120 bpm, 48 kHz: a sixteenth is 6000 frames, a swung pair 8000 + 4000.
        let ons: Vec<u64> = Playback::compile(&c, 48000).events.iter().filter(|e| e.msg[0] == 0x90).map(|e| e.frame).collect();
        assert_eq!(ons, vec![0, 8000, 12000, 20000]);
        // The notes themselves stay on the grid.
        assert_eq!(c.tracks()[0].segments()[0].notes()[1].start, 240);
    }
}
