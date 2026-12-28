use crate::playback::Playback;
use crate::processor::{Processor, TimedEvent};
use rtrb::{Consumer, Producer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Largest block handed to a processor.
pub const MAX_BLOCK: usize = 512;
/// Events a track can take per block. Any excess is delivered in the next block.
const EVENT_CAP: usize = 2048;

pub struct TrackNode {
    pub instrument: Option<Box<dyn Processor>>,
    pub effects: Vec<Box<dyn Processor>>,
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
            gain_l,
            gain_r,
            mute,
            events: Vec::with_capacity(EVENT_CAP),
        }
    }
}

/// Everything that makes sound, one node per track in composition order.
pub struct Graph {
    pub tracks: Vec<TrackNode>,
    /// Peak level per track since last read, as `f32` bits.
    pub meters: Arc<[AtomicU32]>,
}

impl Graph {
    pub fn new(tracks: Vec<TrackNode>) -> Graph {
        let meters = tracks.iter().map(|_| AtomicU32::new(0)).collect();
        Graph { tracks, meters }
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
    /// A live message (keyboard, note audition) for a track's instrument.
    Midi { track: usize, msg: [u8; 3] },
    /// Keep rolling past the end of the composition (for recording).
    SetStopAtEnd(bool),
}

/// Things the audio thread hands back to be freed elsewhere.
pub enum Garbage {
    Playback(Box<Playback>),
    Graph(Box<Graph>),
}

/// State the audio thread publishes.
#[derive(Default)]
pub struct Shared {
    pub position: AtomicU64,
    pub playing: AtomicBool,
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
            for p in &mut t.effects {
                p.reset();
            }
            t.events.clear();
        }
    }

    fn locate(&mut self, frame: u64) {
        self.position = frame;
        self.next = self.playback.events.partition_point(|e| e.frame < frame);
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Play => {
                if !self.playing {
                    if self.stop_at_end && self.position >= self.playback.length {
                        self.locate(0);
                    }
                    self.playing = true;
                }
            }
            Msg::Pause => {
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
                if self.playing {
                    // A sounding note may have lost its note-off in the new list.
                    self.reset_processors();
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
            Msg::Midi { track, msg } => {
                if let Some(t) = self.graph.tracks.get_mut(track) {
                    if t.events.len() < EVENT_CAP {
                        t.events.push(TimedEvent { frame: 0, msg });
                    }
                }
            }
            Msg::SetStopAtEnd(on) => self.stop_at_end = on,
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
                }
                self.next += 1;
            }
        }

        let (l, r) = (&mut self.l[..n], &mut self.r[..n]);
        let (tl, tr) = (&mut self.tl[..n], &mut self.tr[..n]);
        l.fill(0.0);
        r.fill(0.0);
        for (t, meter) in self.graph.tracks.iter_mut().zip(self.graph.meters.iter()) {
            let Some(inst) = &mut t.instrument else {
                t.events.clear();
                continue;
            };
            tl.fill(0.0);
            tr.fill(0.0);
            inst.process(&t.events, tl, tr);
            t.events.clear();
            for fx in &mut t.effects {
                fx.process(&[], tl, tr);
            }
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
        raise_peak(&self.shared.peak[0], peak_of(l));
        raise_peak(&self.shared.peak[1], peak_of(r));

        if self.playing {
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
