use crate::playback::Playback;
use crate::processor::{Processor, TimedEvent};
use cc_score::Channels;
use rtrb::{Consumer, Producer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Largest block handed to a processor.
pub const MAX_BLOCK: usize = 512;
/// Events a track can take per block. Any excess is delivered in the next block.
const EVENT_CAP: usize = 2048;
/// Most notes from the playback list tracked as sounding at once.
const SOUNDING_CAP: usize = 512;
const CLICK_LEVEL: f32 = 0.4;
const CLICK_FLOOR: f32 = 0.0004;

/// An effect in a track's chain.
pub struct Slot {
    pub processor: Box<dyn Processor>,
    /// Skipped while set.
    pub bypass: bool,
}

/// Holds a track back by a fixed number of frames, to line it up with tracks whose
/// processors are late.
#[derive(Default)]
struct Delay {
    left: Vec<f32>,
    right: Vec<f32>,
    at: usize,
}

impl Delay {
    fn new(frames: usize) -> Delay {
        Delay { left: vec![0.0; frames], right: vec![0.0; frames], at: 0 }
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if self.left.is_empty() {
            return;
        }
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            std::mem::swap(l, &mut self.left[self.at]);
            std::mem::swap(r, &mut self.right[self.at]);
            self.at = (self.at + 1) % self.left.len();
        }
    }

    fn clear(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
    }
}

pub struct TrackNode {
    pub instrument: Option<Box<dyn Processor>>,
    pub effects: Vec<Slot>,
    delay: Delay,
    gain_l: f32,
    gain_r: f32,
    mute: bool,
    events: Vec<TimedEvent>,
}

fn pan_gains(gain: f32, pan: f32) -> (f32, f32) {
    // Constant power, unity at centre.
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    (gain * angle.cos() * std::f32::consts::SQRT_2, gain * angle.sin() * std::f32::consts::SQRT_2)
}

impl TrackNode {
    pub fn new(instrument: Option<Box<dyn Processor>>, gain: f32, pan: f32, mute: bool) -> Self {
        let (gain_l, gain_r) = pan_gains(gain, pan);
        TrackNode {
            instrument,
            effects: Vec::new(),
            delay: Delay::default(),
            gain_l,
            gain_r,
            mute,
            events: Vec::with_capacity(EVENT_CAP),
        }
    }

    /// Frames by which the track's sound comes out late: what its instrument and
    /// the effects that are switched on report.
    fn latency(&self) -> u32 {
        let effects = self.effects.iter().filter(|s| !s.bypass).map(|s| s.processor.latency());
        self.instrument.iter().map(|p| p.latency()).chain(effects).fold(0, u32::saturating_add)
    }
}

/// Everything that makes sound, one node per track in composition order.
pub struct Graph {
    pub tracks: Vec<TrackNode>,
    /// Peak level per track since last read, as `f32` bits.
    pub meters: Arc<[AtomicU32]>,
    /// Frames by which the whole mix is late: the latency of the latest track, which
    /// the others are held back to meet.
    pub latency: u32,
}

/// The longest a track is held back for another (at 48 kHz, ten seconds).
const MAX_LATENCY: u32 = 480_000;

impl Graph {
    /// The tracks' effect chains must be in place: this is where the tracks are
    /// lined up with the latest of them.
    pub fn new(mut tracks: Vec<TrackNode>) -> Graph {
        let meters = tracks.iter().map(|_| AtomicU32::new(0)).collect();
        let latency = tracks.iter().map(TrackNode::latency).max().unwrap_or(0).min(MAX_LATENCY);
        for t in &mut tracks {
            t.delay = Delay::new((latency - t.latency().min(latency)) as usize);
        }
        Graph { tracks, meters, latency }
    }

    pub fn empty() -> Graph {
        Graph::new(Vec::new())
    }
}

