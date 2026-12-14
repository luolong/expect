use std::fs::File;
use std::io::{stderr, stdin, stdout, BufRead, BufReader, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use crate::align::{Aligner, Window};
use crate::ansi::strip;
use crate::error::CliError;
use crate::library::Library;
use crate::matcher::Strategy;
use crate::options::{load_settings, Command, Options};

mod align;
mod ansi;
mod datetime;
mod error;
mod library;
mod matcher;
mod options;
mod pattern;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is_broken_pipe() => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::from(error.kind().exit_code())
        }
    }
}

fn run() -> Result<(), CliError> {
    let options = Options::parse();

    if let Some(command) = options.command.as_ref() {
        return match command {
            Command::Completion(completion) => {
                let mut out = stdout().lock();
                let mut report = stderr();
                completion
                    .run_split("expect", &mut out, &mut report)
                    .map_err(|error| {
                        CliError::internal(format!("generating completion: {error}"))
                    })?;
                Ok(())
            }
            Command::Manpage(manpage) => {
                let page = manpage
                    .render()
                    .map_err(|error| CliError::internal("rendering man page").with_source(error))?;
                match &manpage.out_file {
                    Some(path) if path != Path::new("-") => {
                        std::fs::write(path, page).map_err(|error| {
                            CliError::output(format!("Writing man page: {}", path.display()))
                                .with_source(error)
                        })?;
                    }
                    _ => print!("{page}"),
                }
                Ok(())
            }
        };
    }

    let settings = load_settings()
        .map_err(|error| CliError::config("loading configuration").with_source(error))?;
    let effective = options
        .effective(&settings)
        .map_err(|error| CliError::config("resolving settings").with_source(error))?;
    let library = library(
        effective.patterns_dir.as_deref(),
        &effective.patterns,
        &effective.define,
    )
    .map_err(|error| CliError::pattern("loading token library").with_source(error))?;

    let filename = effective
        .from_file
        .as_ref()
        .ok_or_else(|| CliError::usage("an expected input file is required"))?;
    let reader = BufReader::new(File::open(filename).map_err(|error| {
        CliError::input(format!("Opening file: {}", filename.display())).with_source(error)
    })?);

    filter_matching_lines(
        reader,
        filename,
        effective.strategy,
        &library,
        effective.window,
    )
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

/// Flush pending output when input pauses for at least this long.
const SPARSE_GAP: Duration = Duration::from_millis(50);
/// Flush an unexpected line immediately when the previous one was this long ago.
const SPARSE_ANOMALY_GAP: Duration = Duration::from_millis(50);
/// Flush at least this often during a continuous flood.
const MAX_FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// Flush after this many pending unexpected lines.
const FLUSH_LINES: usize = 64;

/// Flush on input pauses or sparse anomalies, and batch during floods.
/// A trailing burst followed by an indefinite pause is flushed by the next
/// line or EOF.
fn filter_matching_lines(
    mut expected_input: impl BufRead,
    expected_name: &Path,
    strategy: Strategy,
    library: &Library,
    window: Window,
) -> Result<(), CliError> {
    let stdout = stdout();
    let line_buffered = stdout.is_terminal();
    let mut out = BufWriter::new(stdout.lock());

    let mut expected = Vec::new();
    let mut raw = Vec::new();
    let mut line_number = 0usize;
    loop {
        raw.clear();
        if expected_input
            .read_until(b'\n', &mut raw)
            .map_err(|error| {
                CliError::input(format!(
                    "Reading expected input: {}",
                    expected_name.display()
                ))
                .with_source(error)
            })?
            == 0
        {
            break;
        }
        line_number += 1;
        let text = String::from_utf8_lossy(&raw);
        let line = text.trim_end_matches(['\n', '\r']);
        expected.push(strategy.compile(&strip(line), library).map_err(|error| {
            CliError::pattern(format!(
                "Compiling expected line {line_number} of {}",
                expected_name.display()
            ))
            .with_source(error)
        })?);
    }

    let mut aligner = Aligner::new(expected, window);

    let stdin = stdin();
    let mut input = stdin.lock();
    let mut raw = Vec::new();

    let mut last_line_at: Option<Instant> = None;
    let mut last_anomaly_at: Option<Instant> = None;
    let mut last_flush_at = Instant::now();
    let mut pending_lines = 0usize;

    loop {
        raw.clear();
        match input.read_until(b'\n', &mut raw) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                eprintln!("Warning: reading stdin: {error}");
                break;
            }
        }

        let now = Instant::now();
        let gap = last_line_at.map_or(SPARSE_GAP, |last| now.duration_since(last));
        last_line_at = Some(now);

        let text = String::from_utf8_lossy(&raw);
        let line = text.trim_end_matches(['\n', '\r']);
        let stripped = strip(line);

        if cfg!(debug_assertions) {
            if let Some(expected) = aligner.current() {
                eprintln!("Comparing: '{expected}' <=> '{line}'");
            }
        }

        if !aligner.consume(&stripped) {
            let anomaly_gap =
                last_anomaly_at.map_or(SPARSE_ANOMALY_GAP, |last| now.duration_since(last));
            last_anomaly_at = Some(now);

            out.write_all(&raw).map_err(write_error)?;
            pending_lines += 1;

            if line_buffered
                || gap >= SPARSE_GAP
                || anomaly_gap >= SPARSE_ANOMALY_GAP
                || pending_lines >= FLUSH_LINES
                || now.duration_since(last_flush_at) >= MAX_FLUSH_INTERVAL
            {
                out.flush().map_err(write_error)?;
                pending_lines = 0;
                last_flush_at = now;
            }
        }

        if pending_lines > 0
            && (line_buffered
                || gap >= SPARSE_GAP
                || pending_lines >= FLUSH_LINES
                || now.duration_since(last_flush_at) >= MAX_FLUSH_INTERVAL)
        {
            out.flush().map_err(write_error)?;
            pending_lines = 0;
            last_flush_at = now;
        }
    }

    if pending_lines > 0 {
        out.flush().map_err(write_error)?;
    }
    Ok(())
}

fn write_error(error: std::io::Error) -> CliError {
    if error.kind() == std::io::ErrorKind::BrokenPipe {
        CliError::broken_pipe()
    } else {
        CliError::output("Writing stdout").with_source(error)
    }
}
