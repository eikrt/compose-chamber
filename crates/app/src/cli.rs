//! Command-line front end: render, play, convert.

use anyhow::{Context, Result, bail};
use cc_engine::{FontCache, Msg, Playback, build_graph, find_default_soundfont, live, render};
use cc_io::wav::WavFormat;
use cc_io::{midi, project};
use cc_score::Composition;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

pub const USAGE: &str = "\
Compose Chamber

Usage:
  compose-chamber [PROJECT | FILE.mid]         open the editor
  compose-chamber render INPUT OUTPUT.wav      render to a WAV file
  compose-chamber play INPUT                   play through the default audio device
  compose-chamber convert INPUT OUTPUT         convert between project and MIDI file

INPUT is a project directory or a .mid file. For convert, OUTPUT ending in .mid
is written as a MIDI file; anything else as a project directory.

Options:
  --sf2 FILE       SoundFont for tracks that do not name their own
                   (default: $CC_SOUNDFONT, then the system soundfonts folder)
  --rate HZ        sample rate for render (default 48000)
  --format FMT     16, 24 or float for render (default 16)
  -h, --help       this text
";

#[derive(Debug, Default)]
pub struct Args {
    pub positional: Vec<String>,
    pub sf2: Option<PathBuf>,
    pub rate: Option<u32>,
    pub format: Option<String>,
    pub help: bool,
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args> {
    let mut out = Args::default();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().with_context(|| format!("{name} needs a value"));
        match a.as_str() {
            "-h" | "--help" => out.help = true,
            "--sf2" => out.sf2 = Some(value("--sf2")?.into()),
            "--rate" => {
                let v = value("--rate")?;
                let rate: u32 = v.parse().ok().filter(|r| (8000..=384_000).contains(r))
                    .with_context(|| format!("--rate {v}: expected a sample rate in Hz"))?;
                out.rate = Some(rate);
            }
            "--format" => out.format = Some(value("--format")?),
            s if s.starts_with('-') && s.len() > 1 => bail!("unknown option {s}"),
            _ => out.positional.push(a),
        }
    }
    Ok(out)
}

pub fn is_midi(path: &Path) -> bool {
    path.extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("mid") || x.eq_ignore_ascii_case("midi"))
}

pub fn load(path: &Path) -> Result<Composition> {
    if is_midi(path) { midi::import_file(path) } else { project::load(path) }
}

pub fn fonts(args: &Args) -> Result<FontCache> {
    if let Some(p) = &args.sf2 {
        if !p.is_file() {
            bail!("SoundFont {} not found", p.display());
        }
    }
    Ok(FontCache::new(args.sf2.clone().or_else(find_default_soundfont)))
}

fn render(args: &Args, input: &Path, output: &Path) -> Result<()> {
    let format = match args.format.as_deref() {
        None | Some("16") => WavFormat::Pcm16,
        Some("24") => WavFormat::Pcm24,
        Some("float") => WavFormat::Float32,
        Some(other) => bail!("--format {other}: expected 16, 24 or float"),
    };
    let rate = args.rate.unwrap_or(48000);
    let comp = load(input)?;
    let (graph, warnings) = build_graph(&comp, rate, &mut fonts(args)?);
    if !warnings.is_empty() && warnings.len() == comp.tracks().len() {
        bail!("no track can sound:\n  {}", warnings.join("\n  "));
    }
    for w in &warnings {
        eprintln!("warning: silent track: {w}");
    }
    let samples = render::render(&comp, graph, rate, 10.0);
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    cc_io::wav::write(output, &samples, 2, rate, format)?;
    println!(
        "{}: {:.1} s, {} tracks, {} notes, peak {:.1} dBFS",
        output.display(),
        samples.len() as f64 / 2.0 / rate as f64,
        comp.tracks().len(),
        comp.note_count(),
        20.0 * peak.max(1e-9).log10()
    );
    if peak > 1.0 && format != WavFormat::Float32 {
        eprintln!("warning: the mix clips; lower track gains or use --format float");
    }
    Ok(())
}

fn play(args: &Args, input: &Path) -> Result<()> {
    let comp = load(input)?;
    let mut out = live::start()?;
    let rate = out.controller.sample_rate;
    let (graph, warnings) = build_graph(&comp, rate, &mut fonts(args)?);
    for w in &warnings {
        eprintln!("warning: silent track: {w}");
    }
    let playback = Playback::compile(&comp, rate);
    let total = playback.length as f64 / rate as f64;
    let ctl = &mut out.controller;
    ctl.send(Msg::SetGraph(Box::new(graph)));
    ctl.send(Msg::SetPlayback(Box::new(playback)));
    ctl.send(Msg::Play);
    println!("playing on {} at {rate} Hz, {total:.1} s (Ctrl-C to stop)", out.device_name);
    // The engine clears `playing` when it reaches the end; wait for it to start first.
    let mut started = false;
    loop {
        std::thread::sleep(Duration::from_millis(50));
        ctl.collect_garbage();
        let playing = ctl.shared.playing.load(Ordering::Relaxed);
        started |= playing;
        if started && !playing {
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(1500)); // let the last notes ring out
    Ok(())
}

fn convert(input: &Path, output: &Path) -> Result<()> {
    let comp = load(input)?;
    if is_midi(output) { midi::export_file(&comp, output) } else { project::save(output, &comp) }
}

/// Run a subcommand. Returns `Ok(false)` if the arguments ask for the editor instead.
pub fn run(args: &Args) -> Result<bool> {
    let pos: Vec<&Path> = args.positional.iter().map(Path::new).collect();
    match (args.positional.first().map(String::as_str), &pos[..]) {
        (Some("render"), [_, input, output]) => render(args, input, output)?,
        (Some("play"), [_, input]) => play(args, input)?,
        (Some("convert"), [_, input, output]) => convert(input, output)?,
        (Some(cmd @ ("render" | "play" | "convert")), _) => {
            bail!("wrong number of arguments for {cmd}\n\n{USAGE}")
        }
        (_, [] | [_]) => return Ok(false),
        _ => bail!("unexpected arguments\n\n{USAGE}"),
    }
    Ok(true)
}
