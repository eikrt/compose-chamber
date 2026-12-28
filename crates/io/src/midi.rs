//! Standard MIDI file import and export.

use anyhow::{Context, Result, anyhow, bail};
use cc_score::{
    Command, Composition, Instrument, Note, PPQ, Segment, Tick, TimeSig, Track,
};
use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};
use std::collections::BTreeMap;
use std::path::Path;

const DRUM_CHANNEL: u8 = 9;

pub fn import_file(path: &Path) -> Result<Composition> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    import(&bytes).with_context(|| format!("importing {}", path.display()))
}

#[derive(Default)]
struct Part {
    name: Option<String>,
    program: Option<u8>,
    bank: u8,
    notes: Vec<Note>,
    /// Sounding notes: key → stack of (start, velocity).
    open: BTreeMap<u8, Vec<(Tick, u8)>>,
}

/// Import a MIDI file. Each (file track, channel) pair that has notes becomes a track
/// holding one segment.
pub fn import(bytes: &[u8]) -> Result<Composition> {
    let smf = Smf::parse(bytes).map_err(|e| anyhow!("not a readable MIDI file: {e}"))?;
    let ppq = match smf.header.timing {
        Timing::Metrical(t) => t.as_int() as i64,
        Timing::Timecode(..) => bail!("SMPTE-timed MIDI files are not supported"),
    };
    if ppq == 0 {
        bail!("MIDI file has zero ticks per quarter note");
    }
    // Round to nearest tick of our resolution.
    let scale = |t: u64| -> Tick { ((t as i128 * PPQ as i128 * 2 + ppq as i128) / (ppq as i128 * 2)) as Tick };

    let mut tempos: Vec<(Tick, f64)> = Vec::new();
    let mut sigs: Vec<(Tick, TimeSig)> = Vec::new();
    let mut parts: BTreeMap<(usize, u8), Part> = BTreeMap::new();

    for (ti, track) in smf.tracks.iter().enumerate() {
        let mut raw: u64 = 0;
        let mut track_name: Option<String> = None;
        for ev in track {
            raw += ev.delta.as_int() as u64;
            let now = scale(raw);
            match ev.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(us)) if us.as_int() > 0 => {
                    tempos.push((now, 60_000_000.0 / us.as_int() as f64));
                }
                TrackEventKind::Meta(MetaMessage::TimeSignature(num, den_pow, _, _)) => {
                    let sig = TimeSig { num, den: 1u8.checked_shl(den_pow as u32).unwrap_or(0) };
                    if sig.is_valid() {
                        sigs.push((now, sig));
                    }
                }
                TrackEventKind::Meta(MetaMessage::TrackName(name)) => {
                    let name = String::from_utf8_lossy(name).trim().to_string();
                    if !name.is_empty() && track_name.is_none() {
                        track_name = Some(name);
                    }
                }
                TrackEventKind::Midi { channel, message } => {
                    let ch = channel.as_int();
                    let part = parts.entry((ti, ch)).or_default();
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            part.open.entry(key.as_int()).or_default().push((now, vel.as_int()));
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            let key = key.as_int();
                            if let Some((start, vel)) =
                                part.open.get_mut(&key).and_then(|stack| stack.pop())
                            {
                                part.notes.push(Note::new(start, (now - start).max(1), key, vel));
                            }
                        }
                        MidiMessage::ProgramChange { program } => {
                            part.program.get_or_insert(program.as_int());
                        }
                        MidiMessage::Controller { controller, value }
                            if controller.as_int() == 0 && part.program.is_none() =>
                        {
                            part.bank = value.as_int();
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let end = scale(raw);
        for ((t, _), part) in parts.iter_mut() {
            if *t != ti {
                continue;
            }
            // Notes never released end with the track.
            for (key, stack) in std::mem::take(&mut part.open) {
                for (start, vel) in stack {
                    part.notes.push(Note::new(start, (end - start).max(1), key, vel));
                }
            }
            part.name = track_name.clone();
        }
    }

    let mut comp = Composition::default();
    let mut setup = Vec::new();
    tempos.sort_by_key(|t| t.0);
    for (tick, bpm) in tempos {
        setup.push(Command::SetTempo { tick, bpm });
    }
    comp = Command::Batch { label: String::new(), commands: setup }.apply(&comp)?;
    // Time signatures snap to the bar they fall in, applied in order so that each
    // lookup sees the changes before it.
    sigs.sort_by_key(|s| s.0);
    for (tick, sig) in sigs {
        let bar = comp.meter().bar_at(tick).0;
        comp = Command::SetTimeSig { bar, sig }.apply(&comp)?;
    }

    let multi_channel = |ti: usize| parts.keys().filter(|k| k.0 == ti).count() > 1;
    for (&(ti, ch), part) in &parts {
        if part.notes.is_empty() {
            continue;
        }
        let drums = ch == DRUM_CHANNEL;
        let instrument = Instrument::SoundFont {
            path: None,
            bank: if drums { 128 } else { part.bank },
            program: part.program.unwrap_or(0),
        };
        let mut name = part.name.clone().unwrap_or_else(|| {
            if drums { "Drums".to_string() } else { format!("Track {}", ti + 1) }
        });
        if part.name.is_some() && multi_channel(ti) {
            name = format!("{name} (ch {})", ch + 1);
        }
        let last = part.notes.iter().map(|n| n.end()).max().unwrap_or(0);
        let len = comp.meter().next_bar_start(last).max(1);
        let segment = Segment::new(name.clone(), 0, len).with_notes(part.notes.clone());
        let track = Track::new(name, instrument).with_segment(segment);
        comp = Command::AddTrack { track, index: None }.apply(&comp)?;
    }
    Ok(comp)
}

pub fn export_file(comp: &Composition, path: &Path) -> Result<()> {
    std::fs::write(path, export(comp)?).with_context(|| format!("writing {}", path.display()))
}

fn push_delta<'a>(track: &mut Vec<TrackEvent<'a>>, last: &mut Tick, at: Tick, kind: TrackEventKind<'a>) {
    let delta = (at - *last).max(0);
    *last = at.max(*last);
    track.push(TrackEvent { delta: u28::new(delta as u32), kind });
}

