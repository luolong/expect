use regex::Regex;
use regex_syntax::hir::{Hir, HirKind};

use crate::library::Library;
use crate::pattern::Pattern;

/// Fewest non-whitespace characters worth checking before a regex match.
const MIN_PREFILTER_CHARS: usize = 2;

/// A cheap literal check, or `Always` when no useful snippet exists.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Prefilter<'a> {
    Always,
    Literal(&'a str),
}

impl<'a> Prefilter<'a> {
    #[cfg(test)]
    pub(crate) fn literal(self) -> Option<&'a str> {
        match self {
            Self::Always => None,
            Self::Literal(literal) => Some(literal),
        }
    }
}

/// Extract the longest static string that every match must contain.
fn regex_literal(pattern: &str) -> Option<String> {
    // Case-insensitive matching can turn a literal into a different case.
    // Skip extraction rather than risk a false negative.
    if pattern.contains("(?i") || pattern.contains("(?-i") {
        return None;
    }

    let hir = regex_syntax::parse(pattern).ok()?;
    let literal = longest_required(&hir)?;
    has_significant_text(&literal).then_some(literal)
}

fn longest_required(hir: &Hir) -> Option<String> {
    match hir.kind() {
        HirKind::Empty | HirKind::Class(_) | HirKind::Look(_) => None,
        HirKind::Literal(literal) => std::str::from_utf8(&literal.0)
            .ok()
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        HirKind::Repetition(repetition) => {
            if repetition.min == 0 {
                None
            } else {
                longest_required(&repetition.sub)
            }
        }
        HirKind::Capture(capture) => longest_required(&capture.sub),
        HirKind::Concat(children) => {
            let mut best = None;
            let mut run = String::new();
            for child in children {
                if let HirKind::Literal(literal) = child.kind() {
                    if let Ok(text) = std::str::from_utf8(&literal.0) {
                        run.push_str(text);
                        continue;
                    }
                }
                if !run.is_empty() {
                    best = longer(best, Some(std::mem::take(&mut run)));
                }
                best = longer(best, longest_required(child));
            }
            if !run.is_empty() {
                best = longer(best, Some(run));
            }
            best
        }
        HirKind::Alternation(children) => {
            let mut children = children.iter();
            let mut common = longest_required(children.next()?)?;
            for child in children {
                let literal = longest_required(child)?;
                common = common_prefix_or_suffix(&common, &literal)?;
            }
            Some(common)
        }
    }
}

fn longer(best: Option<String>, candidate: Option<String>) -> Option<String> {
    match (best, candidate) {
        (Some(best), Some(candidate)) => Some(if candidate.len() > best.len() {
            candidate
        } else {
            best
        }),
        (None, candidate) => candidate,
        (best, None) => best,
    }
}

fn common_prefix_or_suffix(left: &str, right: &str) -> Option<String> {
    let prefix: String = left
        .chars()
        .zip(right.chars())
        .take_while(|(left, right)| left == right)
        .map(|(left, _)| left)
        .collect();

    let mut suffix: Vec<char> = left
        .chars()
        .rev()
        .zip(right.chars().rev())
        .take_while(|(left, right)| left == right)
        .map(|(left, _)| left)
        .collect();
    suffix.reverse();
    let suffix: String = suffix.into_iter().collect();

    let common = if suffix.len() > prefix.len() {
        suffix
    } else {
        prefix
    };
    (!common.is_empty()).then_some(common)
}

fn has_significant_text(text: &str) -> bool {
    text.chars().filter(|c| !c.is_whitespace()).count() >= MIN_PREFILTER_CHARS
}

/// Matching strategy applied to every expected line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, usage_rs::ValueEnum)]
pub enum Strategy {
    /// Byte-for-byte equality.
    Exact,
    /// The expected line is a regular expression matched against the whole line.
    Regex,
    /// The expected line is a pattern: literals plus `<...>` tokens, e.g. `<_>`, `<IPV4>`.
    Pattern,
}

