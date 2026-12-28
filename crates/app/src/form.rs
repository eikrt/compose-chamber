//! The form of a piece written as text: `Intro A:4 B A:2 C A Outro`.
//!
//! Each word is a section; `:n` plays it n times. Sections with the same name are
//! repeats of each other. One pass of a section is as long as the longest segment
//! labelled with its name, and shorter ones labelled so loop to fill the section.
//! A segment can have several labels, as the words of its name: one labelled `A B`
//! plays in every A and every B.
//! A segment that has been unlinked (`free`) is left out of all this.

use crate::doc::Doc;
use cc_score::{Command, Composition, Id, Section, Segment, Tick, Track};
use std::collections::HashMap;

/// Bars in one pass of a section that has no labelled segment to measure it by.
const DEFAULT_BARS: u32 = 4;

/// The structure as text.
pub fn to_text(sections: &[Section]) -> String {
    let words: Vec<String> =
        sections.iter().map(|s| if s.times > 1 { format!("{}:{}", s.name, s.times) } else { s.name.clone() }).collect();
    words.join(" ")
}

/// Read a form. The nth section of a name keeps the identity of the nth one of that
/// name in `current`, so its segments stay with it when the order or lengths change.
pub fn parse(text: &str, current: &[Section]) -> Result<Vec<Section>, String> {
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let (name, times) = match word.rsplit_once(':') {
            Some((name, times)) => {
                let times: u32 = times.parse().ok().filter(|t| (1..=999).contains(t)).ok_or(format!("{word}: the number of times must be 1 to 999"))?;
                (name, times)
            }
            None => (word, 1),
        };
        if name.is_empty() {
            return Err(format!("{word}: a section needs a name"));
        }
        let nth = used.entry(name.to_string()).or_default();
        let earlier = current.iter().filter(|s| s.name == name).nth(*nth);
        *nth += 1;
        // One pass is as long as it was; labelled segments set it when the form is placed.
        let pass = current.iter().find(|s| s.name == name).map_or(DEFAULT_BARS, |s| (s.bars / s.times.max(1)).max(1));
        out.push(Section { id: earlier.map_or(Id::NEW, |s| s.id), name: name.to_string(), bars: (pass * times).min(999), times });
    }
    Ok(out)
}

/// The sections at the lengths their music gives them: one pass of a name is as long
/// as the longest segment labelled with it, in whole bars, and a section is its
/// passes. A name nothing is labelled with keeps the pass length it has.
fn sized(comp: &Composition) -> Vec<Section> {
    let mut passes: HashMap<String, u32> = HashMap::new();
    let mut bar = 0i64;
    let mut out = Vec::new();
    for s in comp.sections() {
        let times = s.times.max(1);
        let pass = *passes.entry(s.name.trim().to_lowercase()).or_insert_with(|| {
            let longest = comp.tracks().iter().flat_map(|t| t.segments()).filter(|seg| !seg.free && labelled(&seg.name, &s.name)).map(|seg| seg.len).max();
            match longest {
                Some(len) => {
                    let from = comp.meter().bar_start(bar);
                    (1..999u32).find(|b| comp.meter().bar_start(bar + *b as i64) - from >= len).unwrap_or(999)
                }
                None => (s.bars / times).max(1),
            }
        });
        let bars = (pass * times).min(999);
        bar += bars as i64;
        out.push(Section { bars, ..s.clone() });
    }
    out
}

/// Where Fill repeats would put a segment: the start it takes itself, and the starts
/// of its copies.
///
/// A segment labelled with section names ("A", or "A B", any case) belongs to the
/// sections of those names: sitting elsewhere, it moves to the first of them.
/// Otherwise it belongs to the sections named like the one it sits in.
fn plan(comp: &Composition, seg: &Segment) -> Option<(Tick, Vec<Tick>)> {
    let spans = comp.section_spans();
    let home = comp.section_at(seg.start);
    let by_label = spans.iter().any(|s| labelled(&seg.name, &s.section.name));
    let around = home.as_ref().map(|h| h.section.name.clone());
    if !by_label && around.is_none() {
        return None;
    }
    let belongs = |name: &str| if by_label { labelled(&seg.name, name) } else { around.as_deref().is_some_and(|a| same(a, name)) };
    let mut places = spans.iter().filter(|s| belongs(&s.section.name));
    let (own, offset) = match home.filter(|h| belongs(&h.section.name)) {
        Some(h) => (h.section.id, seg.start - h.start),
        None => (places.clone().next()?.section.id, 0),
    };
    let own_start = spans.iter().find(|s| s.section.id == own)?.start + offset;
    let copies: Vec<Tick> = places.by_ref().filter(|s| s.section.id != own).map(|s| s.start + offset).collect();
    (own_start != seg.start || !copies.is_empty()).then_some((own_start, copies))
}

