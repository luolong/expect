use std::path::{Path, PathBuf};

use anyhow::Context;
use derive_getters::Getters;
use usage_rs::completion::Completion;
use usage_rs::config::{resolve, EnvLayer, FileLayer, FileScope, Layers, WarningKind, XdgBase};
use usage_rs::spec::ValueEnum as _;
use usage_rs::{Args, Cli, Subcommands};

use crate::align::Window;
use crate::matcher::Strategy;

/// Filter expected lines out of stdin and print only the unexpected ones.
#[derive(Debug, Getters, Cli)]
#[usage(
    bin = "expect",
    version,
    arg_required_else_help,
    completion,
    config = Settings
)]
pub struct Options {
    /// Expected input file
    #[usage(arg, value_name = "FILE")]
    from_file: Option<PathBuf>,

    /// Strategy used to match expected lines against actual input
    #[usage(short, long, value_enum)]
    strategy: Option<Strategy>,

    /// Add a token library file for `pattern` matching (repeatable)
    #[usage(short, long, value_name = "FILE")]
    patterns: Vec<PathBuf>,

    /// Define a one-off token for `pattern` matching, as NAME=REGEX (repeatable)
    #[usage(short = 'D', long, value_name = "NAME=REGEX")]
    define: Vec<String>,

    /// Override the extended patterns directory
    #[usage(long, value_name = "DIR")]
    patterns_dir: Option<PathBuf>,

    /// Optional cap: earlier expected lines to search for a repeated block
    /// (default: all previous)
    #[usage(short = 'B', long = "backtracking-context", value_name = "N")]
    back: Option<usize>,

    /// Optional cap: later expected lines to search for a missing line
    /// (default: all remaining)
    #[usage(short = 'A', long = "look-ahead-context", value_name = "N")]
    ahead: Option<usize>,

    /// Optional cap for both directions; overridden by
    /// --backtracking-context or --look-ahead-context
    #[usage(short = 'C', long = "context-window", value_name = "N")]
    context: Option<usize>,

    #[getter(skip)]
    #[usage(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommands)]
pub enum Command {
    /// Generate shell completions
    Completion(Completion),
    /// Generate a man page
    Manpage(Manpage),
}

#[derive(Debug, Args)]
pub struct Manpage {
    /// Manual section number (default: 1)
    #[usage(short, long, default = "1")]
    pub section: u8,

    /// Output file path, or "-" for stdout (default)
    #[usage(short, long, value_name = "FILE")]
    pub out_file: Option<PathBuf>,
}

impl Manpage {
    pub fn render(&self) -> anyhow::Result<String> {
        let spec =
            usage::Spec::parse_str_with_path(&Options::to_kdl(), Path::new("expect.usage.kdl"))
                .map_err(|err| anyhow::anyhow!("building man page spec: {err}"))?;

        let mut page = usage::docs::manpage::ManpageRenderer::new(spec)
            .with_section(self.section)
            .render()
            .map_err(|err| anyhow::anyhow!("rendering man page: {err}"))?;
        page.push_str(EXAMPLES);
        Ok(page)
    }
}

const EXAMPLES: &str = r#"
.SH EXAMPLES
Filter standard output using an exact expected list:
.PP
.nf
expect expected.txt < actual.log
.fi
.PP
Treat each expected line as a regular expression:
.PP
.nf
expect -s regex expected.regex < actual.log
.fi
.PP
Use pattern matching with a one-off token:
.PP
.nf
expect -s pattern -D 'TRACE=[0-9a-f]{16}' expected.patterns < actual.log
.fi
"#;

/// Settings that may come from the environment or a config file.
///
/// Flags still win over these. The config file is `expect.toml` in the current
/// directory or any parent, or `expect/config.toml` under the XDG config
/// directory.
#[allow(clippy::duplicated_attributes)]
#[derive(Debug, usage_rs::Config)]
#[usage(
    file(path = "expect/config.toml", xdg = "config", format = "toml"),
    file(path = "expect.toml", findup, scope = "project", format = "toml")
)]
pub struct Settings {
    /// Matching strategy
    #[usage(
        env = "EXPECT_STRATEGY",
        default = "exact",
        choices("exact", "regex", "pattern")
    )]
    pub strategy: String,

    /// Earlier expected lines to search for a repeated block
    #[usage(env = "EXPECT_BACKTRACKING_CONTEXT")]
    pub back: Option<usize>,

    /// Later expected lines to search for a missing line
    #[usage(env = "EXPECT_LOOK_AHEAD_CONTEXT")]
    pub ahead: Option<usize>,

    /// Symmetric cap for both directions
    #[usage(env = "EXPECT_CONTEXT_WINDOW")]
    pub context: Option<usize>,

    /// Extended patterns directory
    #[usage(env = "EXPECT_PATTERNS_DIR")]
    pub patterns_dir: Option<PathBuf>,

    /// Token library files
    #[usage(env = "EXPECT_PATTERNS", parse = "list_by_comma")]
    pub patterns: Option<Vec<PathBuf>>,

    /// One-off token definitions as NAME=REGEX
    #[usage(env = "EXPECT_DEFINE", parse = "list_by_comma")]
    pub define: Option<Vec<String>>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            strategy: "exact".to_string(),
            back: None,
            ahead: None,
            context: None,
            patterns_dir: None,
            patterns: None,
            define: None,
        }
    }
}

