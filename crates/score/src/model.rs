//! Composition → Tracks → Segments → Notes.
//!
//! Snapshots share structure: a `Composition` clone copies only a few `Arc`s, and an
//! edit copies just the track and segment it touches.

use crate::effect::{Effect, EffectKind};
use crate::time::{MeterMap, Swing, TempoMap, Tick};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// Identity of a track, segment or note. `Id::NEW` asks the command that inserts the
/// object to assign a fresh one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Id(pub u64);

impl Id {
    pub const NEW: Id = Id(0);
}

/// How a pitch is written: C♯ and D♭ are the same key but different spellings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Spelling {
    /// 0 = C … 6 = B.
    pub step: u8,
    /// Semitones of alteration, -2 (double flat) to 2 (double sharp).
    pub alter: i8,
}

impl Spelling {
    /// A neutral spelling for a MIDI key: C C♯ D E♭ E F F♯ G A♭ A B♭ B.
    pub fn default_for(pitch: u8) -> Spelling {
        const TABLE: [(u8, i8); 12] = [
            (0, 0), (0, 1), (1, 0), (2, -1), (2, 0), (3, 0),
            (3, 1), (4, 0), (5, -1), (5, 0), (6, -1), (6, 0),
        ];
        let (step, alter) = TABLE[(pitch % 12) as usize];
        Spelling { step, alter }
    }

    /// Pitch class (0–11) this spelling denotes.
    pub fn pitch_class(self) -> u8 {
        const NATURAL: [i8; 7] = [0, 2, 4, 5, 7, 9, 11];
        (NATURAL[self.step as usize % 7] + self.alter).rem_euclid(12) as u8
    }

    /// Octave number (middle C = C4) of `pitch` when written with this spelling.
    pub fn octave(self, pitch: u8) -> i8 {
        const NATURAL: [i16; 7] = [0, 2, 4, 5, 7, 9, 11];
        let natural = pitch as i16 - self.alter as i16 - NATURAL[self.step as usize % 7];
        (natural.div_euclid(12) - 1) as i8
    }

    pub fn name(self) -> String {
        let letter = ['C', 'D', 'E', 'F', 'G', 'A', 'B'][self.step as usize % 7];
        let acc = match self.alter {
            -2 => "𝄫",
            -1 => "♭",
            1 => "♯",
            2 => "𝄪",
            _ => "",
        };
        format!("{letter}{acc}")
    }
}

/// A note. Times are relative to the start of its segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: Id,
    /// Performed start and duration: what is played.
    pub start: Tick,
    pub dur: Tick,
    /// MIDI key, 0–127.
    pub pitch: u8,
    /// MIDI velocity, 1–127.
    pub vel: u8,
    /// Notated start and duration: what is written on the staff.
    pub n_start: Tick,
    pub n_dur: Tick,
    pub spelling: Spelling,
}

impl Note {
    /// A note whose notated time equals its performed time, with the default spelling.
    pub fn new(start: Tick, dur: Tick, pitch: u8, vel: u8) -> Note {
        Note {
            id: Id::NEW,
            start,
            dur,
            pitch,
            vel,
            n_start: start,
            n_dur: dur,
            spelling: Spelling::default_for(pitch),
        }
    }

    pub fn end(&self) -> Tick {
        self.start + self.dur
    }

    /// Move in time and pitch, keeping notated time alongside and respelling if the
    /// pitch changed.
    pub fn shifted(mut self, dt: Tick, semitones: i32) -> Note {
        self.start += dt;
        self.n_start += dt;
        if semitones != 0 {
            self.pitch = (self.pitch as i32 + semitones).clamp(0, 127) as u8;
            self.spelling = Spelling::default_for(self.pitch);
        }
        self
    }

    pub(crate) fn sort_key(&self) -> (Tick, u8, Id) {
        (self.start, self.pitch, self.id)
    }

