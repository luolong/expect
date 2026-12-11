//! Stream alignment of expected lines against actual input.
//!
//! The expected lines form an ordered queue. An actual line is suppressed when
//! it matches an expected line in the matching window around the cursor, and
//! that expected line becomes the new cursor. Matching a line *later* in the
//! queue means the expected lines in between never appeared, so they are
//! skipped. Matching a line *earlier* in the queue rewinds the cursor, which
//! lets a block of expected lines repeat.
//!
//! Both sides are bounded by the expected list itself. `back` and `ahead` may
//! tighten those bounds; `None` leaves a side unbounded within the list. Every
//! matching candidate in the window is kept as a possible cursor instead of
//! guessing; later lines narrow the choice. Pending output is held only while
//! surviving paths disagree.
//!
//! This stays stream alignment: a line is suppressed only by consuming an
//! expected line, and each actual line is consumed at most once. Unexpected
//! lines are never eaten.

use std::cmp::Reverse;
use std::collections::{btree_map::Entry, BTreeMap};

use aho_corasick::AhoCorasick;

use crate::matcher::Matcher;

/// Literal prefilter for expected patterns.
///
/// Each expected pattern exposes a literal substring that every matching line
/// must contain. Aho-Corasick finds which of those literals occur in the actual
/// line, so only the corresponding patterns need a full match attempt.
struct LiteralIndex {
    ac: AhoCorasick,
    expected: Vec<Vec<usize>>,
}