pub struct Effective {
    pub from_file: Option<PathBuf>,
    pub strategy: Strategy,
    pub patterns: Vec<PathBuf>,
    pub define: Vec<String>,
    pub patterns_dir: Option<PathBuf>,
    pub window: Window,
}

impl Options {
    /// Resolve the matching window from the flags.
    ///
    /// `--context-window` caps both sides; an explicit
    /// `--backtracking-context` or `--look-ahead-context` overrides its side.
    /// Without any flag, there is no tighter limit than the expected list.
    #[cfg(test)]
    pub fn window(&self) -> Window {
        resolve_window(self.back, self.ahead, self.context)
    }

    pub fn effective(&self, settings: &Settings) -> anyhow::Result<Effective> {
        let strategy = match self.strategy {
            Some(strategy) => strategy,
            None => Strategy::from_choice(&settings.strategy)
                .ok_or_else(|| anyhow::anyhow!("unknown strategy '{}'", settings.strategy))?,
        };

        let back = self
            .back
            .or(self.context)
            .or(settings.back)
            .or(settings.context);
        let ahead = self
            .ahead
            .or(self.context)
            .or(settings.ahead)
            .or(settings.context);

        Ok(Effective {
            from_file: self.from_file.clone(),
            strategy,
            patterns: flag_or_setting(&self.patterns, &settings.patterns),
            define: flag_or_setting(&self.define, &settings.define),
            patterns_dir: self
                .patterns_dir
                .clone()
                .or_else(|| settings.patterns_dir.clone()),
            window: Window::new(back, ahead),
        })
    }
}

/// A repeatable flag overrides the configured list; an empty flag list falls
/// back to the setting.
fn flag_or_setting<T: Clone>(flags: &[T], setting: &Option<Vec<T>>) -> Vec<T> {
    if flags.is_empty() {
        setting.clone().unwrap_or_default()
    } else {
        flags.to_vec()
    }
}

#[cfg(test)]
fn resolve_window(back: Option<usize>, ahead: Option<usize>, context: Option<usize>) -> Window {
    let mut back = back;
    let mut ahead = ahead;

    if let Some(context) = context {
        back = back.or(Some(context));
        ahead = ahead.or(Some(context));
    }

    Window::new(back, ahead)
}

