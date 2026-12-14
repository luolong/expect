//! Stream alignment of expected lines against actual input.
//!
//! The expected lines form an ordered queue. Candidate cursors represent
//! possible alignments. The first line is matched against the window, producing
//! candidates. After that, each candidate checks only the next expected line.
//! Candidates that continue advance; candidates that do not are dropped.
//!
//! When no candidate continues, the window is rescanned around the surviving
//! candidates. Matches before a candidate position start a loop; matches after
//! it skip expected lines. Those positions become the new candidate set. Both
//! sides are bounded by the expected list itself; `back` and `ahead` may
//! tighten those bounds.
//!
//! Every actual line is classified immediately: if any candidate continues, or
//! the window rescan finds a match, the line is expected and suppressed;
//! otherwise it is unexpected and printed at once. No output is buffered, so a
//! line's outcome never depends on later input.
//!
//! This stays stream alignment: a line is suppressed only by consuming an
//! expected line, and each actual line is consumed at most once. Unexpected
//! lines are never eaten.

use std::collections::{BTreeMap, BTreeSet};

use aho_corasick::AhoCorasick;

use crate::matcher::{Matcher, Prefilter};

/// Literal prefilter for expected patterns.
///
/// Each expected pattern exposes a literal substring that every matching line
/// must contain. Aho-Corasick finds which of those literals occur in the actual
/// line, so only the corresponding patterns need a full match attempt.
struct LiteralIndex {
    ac: AhoCorasick,
    expected: Vec<Vec<usize>>,
}

/// Fewer indexed matchers than this are cheaper to check directly than through Aho-Corasick.
const MIN_INDEX_MATCHERS: usize = 8;

impl LiteralIndex {
    fn new(matchers: &[Matcher]) -> (Option<Self>, Vec<usize>) {
        let mut by_literal: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut always = Vec::new();

        for (index, matcher) in matchers.iter().enumerate() {
            match matcher.prefilter() {
                Prefilter::Literal(literal) if !literal.is_empty() => {
                    by_literal.entry(literal).or_default().push(index);
                }
                _ => always.push(index),
            }
        }

        let indexed: usize = by_literal.values().map(Vec::len).sum();
        if indexed < MIN_INDEX_MATCHERS {
            return (None, always);
        }

        let literals: Vec<&str> = by_literal.keys().copied().collect();
        let expected: Vec<Vec<usize>> = by_literal.values().cloned().collect();

        match AhoCorasick::new(literals.iter().copied()) {
            Ok(ac) => (Some(LiteralIndex { ac, expected }), always),
            Err(_) => (None, always),
        }
    }

    fn candidates(&self, line: &str, always: &[usize], out: &mut Vec<usize>) {
        out.clear();
        out.extend_from_slice(always);

        // Overlapping matches matter: `abc` and `bcd` both occur in `abcd`.
        for found in self.ac.find_overlapping_iter(line) {
            out.extend_from_slice(&self.expected[found.pattern()]);
        }
    }
}

/// How far around a candidate cursor the rescan may look.
///
/// `None` on either side means no tighter limit than the expected list: all
/// previous patterns may start a loop, or all remaining patterns may be
/// skipped to. `Window::default()` applies no tighter bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Window {
    /// Expected patterns before a candidate that may start a loop.
    pub back: Option<usize>,
    /// Expected patterns after a candidate that may be skipped to.
    pub ahead: Option<usize>,
}

impl Window {
    pub fn new(back: Option<usize>, ahead: Option<usize>) -> Self {
        Window { back, ahead }
    }
}

/// Live candidate cursors.
const MAX_CURSORS: usize = 64;

/// Consumes expected lines as actual lines arrive.
///
/// Each line is decided immediately. A line that continues at least one
/// candidate is expected; otherwise the window around the candidates is
/// rescanned for a loop or skipped block. A line that matches nothing is
/// unexpected and is reported at once.
pub struct Aligner {
    expected: Vec<Matcher>,
    window: Window,
    literal_index: Option<LiteralIndex>,
    always_candidates: Vec<usize>,
    scratch: Vec<usize>,
    cursors: BTreeSet<usize>,
}

