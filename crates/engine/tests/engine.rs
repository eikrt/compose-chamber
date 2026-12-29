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
        let (graph, warnings) = build_graph(&comp, 44100, &mut fonts, &mut NoPlugins);
        assert!(warnings.is_empty(), "{warnings:?}");
        render::render(&comp, graph, &mut AudioPool::new(), 44100, 10.0)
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
    let (graph, _) = build_graph(&comp, 48000, &mut fonts, &mut NoPlugins);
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
fn a_tuned_key_plays_another_keys_sound_faster_or_slower() {
    let font = Instrument::SoundFont { path: Some(test_font()), bank: 0, program: 0 };
    let render_at = |key: u8, tuned: Option<(u8, i8)>, rate: u32| {
        let mut comp = one_track(vec![Note::new(0, 3840, key, 100)], 3840, font.clone());
        if let Some(tuned) = tuned {
            let track = comp.tracks()[0].id;
            comp = Command::SetTuned { track, key, tuned: Some(tuned) }.apply(&comp).unwrap();
        }
        let (graph, warnings) = build_graph(&comp, rate, &mut FontCache::default(), &mut NoPlugins);
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut e = Engine::new(rate);
        e.handle(Msg::SetGraph(Box::new(graph)));
        e.handle(Msg::SetPlayback(Box::new(Playback::compile(&comp, rate))));
        e.handle(Msg::Play);
        let mut buf = vec![0.0f32; 2 * 20000];
        assert_no_alloc(|| e.process(&mut buf, 2));
        buf
    };
    // An octave up is the sound as it is at half the sample rate, played at the full one.
    let up = render_at(100, Some((40, 12)), 44100);
    assert!(up == render_at(40, None, 22050), "not the sound an octave up");
    assert!(up != render_at(40, None, 44100));
    // Further than rates reach, and downwards: still a sound.
    for tune in [30, -24] {
        let far = render_at(100, Some((40, tune)), 44100);
        let rms = (far.iter().map(|s| s * s).sum::<f32>() / far.len() as f32).sqrt();
        assert!(rms > 0.005, "tuned {tune}: rms {rms}");
    }
}

#[test]
fn missing_soundfont_is_a_warning_not_a_failure() {
    let comp = one_track(
        vec![Note::new(0, 480, 60, 100)],
        960,
        Instrument::SoundFont { path: Some("/nonexistent/font.sf2".into()), bank: 0, program: 0 },
    );
    let (graph, warnings) = build_graph(&comp, 48000, &mut FontCache::default(), &mut NoPlugins);
    assert_eq!(warnings.len(), 1);
    let out = render::render(&comp, graph, &mut AudioPool::new(), 48000, 1.0);
    assert!(out.iter().all(|s| *s == 0.0));
}

/// A ramp on an audio track: sample `i` of the file has the value `i / 100000`.
fn ramp_piece(offset: f64, repeats: u32) -> (Composition, AudioPool) {
    let mut seg = Segment::new("take", 960, 960).with_audio(AudioClip { file: "ramp.wav".into(), offset });
    seg.repeats = repeats;
    let comp = Command::AddTrack { track: Track::new("a", Instrument::Audio).with_segment(seg), index: None }
        .apply(&Composition::default())
        .unwrap();
    let mut pool = AudioPool::new();
    let ramp: Vec<f32> = (0..30000).map(|i| i as f32 / 100000.0).collect();
    pool.insert("ramp.wav", AudioData::from_interleaved(&ramp, 1, 48000));
    (comp, pool)
}