impl LiteralIndex {
    fn new(matchers: &[Box<dyn Matcher>]) -> (Option<Self>, Vec<usize>) {
        let mut by_literal: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut always = Vec::new();

        for (index, matcher) in matchers.iter().enumerate() {
            match matcher.literal() {
                Some(literal) if !literal.is_empty() => {
                    by_literal.entry(literal).or_default().push(index);
                }
                _ => always.push(index),
            }
        }

        if by_literal.is_empty() {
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

/// How far around the cursor an actual line may match.
///
/// `None` on either side means the expected list itself is the bound: all
/// previous patterns may be reconsidered, or all remaining patterns may be
/// skipped to. `Window::default()` applies no tighter bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Window {
    /// Expected patterns before the cursor that may be reconsidered.
    pub back: Option<usize>,
    /// Expected patterns after the cursor that may be skipped to.
    pub ahead: Option<usize>,
}

impl Window {
    pub fn new(back: Option<usize>, ahead: Option<usize>) -> Self {
        Window { back, ahead }
    }
}

/// One possible alignment: the next expected line, plus whether each pending
/// actual line matched on this path.
#[derive(Clone)]
struct State {
    cursor: usize,
    matches: Vec<bool>,
}

/// Lines held while paths disagree. Beyond this, keep the best paths.
const MAX_PENDING: usize = 64;
/// Live paths in the beam.
const MAX_STATES: usize = 64;
/// Matching candidates expanded from one path.
const MAX_TRANSITIONS: usize = 64;

/// Consumes expected lines as actual lines arrive.
///
/// When several earlier patterns match the same line, the aligner keeps each
/// possible cursor alive instead of guessing. Lines whose outcome is already
/// the same on every surviving path are emitted immediately; the rest wait
/// until the paths agree, collapse, or reach the pending limit.
pub struct Aligner {
    expected: Vec<Box<dyn Matcher>>,
    window: Window,
    loop_expected: bool,
    literal_index: Option<LiteralIndex>,
    always_candidates: Vec<usize>,
    candidates: Vec<usize>,
    states: Vec<State>,
    pending: Vec<String>,
}

impl Aligner {
    pub fn new(expected: Vec<Box<dyn Matcher>>, window: Window) -> Self {
        Self::with_loop(expected, window, false)
    }

    pub fn with_loop(expected: Vec<Box<dyn Matcher>>, window: Window, loop_expected: bool) -> Self {
        let (literal_index, always_candidates) = LiteralIndex::new(&expected);

        Aligner {
            expected,
            window,
            loop_expected,
            literal_index,
            always_candidates,
            candidates: Vec::new(),
            states: vec![State {
                cursor: 0,
                matches: Vec::new(),
            }],
            pending: Vec::new(),
        }
    }

    /// Feed one actual line. Returns any lines that are now known to be
    /// unexpected, in input order.
    pub fn consume(&mut self, raw: &str, line: &str) -> Vec<String> {
        if self.expected.is_empty() {
            return vec![raw.to_string()];
        }

        self.pending.push(raw.to_string());

        let (min_lo, max_hi) = self
            .states
            .iter()
            .map(|state| self.bounds(state.cursor))
            .fold((usize::MAX, 0), |(lo, hi), (state_lo, state_hi)| {
                (lo.min(state_lo), hi.max(state_hi))
            });

        let mut matching = std::mem::take(&mut self.candidates);
        self.matching_indices(line, min_lo, max_hi, &mut matching);

        let mut next_states = Vec::new();
        for state in &self.states {
            let transitions = self.transitions(state.cursor, &matching);

            if transitions.is_empty() {
                let mut matches = state.matches.clone();
                matches.push(false);
                next_states.push(State {
                    cursor: state.cursor,
                    matches,
                });
            } else {
                for cursor in transitions {
                    let mut matches = state.matches.clone();
                    matches.push(true);
                    next_states.push(State { cursor, matches });
                }
            }
        }

        self.candidates = matching;
        self.states = merge_states(next_states);
        self.limit_states();

        let mut out = self.flush_agreed_prefix();
        if self.pending.len() >= MAX_PENDING {
            self.retain_best();
            out.extend(self.flush_all());
        }
        out
    }

    /// Flush anything still pending at end of input.
    pub fn finish(&mut self) -> Vec<String> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        if self.states.len() > 1 {
            self.retain_best();
        }
        self.flush_all()
    }

    /// All expected indices whose full matcher accepts `line`, restricted to
    /// the union of the live states' windows.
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

    /// The window around one cursor.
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

    /// Possible next cursors for one state. Every match in the window is kept;
    /// if there are too many, the closest to the cursor win.
    fn transitions(&self, cursor: usize, matching: &[usize]) -> Vec<usize> {
        let (lo, hi) = self.bounds(cursor);
        let mut candidates: Vec<usize> = matching
            .iter()
            .copied()
            .filter(|&i| i >= lo && i <= hi)
            .collect();

        if candidates.len() > MAX_TRANSITIONS {
            candidates.sort_by_key(|&i| (i.abs_diff(cursor), i));
            candidates.truncate(MAX_TRANSITIONS);
        }

        candidates
            .into_iter()
            .map(|i| self.advance(i))
            .collect()
    }

    fn advance(&self, index: usize) -> usize {
        let next = index + 1;
        if self.loop_expected && next == self.expected.len() {
            0
        } else {
            next
        }
    }

    /// Emit the longest prefix whose match status is the same on every path.
    fn flush_agreed_prefix(&mut self) -> Vec<String> {
        let mut agreed = 0;
        while agreed < self.pending.len() {
            let first = self.states[0].matches[agreed];
            if self.states.iter().all(|state| state.matches[agreed] == first) {
                agreed += 1;
            } else {
                break;
            }
        }

        if agreed == 0 {
            return Vec::new();
        }

        let lines: Vec<String> = self.pending.drain(..agreed).collect();
        let matches: Vec<bool> = self.states[0].matches.drain(..agreed).collect();
        for state in &mut self.states[1..] {
            state.matches.drain(..agreed);
        }

        let mut out = Vec::new();
        for (line, matched) in lines.into_iter().zip(matches) {
            if !matched {
                out.push(line);
            }
        }
        out
    }

    /// Emit all pending lines. When several equally good paths remain, a line
    /// is suppressed only if every one of them matched it.
    fn flush_all(&mut self) -> Vec<String> {
        let mut matches = vec![true; self.pending.len()];
        for state in &self.states {
            for (matched, path_matched) in matches.iter_mut().zip(state.matches.iter()) {
                *matched &= *path_matched;
            }
        }
        for state in &mut self.states {
            state.matches.clear();
        }

        let mut out = Vec::new();
        for (line, matched) in self.pending.drain(..).zip(matches) {
            if !matched {
                out.push(line);
            }
        }
        out
    }

    /// Drop paths that explain fewer pending lines than the best ones. If
    /// several paths tie, all of them stay; flushing them is conservative.
    fn retain_best(&mut self) {
        let best = self
            .states
            .iter()
            .map(|state| score(&state.matches))
            .max()
            .unwrap_or(0);
        self.states.retain(|state| score(&state.matches) == best);
    }

    /// Bound the beam. Best paths first, then the smallest cursors.
    fn limit_states(&mut self) {
        if self.states.len() > MAX_STATES {
            self.states
                .sort_by_key(|state| (Reverse(score(&state.matches)), state.cursor));
            self.states.truncate(MAX_STATES);
        }
    }

    /// The next expected line, for diagnostics. Ambiguous paths have none.
    pub fn current(&self) -> Option<&str> {
        match self.states.as_slice() {
            [state] => self.expected.get(state.cursor).map(|m| m.expected()),
            _ => None,
        }
    }

    #[cfg(test)]
    fn cursors(&self) -> Vec<usize> {
        self.states.iter().map(|state| state.cursor).collect()
    }
}

/// Merge paths that reached the same cursor. The path that explains more
/// pending lines wins; if two paths tie, a line counts as matched only if both
/// matched it, so merging never hides an unexpected line.
fn merge_states(states: Vec<State>) -> Vec<State> {
    let mut merged: BTreeMap<usize, Vec<bool>> = BTreeMap::new();

    for state in states {
        match merged.entry(state.cursor) {
            Entry::Vacant(entry) => {
                entry.insert(state.matches);
            }
            Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                let existing_score = score(existing);
                let other_score = score(&state.matches);

                if other_score > existing_score {
                    *existing = state.matches;
                } else if other_score == existing_score {
                    for (a, b) in existing.iter_mut().zip(state.matches.iter()) {
                        *a &= *b;
                    }
                }
            }
        }
    }