/// Whether the section at a tick holds an unlinked segment on this track: such a
/// section is that segment's, and gets no copy.
fn held(comp: &Composition, lane: &Track, start: Tick) -> bool {
    comp.section_at(start).is_some_and(|span| lane.segments().iter().any(|s| s.free && (span.start..span.end).contains(&s.start)))
}

pub fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// The labels of a segment: the words of its name.
pub fn labels(name: &str) -> impl Iterator<Item = &str> {
    name.split(|c: char| c.is_whitespace() || c == ',').filter(|word| !word.is_empty())
}

/// Whether a segment's name labels it with a section's name.
pub fn labelled(segment: &str, section: &str) -> bool {
    same(segment, section) || labels(segment).any(|label| same(label, section))
}

/// Whether two segments have the same labels, in any order.
pub fn same_labels(a: &str, b: &str) -> bool {
    labels(a).all(|label| labelled(b, label)) && labels(b).all(|label| labelled(a, label))
}

/// The edits that make the piece follow its form. Sections take the length of their
/// music (see [`sized`]). A segment labelled "A" moves into the first A and gets a
/// linked copy in each other A, on its own track, and each of them repeats to the end
/// of its section: four times in an `A:4`, more if it is shorter than a pass. One
/// labelled "A B" gets its copies in every A and every B. Nothing is done for a
/// segment that shares a label with a different segment on its track (which of them
/// is "the" A is not ours to say), nor for what is already in place. Unlinked segments
/// are not touched, and the section one sits in gets no copy on its track.
pub fn place_commands(comp: &Composition) -> Vec<Command> {
    // One segment, or one linked group, per track and section name.
    let mut picked: Vec<(Id, Id, bool)> = Vec::new();
    for track in comp.tracks() {
        let group = |seg: &Segment| seg.link.unwrap_or(seg.id);
        let names = |seg: &Segment| -> Vec<String> {
            let mut names: Vec<String> =
                comp.sections().iter().filter(|s| labelled(&seg.name, &s.name)).map(|s| s.name.trim().to_lowercase()).collect();
            names.sort();
            names.dedup();
            names
        };
        let mut by_name: HashMap<String, Vec<&Segment>> = HashMap::new();
        for seg in track.segments().iter().filter(|s| !s.free) {
            for name in names(seg) {
                by_name.entry(name).or_default().push(seg);
            }
        }
        // A segment is placed when it is the only one, or one linked group, under each of its labels.
        let clear = |seg: &Segment| {
            let names = names(seg);
            !names.is_empty() && names.iter().all(|name| by_name[name].iter().all(|s| group(s) == group(seg)))
        };
        let mut groups: Vec<(Id, Id, usize)> = Vec::new();
        for seg in track.segments().iter().filter(|s| !s.free && clear(s)) {
            match groups.iter_mut().find(|(key, ..)| *key == group(seg)) {
                Some((.., count)) => *count += 1,
                None => groups.push((group(seg), seg.id, 1)),
            }
        }
        picked.extend(groups.into_iter().map(|(_, first, count)| (track.id, first, count == 1)));
    }
    picked.sort_by_key(|(_, seg, _)| *seg);

    let mut work = comp.clone();
    let mut out = Vec::new();
    let mut push = |work: &mut Composition, cmd: Command| {
        if let Ok(next) = cmd.apply(work) {
            *work = next;
            out.push(cmd);
        }
    };
    let sections = sized(comp);
    if sections.as_slice() != comp.sections() {
        push(&mut work, Command::SetStructure { sections });
    }
    // First everything goes home, so that no copy lands on a segment still on its way.
    for (_, id, alone) in &picked {
        let Some(seg) = work.segment(*id).cloned().filter(|_| *alone) else { continue };
        if let Some((own, _)) = plan(&work, &seg).filter(|(own, _)| *own != seg.start) {
            push(&mut work, Command::MoveSegment { segment: seg.id, start: own, track: None });
        }
    }
    for (track, id, _) in &picked {
        let Some(seg) = work.segment(*id).cloned() else { continue };
        let Some((_, copies)) = plan(&work, &seg) else { continue };
        let Some(lane) = work.tracks().iter().find(|t| t.id == *track).cloned() else { continue };
        let filled = |start: Tick| lane.segments().iter().any(|s| s.start == start && seg.link.is_some() && s.link == seg.link);
        let missing: Vec<Tick> = copies.into_iter().filter(|start| !filled(*start) && !held(&work, &lane, *start)).collect();
        if missing.is_empty() {
            continue;
        }
        let link = seg.link.unwrap_or(seg.id);
        for old in lane.segments().iter().filter(|s| missing.contains(&s.start) && s.id != seg.id) {
            push(&mut work, Command::RemoveSegment { segment: old.id });
        }
        if seg.link.is_none() {
            push(&mut work, Command::SetLink { segment: seg.id, link: Some(link) });
        }
        for start in missing {
            let mut copy = Segment::new(seg.name.clone(), start, seg.len);
            copy.repeats = seg.repeats;
            copy.link = Some(link);
            push(&mut work, Command::AddSegment { track: *track, segment: copy });
        }
    }
    // Each one plays to the end of its section, or up to an unlinked segment in its way.
    for (track, id, _) in &picked {
        let Some(seg) = work.segment(*id).cloned() else { continue };
        let Some(lane) = work.tracks().iter().find(|t| t.id == *track).cloned() else { continue };
        for s in lane.segments().iter().filter(|s| s.id == seg.id || (seg.link.is_some() && s.link == seg.link)) {
            let Some(span) = work.section_at(s.start).filter(|span| labelled(&s.name, &span.section.name)) else { continue };
            let end = lane.segments().iter().filter(|o| o.free && o.start > s.start).map(|o| o.start).fold(span.end, Tick::min);
            let repeats = (((end - s.start) / s.len).max(1) - 1) as u32;
            if repeats != s.repeats {
                push(&mut work, Command::SetSegment { segment: s.id, name: None, len: None, repeats: Some(repeats) });
            }
        }
    }
    out
}

