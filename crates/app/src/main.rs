mod app;
mod arrange;
mod audio;
mod bundle;
mod cli;
mod clips;
mod config;
mod doc;
mod drums;
mod form;
mod midi_in;
mod pianoroll;
mod plugins;
mod staff;

use anyhow::Result;
use std::path::PathBuf;

// Debug builds abort if the audio callback allocates (see cc_engine::live).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

fn main() -> Result<()> {
    let args = cli::parse(std::env::args().skip(1))?;
    if args.help {
        print!("{}", cli::USAGE);
        return Ok(());
    }
    if cli::run(&args)? {
        return Ok(());
    }
    // No subcommand: open the editor, on a project or MIDI file if one was named.
    let (comp, path) = match args.positional.first().map(PathBuf::from) {
        Some(p) if cli::is_midi(&p) => (cli::load(&p)?, None),
        Some(p) if p.exists() => {
            let comp = cli::load(&p)?;
            let dir = if p.is_dir() { p } else { p.parent().map(PathBuf::from).unwrap_or(p) };
            (comp, Some(dir))
        }
        // A project that does not exist yet: start empty and save there.
        Some(p) => (app::starter(), Some(p)),
        None => (app::starter(), None),
    };
    if let Some(font) = &args.sf2 {
        anyhow::ensure!(font.is_file(), "SoundFont {} not found", font.display());
    }
    app::run(comp, path, args.sf2)
}
