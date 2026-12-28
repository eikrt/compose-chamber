use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use cc_engine::*;
use cc_score::*;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

// Any allocation inside `assert_no_alloc` aborts the test binary.
#[global_allocator]
static ALLOC: AllocDisabler = AllocDisabler;

/// Records every event with its absolute frame, and outputs a constant 1.0.
struct Probe {
    clock: u64,
    log: Arc<Mutex<Vec<(u64, [u8; 3])>>>,
    resets: Arc<Mutex<Vec<u64>>>,
}

impl Processor for Probe {
    fn process(&mut self, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        assert!(left.len() <= MAX_BLOCK && left.len() == right.len());
        assert!(events.windows(2).all(|w| w[0].frame <= w[1].frame));
        let mut log = self.log.lock().unwrap();
        for e in events {
            assert!((e.frame as usize) < left.len());
            log.push((self.clock + e.frame as u64, e.msg));
        }
        self.clock += left.len() as u64;
        left.fill(1.0);
        right.fill(1.0);
    }

    fn reset(&mut self) {
        self.resets.lock().unwrap().push(self.clock);
    }
}

type Log = Arc<Mutex<Vec<(u64, [u8; 3])>>>;

fn probe_graph(gain: f32, pan: f32) -> (Graph, Log, Arc<Mutex<Vec<u64>>>) {
    let log = Log::default();
    let resets = Arc::new(Mutex::new(Vec::new()));
    let mut l = log.lock().unwrap();
    l.reserve(10_000);
    drop(l);
    resets.lock().unwrap().reserve(1000);
    let probe = Probe { clock: 0, log: log.clone(), resets: resets.clone() };
    (Graph::new(vec![TrackNode::new(Some(Box::new(probe)), gain, pan, false)]), log, resets)
}

fn one_track(notes: Vec<Note>, len: Tick, instrument: Instrument) -> Composition {
    let seg = Segment::new("s", 0, len).with_notes(notes);
    Command::AddTrack { track: Track::new("t", instrument).with_segment(seg), index: None }
        .apply(&Composition::default())
        .unwrap()
}

/// Four quarter notes at 120 bpm: on every 24000 frames at 48 kHz.
fn quarters() -> Composition {
    one_track((0..4).map(|i| Note::new(i * 960, 480, 60 + i as u8, 100)).collect(), 3840, Instrument::None)
}

#[test]
fn events_are_sample_accurate_for_any_block_size() {
    let comp = quarters();
    let playback = Playback::compile(&comp, 48000);
    let expected: Vec<(u64, [u8; 3])> = playback.events.iter().map(|e| (e.frame, e.msg)).collect();
    assert_eq!(expected.len(), 8);
    for block in [1usize, 7, 64, 500, 512, 4096, 100_000] {
        let (graph, log, _) = probe_graph(1.0, 0.0);
        let mut e = Engine::new(48000);
        e.handle(Msg::SetGraph(Box::new(graph)));
        e.handle(Msg::SetPlayback(Box::new(playback.clone())));
        e.handle(Msg::Play);
        let mut buf = vec![0.0f32; block * 2];
        let mut done = 0;
        while done < 100_000 {
            assert_no_alloc(|| e.process(&mut buf, 2));
            done += block;
        }
        assert_eq!(*log.lock().unwrap(), expected, "block size {block}");
        assert!(!e.is_playing(), "stops at the end");
        assert_eq!(e.position(), 96000);
    }
}