pub fn load_settings() -> anyhow::Result<Settings> {
    let cwd = std::env::current_dir().context("reading current directory")?;
    let env = EnvLayer::from_process();
    let project = FileLayer::find_up("expect.toml", &cwd, None, FileScope::Project);
    let user = FileLayer::xdg(XdgBase::Config, "expect/config.toml");
    let layers = Layers::new().then(&env).then(&project).then(&user);

    let resolved = resolve(Settings::SETTINGS_REGISTRY, layers)
        .map_err(|err| anyhow::anyhow!("loading configuration: {err}"))?;

    let messages = usage_rs::config::explain::warnings(&resolved);
    let mut fatal = Vec::new();
    for (warning, message) in resolved.warnings.iter().zip(messages.iter()) {
        if matches!(
            warning.kind,
            WarningKind::WrongType
                | WarningKind::NotAllowed
                | WarningKind::OutOfScope
                | WarningKind::Removed
                | WarningKind::Other
        ) {
            fatal.push(message.as_str());
        }
    }
    if !fatal.is_empty() {
        return Err(anyhow::anyhow!(
            "invalid configuration: {}",
            fatal.join("; ")
        ));
    }

    for warning in &messages {
        eprintln!("{warning}");
    }

    Settings::read(&resolved).map_err(|err| anyhow::anyhow!("reading configuration: {err}"))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn options(args: &[&str]) -> Options {
        let mut argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        argv.push(OsStr::new("dummy"));
        Options::parse_from(&argv).expect("parse options")
    }

    #[test]
    fn window_defaults_to_the_expected_list_bound() {
        assert_eq!(options(&[]).window(), Window::new(None, None));
        assert_eq!(options(&[]).window(), Window::default());
    }

    #[test]
    fn back_and_ahead_cap_the_default_window() {
        assert_eq!(
            options(&["-B", "5", "-A", "1"]).window(),
            Window::new(Some(5), Some(1))
        );
        assert_eq!(
            options(&["--backtracking-context", "5", "--look-ahead-context", "1"]).window(),
            Window::new(Some(5), Some(1))
        );
    }

    #[test]
    fn one_sided_override_leaves_the_other_unbounded() {
        assert_eq!(options(&["-B", "5"]).window(), Window::new(Some(5), None));
        assert_eq!(options(&["-A", "1"]).window(), Window::new(None, Some(1)));
    }

    #[test]
    fn context_window_caps_both_sides() {
        assert_eq!(
            options(&["-C", "2"]).window(),
            Window::new(Some(2), Some(2))
        );
        assert_eq!(
            options(&["--context-window", "2"]).window(),
            Window::new(Some(2), Some(2))
        );
    }

    #[test]
    fn explicit_sides_override_the_symmetric_window() {
        assert_eq!(
            options(&["-C", "2", "-B", "5"]).window(),
            Window::new(Some(5), Some(2))
        );
        assert_eq!(
            options(&["-C", "2", "-A", "0"]).window(),
            Window::new(Some(2), Some(0))
        );
    }

    #[test]
    fn zero_context_disables_both_sides() {
        assert_eq!(
            options(&["-C", "0"]).window(),
            Window::new(Some(0), Some(0))
        );
    }

    #[test]
    fn settings_supply_defaults_when_flags_are_absent() {
        let settings = Settings {
            strategy: "pattern".to_string(),
            back: Some(3),
            ahead: Some(1),
            ..Settings::default()
        };

        let effective = options(&[]).effective(&settings).unwrap();
        assert_eq!(effective.strategy, Strategy::Pattern);
        assert_eq!(effective.window, Window::new(Some(3), Some(1)));
    }

    #[test]
    fn flags_override_settings() {
        let settings = Settings {
            strategy: "pattern".to_string(),
            back: Some(3),
            ..Settings::default()
        };

        let effective = options(&["-s", "regex", "-B", "0"])
            .effective(&settings)
            .unwrap();
        assert_eq!(effective.strategy, Strategy::Regex);
        assert_eq!(effective.window, Window::new(Some(0), None));
    }

    #[test]
    fn cli_context_overrides_a_configured_back_window() {
        let settings = Settings {
            back: Some(9),
            ..Settings::default()
        };

        let effective = options(&["-C", "2"]).effective(&settings).unwrap();
        assert_eq!(effective.window, Window::new(Some(2), Some(2)));
    }
}