    pub(crate) fn sanitize(&mut self) {
        self.dur = self.dur.max(1);
        self.n_dur = self.n_dur.max(1);
        self.pitch = self.pitch.min(127);
        self.vel = self.vel.clamp(1, 127);
        if self.spelling.pitch_class() != self.pitch % 12 || self.spelling.step > 6 {
            self.spelling = Spelling::default_for(self.pitch);
        }
    }
}

/// Recorded or imported sound in a segment. It plays at its own speed from the start
/// of each pass, whatever the tempo, and is cut where the pass ends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioClip {
    /// File name in the project's `audio` folder.
    pub file: String,
    /// Seconds into the file at which the segment starts.
    #[serde(default)]
    pub offset: f64,
}

impl AudioClip {
    pub fn new(file: impl Into<String>) -> AudioClip {
        AudioClip { file: file.into(), offset: 0.0 }
    }
}

fn is_zero(ticks: &Tick) -> bool {
    *ticks == 0
}

/// How loud a fade is `t` of the way from silence (0) to full (1): a quarter of a
/// sine wave, which keeps the power even where one sound fades into another.
pub fn fade_curve(t: f32) -> f32 {
    (t.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2).sin()
}

/// A stretch of notes or recorded sound on a track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub id: Id,
    pub name: String,
    /// Position on the track.
    pub start: Tick,
    /// Length of one pass. Notes starting at or after this are not played.
    pub len: Tick,
    /// Extra passes played straight after the first.
    pub repeats: u32,
    /// Segments with the same link are one piece of music in several places: their
    /// notes and length change together.
    #[serde(default)]
    pub link: Option<Id>,
    /// Cut loose from the form: it is not moved, copied over, repeated or measured
    /// by the sections of the piece, whatever its label.
    #[serde(default)]
    pub free: bool,
    /// Recorded sound, on an audio track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioClip>,
    /// How long recorded sound takes to come up from silence at the start of the
    /// segment, and to die away to silence at its end (the end of its last pass).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fade_in: Tick,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fade_out: Tick,
    /// Sorted by `(start, pitch, id)`.
    pub(crate) notes: Arc<Vec<Note>>,
}

impl Segment {
    pub fn new(name: impl Into<String>, start: Tick, len: Tick) -> Segment {
        Segment {
            id: Id::NEW,
            name: name.into(),
            start,
            len: len.max(1),
            repeats: 0,
            link: None,
            free: false,
            audio: None,
            fade_in: 0,
            fade_out: 0,
            notes: Arc::new(Vec::new()),
        }
    }

    pub fn with_audio(mut self, audio: AudioClip) -> Segment {
        self.audio = Some(audio);
        self
    }

    /// Build a segment with notes. Ids are assigned when the segment is added.
    pub fn with_notes(mut self, mut notes: Vec<Note>) -> Segment {
        for n in &mut notes {
            n.sanitize();
        }
        notes.sort_by_key(Note::sort_key);
        self.notes = Arc::new(notes);
        self
    }

    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    pub fn note(&self, id: Id) -> Option<&Note> {
        self.notes.iter().find(|n| n.id == id)
    }

    /// End on the track, including repeats.
    pub fn end(&self) -> Tick {
        self.start + self.len * (self.repeats as Tick + 1)
    }

    /// Length on the track, all passes together.
    pub fn span(&self) -> Tick {
        self.len * (self.repeats as Tick + 1)
    }

    /// The fades in and out, neither longer than the segment.
    pub fn fades(&self) -> (Tick, Tick) {
        (self.fade_in.clamp(0, self.span()), self.fade_out.clamp(0, self.span()))
    }

    /// How loud the fades leave the sound `at` ticks after the segment's start.
    pub fn fade_gain(&self, at: Tick) -> f32 {
        let (fade_in, fade_out) = self.fades();
        let mut gain = 1.0;
        if at < fade_in {
            gain *= fade_curve(at as f32 / fade_in as f32);
        }
        if at > self.span() - fade_out {
            gain *= fade_curve((self.span() - at) as f32 / fade_out as f32);
        }
        gain
    }

