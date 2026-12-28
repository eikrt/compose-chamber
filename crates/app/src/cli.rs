//! Command-line front end: render, play, convert.

use anyhow::{Context, Result, bail};
use cc_engine::{AudioPool, FontCache, Msg, Playback, build_graph, find_default_soundfont, live, render};
use cc_io::wav::WavFormat;
use cc_io::{midi, project};
use cc_plugins::{Rack, scan};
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
  compose-chamber plugins                      look for VST3 plugins and list them
  compose-chamber bundle INPUT FOLDER          write a project into FOLDER with its SoundFonts
  compose-chamber pack-plugins PROJECT FOLDER  copy the plugins a project uses into FOLDER

INPUT is a project directory or a .mid file. For convert, OUTPUT ending in .mid
is written as a MIDI file; anything else as a project directory.

Options:
  --sf2 FILE       SoundFont for tracks that do not name their own
                   (default: $CC_SOUNDFONT, then the system soundfonts folder)
  --rate HZ        sample rate for render (default 48000)
  --format FMT     16, 24 or float for render (default 16)
  -h, --help       this text

The folder bundle fills is a project that carries its SoundFonts, the default one
too, and opens as it is on another machine.

Plugins are looked for in $VST3_PATH, ~/.vst3, the Nix profiles and the system's
lib/vst3 folders. The folder pack-plugins fills can be dropped into any of them
on another machine.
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

/// The recorded sound of a project that was loaded from `input`.
fn audio(comp: &Composition, input: &Path) -> AudioPool {
    let mut pool = AudioPool::new();
    if let Some(dir) = project_dir(input) {
        for problem in crate::clips::load_all(comp, &dir, &mut pool) {
            eprintln!("warning: silent segment: {problem}");
        }
    }
    pool
}

/// The project directory a path names: itself, or the folder of its `project.json`.
pub fn project_dir(path: &Path) -> Option<PathBuf> {
    if is_midi(path) {
        None
    } else if path.is_dir() {
        Some(path.to_path_buf())
    } else {
        path.parent().map(PathBuf::from)
    }
}

/// The plugins of a project that was loaded from `input`, ready to be started as
/// they were saved.
fn plugins(input: &Path) -> Rack {
    let mut rack = Rack::new(crate::plugins::catalog());
    if let Some(dir) = project_dir(input) {
        rack.set_states(project::load_plugin_states(&dir));
    }
    rack
}

/// Look for plugins and print what there is.
fn list_plugins() -> Result<()> {
    let (catalog, scanned) = crate::plugins::refresh(crate::plugins::catalog())?;
    for p in catalog.plugins() {
        let kind = if p.instrument { "instrument" } else { "effect" };
        println!("{:<10}  {}  ({})  {}", kind, p.name, p.vendor, p.path.display());
    }
    for (path, error) in catalog.problems() {
        eprintln!("warning: {}: {error}", path.display());
    }
    println!("{} plugins in {} bundles, {scanned} looked into now", catalog.plugins().len(), catalog.entries.len());
    Ok(())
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
    let mut rack = plugins(input);
    let (graph, warnings) = build_graph(&comp, rate, &mut fonts(args)?, &mut rack);
    let mut pool = audio(&comp, input);
    if !warnings.is_empty() && warnings.len() == comp.tracks().len() && comp.audio_files().is_empty() {
        bail!("no track can sound:\n  {}", warnings.join("\n  "));
    }
    for w in &warnings {
        eprintln!("warning: silent track: {w}");
    }
    let samples = render::render(&comp, graph, &mut pool, rate, 10.0);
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
    let mut rack = plugins(input);
    let (graph, warnings) = build_graph(&comp, rate, &mut fonts(args)?, &mut rack);
    for w in &warnings {
        eprintln!("warning: silent track: {w}");
    }
    let (playback, _) = Playback::compile_with_audio(&comp, rate, &mut audio(&comp, input));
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
    if is_midi(output) {
        return midi::export_file(&comp, output);
    }
    project::save(output, &comp)?;
    if let Some(dir) = project_dir(input) {
        let slots = crate::audio::plugin_slots(&comp);
        let states: Vec<_> = project::load_plugin_states(&dir).into_iter().filter(|(id, _)| slots.contains(id)).collect();
        project::save_plugin_states(output, &states)?;
    }
    crate::clips::save_all(&comp, output, &audio(&comp, input))
}

/// Write a project into a folder of its own, with the SoundFonts it plays.
fn bundle(args: &Args, input: &Path, output: &Path) -> Result<()> {
    let comp = load(input)?;
    let default = fonts(args)?.default;
    let slots = crate::audio::plugin_slots(&comp);
    let states: Vec<_> = project_dir(input)
        .map(|dir| project::load_plugin_states(&dir).into_iter().filter(|(id, _)| slots.contains(id)).collect())
        .unwrap_or_default();
    let bundle = crate::bundle::export(&comp, default.as_deref(), &audio(&comp, input), &states, output)?;
    for name in &bundle.copied {
        println!("copied   {name}");
    }
    for name in &bundle.present {
        println!("present  {name}");
    }
    for problem in &bundle.problems {
        eprintln!("warning: left out: {problem}");
    }
    println!("{}: {}", output.display(), bundle.summary());
    Ok(())
}

/// Copy the bundles of the plugins a project uses into a folder.
fn pack_plugins(input: &Path, output: &Path) -> Result<()> {
    let comp = load(input)?;
    let (catalog, _) = crate::plugins::refresh(crate::plugins::catalog())?;
    let pack = crate::plugins::export_pack(&comp, &catalog, output)?;
    for name in &pack.copied {
        println!("copied   {name}");
    }
    for name in &pack.present {
        println!("present  {name}");
    }
    for problem in &pack.problems {
        eprintln!("warning: left out: {problem}");
    }
    println!("{} of {} bundles in {}", pack.copied.len() + pack.present.len(), pack.copied.len() + pack.present.len() + pack.problems.len(), output.display());
    Ok(())
}

/// Run a subcommand. Returns `Ok(false)` if the arguments ask for the editor instead.
pub fn run(args: &Args) -> Result<bool> {
    let pos: Vec<&Path> = args.positional.iter().map(Path::new).collect();
    match (args.positional.first().map(String::as_str), &pos[..]) {
        (Some("render"), [_, input, output]) => render(args, input, output)?,
        (Some("play"), [_, input]) => play(args, input)?,
        (Some("convert"), [_, input, output]) => convert(input, output)?,
        (Some("plugins"), [_]) => list_plugins()?,
        (Some("bundle"), [_, input, output]) => bundle(args, input, output)?,
        (Some("pack-plugins"), [_, input, output]) => pack_plugins(input, output)?,
        // What the scan runs for each bundle, so that one that crashes takes only
        // that process with it.
        (Some(scan::SCAN_COMMAND), [_, bundle]) => scan::scan_here(bundle)?,
        (Some(cmd @ ("render" | "play" | "convert" | "bundle" | "pack-plugins")), _) => {
            bail!("wrong number of arguments for {cmd}\n\n{USAGE}")
        }
        (_, [] | [_]) => return Ok(false),
        _ => bail!("unexpected arguments\n\n{USAGE}"),
    }
    Ok(true)
}