/// Export as a format 1 file at our own resolution: a conductor track, then one per
/// track. Segment repeats are written out; notes are cut at the end of their segment.
pub fn export(comp: &Composition) -> Result<Vec<u8>> {
    let names: Vec<Vec<u8>> = comp.tracks().iter().map(|t| t.name.clone().into_bytes()).collect();
    let mut smf = Smf::new(Header::new(Format::Parallel, Timing::Metrical(u15::new(PPQ as u16))));

    let mut conductor = Vec::new();
    let mut meta: Vec<(Tick, MetaMessage)> = Vec::new();
    for &(tick, bpm) in comp.tempo().points() {
        let us = (60_000_000.0 / bpm).round().clamp(1.0, 16_777_215.0) as u32;
        meta.push((tick, MetaMessage::Tempo(u24::new(us))));
    }
    for &(bar, sig) in comp.meter().points() {
        let den_pow = sig.den.trailing_zeros() as u8;
        meta.push((comp.meter().bar_start(bar), MetaMessage::TimeSignature(sig.num, den_pow, 24, 8)));
    }
    meta.sort_by_key(|m| m.0);
    let mut last = 0;
    for (tick, m) in meta {
        push_delta(&mut conductor, &mut last, tick, TrackEventKind::Meta(m));
    }
    conductor.push(TrackEvent { delta: u28::new(0), kind: TrackEventKind::Meta(MetaMessage::EndOfTrack) });
    smf.tracks.push(conductor);

    let mut next_channel = 0u8;
    for (track, name) in comp.tracks().iter().zip(&names) {
        let (bank, program) = match &track.instrument {
            Instrument::SoundFont { bank, program, .. } => (*bank, *program),
            Instrument::None | Instrument::Audio | Instrument::Plugin(_) => (0, 0),
        };
        let channel = if bank == 128 {
            DRUM_CHANNEL
        } else {
            let c = next_channel;
            next_channel = (next_channel + 1) % 16;
            if next_channel == DRUM_CHANNEL {
                next_channel += 1;
            }
            c
        };
        let ch = u4::new(channel);
        let mut out = vec![TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Meta(MetaMessage::TrackName(name)),
        }];
        if bank != 128 {
            if bank != 0 {
                out.push(TrackEvent {
                    delta: u28::new(0),
                    kind: TrackEventKind::Midi {
                        channel: ch,
                        message: MidiMessage::Controller { controller: u7::new(0), value: u7::new(bank) },
                    },
                });
            }
        }
        out.push(TrackEvent {
            delta: u28::new(0),
            kind: TrackEventKind::Midi {
                channel: ch,
                message: MidiMessage::ProgramChange { program: u7::new(program.min(127)) },
            },
        });

        // (tick, is_on, key, vel): offs sort before ons at the same tick.
        let mut evs: Vec<(Tick, bool, u8, u8)> = Vec::new();
        for seg in track.segments() {
            for pass in 0..=seg.repeats as Tick {
                let base = seg.start + pass * seg.len;
                for n in seg.notes() {
                    if n.start < 0 || n.start >= seg.len || base + n.start < 0 {
                        continue;
                    }
                    // Swing is written out: a file has no other way to carry it.
                    let on = track.swing.at(comp.meter(), base + n.start);
                    let off = track.swing.at(comp.meter(), base + n.end().min(seg.len)).max(on + 1);
                    // A tuned drum is written as the drum it is a copy of: MIDI has
                    // no word for its pitch.
                    let (key, _) = track.sound_of(n.pitch);
                    evs.push((on, true, key, n.vel));
                    evs.push((off, false, key, 0));
                }
            }
        }
        evs.sort();
        let mut last = 0;
        for (tick, on, key, vel) in evs {
            let message = if on {
                MidiMessage::NoteOn { key: u7::new(key), vel: u7::new(vel) }
            } else {
                MidiMessage::NoteOff { key: u7::new(key), vel: u7::new(0) }
            };
            push_delta(&mut out, &mut last, tick, TrackEventKind::Midi { channel: ch, message });
        }
        out.push(TrackEvent { delta: u28::new(0), kind: TrackEventKind::Meta(MetaMessage::EndOfTrack) });
        smf.tracks.push(out);
    }

    let mut bytes = Vec::new();
    smf.write(&mut bytes).map_err(|e| anyhow!("writing MIDI: {e}"))?;
    Ok(bytes)
}