/// Requests to the audio thread.
pub enum Msg {
    Play,
    /// Stop where we are.
    Pause,
    Seek(u64),
    /// Loop between two frames, or `None` to play straight through.
    SetLoop(Option<(u64, u64)>),
    SetPlayback(Box<Playback>),
    SetGraph(Box<Graph>),
    SetMix { track: usize, gain: f32, pan: f32, mute: bool },
    SetMaster(f32),
    /// Replace a track's effect chain.
    SetEffects { track: usize, effects: Vec<Slot> },
    /// Change one setting of the effect at position `effect` in a track's chain.
    SetParam { track: usize, effect: usize, index: usize, value: f32 },
    SetBypass { track: usize, effect: usize, on: bool },
    /// A live message (keyboard, note audition) for a track's instrument.
    Midi { track: usize, msg: [u8; 3] },
    /// Keep rolling past the end of the composition (for recording).
    SetStopAtEnd(bool),
    /// Sound the beats of the metre while playing.
    SetMetronome(bool),
    /// Click `beats` times, `beat_frames` apart, then start playing.
    CountIn { beats: u32, beat_frames: u32 },
}

/// Things the audio thread hands back to be freed elsewhere.
pub enum Garbage {
    Playback(Box<Playback>),
    Graph(Box<Graph>),
    Effects(Vec<Slot>),
}

/// State the audio thread publishes.
#[derive(Default)]
pub struct Shared {
    pub position: AtomicU64,
    pub playing: AtomicBool,
    /// Counting in before playback starts.
    pub counting: AtomicBool,
    /// Master peak (left, right) since last read, as `f32` bits.
    pub peak: [AtomicU32; 2],
}

/// Read a peak meter and reset it.
pub fn take_peak(meter: &AtomicU32) -> f32 {
    f32::from_bits(meter.swap(0, Ordering::Relaxed))
}

fn raise_peak(meter: &AtomicU32, value: f32) {
    if value > f32::from_bits(meter.load(Ordering::Relaxed)) {
        meter.store(value.to_bits(), Ordering::Relaxed);
    }
}

