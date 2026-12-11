use std::fs::File;
use std::io::{stderr, stdin, stdout, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::align::{Aligner, Window};
use crate::ansi::strip;
use crate::library::Library;
use crate::matcher::Strategy;
use crate::options::{load_settings, Command, Options};

mod align;
mod ansi;
mod datetime;
mod library;
mod matcher;
mod options;
mod pattern;

fn main() -> anyhow::Result<()> {
    let options = Options::parse();

    if let Some(command) = options.command.as_ref() {
        return match command {
            Command::Completion(completion) => {
                let mut out = stdout().lock();
                let mut report = stderr();
                completion.run_split("expect", &mut out, &mut report)?;
                Ok(())
            }
            Command::Manpage(manpage) => {
                let page = manpage.render()?;
                match &manpage.out_file {
                    Some(path) if path != Path::new("-") => {
                        std::fs::write(path, page)
                            .with_context(|| format!("Writing man page: {}", path.display()))?;
                    }
                    _ => print!("{page}"),
                }
                Ok(())
            }
        };
    }

    let settings = load_settings()?;
    let effective = options.effective(&settings)?;
    let library = library(
        effective.patterns_dir.as_deref(),
        &effective.patterns,
        &effective.define,
    )?;

    if let Some(filename) = &effective.from_file {
        let file = File::open(filename)
            .with_context(|| format!("Opening file: {}", filename.display()))?;

        let reader: &mut dyn BufRead = &mut BufReader::new(file);
        filter_matching_lines(reader, effective.strategy, &library, effective.window)
    } else {
        let args = effective.args.join(" ");
        let expected_input = args.as_bytes();
        let reader: &mut dyn BufRead = &mut BufReader::new(expected_input);
        filter_matching_lines(reader, effective.strategy, &library, effective.window)
    }
}

/// Build the token library: the core set, then the extended directory, then any
/// per-invocation files and one-off definitions. Later layers override earlier
/// ones by name.
fn library(
    dir: Option<&Path>,
    files: &[PathBuf],
    definitions: &[String],
) -> anyhow::Result<Library> {
    let mut library = Library::core()?;

    let extended = match dir {
        Some(dir) => Some(dir.to_path_buf()),
        None => Library::extended_dir(),
    };
    if let Some(dir) = extended {
        library.extend(Library::load_dir(&dir)?);
    }

    for path in files {
        library.extend(Library::load(path)?);
    }

    for definition in definitions {
        library.extend(Library::define(definition)?);
    }

    Ok(library)
}

fn filter_matching_lines(
    expected_input: &mut dyn BufRead,
    strategy: Strategy,
    library: &Library,
    window: Window,
) -> anyhow::Result<()> {
    let mut out = stdout().lock();

    let expected = expected_input
        .lines()
        .map_while(Result::ok)
        .map(|line| strategy.compile(&strip(&line), library))
        .collect::<anyhow::Result<Vec<_>>>()?;

    let mut aligner = Aligner::new(expected, window);

    for actual_line in stdin().lines().map_while(Result::ok) {
        let stripped = strip(&actual_line);

        if cfg!(debug_assertions) {
            if let Some(expected) = aligner.current() {
                eprintln!("Comparing: '{expected}' <=> '{actual_line}'");
            }
        }

        for unexpected in aligner.consume(&actual_line, &stripped) {
            writeln!(out, "{unexpected}")?;
        }
    }

    for unexpected in aligner.finish() {
        writeln!(out, "{unexpected}")?;
    }

    Ok(())
}