    pub(crate) fn notes_mut(&mut self) -> &mut Vec<Note> {
        Arc::make_mut(&mut self.notes)
    }

    pub(crate) fn sort(&mut self) {
        self.notes_mut().sort_by_key(Note::sort_key);
    }
}

/// What makes a track sound.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Instrument {
    #[default]
    None,
    /// An audio track: its segments hold recorded or imported sound.
    Audio,
    SoundFont {
        /// `None` uses the application's default SoundFont.
        path: Option<PathBuf>,
        /// 0–127 melodic banks, 128 percussion.
        bank: u8,
        program: u8,
    },
    /// A plugin instrument. Its settings are kept by the plugin, not in the score.
    Plugin(PluginRef),
}

/// Which plugin, by what it is. Where it was last found is only a hint: the class
/// id is what names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PluginRef {
    /// The plugin's class id, as 32 hex digits.
    pub uid: String,
    pub name: String,
    /// The bundle it was loaded from when it was chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

impl Instrument {
    pub fn general_midi(program: u8) -> Instrument {
        Instrument::SoundFont { path: None, bank: 0, program }
    }

    pub fn drums() -> Instrument {
        Instrument::SoundFont { path: None, bank: 128, program: 0 }
    }
}

/// A copy of a drum sound at another pitch: notes on `key` play the sound of the
/// key `sound`, `tune` semitones away from where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tuned {
    pub key: u8,
    pub sound: u8,
    pub tune: i8,
}

impl Tuned {
    /// Furthest a sound can be tuned, in semitones either way.
    pub const RANGE: i8 = 36;
}

/// Which sides of a track's recorded sound are heard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Channels {
    /// Each side as it was recorded.
    #[default]
    Stereo,
    /// Both sides mixed, on both sides.
    Mono,
    /// The left side on both sides.
    Left,
    /// The right side on both sides.
    Right,
}

impl Channels {
    pub const ALL: [Channels; 4] = [Channels::Stereo, Channels::Mono, Channels::Left, Channels::Right];

    pub fn is_stereo(&self) -> bool {
        *self == Channels::Stereo
    }