fn peak_of(buf: &[f32]) -> f32 {
    buf.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

pub struct Engine {
    sample_rate: u32,
    graph: Box<Graph>,
    playback: Box<Playback>,
    next: usize,
    /// Notes started from the playback list and not yet ended: (track, pitch).
    /// Never grows past `SOUNDING_CAP`; `sounding_lost` is set if it would.
    sounding: Vec<(u16, u8)>,
    sounding_lost: bool,
    metronome: bool,
    /// A count-in under way: (frames done, frames per beat, frames in all).
    count_in: Option<(u64, u64, u64)>,
    next_click: usize,
    /// The click being sounded: oscillator phase, phase step and falling level.
    click: (f32, f32, f32),
    click_decay: f32,
    position: u64,
    playing: bool,
    stop_at_end: bool,
    looping: Option<(u64, u64)>,
    master: f32,
    shared: Arc<Shared>,
    queues: Option<(Consumer<Msg>, Producer<Garbage>)>,
    l: Vec<f32>,
    r: Vec<f32>,
    tl: Vec<f32>,
    tr: Vec<f32>,
}

impl Engine {
    /// An engine driven directly through [`Engine::handle`] (offline rendering, tests).
    pub fn new(sample_rate: u32) -> Engine {
        Engine {
            sample_rate,
            graph: Box::new(Graph::empty()),
            playback: Box::new(Playback::default()),
            next: 0,
            sounding: Vec::with_capacity(SOUNDING_CAP),
            sounding_lost: false,
            metronome: false,
            count_in: None,
            next_click: 0,
            click: (0.0, 0.0, 0.0),
            // Falls to a tenth in about 30 ms.
            click_decay: (-1.0 / (0.013 * sample_rate as f32)).exp(),
            position: 0,
            playing: false,
            stop_at_end: true,
            looping: None,
            master: 1.0,
            shared: Arc::new(Shared::default()),
            queues: None,
            l: vec![0.0; MAX_BLOCK],
            r: vec![0.0; MAX_BLOCK],
            tl: vec![0.0; MAX_BLOCK],
            tr: vec![0.0; MAX_BLOCK],
        }
    }

    /// An engine fed by queues, for the audio callback.
    pub fn with_queues(sample_rate: u32, rx: Consumer<Msg>, garbage: Producer<Garbage>) -> Engine {
        let mut e = Engine::new(sample_rate);
        e.queues = Some((rx, garbage));
        e
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    fn discard(&mut self, garbage: Garbage) {
        match &mut self.queues {
            // Offline there is no audio deadline: free in place.
            None => drop(garbage),
            Some((_, tx)) => {
                if let Err(rtrb::PushError::Full(g)) = tx.push(garbage) {
                    // Nobody is collecting. Leaking beats freeing on this thread.
                    std::mem::forget(g);
                }
            }
        }
    }

    fn reset_processors(&mut self) {
        for t in &mut self.graph.tracks {
            if let Some(p) = &mut t.instrument {
                p.reset();
            }
            for slot in &mut t.effects {
                slot.processor.reset();
            }
            t.delay.clear();
            t.events.clear();
        }
        self.sounding.clear();
        self.sounding_lost = false;
    }

    /// After the playback list was replaced mid-play: end the notes whose note-off
    /// is gone from the new list, and leave everything else sounding, including
    /// notes played live.
    fn release_orphans(&mut self) {
        if self.sounding_lost {
            self.reset_processors();
            return;
        }
        let ahead = &self.playback.events[self.next..];
        let mut i = 0;
        while i < self.sounding.len() {
            let (track, pitch) = self.sounding[i];
            let upcoming = ahead.iter().find(|e| e.track == track && e.msg[1] == pitch);
            if upcoming.is_some_and(|e| e.msg[0] & 0xF0 == 0x80) {
                i += 1;
                continue;
            }
            if let Some(t) = self.graph.tracks.get_mut(track as usize) {
                if t.events.len() < EVENT_CAP {
                    t.events.push(TimedEvent { frame: 0, msg: [0x80, pitch, 0] });
                }
            }
            self.sounding.swap_remove(i);
        }
    }

    fn locate(&mut self, frame: u64) {
        self.position = frame;
        self.next = self.playback.events.partition_point(|e| e.frame < frame);
        self.next_click = self.playback.clicks.partition_point(|c| c.frame < frame);
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Play => {
                self.count_in = None;
                if !self.playing {
                    if self.stop_at_end && self.position >= self.playback.length {
                        self.locate(0);
                    }
                    self.playing = true;
                }
            }
            Msg::Pause => {
                self.count_in = None;
                self.playing = false;
                self.reset_processors();
            }
            Msg::Seek(frame) => {
                self.reset_processors();
                self.locate(frame);
            }
            Msg::SetLoop(range) => {
                self.looping = range.filter(|(a, b)| b > a);
            }
            Msg::SetPlayback(new) => {
                let old = std::mem::replace(&mut self.playback, new);
                self.discard(Garbage::Playback(old));
                self.next = self.playback.events.partition_point(|e| e.frame < self.position);
                self.next_click = self.playback.clicks.partition_point(|c| c.frame < self.position);
                if self.playing {
                    self.release_orphans();
                }
            }
            Msg::SetGraph(new) => {
                let old = std::mem::replace(&mut self.graph, new);
                self.discard(Garbage::Graph(old));
            }
            Msg::SetMix { track, gain, pan, mute } => {
                if let Some(t) = self.graph.tracks.get_mut(track) {
                    (t.gain_l, t.gain_r) = pan_gains(gain, pan);
                    t.mute = mute;
                }
            }
            Msg::SetMaster(gain) => self.master = gain,
            Msg::SetEffects { track, effects } => match self.graph.tracks.get_mut(track) {
                Some(t) => {
                    let old = std::mem::replace(&mut t.effects, effects);
                    self.discard(Garbage::Effects(old));
                }
                None => self.discard(Garbage::Effects(effects)),
            },
            Msg::SetParam { track, effect, index, value } => {
                if let Some(slot) = self.graph.tracks.get_mut(track).and_then(|t| t.effects.get_mut(effect)) {
                    slot.processor.set_param(index, value);
                }
            }
            Msg::SetBypass { track, effect, on } => {
                if let Some(slot) = self.graph.tracks.get_mut(track).and_then(|t| t.effects.get_mut(effect)) {
                    slot.bypass = on;
                }
            }
            Msg::Midi { track, msg } => {
                if let Some(t) = self.graph.tracks.get_mut(track) {
                    if t.events.len() < EVENT_CAP {
                        t.events.push(TimedEvent { frame: 0, msg });
                    }
                }
            }
            Msg::SetStopAtEnd(on) => self.stop_at_end = on,
            Msg::SetMetronome(on) => self.metronome = on,
            Msg::CountIn { beats, beat_frames } => {
                if !self.playing && beats > 0 && beat_frames > 0 {
                    if self.stop_at_end && self.position >= self.playback.length {
                        self.locate(0);
                    }
                    self.count_in = Some((0, beat_frames as u64, beats as u64 * beat_frames as u64));
                }
            }
        }
    }

    /// Render interleaved frames (`channels` samples each; stereo goes to the first
    /// two, mono gets the sum halved).
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        while let Some(msg) = self.queues.as_mut().and_then(|(rx, _)| rx.pop().ok()) {
            self.handle(msg);
        }
        let frames = out.len() / channels.max(1);
        let mut done = 0;
        while done < frames {
            let mut n = MAX_BLOCK.min(frames - done);
            if let Some((at, _, total)) = self.count_in {
                // End the block exactly where playback starts.
                n = n.min((total - at).min(MAX_BLOCK as u64) as usize);
            }
            if self.playing {
                // End blocks exactly on the loop end and on the end of the piece.
                let stop = if self.stop_at_end { self.playback.length } else { u64::MAX };
                let boundary = self.looping.map_or(stop, |(_, end)| end);
                if self.position < boundary {
                    n = n.min((boundary - self.position).min(MAX_BLOCK as u64) as usize);
                }
            }
            self.block(n);
            for (j, frame) in out[done * channels..(done + n) * channels]
                .chunks_exact_mut(channels)
                .enumerate()
            {
                match frame {
                    [mono] => *mono = (self.l[j] + self.r[j]) * 0.5,
                    [left, right, rest @ ..] => {
                        *left = self.l[j];
                        *right = self.r[j];
                        rest.fill(0.0);
                    }
                    [] => {}
                }
            }
            done += n;
        }
        self.shared.position.store(self.position, Ordering::Relaxed);
        self.shared.playing.store(self.playing, Ordering::Relaxed);
        self.shared.counting.store(self.count_in.is_some(), Ordering::Relaxed);
    }

    fn block(&mut self, n: usize) {
        if self.playing {
            let end = self.position + n as u64;
            while let Some(e) = self.playback.events.get(self.next) {
                if e.frame >= end {
                    break;
                }
                if let Some(t) = self.graph.tracks.get_mut(e.track as usize) {
                    if t.events.len() >= EVENT_CAP {
                        break; // deliver the rest next block
                    }
                    let frame = e.frame.saturating_sub(self.position) as u32;
                    t.events.push(TimedEvent { frame, msg: e.msg });
                    let key = (e.track, e.msg[1]);
                    match e.msg[0] & 0xF0 {
                        0x90 if self.sounding.len() < SOUNDING_CAP => self.sounding.push(key),
                        0x90 => self.sounding_lost = true,
                        0x80 => {
                            if let Some(i) = self.sounding.iter().position(|k| *k == key) {
                                self.sounding.swap_remove(i);
                            }
                        }
                        _ => {}
                    }
                }
                self.next += 1;
            }
        }

        let (l, r) = (&mut self.l[..n], &mut self.r[..n]);
        let (tl, tr) = (&mut self.tl[..n], &mut self.tr[..n]);
        l.fill(0.0);
        r.fill(0.0);
        let (from, to) = (self.position, self.position + n as u64);
        let transport = self.playback.transport(self.position, self.playing, self.sample_rate);
        for (ti, (t, meter)) in self.graph.tracks.iter_mut().zip(self.graph.meters.iter()).enumerate() {
            let has_clips = self.playing && self.playback.clips.iter().any(|c| c.track as usize == ti);
            if t.instrument.is_none() && !has_clips {
                t.events.clear();
                continue;
            }
            tl.fill(0.0);
            tr.fill(0.0);
            if let Some(inst) = &mut t.instrument {
                inst.set_transport(&transport);
                inst.process(&t.events, tl, tr);
            }
            t.events.clear();
            if has_clips {
                for c in self.playback.clips.iter().filter(|c| c.track as usize == ti && c.start < to && c.end > from) {
                    let (a, b) = (from.max(c.start), to.min(c.end));
                    let src = (c.offset + (a - c.start)) as usize;
                    let dst = (a - from) as usize;
                    let len = ((b - a) as usize).min(c.audio.frames().saturating_sub(src));
                    let (left, right) = (&c.audio.left[src..src + len], &c.audio.right[src..src + len]);
                    if c.fades_between(a, b) {
                        let (gl, gr) = c.channels.gains();
                        let stereo = c.channels == Channels::Stereo;
                        for j in 0..len {
                            let gain = c.fade_gain(a + j as u64);
                            let (sl, sr) = if stereo {
                                (left[j], right[j])
                            } else {
                                let s = left[j] * gl + right[j] * gr;
                                (s, s)
                            };
                            tl[dst + j] += sl * gain;
                            tr[dst + j] += sr * gain;
                        }
                    } else if c.channels == Channels::Stereo {
                        for j in 0..len {
                            tl[dst + j] += left[j];
                            tr[dst + j] += right[j];
                        }
                    } else {
                        let (gl, gr) = c.channels.gains();
                        for j in 0..len {
                            let s = left[j] * gl + right[j] * gr;
                            tl[dst + j] += s;
                            tr[dst + j] += s;
                        }
                    }
                }
            }
            for slot in t.effects.iter_mut().filter(|s| !s.bypass) {
                slot.processor.set_transport(&transport);
                slot.processor.process(&[], tl, tr);
            }
            t.delay.process(tl, tr);
            if t.mute {
                continue;
            }
            for j in 0..n {
                tl[j] *= t.gain_l;
                tr[j] *= t.gain_r;
                l[j] += tl[j];
                r[j] += tr[j];
            }
            raise_peak(meter, peak_of(tl).max(peak_of(tr)));
        }
        if self.master != 1.0 {
            for j in 0..n {
                l[j] *= self.master;
                r[j] *= self.master;
            }
        }

        // Metronome: a short sine blip on each beat, higher on the first of the bar.
        if (self.playing && self.metronome) || self.count_in.is_some() || self.click.2 > CLICK_FLOOR {
            for j in 0..n {
                if let Some((at, beat, _)) = &mut self.count_in {
                    if *at % *beat == 0 {
                        let hz = if *at == 0 { 1760.0 } else { 1175.0 };
                        self.click = (0.0, std::f32::consts::TAU * hz / self.sample_rate as f32, CLICK_LEVEL);
                    }
                    *at += 1;
                }
                if self.playing {
                    let now = self.position + j as u64;
                    while let Some(c) = self.playback.clicks.get(self.next_click) {
                        if c.frame > now {
                            break;
                        }
                        if self.metronome && c.frame == now {
                            let hz = if c.accent { 1760.0 } else { 1175.0 };
                            self.click = (0.0, std::f32::consts::TAU * hz / self.sample_rate as f32, CLICK_LEVEL);
                        }
                        self.next_click += 1;
                    }
                }
                let (phase, step, level) = &mut self.click;
                if *level > CLICK_FLOOR {
                    let v = phase.sin() * *level;
                    l[j] += v;
                    r[j] += v;
                    *phase += *step;
                    *level *= self.click_decay;
                }
            }
        }
        raise_peak(&self.shared.peak[0], peak_of(l));
        raise_peak(&self.shared.peak[1], peak_of(r));

        if self.count_in.is_some_and(|(at, _, total)| at >= total) {
            self.count_in = None;
            self.playing = true;
        } else if self.playing {
            self.position += n as u64;
            match self.looping {
                Some((start, end)) if self.position == end => {
                    self.reset_processors();
                    self.locate(start);
                }
                _ if self.stop_at_end && self.position >= self.playback.length => {
                    self.playing = false;
                    // Let the last notes ring out through their release.
                    self.reset_processors();
                }
                _ => {}
            }
        }
    }
}