#[test]
fn seek_pause_and_loop() {
    let comp = quarters();
    let (graph, log, resets) = probe_graph(1.0, 0.0);
    let mut e = Engine::new(48000);
    e.handle(Msg::SetGraph(Box::new(graph)));
    e.handle(Msg::SetPlayback(Box::new(Playback::compile(&comp, 48000))));
    let mut buf = vec![0.0f32; 2 * 24000];

    // Stopped: time does not advance, nothing is scheduled.
    e.process(&mut buf, 2);
    assert_eq!(e.position(), 0);
    assert!(log.lock().unwrap().is_empty());

    // Seek into the third note and play one beat: its on (48000) is skipped as it is
    // before the position; we get its off and the fourth note's on.
    e.handle(Msg::Seek(50_000));
    e.handle(Msg::Play);
    e.process(&mut buf, 2);
    let msgs: Vec<[u8; 3]> = log.lock().unwrap().iter().map(|e| e.1).collect();
    assert_eq!(msgs, vec![[0x80, 62, 0], [0x90, 63, 100]]);
    assert_eq!(e.position(), 74_000);
    e.handle(Msg::Pause);
    assert!(!resets.lock().unwrap().is_empty(), "pausing releases notes");

    // Loop the first beat three times.
    log.lock().unwrap().clear();
    e.handle(Msg::Seek(0));
    e.handle(Msg::SetLoop(Some((0, 24000))));
    e.handle(Msg::Play);
    let mut long = vec![0.0f32; 2 * 72000];
    e.process(&mut long, 2);
    let ons: Vec<u64> =
        log.lock().unwrap().iter().filter(|e| e.1[0] == 0x90).map(|e| e.0 - 48000).collect();
    assert_eq!(ons, vec![0, 24000, 48000]);
    assert_eq!(e.position(), 0);
    assert!(e.is_playing());
}

#[test]
fn editing_while_playing_keeps_notes_sounding() {
    let held = Note::new(0, 3840, 48, 100);
    let comp = |extra: Vec<Note>| one_track(extra, 3840, Instrument::None);
    let (graph, log, resets) = probe_graph(1.0, 0.0);
    let mut e = Engine::new(48000);
    e.handle(Msg::SetGraph(Box::new(graph)));
    e.handle(Msg::SetPlayback(Box::new(Playback::compile(&comp(vec![held]), 48000))));
    e.handle(Msg::Play);
    let mut buf = vec![0.0f32; 2 * 12000];
    e.process(&mut buf, 2);

    // A note is added behind the play position, as recording does, while a key is
    // held on the keyboard: neither the long note nor the live one is cut off.
    e.handle(Msg::Midi { track: 0, msg: [0x90, 72, 90] });
    let added = Playback::compile(&comp(vec![held, Note::new(0, 200, 60, 100)]), 48000);
    e.handle(Msg::SetPlayback(Box::new(added)));
    e.process(&mut buf, 2);
    assert!(resets.lock().unwrap().is_empty(), "nothing is released wholesale");
    let msgs: Vec<[u8; 3]> = log.lock().unwrap().iter().map(|e| e.1).collect();
    assert_eq!(msgs, vec![[0x90, 48, 100], [0x90, 72, 90]]);

    // Deleting the long note while it sounds ends just that note.
    e.handle(Msg::SetPlayback(Box::new(Playback::compile(&comp(vec![Note::new(0, 200, 60, 100)]), 48000))));
    e.process(&mut buf, 2);
    assert!(resets.lock().unwrap().is_empty());
    assert_eq!(log.lock().unwrap().last().unwrap().1, [0x80, 48, 0]);
    assert_eq!(log.lock().unwrap().len(), 3);
}

#[test]
fn metronome_clicks_on_every_beat() {
    // No tracks: whatever is heard is the metronome. 120 bpm, a beat is 24000 frames.
    let comp = one_track(vec![], 3840, Instrument::None);
    let playback = Playback::compile(&comp, 48000);
    let beats: Vec<(u64, bool)> = playback.clicks.iter().take(5).map(|c| (c.frame, c.accent)).collect();
    assert_eq!(beats, [(0, true), (24000, false), (48000, false), (72000, false), (96000, true)]);
    assert!(playback.clicks.last().unwrap().frame > playback.length, "beats run on for recording");

    let mut e = Engine::new(48000);
    e.handle(Msg::SetPlayback(Box::new(playback)));
    e.handle(Msg::Play);
    let mut buf = vec![0.0f32; 2 * 48000];
    e.process(&mut buf, 2);
    assert!(buf.iter().all(|s| *s == 0.0), "silent unless switched on");

    e.handle(Msg::Seek(0));
    e.handle(Msg::SetMetronome(true));
    assert_no_alloc(|| e.process(&mut buf, 2));
    let loud = |buf: &[f32], from: usize, to: usize| buf[2 * from..2 * to].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(loud(&buf, 0, 500) > 0.2 && loud(&buf, 24000, 24500) > 0.2, "a click on each beat");
    assert!(loud(&buf, 12000, 24000) == 0.0, "and quiet in between");
    // Stopped, it is silent again.
    e.handle(Msg::Pause);
    e.process(&mut buf, 2);
    assert!(loud(&buf, 4800, 48000) == 0.0);
}