/// Apply an edit (if any) and then place the labelled segments, as one undo step.
pub fn apply_placed(doc: &mut Doc, first: Option<Command>) -> bool {
    let comp = match &first {
        Some(cmd) => match cmd.apply(doc.comp()) {
            Ok(comp) => comp,
            Err(_) => return false,
        },
        None => doc.comp().clone(),
    };
    let placing = place_commands(&comp);
    match (first, placing.is_empty()) {
        (Some(cmd), true) => doc.apply(cmd),
        (None, true) => false,
        (first, false) => {
            let label = first.as_ref().map_or("Place segments".to_string(), |c| c.label().to_string());
            doc.apply(Command::Batch { label, commands: first.into_iter().chain(placing).collect() })
        }
    }
}

/// Whether Fill repeats has anything to do for a segment.
pub fn can_fill(comp: &Composition, segment: Id) -> bool {
    comp.segment(segment).is_some_and(|seg| plan(comp, seg).is_some())
}

/// Put a linked copy of a segment in every section it belongs to (see [`plan`]), on
/// its track, replacing what starts there (but not in a section that holds an
/// unlinked segment). The copies and the segment are then one
/// piece of music: editing any of them edits all. Returns how many sections it is
/// in afterwards, or 0 if there was nothing to do.
pub fn fill_repeats(doc: &mut Doc, segment: Id) -> usize {
    let comp: &Composition = doc.comp();
    let Some((track, _)) = comp.locate_segment(segment) else { return 0 };
    let Some(seg) = comp.segment(segment) else { return 0 };
    let Some((own, copies)) = plan(comp, seg) else { return 0 };
    let track = &comp.tracks()[track];
    let copies: Vec<Tick> = copies.into_iter().filter(|start| !held(comp, track, *start)).collect();
    let link = seg.link.unwrap_or(seg.id);
    let mut commands = Vec::new();
    for start in copies.iter().chain([&own]) {
        for old in track.segments().iter().filter(|s| s.start == *start && s.id != seg.id) {
            commands.push(Command::RemoveSegment { segment: old.id });
        }
    }
    if own != seg.start {
        commands.push(Command::MoveSegment { segment: seg.id, start: own, track: None });
    }
    if seg.free {
        commands.push(Command::SetFree { segment: seg.id, free: false });
    }
    if !copies.is_empty() {
        commands.push(Command::SetLink { segment: seg.id, link: Some(link) });
    }
    for start in &copies {
        // Joining the link gives the copy the segment's notes and length.
        let mut copy = Segment::new(seg.name.clone(), *start, seg.len);
        copy.repeats = seg.repeats;
        copy.link = Some(link);
        commands.push(Command::AddSegment { track: track.id, segment: copy });
    }
    let places = copies.len() + 1;
    if doc.apply(Command::Batch { label: "Fill repeats".into(), commands }) { places } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_score::{Instrument, Note, PPQ};

    fn names(sections: &[Section]) -> Vec<(&str, u32)> {
        sections.iter().map(|s| (s.name.as_str(), s.bars)).collect()
    }

    fn sections(form: &[(&str, u32)]) -> Vec<Section> {
        form.iter().map(|(name, bars)| Section::new(*name, *bars)).collect()
    }

    #[test]
    fn a_form_is_read_and_written_back() {
        let form = parse("intro a:4 b a:2 a", &[]).unwrap();
        assert_eq!(names(&form), [("intro", 4), ("a", 16), ("b", 4), ("a", 8), ("a", 4)]);
        assert_eq!(form.iter().map(|s| s.times).collect::<Vec<_>>(), [1, 4, 1, 2, 1]);
        assert_eq!(to_text(&form), "intro a:4 b a:2 a");
        assert!(parse("a:0", &[]).is_err());
        assert!(parse(":2", &[]).is_err());
        assert!(parse("", &[]).unwrap().is_empty());
    }

    #[test]
    fn sections_keep_their_identity_when_the_form_is_rewritten() {
        let mut old = parse("a:4 b a", &[]).unwrap();
        for (i, s) in old.iter_mut().enumerate() {
            s.id = Id(10 + i as u64);
            s.bars /= 2;
        }
        // Reordered, with a new section and b twice; the length of a pass is remembered.
        let new = parse("b:2 a c a a", &old).unwrap();
        let got: Vec<(&str, u32, u64)> = new.iter().map(|s| (s.name.as_str(), s.bars, s.id.0)).collect();
        assert_eq!(got, [("b", 4, 11), ("a", 2, 10), ("c", 4, 0), ("a", 2, 12), ("a", 2, 0)]);
    }

    #[test]
    fn a_labelled_segment_plays_as_many_times_as_the_form_says() {
        let bar = 4 * PPQ;
        let melody = Track::new("m", Instrument::None)
            .with_segment(Segment::new("a", 0, 2 * bar).with_notes(vec![Note::new(0, PPQ, 60, 100)]))
            .with_segment(Segment::new("b", 2 * bar, bar));
        let drums = Track::new("d", Instrument::None).with_segment(Segment::new("A", 0, bar));
        let comp = Command::AddTrack { track: melody, index: None }.apply(&Composition::default()).unwrap();
        let mut doc = Doc::new(Command::AddTrack { track: drums, index: None }.apply(&comp).unwrap());
        let form = parse("a:4 b a:2", &[]).unwrap();
        assert!(apply_placed(&mut doc, Some(Command::SetStructure { sections: form })));
        // A pass of a is its longest segment, two bars.
        assert_eq!(names(doc.comp().sections()), [("a", 8), ("b", 1), ("a", 4)]);
        assert_eq!(to_text(doc.comp().sections()), "a:4 b a:2");
        let lane = |t: usize| -> Vec<(String, Tick, u32, usize)> {
            doc.comp().tracks()[t].segments().iter().map(|s| (s.name.clone(), s.start, s.repeats + 1, s.notes().len())).collect()
        };
        assert_eq!(lane(0), [("a".to_string(), 0, 4, 1), ("b".into(), 8 * bar, 1, 0), ("a".into(), 9 * bar, 2, 1)]);
        // The one-bar pattern loops under the whole section.
        assert_eq!(lane(1), [("A".to_string(), 0, 8, 0), ("A".into(), 9 * bar, 4, 0)]);
        assert!(place_commands(doc.comp()).is_empty());
        // Once more through the first a, and everything after it moves along.
        let form = parse("a:5 b a:2", doc.comp().sections()).unwrap();
        assert!(apply_placed(&mut doc, Some(Command::SetStructure { sections: form })));
        let starts: Vec<(Tick, u32)> = doc.comp().tracks()[0].segments().iter().map(|s| (s.start, s.repeats + 1)).collect();
        assert_eq!(starts, [(0, 5), (10 * bar, 1), (11 * bar, 2)]);
    }

    #[test]
    fn a_segment_with_several_labels_plays_in_each_of_their_sections() {
        let bar = 4 * PPQ;
        let drums = Track::new("d", Instrument::None)
            .with_segment(Segment::new("a b", 0, bar).with_notes(vec![Note::new(0, PPQ, 36, 100)]))
            .with_segment(Segment::new("c", 0, 2 * bar));
        let melody = Track::new("m", Instrument::None).with_segment(Segment::new("A", 0, 2 * bar)).with_segment(Segment::new("B, C", 2 * bar, bar));
        let comp = Command::AddTrack { track: drums, index: None }.apply(&Composition::default()).unwrap();
        let mut doc = Doc::new(Command::AddTrack { track: melody, index: None }.apply(&comp).unwrap());
        let form = parse("a:2 b c a", &[]).unwrap();
        assert!(apply_placed(&mut doc, Some(Command::SetStructure { sections: form })));
        assert_eq!(names(doc.comp().sections()), [("a", 4), ("b", 1), ("c", 2), ("a", 2)]);
        let lane = |doc: &Doc, t: usize| -> Vec<(String, Tick, u32, usize)> {
            doc.comp().tracks()[t].segments().iter().map(|s| (s.name.clone(), s.start, s.repeats + 1, s.notes().len())).collect()
        };
        // The drum bar loops under both a's and the b, as one linked piece of music.
        assert_eq!(lane(&doc, 0), [("a b".to_string(), 0, 4, 1), ("a b".into(), 4 * bar, 1, 1), ("c".into(), 5 * bar, 1, 0), ("a b".into(), 7 * bar, 2, 1)]);
        assert_eq!(lane(&doc, 1), [("A".to_string(), 0, 2, 0), ("B, C".into(), 4 * bar, 1, 0), ("B, C".into(), 5 * bar, 2, 0), ("A".into(), 7 * bar, 1, 0)]);
        assert!(place_commands(doc.comp()).is_empty());
        // A second, different b on the drum track: which is "the" b is not ours to say,
        // so neither is placed from then on.
        let track = doc.comp().tracks()[0].id;
        assert!(doc.apply(Command::AddSegment { track, segment: Segment::new("B", 20 * bar, bar) }));
        assert!(place_commands(doc.comp()).is_empty());
        assert!(same_labels("a  B", "b,A") && !same_labels("a b", "a"));
    }

    #[test]
    fn an_unlinked_segment_goes_its_own_way() {
        let bar = 4 * PPQ;
        let track = Track::new("m", Instrument::None).with_segment(Segment::new("a", 0, bar).with_notes(vec![Note::new(0, PPQ, 60, 100)]));
        let mut doc = Doc::new(Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap());
        let form = parse("a b a", &[]).unwrap();
        assert!(apply_placed(&mut doc, Some(Command::SetStructure { sections: form })));
        let segs = |doc: &Doc| -> Vec<(Tick, Tick, u32, usize)> {
            doc.comp().tracks()[0].segments().iter().map(|s| (s.start, s.len, s.repeats + 1, s.notes().len())).collect()
        };
        assert_eq!(segs(&doc), [(0, bar, 1, 1), (5 * bar, bar, 1, 1)]);
        let (first, second) = (doc.comp().tracks()[0].segments()[0].id, doc.comp().tracks()[0].segments()[1].id);
        assert!(crate::arrange::can_unlink(doc.comp(), second));
        assert!(crate::arrange::unlink(&mut doc, second));
        assert!(!crate::arrange::can_unlink(doc.comp(), second));
        // Its notes and length are its own, and the form is not measured by it.
        assert!(doc.apply(Command::AddNotes { segment: second, notes: vec![Note::new(PPQ, PPQ, 64, 100)] }));
        assert!(doc.apply(Command::SetSegment { segment: second, name: None, len: Some(3 * bar), repeats: None }));
        assert!(!apply_placed(&mut doc, None));
        assert_eq!(segs(&doc), [(0, bar, 1, 1), (5 * bar, 3 * bar, 1, 2)]);
        // A new form repeats the first a and adds one at the end; the unlinked one
        // rides along with its section and is otherwise left as it is.
        let form = parse("a:2 b a:2 a", doc.comp().sections()).unwrap();
        assert!(apply_placed(&mut doc, Some(Command::SetStructure { sections: form })));
        assert_eq!(names(doc.comp().sections()), [("a", 2), ("b", 4), ("a", 2), ("a", 1)]);
        assert_eq!(segs(&doc), [(0, bar, 2, 1), (6 * bar, 3 * bar, 1, 2), (8 * bar, bar, 1, 1)]);
        assert_eq!(fill_repeats(&mut doc, first), 2);
        assert_eq!(segs(&doc).len(), 3);
        // Relinked, it is the form's again: the same music, as often as its section says.
        assert!(crate::arrange::relink(&mut doc, second));
        assert_eq!(segs(&doc), [(0, bar, 2, 1), (6 * bar, bar, 2, 1), (8 * bar, bar, 1, 1)]);
        assert!(doc.comp().tracks()[0].segments().iter().all(|s| s.link.is_some() && !s.free));
    }

    #[test]
    fn one_pass_of_a_repeated_segment_can_be_unlinked() {
        let bar = 4 * PPQ;
        let track = Track::new("m", Instrument::None)
            .with_segment(Segment::new("a", 0, bar).with_notes(vec![Note::new(0, PPQ, 60, 100)]))
            .with_segment(Segment::new("loose", 20 * bar, bar));
        let mut doc = Doc::new(Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap());
        // Any segment can be unlinked, labelled by the form or not.
        assert!(crate::arrange::can_unlink(doc.comp(), doc.comp().tracks()[0].segments()[1].id));
        let form = parse("a:4 b a:2", &[]).unwrap();
        assert!(apply_placed(&mut doc, Some(Command::SetStructure { sections: form })));
        let segs = |doc: &Doc| -> Vec<(Tick, u32, usize, bool)> {
            doc.comp().tracks()[0].segments().iter().filter(|s| s.name == "a").map(|s| (s.start, s.repeats + 1, s.notes().len(), s.free)).collect()
        };
        assert_eq!(segs(&doc), [(0, 4, 1, false), (8 * bar, 2, 1, false)]);
        // The third of the four passes, and then the first of the last two.
        let first = doc.comp().tracks()[0].segments()[0].id;
        let third = crate::arrange::unlink_pass(&mut doc, first, 2).unwrap();
        let last = doc.comp().tracks()[0].segments().iter().find(|s| s.start == 8 * bar).unwrap().id;
        assert_eq!(crate::arrange::unlink_pass(&mut doc, last, 0), Some(last));
        let cut = [(0, 2, 1, false), (2 * bar, 1, 1, true), (3 * bar, 1, 1, false), (8 * bar, 1, 1, true), (9 * bar, 1, 1, false)];
        assert_eq!(segs(&doc), cut);
        // The form has nothing to put right, and the passes differ from then on.
        assert!(!apply_placed(&mut doc, None));
        assert!(doc.apply(Command::AddNotes { segment: third, notes: vec![Note::new(PPQ, PPQ, 64, 100)] }));
        assert!(doc.apply(Command::AddNotes { segment: first, notes: vec![Note::new(2 * PPQ, PPQ, 67, 100), Note::new(3 * PPQ, PPQ, 69, 100)] }));
        let notes: Vec<usize> = segs(&doc).iter().map(|s| s.2).collect();
        assert_eq!(notes, [3, 2, 3, 1, 3]);
        assert!(!apply_placed(&mut doc, None));
        doc.undo();
        doc.undo();
        doc.undo();
        doc.undo();
        assert_eq!(segs(&doc), [(0, 4, 1, false), (8 * bar, 2, 1, false)]);
    }

    #[test]
    fn a_segment_is_copied_to_every_repeat_of_its_section() {
        let bar = 4 * PPQ;
        let verse = Segment::new("verse", 4 * bar + PPQ, 2 * bar).with_notes(vec![Note::new(0, PPQ, 60, 100)]);
        let stale = Segment::new("old", 20 * bar + PPQ, bar);
        let track = Track::new("t", Instrument::None).with_segment(verse).with_segment(stale);
        let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
        let form = sections(&[("intro", 4), ("a", 8), ("b", 8), ("a", 8), ("a", 8)]);
        let mut doc = Doc::new(Command::SetStructure { sections: form }.apply(&comp).unwrap());
        let id = doc.comp().tracks()[0].segments()[0].id;
        assert_eq!(fill_repeats(&mut doc, id), 3);
        let segs: Vec<(String, Tick, usize)> =
            doc.comp().tracks()[0].segments().iter().map(|s| (s.name.clone(), s.start, s.notes().len())).collect();
        // The stale segment at the same spot in the second A is replaced.
        assert_eq!(
            segs,
            [("verse".into(), 4 * bar + PPQ, 1), ("verse".into(), 20 * bar + PPQ, 1), ("verse".into(), 28 * bar + PPQ, 1)]
        );
        // The copies are linked: a note drawn in the last A appears in all three.
        let last = doc.comp().tracks()[0].segments()[2].id;
        assert!(doc.apply(Command::AddNotes { segment: last, notes: vec![Note::new(PPQ, PPQ, 64, 100)] }));
        assert!(doc.comp().tracks()[0].segments().iter().all(|s| s.notes().len() == 2));
        // Filling again makes no pile of duplicates, and undo takes the edit back everywhere.
        assert_eq!(fill_repeats(&mut doc, last), 3);
        assert_eq!(doc.comp().tracks()[0].segments().len(), 3);
        doc.undo();
        doc.undo();
        assert!(doc.comp().tracks()[0].segments().iter().all(|s| s.notes().len() == 1));
        // A segment labelled "b" sitting in the intro goes to B; one labelled "a" sitting
        // past the form goes to all three A's.
        let labelled = |name: &str, start: Tick| {
            let track = Track::new("t", Instrument::None).with_segment(Segment::new(name, start, bar));
            let comp = Command::AddTrack { track, index: None }.apply(&Composition::default()).unwrap();
            let form = sections(&[("Intro", 4), ("A", 8), ("B", 8), ("A", 8), ("A", 8)]);
            let mut doc = Doc::new(Command::SetStructure { sections: form }.apply(&comp).unwrap());
            let id = doc.comp().tracks()[0].segments()[0].id;
            assert!(can_fill(doc.comp(), id));
            let n = fill_repeats(&mut doc, id);
            let starts: Vec<Tick> = doc.comp().tracks()[0].segments().iter().map(|s| s.start).collect();
            (n, starts, doc.comp().tracks()[0].segments().iter().all(|s| s.link.is_some()))
        };
        assert_eq!(labelled("b", 0), (1, vec![12 * bar], false));
        assert_eq!(labelled("a", 50 * bar), (3, vec![4 * bar, 20 * bar, 28 * bar], true));
        // Written back to back and labelled, segments are laid out when the form is set.
        let mut track = Track::new("t", Instrument::None);
        for (i, name) in ["intro", "A", "b", "A"].iter().enumerate() {
            let notes = vec![Note::new(0, PPQ, 60 + i as u8, 100)];
            // The two A's differ only on the second track.
            track = track.with_segment(Segment::new(*name, i as Tick * bar, bar).with_notes(notes));
        }
        let one = Track::new("u", Instrument::None).with_segment(Segment::new("a", 0, bar)).with_segment(Segment::new("free", 2 * bar, bar));
        let two = Command::AddTrack { track: one, index: None }.apply(&Composition::default()).unwrap();
        let two = Command::AddTrack { track, index: None }.apply(&two).unwrap();
        let mut doc = Doc::new(two);
        let form = parse("Intro A B A A", &[]).unwrap();
        assert!(apply_placed(&mut doc, Some(Command::SetStructure { sections: form })));
        let lane = |doc: &Doc, t: usize| -> Vec<(String, Tick)> { doc.comp().tracks()[t].segments().iter().map(|s| (s.name.clone(), s.start)).collect() };
        assert_eq!(lane(&doc, 0), [("a".to_string(), bar), ("free".into(), 2 * bar), ("a".into(), 3 * bar), ("a".into(), 4 * bar)]);
        // Two different A's on one track are left alone.
        assert_eq!(lane(&doc, 1), [("intro".to_string(), 0), ("A".into(), bar), ("b".into(), 2 * bar), ("A".into(), 3 * bar)]);
        // Nothing more to do the second time, and it was all one undo step.
        assert!(place_commands(doc.comp()).is_empty());
        doc.undo();
        assert!(doc.comp().sections().is_empty());
        assert_eq!(lane(&doc, 0)[0], ("a".to_string(), 0));
        // A segment outside any section has no repeats.
        let (mut doc2, _) = (Doc::new(comp), ());
        let id = doc2.comp().tracks()[0].segments()[0].id;
        assert!(!can_fill(doc2.comp(), id));
        assert_eq!(fill_repeats(&mut doc2, id), 0);
    }
}