#[test]
fn recorded_sound_plays_in_place_and_is_cut_by_its_segment() {
    // 120 bpm at 48 kHz: the segment covers frames 24000..48000, twice.
    let (comp, mut pool) = ramp_piece(0.125, 1);
    let (playback, missing) = Playback::compile_with_audio(&comp, 48000, &mut pool);
    assert!(missing.is_empty());
    assert_eq!(playback.clips.len(), 2);
    let mut e = Engine::new(48000);
    e.handle(Msg::SetGraph(Box::new(Graph::new(vec![TrackNode::new(None, 1.0, 0.0, false)]))));
    e.handle(Msg::SetPlayback(Box::new(playback)));
    e.handle(Msg::Play);
    let mut out = vec![0.0f32; 72000 * 2];
    assert_no_alloc(|| e.process(&mut out, 2));
    let left = |frame: usize| out[frame * 2];
    // Centre pan is unity only to within rounding.
    let near = |got: f32, want: f32| assert!((got - want).abs() < 1e-6, "{got} vs {want}");
    assert_eq!(left(23999), 0.0);
    // The offset skips the first 6000 frames of the file.
    near(left(24000), 0.06);
    near(left(24001), 6001.0 / 100000.0);
    assert_eq!(out[24001 * 2 + 1], left(24001));
    // The file runs out 24000 frames in; the second pass starts it again.
    near(left(47999), 29999.0 / 100000.0);
    near(left(48000), 0.06);
    near(left(71999), 29999.0 / 100000.0);

    // Seeking into the segment picks the sound up there.
    e.handle(Msg::Seek(30000));
    e.handle(Msg::Play);
    let mut out = vec![0.0f32; 16];
    e.process(&mut out, 2);
    assert!((out[0] - 0.12).abs() < 1e-6);
}

#[test]
fn recorded_sound_is_resampled_split_and_reported_missing() {
    let (comp, mut pool) = ramp_piece(0.0, 0);
    // At 24 kHz the same half second is 12000 frames.
    let (playback, _) = Playback::compile_with_audio(&comp, 24000, &mut pool);
    let clip = &playback.clips[0];
    assert_eq!((clip.start, clip.end, clip.audio.frames()), (12000, 24000, 15000));
    assert!((clip.audio.left[5000] - 0.1).abs() < 1e-4);

    // Splitting leaves the sound where it was: the tail starts a quarter second in.
    let id = comp.tracks()[0].segments()[0].id;
    let split = Command::SplitSegment { segment: id, at: 1440 }.apply(&comp).unwrap();
    let offsets: Vec<f64> = split.tracks()[0].segments().iter().map(|s| s.audio.as_ref().unwrap().offset).collect();
    assert_eq!(offsets, [0.0, 0.25]);
    let whole = render::render(&comp, Graph::new(vec![TrackNode::new(None, 1.0, 0.0, false)]), &mut pool, 48000, 0.0);
    let halves = render::render(&split, Graph::new(vec![TrackNode::new(None, 1.0, 0.0, false)]), &mut pool, 48000, 0.0);
    assert_eq!(whole, halves);
    assert!(Command::JoinSegments { first: id, second: split.tracks()[0].segments()[1].id }.apply(&split).is_err());

    let (playback, missing) = Playback::compile_with_audio(&comp, 48000, &mut AudioPool::new());
    assert_eq!((playback.clips.len(), missing), (0, vec!["ramp.wav".to_string()]));
}

#[test]
fn recorded_sound_fades_in_from_its_start_and_out_to_its_end() {
    // A steady 0.5 over the segment's two passes, frames 24000..72000.
    let mut seg = Segment::new("take", 960, 960).with_audio(AudioClip::new("flat.wav"));
    seg.repeats = 1;
    let comp = Command::AddTrack { track: Track::new("a", Instrument::Audio).with_segment(seg), index: None }
        .apply(&Composition::default())
        .unwrap();
    let id = comp.tracks()[0].segments()[0].id;
    let mut pool = AudioPool::new();
    pool.insert("flat.wav", AudioData::from_interleaved(&vec![0.5; 30000], 1, 48000));
    let mut left = |comp: &Composition| -> Vec<f32> {
        let out = render::render(comp, Graph::new(vec![TrackNode::new(None, 1.0, 0.0, false)]), &mut pool, 48000, 0.0);
        out.chunks(2).map(|f| f[0]).collect()
    };
    let plain = left(&comp);
    // In over a quarter of the first pass, out over half of the last.
    let faded = Command::SetFade { segment: id, fade_in: Some(240), fade_out: Some(480) }.apply(&comp).unwrap();
    let got = left(&faded);
    let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-4, "{a} vs {b}");
    assert_eq!(got[24000], 0.0);
    near(got[27000], 0.5 * fade_curve(0.5));
    assert!(got[24000..30000].windows(2).all(|w| w[0] <= w[1]));
    // Between the fades it is as it was, the start of the second pass too.
    assert_eq!(got[30000..60000], plain[30000..60000]);
    near(got[66000], 0.5 * fade_curve(0.5));
    assert!(got[60000..72000].windows(2).all(|w| w[0] >= w[1]));
    near(got[71999], 0.0);

    // A fade is no longer than its segment, and a split shares them out.
    let long = Command::SetFade { segment: id, fade_in: Some(99999), fade_out: None }.apply(&faded).unwrap();
    assert_eq!(long.segment(id).unwrap().fade_in, 1920);
    let once = Command::SetSegment { segment: id, name: None, len: None, repeats: Some(0) }.apply(&faded).unwrap();
    let split = Command::SplitSegment { segment: id, at: 960 + 600 }.apply(&once).unwrap();
    let fades: Vec<(Tick, Tick)> = split.tracks()[0].segments().iter().map(|s| (s.fade_in, s.fade_out)).collect();
    assert_eq!(fades, [(240, 0), (0, 360)]);
}