impl Aligner {
    pub fn new(expected: Vec<Matcher>, window: Window) -> Self {
        let (literal_index, always_candidates) = LiteralIndex::new(&expected);

        Aligner {
            expected,
            window,
            literal_index,
            always_candidates,
            scratch: Vec::new(),
            cursors: BTreeSet::new(),
        }
    }

    /// Feed one actual line. Returns `true` if the line is expected and should
    /// be suppressed, or `false` if it is unexpected and should be printed now.
    pub fn consume(&mut self, line: &str) -> bool {
        if self.expected.is_empty() {
            return false;
        }

        // First try the next expected line on every live cursor. A line that
        // continues some cursors is expected; cursors that cannot continue are
        // dropped.
        let mut next = BTreeSet::new();
        for &cursor in &self.cursors {
            if let Some(matcher) = self.expected.get(cursor) {
                if matcher.matches(line) {
                    next.insert(cursor + 1);
                }
            }
        }

        if !next.is_empty() {
            self.limit_cursors(&mut next);
            self.cursors = next;
            return true;
        }

        // Nothing continued, so this line may start a loop or skip expected
        // lines. Rescan the window and use the matches as fresh cursors.
        let (lo, hi) = self.fallback_bounds();
        let mut matching = std::mem::take(&mut self.scratch);
        self.matching_indices(line, lo, hi, &mut matching);

        if matching.is_empty() {
            self.scratch = matching;
            return false;
        }

        next.extend(matching.iter().map(|&index| index + 1));
        self.scratch = matching;
        self.limit_cursors(&mut next);
        self.cursors = next;
        true
    }

    /// All expected indices whose full matcher accepts `line`, restricted to
    /// the given range.
    fn matching_indices(&self, line: &str, lo: usize, hi: usize, out: &mut Vec<usize>) {
        out.clear();

        if let Some(index) = &self.literal_index {
            index.candidates(line, &self.always_candidates, out);
            out.sort_unstable();
            out.dedup();
            out.retain(|&i| i >= lo && i <= hi && self.expected[i].matches(line));
        } else {
            out.extend((lo..=hi).filter(|&i| self.expected[i].matches(line)));
        }
    }

    /// The rescan window around one cursor.
    fn bounds(&self, cursor: usize) -> (usize, usize) {
        let last = self.expected.len() - 1;
        let lo = match self.window.back {
            Some(back) => cursor.saturating_sub(back),
            None => 0,
        };
        let hi = match self.window.ahead {
            Some(ahead) => cursor.saturating_add(ahead).min(last),
            None => last,
        };
        (lo, hi)
    }

    /// The range to rescan when no cursor continues.
    fn fallback_bounds(&self) -> (usize, usize) {
        if self.cursors.is_empty() {
            return self.bounds(0);
        }

        self.cursors
            .iter()
            .map(|&cursor| self.bounds(cursor))
            .fold((usize::MAX, 0), |(lo, hi), (cursor_lo, cursor_hi)| {
                (lo.min(cursor_lo), hi.max(cursor_hi))
            })
    }

    /// Keep the smallest cursors when the candidate set grows too large.
    fn limit_cursors(&self, cursors: &mut BTreeSet<usize>) {
        while cursors.len() > MAX_CURSORS {
            cursors.pop_last();
        }
    }

    /// The next expected line, for diagnostics. Ambiguous cursors have none.
    pub fn current(&self) -> Option<&str> {
        match self.cursors.len() {
            1 => self
                .cursors
                .iter()
                .next()
                .and_then(|&cursor| self.expected.get(cursor))
                .map(|matcher| matcher.expected()),
            _ => None,
        }
    }