    /// How much of the recorded left and right sides goes to each side of the track.
    pub fn gains(self) -> (f32, f32) {
        match self {
            Channels::Stereo | Channels::Left => (1.0, 0.0),
            Channels::Mono => (0.5, 0.5),
            Channels::Right => (0.0, 1.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: Id,
    pub name: String,
    pub instrument: Instrument,
    /// Linear gain.
    pub gain: f32,
    /// -1 (left) to 1 (right).
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    /// How the track's notes are swung when played.
    #[serde(default, skip_serializing_if = "Swing::is_straight")]
    pub swing: Swing,
    /// Which sides of the recorded sound of an audio track are heard.
    #[serde(default, skip_serializing_if = "Channels::is_stereo")]
    pub channels: Channels,
    /// Effects after the instrument, in order.
    #[serde(default)]
    pub(crate) effects: Vec<Effect>,
    /// Keys that play another key's sound at a pitch of their own, sorted by key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tuned: Vec<Tuned>,
    pub(crate) segments: Vec<Arc<Segment>>,
}

impl Track {
    pub fn new(name: impl Into<String>, instrument: Instrument) -> Track {
        Track {
            id: Id::NEW,
            name: name.into(),
            instrument,
            gain: 1.0,
            pan: 0.0,
            mute: false,
            solo: false,
            swing: Swing::default(),
            channels: Channels::default(),
            effects: Vec::new(),
            tuned: Vec::new(),
            segments: Vec::new(),
        }
    }

    pub fn with_segment(mut self, segment: Segment) -> Track {
        self.segments.push(Arc::new(segment));
        self
    }

    pub fn segments(&self) -> &[Arc<Segment>] {
        &self.segments
    }

    pub fn effects(&self) -> &[Effect] {
        &self.effects
    }

    pub fn tuned(&self) -> &[Tuned] {
        &self.tuned
    }

    /// The key whose sound a key plays, and how far from its own pitch.
    pub fn sound_of(&self, key: u8) -> (u8, i8) {
        self.tuned.iter().find(|t| t.key == key).map_or((key, 0), |t| (t.sound, t.tune))
    }
}

/// A named stretch of the piece's form: an intro, a verse, a chorus. Sections follow
/// one another from the first bar, and ones with the same name are repeats of each other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: Id,
    pub name: String,
    /// Length in bars, all passes together.
    pub bars: u32,
    /// How many times the section's music is played through.
    #[serde(default = "once")]
    pub times: u32,
}

fn once() -> u32 {
    1
}

impl Section {
    pub fn new(name: impl Into<String>, bars: u32) -> Section {
        Section { id: Id::NEW, name: name.into(), bars, times: 1 }
    }
}

/// A section with the ticks it covers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span<'a> {
    pub section: &'a Section,
    pub start: Tick,
    pub end: Tick,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Composition {
    pub(crate) tracks: Vec<Arc<Track>>,
    pub(crate) tempo: Arc<TempoMap>,
    pub(crate) meter: Arc<MeterMap>,
    /// The form of the piece, in order from bar one.
    #[serde(default)]
    pub(crate) sections: Arc<Vec<Section>>,
    /// Linear gain on the mix of all tracks.
    #[serde(default = "unity")]
    pub(crate) master: f32,
    pub(crate) next_id: u64,
}

fn unity() -> f32 {
    1.0
}

impl Default for Composition {
    fn default() -> Self {
        Composition {
            tracks: Vec::new(),
            tempo: Arc::new(TempoMap::default()),
            meter: Arc::new(MeterMap::default()),
            sections: Arc::new(Vec::new()),
            master: 1.0,
            next_id: 1,
        }
    }
}

impl Composition {
    pub fn tracks(&self) -> &[Arc<Track>] {
        &self.tracks
    }

    pub fn tempo(&self) -> &TempoMap {
        &self.tempo
    }

    pub fn meter(&self) -> &MeterMap {
        &self.meter
    }

    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// The sections with their places on the timeline.
    pub fn section_spans(&self) -> Vec<Span<'_>> {
        let mut bar = 0i64;
        self.sections
            .iter()
            .map(|section| {
                let start = self.meter.bar_start(bar);
                bar += section.bars as i64;
                Span { section, start, end: self.meter.bar_start(bar) }
            })
            .collect()
    }

    /// The section a tick falls in.
    pub fn section_at(&self, tick: Tick) -> Option<Span<'_>> {
        self.section_spans().into_iter().find(|s| (s.start..s.end).contains(&tick))
    }

    pub fn master(&self) -> f32 {
        self.master
    }

    pub fn track(&self, id: Id) -> Option<&Arc<Track>> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub fn track_index(&self, id: Id) -> Option<usize> {
        self.tracks.iter().position(|t| t.id == id)
    }

    /// `(track index, segment index)` of a segment.
    pub fn locate_segment(&self, id: Id) -> Option<(usize, usize)> {
        self.tracks.iter().enumerate().find_map(|(ti, t)| {
            t.segments.iter().position(|s| s.id == id).map(|si| (ti, si))
        })
    }

    pub fn segment(&self, id: Id) -> Option<&Arc<Segment>> {
        self.locate_segment(id).map(|(ti, si)| &self.tracks[ti].segments[si])
    }

    /// Tick at which the piece ends: the end of the last segment or of the form,
    /// whichever is later.
    pub fn end(&self) -> Tick {
        let form = self.meter.bar_start(self.sections.iter().map(|s| s.bars as i64).sum());
        self.tracks.iter().flat_map(|t| t.segments.iter()).map(|s| s.end()).max().unwrap_or(0).max(form)
    }

    /// Every audio file the piece uses, once each.
    pub fn audio_files(&self) -> Vec<&str> {
        let mut files: Vec<&str> =
            self.tracks.iter().flat_map(|t| t.segments.iter()).filter_map(|s| s.audio.as_ref()).map(|a| a.file.as_str()).collect();
        files.sort_unstable();
        files.dedup();
        files
    }