    merged
        .into_iter()
        .map(|(cursor, matches)| State { cursor, matches })
        .collect()
}

fn score(matches: &[bool]) -> usize {
    matches.iter().filter(|&&m| m).count()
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
            printed.extend(aligner.consume(line, line));
        }
        printed.extend(aligner.finish());
        printed
    }

    fn printed(expected: &[&str], actual: &[&str]) -> Vec<String> {
        // The original one-line-per-expectation semantics, for the tests that
        // pin down forward-only alignment.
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
            printed.extend(aligner.consume(line, line));
        }
        printed.extend(aligner.finish());
        printed
    }

    fn printed_looping(expected: &[&str], actual: &[&str], window: Window) -> Vec<String> {
        let library = Library::core().unwrap();
        let matchers = expected
            .iter()
            .map(|line| Strategy::Exact.compile(line, &library).unwrap())
            .collect();
        let mut aligner = Aligner::with_loop(matchers, window, true);
        let mut printed = Vec::new();
        for line in actual {
            printed.extend(aligner.consume(line, line));
        }
        printed.extend(aligner.finish());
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
        assert!(printed_with(
            &["a", "b", "c"],
            &["a", "b", "c", "a", "b", "c"],
            window
        )
        .is_empty());
    }

    #[test]
    fn back_window_must_cover_the_whole_block() {
        // With only two patterns of look-back, the second block's first line is
        // printed; the rest of that block still matches.
        let window = Window::new(Some(2), None);
        assert_eq!(
            printed_with(
                &["a", "b", "c"],
                &["a", "b", "c", "a", "b", "c"],
                window
            ),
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
        assert!(printed_with(
            &["a", "b", "c"],
            &["a", "c"],
            Window::new(Some(0), Some(1))
        )
        .is_empty());
    }

    #[test]
    fn ahead_window_is_clamped_at_the_end() {
        let window = Window::new(Some(0), Some(99));
        assert!(printed_with(&["a"], &["a"], window).is_empty());
    }

    #[test]
    fn all_matching_cursors_are_kept() {
        let mut aligner = aligner_with(&["a", "b", "a"], Window::default());
        let _ = aligner.consume("a", "a"); // index 0 and index 2 both match
        assert_eq!(aligner.cursors(), [1, 3]);
    }

    #[test]
    fn ambiguous_backward_matches_are_kept() {
        let mut aligner = aligner_with(&["a", "b", "a"], Window::default());
        let _ = aligner.consume("a", "a");
        let _ = aligner.consume("b", "b");
        let _ = aligner.consume("a", "a"); // forward index 2 -> cursor 3
        let _ = aligner.consume("a", "a"); // backward index 2 and index 0
        assert_eq!(aligner.cursors(), [1, 3]);
    }

    #[test]
    fn ambiguous_cursors_collapse_on_the_next_line() {
        let mut aligner = aligner_with(&["a", "b", "a", "c"], Window::default());
        let _ = aligner.consume("a", "a");
        let _ = aligner.consume("b", "b");
        let _ = aligner.consume("a", "a");
        let _ = aligner.consume("a", "a");
        assert_eq!(aligner.cursors(), [1, 3]);

        let _ = aligner.consume("c", "c"); // both paths match c
        assert_eq!(aligner.cursors(), [4]);
    }

    #[test]
    fn ambiguous_output_waits_for_the_best_path() {
        let mut aligner = aligner_with(&["a", "b", "a", "c"], Window::new(Some(3), Some(0)));
        let _ = aligner.consume("a", "a");
        let _ = aligner.consume("b", "b");
        let _ = aligner.consume("a", "a");
        let _ = aligner.consume("a", "a"); // paths {1, 3}, both matched

        // Only cursor 3 can match `c`, so the outcome is still ambiguous.
        assert!(aligner.consume("c", "c").is_empty());
        assert!(aligner.finish().is_empty());
    }

    #[test]
    fn unresolved_ambiguity_prints_unmatched_lines() {
        let mut aligner = aligner_with(&["a", "b", "a", "c"], Window::new(Some(3), Some(0)));
        let _ = aligner.consume("a", "a");
        let _ = aligner.consume("b", "b");
        let _ = aligner.consume("a", "a");
        let _ = aligner.consume("a", "a");

        assert!(aligner.consume("c", "c").is_empty());
        assert!(aligner.consume("x", "x").is_empty());
        assert_eq!(aligner.finish(), ["x"]);
    }

    #[test]
    fn tied_best_paths_print_lines_they_disagree_on() {
        let window = Window::new(Some(2), Some(1));
        assert_eq!(
            printed_with(
                &["c", "c", "a", "a", "b", "b", "c", "c"],
                &["b", "c", "a", "b", "b", "b", "a", "c"],
                window
            ),
            ["b", "a", "c"]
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
    fn alternate_cursor_can_suppress_a_later_line() {
        // Nearest-backtracking prints both `b` and the final `a`; keeping the
        // alternate cursor lets the final `a` match expected index 2.
        let window = Window::new(Some(2), Some(1));
        assert_eq!(
            printed_with(
                &["b", "a", "a", "c", "c"],
                &["a", "a", "b", "c", "c", "c", "c", "a"],
                window
            ),
            ["b"]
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
    fn loop_allows_a_block_to_repeat() {
        assert!(printed_looping(
            &["a", "b"],
            &["a", "b", "a", "b"],
            Window::new(Some(0), None)
        )
        .is_empty());
    }

    #[test]
    fn loop_handles_a_block_longer_than_the_window() {
        assert!(printed_looping(
            &["a", "b", "c", "d"],
            &["a", "b", "c", "d", "a", "b", "c", "d"],
            Window::default()
        )
        .is_empty());
    }

    #[test]
    fn loop_prints_unexpected_lines_between_blocks() {
        assert_eq!(
            printed_looping(
                &["a", "b"],
                &["a", "b", "x", "a", "b"],
                Window::new(Some(0), None)
            ),
            ["x"]
        );
    }

    #[test]
    fn loop_allows_a_single_expected_line_to_repeat() {
        assert!(printed_looping(&["a"], &["a", "a", "a"], Window::new(Some(0), None)).is_empty());
    }

    #[test]
    fn loop_with_empty_expectations_prints_everything() {
        assert_eq!(
            printed_looping(&[], &["a", "b"], Window::default()),
            ["a", "b"]
        );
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
}
