use std::path::PathBuf;

use clap::Parser;
use derive_getters::Getters;

use crate::align::Window;
use crate::matcher::Strategy;

#[derive(Debug, Getters, Parser)]
#[command(author, version, about, long_about = None, arg_required_else_help = true)]
pub struct Options {
    /// read expected input from the file
    #[arg(short, long, value_name = "FILE")]
    from_file: Option<PathBuf>,

    /// Strategy used to match expected lines against actual input
    #[arg(short, long, value_enum, default_value = "exact")]
    strategy: Strategy,

    /// Add a token library file for `pattern` matching (repeatable)
    #[arg(short, long, value_name = "FILE")]
    patterns: Vec<PathBuf>,

    /// Define a one-off token for `pattern` matching, as NAME=REGEX (repeatable)
    #[arg(short = 'D', long, value_name = "NAME=REGEX")]
    define: Vec<String>,

    /// Override the extended patterns directory
    #[arg(long, value_name = "DIR")]
    patterns_dir: Option<PathBuf>,

    /// Optional cap: expected patterns before the cursor to reconsider
    /// (default: all previous)
    #[arg(short = 'B', long = "backtracking-context", value_name = "N")]
    back: Option<usize>,

    /// Optional cap: expected patterns after the cursor to skip to
    /// (default: all remaining)
    #[arg(short = 'A', long = "look-ahead-context", value_name = "N")]
    ahead: Option<usize>,

    /// Optional cap for both sides; overridden by --backtracking-context or
    /// --look-ahead-context
    #[arg(short = 'C', long = "context-window", value_name = "N")]
    context: Option<usize>,

    /// Repeat the expected plan after its last line is consumed
    #[arg(long = "loop")]
    loop_expected: bool,

    /// Command line to start child process
    #[arg(trailing_var_arg = true, hide = true)]
    args: Vec<String>,
}

impl Options {
    /// Resolve the matching window from the flags.
    ///
    /// `--context-window` caps both sides; an explicit
    /// `--backtracking-context` or `--look-ahead-context` overrides its side.
    /// Without any flag, the expected list itself is the bound.
    pub fn window(&self) -> Window {
        let mut back = self.back;
        let mut ahead = self.ahead;

        if let Some(context) = self.context {
            back = back.or(Some(context));
            ahead = ahead.or(Some(context));
        }

        Window::new(back, ahead)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn options(args: &[&str]) -> Options {
        let mut argv = vec!["expect"];
        argv.extend_from_slice(args);
        argv.push("dummy");
        Options::parse_from(argv)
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
            options(&[
                "--backtracking-context",
                "5",
                "--look-ahead-context",
                "1"
            ])
            .window(),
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
        assert_eq!(options(&["-C", "2"]).window(), Window::new(Some(2), Some(2)));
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
        assert_eq!(options(&["-C", "0"]).window(), Window::new(Some(0), Some(0)));
    }

    #[test]
    fn loop_is_off_by_default() {
        assert!(!*options(&[]).loop_expected());
    }

    #[test]
    fn loop_flag_is_parsed() {
        assert!(*options(&["--loop"]).loop_expected());
    }
}