impl Strategy {
    pub(crate) fn compile(self, expected: &str, library: &Library) -> anyhow::Result<Matcher> {
        Ok(match self {
            Strategy::Exact => Matcher::Exact(expected.to_string()),
            Strategy::Regex => {
                let regex = Regex::new(&format!("^(?:{expected})$"))
                    .map_err(|err| anyhow::anyhow!("invalid pattern '{expected}': {err}"))?;
                Matcher::Regex {
                    expected: expected.to_string(),
                    regex,
                    literal: regex_literal(expected),
                }
            }
            Strategy::Pattern => Matcher::Pattern {
                expected: expected.to_string(),
                pattern: Pattern::compile(expected, library)?,
            },
        })
    }
}

/// A compiled expected line. Strategies differ only in how strictly they
/// compare; the strategy is selected on the command line, not inferred.
pub(crate) enum Matcher {
    Exact(String),
    Regex {
        expected: String,
        regex: Regex,
        literal: Option<String>,
    },
    Pattern {
        expected: String,
        pattern: Pattern,
    },
}

impl Matcher {
    /// The expected line this matcher was built from, for diagnostics.
    pub(crate) fn expected(&self) -> &str {
        match self {
            Matcher::Exact(text) => text,
            Matcher::Regex { expected, .. } | Matcher::Pattern { expected, .. } => expected,
        }
    }

    /// Does `line` match this expected line?
    pub(crate) fn matches(&self, line: &str) -> bool {
        match self {
            Matcher::Exact(text) => text == line,
            Matcher::Regex { regex, .. } => regex.is_match(line),
            Matcher::Pattern { pattern, .. } => pattern.is_match(line),
        }
    }