    #[cfg(test)]
    fn cursors(&self) -> Vec<usize> {
        self.cursors.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use crate::matcher::Strategy;

    fn aligner_with(expected: &[&str], window: Window) -> Aligner {
        let library = Library::core().unwrap();
        let matchers = expected
            .iter()
            .map(|line| Strategy::Exact.compile(line, &library).unwrap())
            .collect();
        Aligner::new(matchers, window)
    }

    /// The lines an aligner would print from `actual`.
    fn printed_with(expected: &[&str], actual: &[&str], window: Window) -> Vec<String> {
        let mut aligner = aligner_with(expected, window);
        let mut printed = Vec::new();
        for line in actual {
            if !aligner.consume(line) {
                printed.push((*line).to_string());
            }
        }
        printed
    }

    fn printed(expected: &[&str], actual: &[&str]) -> Vec<String> {
        // The original one-line-per-expectation semantics, for tests that pin
        // down strict sequential alignment.
        printed_with(expected, actual, Window::new(Some(0), None))
    }

    fn printed_pattern(expected: &[&str], actual: &[&str], window: Window) -> Vec<String> {
        let library = Library::core().unwrap();
        let matchers = expected
            .iter()
            .map(|line| Strategy::Pattern.compile(line, &library).unwrap())
            .collect();
        let mut aligner = Aligner::new(matchers, window);
        let mut printed = Vec::new();
        for line in actual {
            if !aligner.consume(line) {
                printed.push((*line).to_string());
            }
        }
        printed
    }

    #[test]
    fn in_order_input_is_fully_suppressed() {
        assert!(printed(&["a", "b", "c"], &["a", "b", "c"]).is_empty());
    }

    #[test]
    fn unexpected_lines_are_printed() {
        assert_eq!(printed(&["a", "b"], &["a", "x", "b"]), ["x"]);
    }

    #[test]
    fn missing_expected_line_does_not_wedge_the_cursor() {
        // The defect: `b` never appears, but `c` is still expected.
        assert!(printed(&["a", "b", "c"], &["a", "c"]).is_empty());
    }

    #[test]
    fn several_missing_expected_lines_are_skipped() {
        assert!(printed(&["a", "b", "c", "d"], &["a", "d"]).is_empty());
    }

    #[test]
    fn repeated_input_is_not_swallowed_by_one_expectation() {
        // A denylist would eat both `a`; alignment consumes the expectation once.
        assert_eq!(printed(&["a"], &["a", "a"]), ["a"]);
    }

    #[test]
    fn each_expectation_suppresses_at_most_one_line() {
        assert_eq!(printed(&["a", "b"], &["a", "a", "b"]), ["a"]);
    }

    #[test]
    fn exhausted_expectations_print_the_rest() {
        assert_eq!(printed(&["a"], &["a", "b", "c"]), ["b", "c"]);
    }

    #[test]
    fn empty_expectations_print_everything() {
        assert_eq!(printed(&[], &["a", "b"]), ["a", "b"]);
    }

    #[test]
    fn empty_input_prints_nothing() {
        assert!(printed(&["a", "b"], &[]).is_empty());
    }

    #[test]
    fn leading_unexpected_lines_are_printed() {
        assert_eq!(printed(&["b", "c"], &["x", "b", "c"]), ["x"]);
    }

    #[test]
    fn out_of_order_input_prints_the_displaced_line() {
        // `b` arrives before the expected `a`, so `b`'s expectation is consumed
        // first and `a` is left to match later. Only one line is printed; the
        // alignment never eats both.
        let result = printed(&["a", "b"], &["b", "a"]);
        assert_eq!(result.len(), 1);
    }

    #[test]
    fn back_window_allows_a_block_to_repeat() {
        let window = Window::new(Some(3), None);
        assert!(printed_with(&["a", "b", "c"], &["a", "b", "c", "a", "b", "c"], window).is_empty());
    }

    #[test]
    fn back_window_must_cover_the_whole_block() {
        // With only two patterns of look-back, the second block's first line is
        // printed; the rest of that block still matches.
        let window = Window::new(Some(2), None);
        assert_eq!(
            printed_with(&["a", "b", "c"], &["a", "b", "c", "a", "b", "c"], window),
            ["a"]
        );
    }

    #[test]
    fn back_window_allows_a_single_line_to_repeat() {
        let window = Window::new(Some(1), None);
        assert!(printed_with(&["a"], &["a", "a", "a"], window).is_empty());
    }

    #[test]
    fn back_window_is_clamped_at_the_start() {
        let window = Window::new(Some(99), None);
        assert!(printed_with(&["a", "b"], &["a", "b"], window).is_empty());
    }

    #[test]
    fn ahead_window_bounds_forward_skips() {
        assert_eq!(
            printed_with(&["a", "b", "c"], &["a", "c"], Window::new(Some(0), Some(0))),
            ["c"]
        );
        assert!(
            printed_with(&["a", "b", "c"], &["a", "c"], Window::new(Some(0), Some(1))).is_empty()
        );
    }

    #[test]
    fn ahead_window_is_clamped_at_the_end() {
        let window = Window::new(Some(0), Some(99));
        assert!(printed_with(&["a"], &["a"], window).is_empty());
    }

    #[test]
    fn all_matching_cursors_are_kept() {
        let mut aligner = aligner_with(&["a", "b", "a"], Window::default());
        let _ = aligner.consume("a"); // index 0 and index 2 both match
        assert_eq!(aligner.cursors(), [1, 3]);
    }

    #[test]
    fn ambiguous_backward_matches_are_kept() {
        let mut aligner = aligner_with(&["a", "b", "a"], Window::default());
        let _ = aligner.consume("a");
        let _ = aligner.consume("b");
        let _ = aligner.consume("a"); // forward index 2 -> cursor 3
        let _ = aligner.consume("a"); // backward index 2 and index 0
        assert_eq!(aligner.cursors(), [1, 3]);
    }

    #[test]
    fn matching_line_collapses_non_matching_candidates() {
        let library = Library::core().unwrap();
        let expected = (0..8)
            .map(|index| {
                let pattern = if index <= 4 { "^start$|^x$" } else { "^start$" };
                Strategy::Regex.compile(pattern, &library).unwrap()
            })
            .collect();
        let mut aligner = Aligner::new(expected, Window::new(Some(1), Some(7)));

        let _ = aligner.consume("start");
        assert_eq!(aligner.cursors(), (1..=8).collect::<Vec<_>>());

        assert!(aligner.consume("x"));
        assert_eq!(aligner.cursors(), [2, 3, 4, 5]);
    }

    #[test]
    fn ambiguous_cursors_collapse_on_the_next_line() {
        let mut aligner = aligner_with(&["a", "b", "a", "c"], Window::default());
        let _ = aligner.consume("a");
        let _ = aligner.consume("b");
        let _ = aligner.consume("a");
        let _ = aligner.consume("a");
        assert_eq!(aligner.cursors(), [1, 3]);

        let _ = aligner.consume("c"); // both paths match c
        assert_eq!(aligner.cursors(), [4]);
    }

    #[test]
    fn continuation_collapses_to_the_matching_cursor() {
        let mut aligner = aligner_with(&["a", "b", "a", "c"], Window::new(Some(3), Some(0)));
        let _ = aligner.consume("a");
        let _ = aligner.consume("b");
        let _ = aligner.consume("a");
        let _ = aligner.consume("a"); // paths {1, 3}, both matched

        // Only cursor 3 can continue to `c`, so cursor 1 is dropped.
        assert!(aligner.consume("c"));
        assert_eq!(aligner.cursors(), [4]);
    }

    #[test]
    fn eager_collapse_prints_an_unmatched_line_immediately() {
        let mut aligner = aligner_with(&["a", "b", "a", "c"], Window::new(Some(3), Some(0)));
        let _ = aligner.consume("a");
        let _ = aligner.consume("b");
        let _ = aligner.consume("a");
        let _ = aligner.consume("a");

        assert!(aligner.consume("c"));
        assert!(!aligner.consume("x"));
    }

    #[test]
    fn eager_collapse_suppresses_lines_matched_by_some_path() {
        let window = Window::new(Some(2), Some(1));
        assert_eq!(
            printed_with(
                &["c", "c", "a", "a", "b", "b", "c", "c"],
                &["b", "c", "a", "b", "b", "b", "a", "c"],
                window
            ),
            ["b", "c"]
        );
    }

    #[test]
    fn same_static_prefix_is_resolved_by_the_following_sequence() {
        // Both `start <_>` patterns match the same line. The next line decides
        // which occurrence the alignment is following.
        assert!(printed_pattern(
            &["start <_>", "alpha", "start <_>", "beta"],
            &["start x", "alpha", "start y", "beta"],
            Window::default()
        )
        .is_empty());
    }

    #[test]
    fn eager_collapse_drops_the_alternate_cursor() {
        // `b` does not continue the surviving cursor, and the capped window
        // does not reach the earlier `b`. The final `a` is outside that window
        // too, so both are printed.
        let window = Window::new(Some(2), Some(1));
        assert_eq!(
            printed_with(
                &["b", "a", "a", "c", "c"],
                &["a", "a", "b", "c", "c", "c", "c", "a"],
                window
            ),
            ["b", "a"]
        );
    }

    #[test]
    fn back_window_does_not_swallow_unexpected_lines() {
        let window = Window::new(Some(1), None);
        assert_eq!(printed_with(&["a"], &["x", "a"], window), ["x"]);
    }

    #[test]
    fn empty_expectations_are_never_consumed_with_a_window() {
        assert_eq!(
            printed_with(&[], &["a"], Window::new(Some(3), Some(3))),
            ["a"]
        );
    }

    #[test]
    fn default_window_is_bounded_by_the_expected_list() {
        assert_eq!(Window::default(), Window::new(None, None));
    }

    #[test]
    fn default_window_allows_a_block_of_any_length_to_repeat() {
        assert!(printed_with(
            &["a", "b", "c", "d"],
            &["a", "b", "c", "d", "a", "b", "c", "d"],
            Window::default()
        )
        .is_empty());
    }

    #[test]
    fn default_window_skips_any_missing_patterns() {
        assert!(printed_with(
            &["a", "b", "c", "d", "e", "f"],
            &["a", "f"],
            Window::default()
        )
        .is_empty());
    }

    #[test]
    fn literal_prefilter_verifies_the_whole_match() {
        // "abc" occurs in "abcd", but exact matching still fails.
        assert_eq!(
            printed_with(&["abc"], &["abcd"], Window::default()),
            ["abcd"]
        );
    }

    #[test]
    fn literal_prefilter_considers_overlapping_literals() {
        // "abc" and "bcd" overlap in "abcd". The second pattern must still be
        // a candidate even though a non-overlapping scan would skip "bcd".
        assert!(printed_pattern(&["abc", "<_>bcd"], &["abcd"], Window::default()).is_empty());
    }

    #[test]
    fn patterns_without_literals_are_always_candidates() {
        assert!(printed_pattern(&["<_>", "x"], &["y"], Window::default()).is_empty());
    }

    #[test]
    fn pattern_literals_are_used_for_candidate_lookup() {
        assert!(printed_pattern(
            &["request <_> took <_>ms"],
            &["request 12 took 5ms"],
            Window::default()
        )
        .is_empty());
    }

    #[test]
    fn output_never_depends_on_later_input() {
        // Every prefix of the input must produce a prefix of the final output.
        // This fails if a line can be held back for later disambiguation.
        let library = Library::core().unwrap();
        let print = |expected: &[&str], actual: &[&str], window| {
            let matchers = expected
                .iter()
                .map(|line| Strategy::Exact.compile(line, &library).unwrap())
                .collect();
            let mut aligner = Aligner::new(matchers, window);
            let mut printed = Vec::new();
            for line in actual {
                if !aligner.consume(line) {
                    printed.push((*line).to_string());
                }
            }
            printed
        };

        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };

        for _ in 0..2000 {
            let expected: Vec<String> = (0..1 + next() % 6)
                .map(|_| ["a", "b", "c"][next() % 3].to_string())
                .collect();
            let actual: Vec<String> = (0..1 + next() % 10)
                .map(|_| ["a", "b", "c"][next() % 3].to_string())
                .collect();
            let window = Window::new(
                [None, Some(0), Some(1), Some(2)][next() % 4],
                [None, Some(0), Some(1), Some(2)][next() % 4],
            );

            let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
            let actual: Vec<&str> = actual.iter().map(String::as_str).collect();
            let full = print(&expected, &actual, window);

            for cut in 0..=actual.len() {
                let prefix = print(&expected, &actual[..cut], window);
                assert_eq!(
                    &full[..prefix.len()],
                    &prefix[..],
                    "expected={expected:?} actual={actual:?} cut={cut}"
                );
            }
        }
    }
}