#[test]
fn count_in_clicks_then_starts_on_time() {
    let (graph, log, _) = probe_graph(0.0, 0.0);
    let mut e = Engine::new(48000);
    e.handle(Msg::SetGraph(Box::new(graph)));
    e.handle(Msg::SetPlayback(Box::new(Playback::compile(&quarters(), 48000))));
    let shared = e.shared();
    let loud = |buf: &[f32], from: usize, to: usize| buf[2 * from..2 * to].iter().fold(0.0f32, |m, s| m.max(s.abs()));

    // Two beats of 1000 frames: clicks at 0 and 1000, the piece starts at 2000.
    e.handle(Msg::CountIn { beats: 2, beat_frames: 1000 });
    let mut buf = vec![0.0f32; 2 * 1500];
    e.process(&mut buf, 2);
    assert!(loud(&buf, 0, 100) > 0.2 && loud(&buf, 1000, 1100) > 0.2);
    assert_eq!(e.position(), 0);
    assert!(!e.is_playing() && shared.counting.load(std::sync::atomic::Ordering::Relaxed));
    assert!(log.lock().unwrap().is_empty());
    e.process(&mut buf, 2);
    assert!(e.is_playing() && !shared.counting.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(e.position(), 1000);
    // The first note sounds exactly when the count-in ends (frame 2000 of output).
    assert_eq!(log.lock().unwrap()[0], (2000, [0x90, 60, 100]));

    // Pausing during a count-in cancels it.
    e.handle(Msg::Pause);
    e.handle(Msg::CountIn { beats: 4, beat_frames: 1000 });
    e.process(&mut buf, 2);
    e.handle(Msg::Pause);
    e.process(&mut buf, 2);
    assert!(!e.is_playing() && !shared.counting.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn mixing_gain_pan_mute_and_channel_layouts() {
    let (graph, _, _) = probe_graph(0.5, 0.0);
    let meters = graph.meters.clone();
    let mut e = Engine::new(48000);
    let shared = e.shared();
    e.handle(Msg::SetGraph(Box::new(graph)));

    let mut stereo = [9.0f32; 8];
    e.process(&mut stereo, 2);
    assert!(stereo.iter().all(|s| (s - 0.5).abs() < 1e-6), "{stereo:?}");
    assert!((take_peak(&meters[0]) - 0.5).abs() < 1e-6);
    assert!((take_peak(&shared.peak[0]) - 0.5).abs() < 1e-6);
    assert_eq!(take_peak(&meters[0]), 0.0, "reading resets the meter");

    let mut mono = [9.0f32; 4];
    e.process(&mut mono, 1);
    assert!(mono.iter().all(|s| (s - 0.5).abs() < 1e-6));

    let mut six = [9.0f32; 12];
    e.process(&mut six, 6);
    assert!((six[0] - 0.5).abs() < 1e-6 && (six[7] - 0.5).abs() < 1e-6);
    assert_eq!(&six[2..6], &[0.0; 4]);

    e.handle(Msg::SetMix { track: 0, gain: 1.0, pan: -1.0, mute: false });
    e.process(&mut stereo, 2);
    assert!((stereo[0] - std::f32::consts::SQRT_2).abs() < 1e-5 && stereo[1].abs() < 1e-6);

    e.handle(Msg::SetMix { track: 0, gain: 1.0, pan: 0.0, mute: true });
    e.process(&mut stereo, 2);
    assert_eq!(stereo, [0.0; 8]);

    e.handle(Msg::SetMix { track: 0, gain: 1.0, pan: 0.0, mute: false });
    e.handle(Msg::SetMaster(0.25));
    e.process(&mut stereo, 2);
    assert!(stereo.iter().all(|s| (s - 0.25).abs() < 1e-6));
}

#[test]
fn queues_carry_messages_and_return_garbage() {
    let (mut engine, mut ctl) = live::engine_pair(48000);
    let (graph, log, _) = probe_graph(1.0, 0.0);
    assert!(ctl.send(Msg::SetGraph(Box::new(graph))));
    assert!(ctl.send(Msg::SetPlayback(Box::new(Playback::compile(&quarters(), 48000)))));
    assert!(ctl.send(Msg::Midi { track: 0, msg: [0x90, 1, 2] }));
    assert!(ctl.send(Msg::Play));
    let mut buf = vec![0.0f32; 2 * 1000];
    // Swapping graph and playback in must not allocate or free on this side.
    assert_no_alloc(|| engine.process(&mut buf, 2));
    assert_eq!(*log.lock().unwrap(), vec![(0, [0x90, 1, 2]), (0, [0x90, 60, 100])]);
    assert_eq!(ctl.shared.position.load(std::sync::atomic::Ordering::Relaxed), 1000);
    assert!(ctl.shared.playing.load(std::sync::atomic::Ordering::Relaxed));
    ctl.collect_garbage();
}

fn test_font() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sf2/Upright_Bass.sf2")
}

fn bass_line() -> Composition {
    let notes = [40u8, 43, 45, 47, 48, 47, 45, 43]
        .iter()
        .enumerate()
        .map(|(i, &p)| Note::new(i as Tick * 480, 400, p, 100))
        .collect();
    one_track(notes, 3840, Instrument::SoundFont { path: Some(test_font()), bank: 0, program: 0 })
}

#[test]
fn soundfont_render_is_audible_and_repeatable() {
    let comp = bass_line();
    let render_once = || {
        let mut fonts = FontCache::default();
        let (graph, warnings) = build_graph(&comp, 44100, &mut fonts);
        assert!(warnings.is_empty(), "{warnings:?}");
        render::render(&comp, graph, 44100, 10.0)
    };
    let a = render_once();
    let b = render_once();
    assert!(a == b, "two renders differ");
    let body = &a[..2 * 88200];
    let rms = (body.iter().map(|s| s * s).sum::<f32>() / body.len() as f32).sqrt();
    assert!(rms > 0.005, "too quiet: rms {rms}");
    assert!(a.len() >= 2 * 88200, "covers the two seconds of music");
    assert!(a.len() < 2 * 44100 * 12, "tail is bounded");
    let last = &a[a.len() - 2000..];
    assert!(last.iter().all(|s| s.abs() < 1e-3), "ends in silence");
}

#[test]
fn soundfont_synth_does_not_allocate_while_playing() {
    let comp = bass_line();
    let mut fonts = FontCache::default();
    let (graph, _) = build_graph(&comp, 48000, &mut fonts);
    let mut e = Engine::new(48000);
    e.handle(Msg::SetGraph(Box::new(graph)));
    e.handle(Msg::SetPlayback(Box::new(Playback::compile(&comp, 48000))));
    e.handle(Msg::Play);
    let mut buf = vec![0.0f32; 2 * 480];
    assert_no_alloc(|| {
        for _ in 0..250 {
            e.process(&mut buf, 2);
        }
    });
    assert!(!e.is_playing());
}

#[test]
fn missing_soundfont_is_a_warning_not_a_failure() {
    let comp = one_track(
        vec![Note::new(0, 480, 60, 100)],
        960,
        Instrument::SoundFont { path: Some("/nonexistent/font.sf2".into()), bank: 0, program: 0 },
    );
    let (graph, warnings) = build_graph(&comp, 48000, &mut FontCache::default());
    assert_eq!(warnings.len(), 1);
    let out = render::render(&comp, graph, 48000, 1.0);
    assert!(out.iter().all(|s| *s == 0.0));
}