    /// A literal substring that every matching line must contain, if useful.
    pub(crate) fn prefilter(&self) -> Prefilter<'_> {
        match self {
            Matcher::Exact(text) => {
                if text.is_empty() {
                    Prefilter::Always
                } else {
                    Prefilter::Literal(text)
                }
            }
            Matcher::Regex { literal, .. } => literal
                .as_deref()
                .map(Prefilter::Literal)
                .unwrap_or(Prefilter::Always),
            Matcher::Pattern { pattern, .. } => pattern
                .literal()
                .filter(|literal| has_significant_text(literal))
                .map(Prefilter::Literal)
                .unwrap_or(Prefilter::Always),
        }
    }

    /// A literal substring that every matching line must contain, if known.
    #[cfg(test)]
    pub(crate) fn literal(&self) -> Option<&str> {
        self.prefilter().literal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> Library {
        Library::core().unwrap()
    }

    #[test]
    fn exact_matches_only_identical_lines() {
        let matcher = Strategy::Exact.compile("error", &library()).unwrap();
        assert!(matcher.matches("error"));
        assert!(!matcher.matches("errors"));
        assert!(!matcher.matches("an error occurred"));
        assert!(!matcher.matches("Error"));
    }

    #[test]
    fn exact_treats_metacharacters_literally() {
        let matcher = Strategy::Exact.compile("a.b", &library()).unwrap();
        assert!(matcher.matches("a.b"));
        assert!(!matcher.matches("axb"));
    }

    #[test]
    fn regex_matches_the_whole_line() {
        let matcher = Strategy::Regex.compile("wor.d", &library()).unwrap();
        assert!(matcher.matches("world"));
        assert!(!matcher.matches("hello world"));
        assert!(!matcher.matches("worlds"));
    }

    #[test]
    fn regex_anchors_apply_to_the_whole_line() {
        let matcher = Strategy::Regex.compile("^warning:.*", &library()).unwrap();
        assert!(matcher.matches("warning: unused import"));
        assert!(!matcher.matches("  warning: indented"));
    }

    #[test]
    fn invalid_regex_is_reported() {
        assert!(Strategy::Regex.compile("(", &library()).is_err());
    }

    #[test]
    fn invalid_regex_is_fine_when_exact() {
        assert!(Strategy::Exact.compile("(", &library()).is_ok());
    }

    #[test]
    fn pattern_strategy_matches_typed_segments() {
        let matcher = Strategy::Pattern
            .compile("<_> took <NUM>ms from <IPV4>", &library())
            .unwrap();
        assert!(matcher.matches("request took 12.5ms from 10.0.0.7"));
        assert!(!matcher.matches("request took 12.5ms from nowhere"));
    }

    #[test]
    fn pattern_strategy_reports_unknown_tokens() {
        assert!(Strategy::Pattern.compile("<NOPE>", &library()).is_err());
    }

    #[test]
    fn exact_exposes_its_line_as_a_literal() {
        let matcher = Strategy::Exact.compile("hello world", &library()).unwrap();
        assert_eq!(matcher.literal(), Some("hello world"));
    }

    #[test]
    fn regex_exposes_a_required_prefix() {
        let matcher = Strategy::Regex.compile("wor.d", &library()).unwrap();
        assert_eq!(matcher.literal(), Some("wor"));
        assert!(matcher.matches("world"));
        assert!(!matcher.matches("sword"));
    }

    #[test]
    fn regex_exposes_an_inner_required_literal() {
        let matcher = Strategy::Regex.compile(".*error.*", &library()).unwrap();
        assert_eq!(matcher.literal(), Some("error"));
        assert!(matcher.matches("an error occurred"));
        assert!(!matcher.matches("no problem"));
    }

    #[test]
    fn regex_alternation_uses_a_literal_outside_the_alternation() {
        let matcher = Strategy::Regex
            .compile("(foo|bar) baz", &library())
            .unwrap();
        assert_eq!(matcher.literal(), Some(" baz"));
        assert!(matcher.matches("foo baz"));
        assert!(matcher.matches("bar baz"));
        assert!(!matcher.matches("baz"));
    }

    #[test]
    fn regex_alternation_without_a_shared_literal_has_no_prefilter() {
        let matcher = Strategy::Regex.compile("foo|bar", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
        assert!(matcher.matches("foo"));
        assert!(matcher.matches("bar"));
    }

    #[test]
    fn optional_regex_literal_is_not_used() {
        let matcher = Strategy::Regex.compile("(?:error)?", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
        assert!(matcher.matches(""));
        assert!(matcher.matches("error"));
    }

    #[test]
    fn regex_without_a_static_snippet_has_no_prefilter() {
        let matcher = Strategy::Regex.compile(".*", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
        assert!(matcher.matches(""));
    }

    #[test]
    fn whitespace_only_snippet_is_not_used() {
        let matcher = Strategy::Regex.compile("^ +$", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
        assert!(matches!(matcher.prefilter(), Prefilter::Always));
        assert!(matcher.matches("   "));
    }

    #[test]
    fn short_regex_literal_falls_back_to_always() {
        let matcher = Strategy::Regex.compile("^a+$", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
        assert!(matches!(matcher.prefilter(), Prefilter::Always));
        assert!(matcher.matches("aaa"));
    }

    #[test]
    fn whitespace_only_pattern_literal_falls_back_to_always() {
        let matcher = Strategy::Pattern.compile("<_> <_>", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
        assert!(matches!(matcher.prefilter(), Prefilter::Always));
        assert!(matcher.matches("a b"));
    }

    #[test]
    fn case_insensitive_regex_skips_the_prefilter() {
        let matcher = Strategy::Regex.compile("(?i)foo", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
        assert!(matcher.matches("FOO"));
        assert!(matcher.matches("foo"));
    }

    #[test]
    fn pattern_exposes_a_required_literal() {
        let matcher = Strategy::Pattern
            .compile("request <_> took <_>ms", &library())
            .unwrap();
        assert_eq!(matcher.literal(), Some("request "));
    }

    #[test]
    fn token_only_pattern_has_no_required_literal() {
        let matcher = Strategy::Pattern.compile("<IPV4>", &library()).unwrap();
        assert_eq!(matcher.literal(), None);
    }
}
