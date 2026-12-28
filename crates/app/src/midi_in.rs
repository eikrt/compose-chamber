//! MIDI keyboard input: the port, and turning what is played into notes, either
//! one step at a time at the cursor or in real time while the piece plays.

use crate::doc::Doc;
use crate::pianoroll::PianoRoll;
use anyhow::{Context, Result, anyhow};
use cc_score::{Command, Id, Note, Tick, quantize_tick};
use eframe::egui;
use midir::{Ignore, MidiInput, MidiInputConnection};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const CLIENT: &str = "Compose Chamber";

/// A channel message and when it arrived.
pub type Timed = (Instant, [u8; 3]);

pub struct MidiIn {
    conn: Option<MidiInputConnection<()>>,
    /// Name of the connected port.
    pub port: Option<String>,
    tx: Sender<Timed>,
    rx: Receiver<Timed>,
    listed: Option<(Instant, Vec<String>)>,
}

/// ALSA appends client and port numbers ("Keys MIDI 1 24:0") that change between
/// sessions; compare names without them.
fn stem(name: &str) -> &str {
    let tail = name.rsplit(' ').next().unwrap_or("");
    let numbered = tail.contains(':') && tail.chars().all(|c| c.is_ascii_digit() || c == ':');
    if numbered { name[..name.len() - tail.len()].trim_end() } else { name }
}

impl MidiIn {
    pub fn new() -> MidiIn {
        let (tx, rx) = channel();
        MidiIn { conn: None, port: None, tx, rx, listed: None }
    }

    /// Names of the input ports, refreshed at most once a second.
    pub fn ports(&mut self) -> Vec<String> {
        if let Some((at, names)) = &self.listed {
            if at.elapsed() < Duration::from_secs(1) {
                return names.clone();
            }
        }
        let names: Vec<String> = MidiInput::new(CLIENT)
            .map(|input| input.ports().iter().filter_map(|p| input.port_name(p).ok()).collect())
            .unwrap_or_default();
        self.listed = Some((Instant::now(), names.clone()));
        names
    }

    /// The port to use when none was chosen: the first that is not a loopback.
    pub fn default_port(&mut self) -> Option<String> {
        self.ports().into_iter().find(|n| !n.contains("Midi Through"))
    }

    pub fn disconnect(&mut self) {
        self.conn = None;
        self.port = None;
    }

    /// Listen to a port. `ctx` is woken for every message so that it is handled at once.
    pub fn connect(&mut self, name: &str, ctx: &egui::Context) -> Result<()> {
        self.disconnect();
        let mut input = MidiInput::new(CLIENT).map_err(|e| anyhow!("MIDI: {e}"))?;
        input.ignore(Ignore::All);
        let ports = input.ports();
        let named = |p: &&midir::MidiInputPort, exact: bool| {
            input.port_name(p).is_ok_and(|n| if exact { n == name } else { stem(&n) == stem(name) })
        };
        let port = ports
            .iter()
            .find(|p| named(p, true))
            .or_else(|| ports.iter().find(|p| named(p, false)))
            .with_context(|| format!("MIDI input {name} not found"))?;
        let full = input.port_name(port).map_err(|e| anyhow!("MIDI: {e}"))?;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        let conn = input
            .connect(
                port,
                "input",
                move |_, bytes, _| {
                    // Channel messages only; system messages start at 0xF0.
                    if let [status @ 0x80..=0xEF, rest @ ..] = bytes {
                        let msg = [*status, rest.first().copied().unwrap_or(0), rest.get(1).copied().unwrap_or(0)];
                        if tx.send((Instant::now(), msg)).is_ok() {
                            ctx.request_repaint();
                        }
                    }
                },
                (),
            )
            .map_err(|e| anyhow!("MIDI input {full}: {e}"))?;
        self.conn = Some(conn);
        self.port = Some(full);
        Ok(())
    }

    /// Messages received since the last call.
    pub fn poll(&mut self) -> Vec<Timed> {
        self.rx.try_iter().collect()
    }
}

