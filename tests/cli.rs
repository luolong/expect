use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct TempFile(PathBuf);

impl TempFile {
    fn new(contents: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "expect-cli-test-{}-{}.txt",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, contents).expect("write temp file");
        TempFile(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn run(args: &[&str], expected: &str, actual: &str) -> Output {
    run_configured(args, expected, actual, None, &[])
}

fn run_configured(
    args: &[&str],
    expected: &str,
    actual: &str,
    dir: Option<&Path>,
    envs: &[(&str, &str)],
) -> Output {
    let expected_file = TempFile::new(expected);
    let mut command = Command::new(env!("CARGO_BIN_EXE_expect"));
    command.args(args);
    command.arg("-f").arg(expected_file.path());
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().expect("spawn expect");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(actual.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for expect")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "expect-cli-test-dir-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn exact_default_suppresses_expected_and_prints_unexpected() {
    let output = run(&[], "a\nb\n", "a\nx\nb\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "x\n");
}

#[test]
fn default_context_skips_missing_expected_lines() {
    let output = run(&[], "a\nb\nc\n", "a\nc\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
}

#[test]
fn backtracking_zero_is_forward_only() {
    let output = run(&["-B", "0"], "a\n", "a\na\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "a\n");
}

#[test]
fn look_ahead_zero_refuses_to_skip_missing_lines() {
    let output = run(&["-A", "0"], "a\nb\nc\n", "a\nc\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "c\n");
}

#[test]
fn default_context_repeats_a_block() {
    let output = run(&[], "a\nb\nc\n", "a\nb\nc\na\nb\nc\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
}

#[test]
fn regex_matches_the_whole_line() {
    let output = run(
        &["-s", "regex"],
        "^warning:.*\n",
        "warning: unused\n  warning: indented\n",
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), "  warning: indented\n");
}

#[test]
fn pattern_tokens_match_values_and_placeholders() {
    let output = run(
        &["-s", "pattern"],
        "request <_> took <NUM>ms\n<IPV4>\n",
        "request GET took 12ms\n<IPV4>\nrequest GET took fast\n",
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), "request GET took fast\n");
}

#[test]
fn unknown_pattern_token_fails() {
    let output = run(&["-s", "pattern"], "<NOPE>\n", "");
    assert!(!output.status.success());
    assert!(stderr(&output).contains("unknown token '<NOPE>'"));
}

#[test]
fn escaped_token_is_literal() {
    let output = run(&["-s", "pattern"], "\\<NOPE>\n", "<NOPE>\nNOPE\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "NOPE\n");
}

#[test]
fn define_adds_a_one_off_token() {
    let output = run(
        &["-s", "pattern", "-D", "TRACE=[0-9a-f]{4}"],
        "id=<TRACE>\n",
        "id=dead\nid=zzzz\n",
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), "id=zzzz\n");
}

#[test]
fn patterns_file_adds_tokens() {
    let patterns = TempFile::new("[tokens]\nTRACE = '[0-9a-f]{4}'\n");
    let output = run(
        &["-s", "pattern", "-p", patterns.path().to_str().unwrap()],
        "id=<TRACE>\n",
        "id=dead\nid=zzzz\n",
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), "id=zzzz\n");
}

#[test]
fn ansi_is_stripped_for_matching_but_preserved_in_output() {
    let output = run(&[], "done\n", "\x1b[31mnoise\x1b[0m\ndone\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "\x1b[31mnoise\x1b[0m\n");
}

#[test]
fn ambiguous_backtracking_collapses_eagerly() {
    // `b` does not continue the surviving cursor, and the capped window does
    // not reach the earlier `b`. The final `a` is outside that window too.
    let output = run(
        &["-B", "2", "-A", "1"],
        "b\na\na\nc\nc\n",
        "a\na\nb\nc\nc\nc\nc\na\n",
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), "b\na\n");
}

#[test]
fn same_static_prefix_is_resolved_by_the_following_sequence() {
    let output = run(
        &["-s", "pattern"],
        "start <_>\nalpha\nstart <_>\nbeta\n",
        "start x\nalpha\nstart y\nbeta\n",
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
}

#[test]
fn kubectl_upgrade_noise_does_not_hide_failures() {
    let expected = "\
deployment.apps/<_> configured
deployment.apps/<_> unchanged
Waiting for deployment \"<_>\" rollout to finish: <_> of <_> updated replicas are available...
deployment \"<_>\" successfully rolled out
";
    let actual = "\
deployment.apps/api configured
Waiting for deployment \"api\" rollout to finish: 1 of 3 updated replicas are available...
Waiting for deployment \"api\" rollout to finish: 2 of 3 updated replicas are available...
deployment \"api\" successfully rolled out
deployment.apps/worker configured
Waiting for deployment \"worker\" rollout to finish: 1 of 3 updated replicas are available...
Error from server (NotFound): deployments.apps \"worker\" not found
error: timed out waiting for the condition
deployment.apps/cache unchanged
";

    let output = run(&["-s", "pattern"], expected, actual);
    assert!(output.status.success());
    assert_eq!(
        stdout(&output),
        "Error from server (NotFound): deployments.apps \"worker\" not found\n\
error: timed out waiting for the condition\n"
    );
}

#[test]
fn empty_expected_file_prints_everything() {
    let output = run(&[], "", "a\nb\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output), "a\nb\n");
}

#[test]
fn missing_expected_file_is_reported() {
    let path = std::env::temp_dir().join(format!(
        "expect-missing-{}-{}.txt",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let output = Command::new(env!("CARGO_BIN_EXE_expect"))
        .arg("-f")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .expect("run expect");

    assert!(!output.status.success());
    assert!(stderr(&output).contains("Opening file"));
}

#[test]
fn config_file_sets_the_strategy() {
    let dir = TempDir::new();
    fs::write(dir.path().join("expect.toml"), "strategy = \"pattern\"\n").expect("write config");

    let output = run_configured(
        &[],
        "request <_> took <NUM>ms\n",
        "request GET took 12ms\nnoise\n",
        Some(dir.path()),
        &[],
    );

    assert!(output.status.success());
    assert_eq!(stdout(&output), "noise\n");
}

#[test]
fn xdg_config_file_sets_the_strategy() {
    let dir = TempDir::new();
    let config_dir = dir.path().join("expect");
    fs::create_dir_all(&config_dir).expect("create config dir");
    fs::write(config_dir.join("config.toml"), "strategy = \"pattern\"\n").expect("write config");

    let output = run_configured(
        &[],
        "request <_> took <NUM>ms\n",
        "request GET took 12ms\nnoise\n",
        None,
        &[("XDG_CONFIG_HOME", dir.path().to_str().unwrap())],
    );

    assert!(output.status.success());
    assert_eq!(stdout(&output), "noise\n");
}

#[test]
fn environment_sets_the_strategy_and_flags_override_it() {
    let envs = [("EXPECT_STRATEGY", "pattern")];
    let expected = "request <_> took <NUM>ms\n";

    let output = run_configured(&[], expected, "request GET took 12ms\nnoise\n", None, &envs);
    assert!(output.status.success());
    assert_eq!(stdout(&output), "noise\n");

    let output = run_configured(
        &["-s", "exact"],
        expected,
        "request GET took 12ms\n",
        None,
        &envs,
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), "request GET took 12ms\n");
}

#[test]
fn completion_subcommand_prints_a_script() {
    let output = Command::new(env!("CARGO_BIN_EXE_expect"))
        .args(["completion", "bash"])
        .output()
        .expect("run completion");

    assert!(output.status.success());
    let script = stdout(&output);
    assert!(script.contains("__complete_word__"));
    assert!(script.contains("_usage_complete_expect"));
}

#[test]
fn manpage_subcommand_prints_roff() {
    let output = Command::new(env!("CARGO_BIN_EXE_expect"))
        .arg("manpage")
        .output()
        .expect("run manpage");

    assert!(output.status.success());
    let page = stdout(&output);
    assert!(page.starts_with(".TH EXPECT 1"));
    assert!(page.contains("strategy"));
    assert!(page.contains(".SH EXAMPLES"));
    assert!(page.contains("expect -f expected.txt"));
}
