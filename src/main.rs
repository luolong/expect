use std::fs::File;
use std::io::{stderr, stdin, stdout, BufRead, BufReader, Cursor, Write};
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

    let reader: Box<dyn BufRead> = match &effective.from_file {
        Some(filename) => {
            Box::new(BufReader::new(File::open(filename).with_context(|| {
                format!("Opening file: {}", filename.display())
            })?))
        }
        None => Box::new(BufReader::new(Cursor::new(effective.args.join(" ")))),
    };

    filter_matching_lines(reader, effective.strategy, &library, effective.window)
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

    if let Some(dir) = dir.map(Path::to_path_buf).or_else(Library::extended_dir) {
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
    expected_input: impl BufRead,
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