/// Step input: each key played while stopped becomes a note at the cursor. Keys held
/// together form a chord; the cursor moves on when all are released.
#[derive(Default)]
pub struct StepInput {
    keys: HashSet<u8>,
    advance: Option<Tick>,
}

impl StepInput {
    /// Add a note of `len` ticks at `cursor` (a tick on the track) to the open segment.
    pub fn note_on(&mut self, doc: &mut Doc, roll: &mut PianoRoll, cursor: Tick, len: Tick, pitch: u8, vel: u8) -> bool {
        let Some(seg) = roll.segment.and_then(|id| doc.comp().segment(id)) else { return false };
        let (seg_id, start) = (seg.id, cursor - seg.start);
        if start < 0 {
            return false;
        }
        let id = doc.comp().next_id();
        let add = Command::AddNotes { segment: seg_id, notes: vec![Note::new(start, len, pitch, vel)] };
        if !doc.apply(PianoRoll::growing(doc.comp(), seg_id, add)) {
            return false;
        }
        if self.keys.is_empty() {
            roll.selection.clear();
        }
        roll.selection.insert(id);
        self.keys.insert(pitch);
        self.advance = Some(len);
        true
    }

    /// Returns how far to move the cursor once the last key of a step is up.
    pub fn note_off(&mut self, pitch: u8) -> Option<Tick> {
        self.keys.remove(&pitch);
        if self.keys.is_empty() { self.advance.take() } else { None }
    }

    pub fn reset(&mut self) {
        *self = StepInput::default();
    }
}

/// Real-time recording into the open segment. A take (everything recorded without
/// another edit in between) is one undo step.
#[derive(Default)]
pub struct Recorder {
    /// Keys down: pitch → (tick on the track, velocity).
    open: HashMap<u8, (Tick, u8)>,
    take: Vec<Note>,
    active: bool,
    segment: Option<Id>,
    revision: u64,
}

impl Recorder {
    pub fn note_on(&mut self, tick: Tick, pitch: u8, vel: u8) {
        self.open.insert(pitch, (tick, vel));
    }

    /// Finish a held key at `tick` and write the note. What is played stays as
    /// performed; what is written on the staff is rounded to the `snap` grid.
    pub fn note_off(&mut self, doc: &mut Doc, segment: Option<Id>, snap: Tick, tick: Tick, pitch: u8) {
        let Some((from, vel)) = self.open.remove(&pitch) else { return };
        let Some(seg) = segment.and_then(|id| doc.comp().segment(id)) else { return };
        let (seg_id, start) = (seg.id, from - seg.start);
        if start < 0 {
            return;
        }
        let mut note = Note::new(start, (tick - from).max(1), pitch, vel);
        if snap > 1 {
            note.n_start = quantize_tick(note.start, snap);
            note.n_dur = quantize_tick(note.dur, snap).max(snap);
        }
        // Anything else that changed the document closed the take.
        if !self.active || self.segment != Some(seg_id) || self.revision != doc.revision {
            doc.begin_gesture();
            self.take.clear();
            self.active = true;
            self.segment = Some(seg_id);
        }
        self.take.push(note);
        let add = Command::AddNotes { segment: seg_id, notes: self.take.clone() };
        let cmd = PianoRoll::growing(doc.base(), seg_id, add);
        doc.gesture(&Command::Batch { label: "Record".into(), commands: vec![cmd] });
        self.revision = doc.revision;
    }

    pub fn is_idle(&self) -> bool {
        !self.active && self.open.is_empty()
    }