    pub fn note_count(&self) -> usize {
        self.tracks.iter().flat_map(|t| t.segments.iter()).map(|s| s.notes.len()).sum()
    }

    pub(crate) fn fresh_id(&mut self) -> Id {
        let id = Id(self.next_id);
        self.next_id += 1;
        id
    }

    /// Give ids to a segment and its notes where they are `Id::NEW`.
    pub(crate) fn adopt_segment(&mut self, seg: &mut Segment) {
        if seg.id == Id::NEW {
            seg.id = self.fresh_id();
        }
        if seg.notes.iter().any(|n| n.id == Id::NEW) {
            for n in seg.notes_mut() {
                if n.id == Id::NEW {
                    n.id = self.fresh_id();
                }
            }
            seg.sort();
        }
    }

    /// The segments linked with this one, itself excluded.
    pub fn linked(&self, segment: Id) -> Vec<&Arc<Segment>> {
        let Some(link) = self.segment(segment).and_then(|s| s.link) else { return Vec::new() };
        self.tracks.iter().flat_map(|t| t.segments.iter()).filter(|s| s.link == Some(link) && s.id != segment).collect()
    }

    /// Give a segment's notes and length to everything linked with it.
    pub(crate) fn spread_link(&mut self, segment: Id) {
        let Some(source) = self.segment(segment).filter(|s| s.link.is_some()).cloned() else { return };
        for track in &mut self.tracks {
            let stale = |s: &Arc<Segment>| {
                s.link == source.link && s.id != source.id && (!Arc::ptr_eq(&s.notes, &source.notes) || s.len != source.len || s.audio != source.audio)
            };
            if track.segments.iter().any(stale) {
                for seg in Arc::make_mut(track).segments.iter_mut().filter(|s| stale(s)) {
                    let seg = Arc::make_mut(seg);
                    // The same list, shared: linked segments also share note ids.
                    seg.notes = source.notes.clone();
                    seg.audio = source.audio.clone();
                    seg.len = source.len;
                }
            }
        }
    }

    /// Make sure `next_id` is above every id in use (after loading a file).
    pub fn repair_ids(&mut self) {
        let mut max = 0;
        if !self.master.is_finite() {
            self.master = 1.0;
        }
        max = self.sections.iter().fold(max, |m, s| m.max(s.id.0));
        for t in &mut self.tracks {
            let bad = |s: &Arc<Segment>| s.audio.as_ref().is_some_and(|a| !a.offset.is_finite() || a.offset < 0.0);
            if t.segments.iter().any(bad) {
                for s in Arc::make_mut(t).segments.iter_mut().filter(|s| bad(s)) {
                    Arc::make_mut(s).audio.as_mut().unwrap().offset = 0.0;
                }
            }
            if t.effects.iter().any(|e| e.params.len() != e.kind.params().len() || e.plugin.is_some() != (e.kind == EffectKind::Plugin)) {
                Arc::make_mut(t).effects.iter_mut().for_each(Effect::sanitize);
            }
            max = t.effects.iter().fold(max, |m, e| m.max(e.id.0));
            max = max.max(t.id.0);
            for s in &t.segments {
                max = max.max(s.id.0);
                max = s.notes.iter().fold(max, |m, n| m.max(n.id.0));
            }
        }
        self.next_id = self.next_id.max(max + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spelling_matches_pitch() {
        for p in 0..=127u8 {
            let s = Spelling::default_for(p);
            assert_eq!(s.pitch_class(), p % 12);
        }
        assert_eq!(Spelling::default_for(60).octave(60), 4);
        // B♯3 sounds as middle C; C♭4 sounds as B3.
        assert_eq!(Spelling { step: 6, alter: 1 }.octave(60), 3);
        assert_eq!(Spelling { step: 0, alter: -1 }.octave(59), 4);
        assert_eq!(Spelling::default_for(61).name(), "C♯");
    }
}