#[test]
fn a_track_plays_one_side_of_its_recorded_sound_in_both_ears() {
    // Sound on the left alone: 0.8 there, nothing on the right.
    let seg = Segment::new("take", 0, 960).with_audio(AudioClip::new("left.wav"));
    let comp = Command::AddTrack { track: Track::new("a", Instrument::Audio).with_segment(seg), index: None }
        .apply(&Composition::default())
        .unwrap();
    let id = comp.tracks()[0].id;
    let mut pool = AudioPool::new();
    let samples: Vec<f32> = (0..1000).flat_map(|_| [0.8, 0.0]).collect();
    pool.insert("left.wav", AudioData::from_interleaved(&samples, 2, 48000));
    let mut heard = |channels: Channels| {
        let comp = Command::SetChannels { track: id, channels }.apply(&comp).unwrap();
        let out = render::render(&comp, Graph::new(vec![TrackNode::new(None, 1.0, 0.0, false)]), &mut pool, 48000, 0.0);
        (out[200], out[201])
    };
    let near = |got: (f32, f32), want: (f32, f32)| {
        assert!((got.0 - want.0).abs() < 1e-6 && (got.1 - want.1).abs() < 1e-6, "{got:?} vs {want:?}")
    };
    near(heard(Channels::Stereo), (0.8, 0.0));
    near(heard(Channels::Mono), (0.4, 0.4));
    near(heard(Channels::Left), (0.8, 0.8));
    near(heard(Channels::Right), (0.0, 0.0));
}

/// Passes its input on with a click added on every note-on, all `late` frames
/// after it arrives, and says so.
/// Writes down where it was told the music is.
struct Late {
    late: u32,
    line: Vec<f32>,
    at: usize,
    seen: Arc<Mutex<Vec<Transport>>>,
}

impl Late {
    fn boxed(late: u32, seen: &Arc<Mutex<Vec<Transport>>>) -> Box<Late> {
        Box::new(Late { late, line: vec![0.0; late as usize + 1], at: 0, seen: seen.clone() })
    }
}

impl Processor for Late {
    fn process(&mut self, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        for j in 0..left.len() {
            let click = events.iter().any(|e| e.frame as usize == j && e.msg[0] == 0x90);
            let len = self.line.len();
            self.line[(self.at + self.late as usize) % len] = left[j] + if click { 1.0 } else { 0.0 };
            left[j] = self.line[self.at];
            right[j] = left[j];
            self.at = (self.at + 1) % len;
        }
    }

    fn set_transport(&mut self, transport: &Transport) {
        self.seen.lock().unwrap().push(*transport);
    }

    fn reset(&mut self) {}

    fn latency(&self) -> u32 {
        self.late
    }
}