    /// End the take, cutting held keys off at `tick`.
    pub fn finish(&mut self, doc: &mut Doc, segment: Option<Id>, snap: Tick, tick: Tick) {
        let held: Vec<u8> = self.open.keys().copied().collect();
        for pitch in held {
            self.note_off(doc, segment, snap, tick, pitch);
        }
        if self.active && self.revision == doc.revision {
            doc.end_gesture();
        }
        *self = Recorder::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::{Composition, Instrument, PPQ, Segment, Track};

    fn setup() -> (Doc, PianoRoll) {
        let track = Track::new("t", Instrument::None).with_segment(Segment::new("s", 0, 4 * PPQ));
        let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
        let mut roll = PianoRoll::default();
        roll.open(comp.tracks()[0].segments().first().map(|s| s.id));
        (Doc::new(comp), roll)
    }

    fn notes(doc: &Doc, roll: &PianoRoll) -> Vec<Note> {
        doc.comp().segment(roll.segment.unwrap()).unwrap().notes().to_vec()
    }

    fn undo_steps(doc: &Doc) -> usize {
        let mut h = doc.history().clone();
        let mut n = 0;
        while h.undo() {
            n += 1;
        }
        n
    }

    #[test]
    fn port_names_match_without_alsa_numbers() {
        assert_eq!(stem("Keystation 49 MIDI 1 24:0"), "Keystation 49 MIDI 1");
        assert_eq!(stem("Keystation 49 MIDI 1 28:0"), stem("Keystation 49 MIDI 1 24:0"));
        assert_eq!(stem("Digital Piano"), "Digital Piano");
    }

    #[test]
    fn step_input_builds_chords_and_advances_on_release() {
        let (mut doc, mut roll) = setup();
        let mut step = StepInput::default();
        let mut cursor = 0;
        // A single note, then a two-note chord.
        assert!(step.note_on(&mut doc, &mut roll, cursor, PPQ, 60, 90));
        cursor += step.note_off(60).unwrap();
        assert!(step.note_on(&mut doc, &mut roll, cursor, PPQ, 64, 80));
        assert!(step.note_on(&mut doc, &mut roll, cursor, PPQ, 67, 80));
        assert_eq!(step.note_off(64), None, "the chord is still held");
        cursor += step.note_off(67).unwrap();
        assert_eq!(cursor, 2 * PPQ);
        let written: Vec<_> = notes(&doc, &roll).iter().map(|n| (n.start, n.dur, n.pitch, n.vel)).collect();
        assert_eq!(written, [(0, PPQ, 60, 90), (PPQ, PPQ, 64, 80), (PPQ, PPQ, 67, 80)]);
        // The chord just entered is selected.
        assert_eq!(roll.selection.len(), 2);
        // Past the end, the segment grows by a bar.
        assert!(step.note_on(&mut doc, &mut roll, 4 * PPQ, PPQ, 72, 80));
        assert_eq!(doc.comp().segment(roll.segment.unwrap()).unwrap().len, 8 * PPQ);
    }

    #[test]
    fn a_recorded_take_is_one_undo_step_and_keeps_the_performance() {
        let (mut doc, roll) = setup();
        let mut rec = Recorder::default();
        let snap = PPQ / 4;
        rec.note_on(7, 60, 100);
        rec.note_off(&mut doc, roll.segment, snap, PPQ - 20, 60);
        rec.note_on(PPQ + 11, 62, 90);
        rec.note_on(2 * PPQ, 64, 80);
        rec.note_off(&mut doc, roll.segment, snap, 2 * PPQ - 5, 62);
        // Stopping ends the note still held.
        rec.finish(&mut doc, roll.segment, snap, 3 * PPQ + 9);
        assert!(rec.is_idle());
        let got = notes(&doc, &roll);
        let played: Vec<_> = got.iter().map(|n| (n.start, n.dur, n.pitch)).collect();
        assert_eq!(played, [(7, PPQ - 27, 60), (PPQ + 11, PPQ - 16, 62), (2 * PPQ, PPQ + 9, 64)]);
        let written: Vec<_> = got.iter().map(|n| (n.n_start, n.n_dur)).collect();
        assert_eq!(written, [(0, PPQ), (PPQ, PPQ), (2 * PPQ, PPQ)]);
        assert_eq!(undo_steps(&doc), 1);
        // A new take after an edit in between is a step of its own.
        doc.apply(Command::RemoveNotes { segment: roll.segment.unwrap(), ids: vec![got[0].id] });
        rec.note_on(0, 72, 100);
        rec.note_off(&mut doc, roll.segment, snap, PPQ, 72);
        rec.finish(&mut doc, roll.segment, snap, PPQ);
        assert_eq!(notes(&doc, &roll).len(), 3);
        assert_eq!(undo_steps(&doc), 3);
    }
}
