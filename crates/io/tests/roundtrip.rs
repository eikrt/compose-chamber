use cc_io::{midi, project};
use cc_score::*;

fn sample() -> Composition {
    let piano = Segment::new("Piano", 0, 4 * 3840).with_notes(vec![
        Note::new(0, 960, 60, 100),
        Note::new(0, 960, 64, 90),
        Note::new(960, 480, 67, 80),
        Note::new(1440, 480, 67, 81), // same key again, back to back
        Note::new(3840 + 37, 1001, 72, 127),
        Note::new(4 * 3840 - 480, 480, 48, 1),
    ]);
    let mut bass = Segment::new("Bass", 3840, 3840)
        .with_notes(vec![Note::new(0, 1920, 36, 110), Note::new(1920, 1920, 43, 105)]);
    bass.repeats = 2;
    let drums = Segment::new("Drums", 0, 3840)
        .with_notes((0..8).map(|i| Note::new(i * 480, 120, 42, 70 + i as u8)).collect());
    let cmds = vec![
        Command::AddTrack {
            track: Track::new("Piano", Instrument::general_midi(0)).with_segment(piano),
            index: None,
        },
        Command::AddTrack {
            track: Track::new("Bass", Instrument::SoundFont { path: None, bank: 2, program: 32 })
                .with_segment(bass),
            index: None,
        },
        Command::AddTrack {
            track: Track::new("Drums", Instrument::drums()).with_segment(drums),
            index: None,
        },
        Command::SetTempo { tick: 0, bpm: 96.0 },
        Command::SetTempo { tick: 2 * 3840, bpm: 150.0 },
        Command::SetTimeSig { bar: 1, sig: TimeSig { num: 3, den: 4 } },
        Command::SetTimeSig { bar: 3, sig: TimeSig { num: 6, den: 8 } },
    ];
    Command::Batch { label: "setup".into(), commands: cmds }.apply(&Composition::default()).unwrap()
}

/// What a MIDI file can carry: absolute note positions with repeats written out.
fn sounding(c: &Composition) -> Vec<(String, Instrument, Vec<(Tick, Tick, u8, u8)>)> {
    c.tracks()
        .iter()
        .map(|t| {
            let mut notes = Vec::new();
            for s in t.segments() {
                for pass in 0..=s.repeats as Tick {
                    for n in s.notes() {
                        notes.push((s.start + pass * s.len + n.start, n.dur, n.pitch, n.vel));
                    }
                }
            }
            notes.sort();
            (t.name.clone(), t.instrument.clone(), notes)
        })
        .collect()
}

#[test]
fn project_json_round_trips_exactly() {
    let c = sample();
    let back = project::from_json(&project::to_json(&c).unwrap()).unwrap();
    assert_eq!(back, c);
}

#[test]
fn project_directory_round_trips() {
    let dir = std::env::temp_dir().join(format!("cc-io-test-{}", std::process::id()));
    let c = sample();
    project::save(&dir, &c).unwrap();
    project::save(&dir, &c).unwrap(); // overwrite works
    assert_eq!(project::load(&dir).unwrap(), c);
    assert_eq!(project::load(&dir.join(project::PROJECT_FILE)).unwrap(), c);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn project_rejects_other_files() {
    assert!(project::from_json("{}").is_err());
    assert!(project::from_json(r#"{"format":"other","version":1}"#).is_err());
    let newer = project::to_json(&sample()).unwrap().replace("\"version\":1", "\"version\":99");
    let err = project::from_json(&newer).unwrap_err().to_string();
    assert!(err.contains("newer"), "{err}");
}

#[test]
fn midi_round_trips() {
    let c = sample();
    let bytes = midi::export(&c).unwrap();
    let back = midi::import(&bytes).unwrap();
    assert_eq!(sounding(&back), sounding(&c));
    assert_eq!(back.tempo(), c.tempo());
    assert_eq!(back.meter(), c.meter());
    // And the file itself is stable.
    assert_eq!(midi::export(&back).unwrap(), bytes);
}

#[test]
fn midi_import_scales_resolution_and_splits_channels() {
    use midly::num::*;
    use midly::*;
    let ev = |delta: u32, ch: u8, message| TrackEvent {
        delta: u28::new(delta),
        kind: TrackEventKind::Midi { channel: u4::new(ch), message },
    };
    let on = |key: u8| MidiMessage::NoteOn { key: u7::new(key), vel: u7::new(64) };
    let off = |key: u8| MidiMessage::NoteOn { key: u7::new(key), vel: u7::new(0) };
    let mut smf = Smf::new(Header::new(Format::SingleTrack, Timing::Metrical(u15::new(96))));
    smf.tracks.push(vec![
        ev(0, 0, MidiMessage::ProgramChange { program: u7::new(40) }),
        ev(0, 0, on(60)),
        ev(0, 9, on(36)),
        ev(48, 9, off(36)),
        ev(48, 0, off(60)),
        ev(0, 0, on(62)), // never released: ends with the track
        TrackEvent { delta: u28::new(96), kind: TrackEventKind::Meta(MetaMessage::EndOfTrack) },
    ]);
    let mut bytes = Vec::new();
    smf.write(&mut bytes).unwrap();
    let c = midi::import(&bytes).unwrap();
    let s = sounding(&c);
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].1, Instrument::general_midi(40));
    assert_eq!(s[0].2, vec![(0, 960, 60, 64), (960, 960, 62, 64)]);
    assert_eq!(s[1].1, Instrument::drums());
    assert_eq!(s[1].2, vec![(0, 480, 36, 64)]);
    assert_eq!(c.tracks()[0].segments()[0].len, 3840);
}