#[test]
fn tracks_are_lined_up_with_the_latest_of_them() {
    // Two tracks with the same note at frame 1000; one instrument is 300 frames late
    // and the other has an effect that is 50 late. Both clicks must land together.
    let seen = Arc::new(Mutex::new(Vec::with_capacity(10_000)));
    let mut b = TrackNode::new(Some(Late::boxed(0, &seen)), 1.0, 0.0, false);
    b.effects.push(Slot { processor: Late::boxed(50, &seen), bypass: false });
    // An effect that is switched off does not count.
    b.effects.push(Slot { processor: Late::boxed(7000, &seen), bypass: true });
    let graph = Graph::new(vec![TrackNode::new(Some(Late::boxed(300, &seen)), 1.0, 0.0, false), b]);
    assert_eq!(graph.latency, 300);

    let events = (0..2).map(|track| PlayEvent { frame: 1000, track, msg: [0x90, 60, 100] }).collect();
    let mut e = Engine::new(48000);
    e.handle(Msg::SetGraph(Box::new(graph)));
    e.handle(Msg::SetPlayback(Box::new(Playback { events, length: 4000, ..Playback::default() })));
    e.handle(Msg::SetStopAtEnd(false));
    e.handle(Msg::Play);
    let mut buf = vec![0.0f32; 4000 * 2];
    assert_no_alloc(|| e.process(&mut buf, 2));
    let loud: Vec<(usize, f32)> = buf.chunks(2).map(|f| f[0]).enumerate().filter(|(_, s)| *s != 0.0).collect();
    assert_eq!(loud.len(), 1, "{loud:?}");
    assert!(loud[0].0 == 1300 && (loud[0].1 - 2.0).abs() < 1e-5, "{loud:?}");
}

#[test]
fn rendering_cuts_the_latency_from_the_start() {
    let comp = quarters();
    let seen = Arc::new(Mutex::new(Vec::with_capacity(100_000)));
    let graph = Graph::new(vec![TrackNode::new(Some(Late::boxed(777, &seen)), 1.0, 0.0, false)]);
    let out = render::render(&comp, graph, &mut AudioPool::new(), 48000, 0.0);
    let first = out.chunks(2).position(|f| f[0] != 0.0);
    assert_eq!(first, Some(0), "the first note sounds at the start, not 777 frames in");
    assert_eq!(out.chunks(2).skip(1).position(|f| f[0] != 0.0), Some(24000 - 1));
}

#[test]
fn processors_are_told_where_the_music_is() {
    // 120 bpm for two bars of 4/4, then 60 bpm in 3/4.
    let mut comp = quarters();
    for cmd in [Command::SetTempo { tick: 2 * 3840, bpm: 60.0 }, Command::SetTimeSig { bar: 2, sig: TimeSig { num: 3, den: 4 } }] {
        comp = cmd.apply(&comp).unwrap();
    }
    let playback = Playback::compile(&comp, 48000);
    let at = |frame| playback.transport(frame, true, 48000);
    assert_eq!(at(0), Transport { playing: true, frame: 0, beats: 0.0, bar_beats: 0.0, tempo: 120.0, time_sig: (4, 4) });
    // A beat and a half into the second bar.
    let t = at(24000 * 5 + 12000);
    assert!((t.beats - 5.5).abs() < 1e-9 && t.bar_beats == 4.0, "{t:?}");
    // Two bars are 192000 frames; a second later, at half the speed, one beat on.
    let t = at(192_000 + 48000);
    assert_eq!((t.tempo, t.time_sig), (60.0, (3, 4)));
    assert!((t.beats - 9.0).abs() < 1e-9 && t.bar_beats == 8.0, "{t:?}");
    let t = at(192_000 + 48000 * 4);
    assert!((t.beats - 12.0).abs() < 1e-9 && t.bar_beats == 11.0, "{t:?}");

    // And the engine passes it on, block by block.
    let seen = Arc::new(Mutex::new(Vec::with_capacity(1000)));
    let mut e = Engine::new(48000);
    e.handle(Msg::SetGraph(Box::new(Graph::new(vec![TrackNode::new(Some(Late::boxed(0, &seen)), 1.0, 0.0, false)]))));
    e.handle(Msg::SetPlayback(Box::new(playback)));
    let mut buf = vec![0.0f32; MAX_BLOCK * 2];
    assert_no_alloc(|| e.process(&mut buf, 2));
    e.handle(Msg::Play);
    assert_no_alloc(|| e.process(&mut buf, 2));
    assert_no_alloc(|| e.process(&mut buf, 2));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.iter().map(|t| (t.playing, t.frame)).collect::<Vec<_>>(), [(false, 0), (true, 0), (true, MAX_BLOCK as u64)]);
    assert!((seen[2].beats - MAX_BLOCK as f64 / 24000.0).abs() < 1e-9);
}
