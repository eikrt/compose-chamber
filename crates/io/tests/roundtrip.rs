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
fn soundfonts_inside_the_project_move_with_it() {
    let root = std::env::temp_dir().join(format!("cc-io-fonts-{}", std::process::id()));
    let (dir, moved) = (root.join("here"), root.join("there"));
    let font = |path: std::path::PathBuf| Instrument::SoundFont { path: Some(path), bank: 0, program: 0 };
    let piece = |dir: &std::path::Path| {
        let tracks = [("in", dir.join("soundfonts/In.sf2")), ("out", "/elsewhere/Out.sf2".into())];
        let cmds = tracks.into_iter().map(|(name, path)| Command::AddTrack { track: Track::new(name, font(path)), index: None }).collect();
        Command::Batch { label: "setup".into(), commands: cmds }.apply(&Composition::default()).unwrap()
    };
    let c = piece(&dir);
    project::save(&dir, &c).unwrap();
    assert_eq!(project::load(&dir).unwrap(), c);
    std::fs::rename(&dir, &moved).unwrap();
    let fonts = |c: &Composition| c.tracks().iter().map(|t| t.instrument.clone()).collect::<Vec<_>>();
    assert_eq!(fonts(&project::load(&moved).unwrap()), fonts(&piece(&moved)));
    assert_eq!(fonts(&project::load(&moved.join(project::PROJECT_FILE)).unwrap()), fonts(&piece(&moved)));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn project_rejects_other_files() {
    assert!(project::from_json("{}").is_err());
    assert!(project::from_json(r#"{"format":"other","version":1}"#).is_err());
    let newer = project::to_json(&sample()).unwrap().replace(&format!("\"version\":{}", project::FORMAT_VERSION), "\"version\":99");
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

#[test]
fn plugins_and_their_states_round_trip() {
    let synth = PluginRef { uid: "0123456789ABCDEF0123456789ABCDEF".into(), name: "Synth".into(), path: Some("/plugins/Synth.vst3".into()) };
    let fx = PluginRef { uid: "F".repeat(32), name: "Squash".into(), path: None };
    let mut comp = Composition::default();
    for cmd in [
        Command::AddTrack { track: Track::new("Lead", Instrument::Plugin(synth.clone())), index: None },
        Command::AddEffect { track: Id(1), effect: Effect::new(EffectKind::Delay), index: None },
        Command::AddEffect { track: Id(1), effect: Effect::plugin(fx.clone()), index: None },
    ] {
        comp = cmd.apply(&comp).unwrap();
    }
    let track = &comp.tracks()[0];
    assert_eq!(track.instrument, Instrument::Plugin(synth));
    assert_eq!(track.effects()[1].name(), "Squash");
    assert_eq!(track.effects()[1].plugin.as_ref(), Some(&fx));

    let back = project::from_json(&project::to_json(&comp).unwrap()).unwrap();
    assert_eq!(back, comp);

    // States are files named after the place of the plugin; ones no longer asked
    // for are removed, and other files in the folder are left alone.
    let dir = std::env::temp_dir().join(format!("cc-plugin-state-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(project::load_plugin_states(&dir).is_empty());
    project::save_plugin_states(&dir, &[]).unwrap();
    assert!(!dir.exists(), "no folder for a project without plugins");
    project::save_plugin_states(&dir, &[(Id(1), vec![1, 2, 3]), (Id(3), Vec::new())]).unwrap();
    std::fs::write(dir.join(project::PLUGIN_STATE_DIR).join("notes.txt"), "mine").unwrap();
    let states = project::load_plugin_states(&dir);
    assert_eq!(states.len(), 2);
    assert_eq!(states[&Id(1)], [1, 2, 3]);
    project::save_plugin_states(&dir, &[(Id(3), vec![9])]).unwrap();
    let states = project::load_plugin_states(&dir);
    assert_eq!(states.len(), 1);
    assert_eq!(states[&Id(3)], [9]);
    assert!(dir.join(project::PLUGIN_STATE_DIR).join("notes.txt").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn projects_from_before_plugins_still_open() {
    let json = r#"{"format":"compose-chamber","version":1,"composition":{"tracks":[{"id":1,"name":"Piano",
        "instrument":{"kind":"sound-font","path":null,"bank":0,"program":0},"gain":1.0,"pan":0.0,"mute":false,"solo":false,
        "effects":[{"id":2,"kind":"reverb","bypass":false,"params":[0.6,0.5,0.25]}],"segments":[]}],
        "tempo":TEMPO,"meter":METER,"next_id":3}}"#;
    let now = serde_json::to_value(Composition::default()).unwrap();
    let json = json.replace("TEMPO", &now["tempo"].to_string()).replace("METER", &now["meter"].to_string());
    let comp = project::from_json(&json).unwrap();
    assert_eq!(comp.tracks()[0].effects()[0].plugin, None);
    assert_eq!(comp.tracks()[0].instrument, Instrument::general_midi(0));
}
