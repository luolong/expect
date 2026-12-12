# expect

Filter expected lines out of stdin and print only the unexpected ones.

```console
$ cat expected.txt
starting
done

$ printf 'starting\nnoise\ndone\n' | expect -f expected.txt
noise
```

Every strategy matches the **whole line**. A line is suppressed only when it
matches an expected line; otherwise it is printed.

## Strategies

`-s exact` (default) compares bytes:

```console
expect -f expected.txt < actual.log
```

`-s regex` treats each expected line as a regular expression. Anchors are added
automatically, so the pattern must match the whole line:

```console
printf 'warning: unused\nok\n' | expect -s regex -f <(printf '^warning:.*\n')
```

`-s pattern` matches literals plus `<...>` tokens:

```text
request <_> took <NUM>ms from <IPV4>
```

- `<_>` matches any text.
- `<NAME>` uses a token from the library.
- `\<NAME>` matches literal angle brackets.
- An unknown token is a compile error.
- A token also matches its own placeholder text, e.g. `<IPV4>`.

Load extra tokens with `-p FILE` or define one with `-D NAME=REGEX`:

```console
expect -s pattern -f expected.patterns -D 'TRACE=[0-9a-f]{16}'
```

## Matching context

By default the expected list itself is the bound: when no candidate continues,
the rescan can find a loop anywhere before the candidate positions or a skipped
block anywhere after them. This handles repeated blocks and missing lines
without extra flags.

`-B`, `-A`, and `-C` are optional caps:

| Flag | Meaning |
| --- | --- |
| `-B N`, `--backtracking-context N` | Rescan at most N expected lines before each candidate for a loop |
| `-A N`, `--look-ahead-context N` | Rescan at most N expected lines after each candidate for a skipped block |
| `-C N`, `--context-window N` | Cap both rescan directions unless `-B` or `-A` overrides a side |

Use them to make rescanning local, not because the default is slow. For example,
`-B 0` disables loop rescanning, and `-A 0` disables skipped-block rescanning.

## Configuration

Flags override environment variables, which override config files. `expect`
reads the nearest `expect.toml` from the current directory upward, then
`$XDG_CONFIG_HOME/expect/config.toml` (usually
`~/.config/expect/config.toml`).

```toml
strategy = "pattern"
back = 2
ahead = 1
patterns_dir = "/etc/expect/patterns"
patterns = ["tokens.toml"]
define = ["TRACE=[0-9a-f]{16}"]
```

| Setting | Environment variable | Flag |
| --- | --- | --- |
| `strategy` | `EXPECT_STRATEGY` | `-s`, `--strategy` |
| `back` | `EXPECT_BACKTRACKING_CONTEXT` | `-B`, `--backtracking-context` |
| `ahead` | `EXPECT_LOOK_AHEAD_CONTEXT` | `-A`, `--look-ahead-context` |
| `context` | `EXPECT_CONTEXT_WINDOW` | `-C`, `--context-window` |
| `patterns_dir` | `EXPECT_PATTERNS_DIR` | `--patterns-dir` |
| `patterns` | `EXPECT_PATTERNS` | `-p`, `--patterns` |
| `define` | `EXPECT_DEFINE` | `-D`, `--define` |

`EXPECT_PATTERNS` and `EXPECT_DEFINE` take comma-separated lists.

## Completions

```console
expect completion bash
expect completion zsh --install
```

Supported shells are bash, elvish, fish, nushell, PowerShell, and zsh.
`--install` writes the script where the shell looks for it.

## Man page

```console
expect manpage > expect.1
expect manpage --section 1 --out-file expect.1
```

## Loops and skipped patterns

Real logs repeat blocks and omit expected lines. When an actual line matches an
expected line somewhere in the window, the matcher cannot yet know whether it
is:

- the next expected line,
- the first line of another pass through a repeated block,
- the line after one or more expected lines that never appeared.

A single cursor has to guess. If it guesses wrong, the mistake propagates: a
line that should have started a loop is printed as unexpected, or one missing
expected line makes every later line look wrong.

The matcher avoids guessing by keeping several candidate positions alive. Each
candidate is one possible answer to “where are we in the expected list?”
Following lines provide evidence: candidates whose next expected line matches
advance, and candidates that cannot continue are dropped. The candidate set
therefore collapses on its own as soon as the input distinguishes the
possibilities. That collapse is a consequence of the design, not the goal.

When no candidate can continue, the matcher rescans the configured window for
a loop start or a skipped block. The rescan is the fallback that keeps a wrong
early guess from becoming permanent. `-B` and `-A` cap how far that fallback
may look; the default is the whole expected list.

This is deliberately a bounded candidate search rather than full backtracking.
It keeps the common sequential case cheap while still recovering from loops
and missing lines.

## Development

The pipeline is defined with [Dagger](https://dagger.io) in `dagger/`, so the
same steps run in a Rust container on any machine. Install the
[Dagger CLI](https://docs.dagger.io/install) and run:

```sh
dagger call ci   --source=.   # quick: compile + test
dagger call lint --source=.   # rustfmt + clippy
```

Build a release binary for a specific target:

```sh
dagger call build --source=. --target=x86_64-unknown-linux-gnu export --path=./expect
```

## CI

`.github/workflows/ci.yml` runs on every push and pull request. The
`dagger/dagger-for-github` action is only a bridge: it installs the Dagger CLI
and calls `dagger call ci` (compile + test) against the module.

## Release

`.github/workflows/release.yml` runs when a `v*` tag is pushed. It verifies the
build, then compiles release binaries and publishes archives plus a
`sha256sums.txt` to the GitHub release for that tag.

| Target | Built by |
| --- | --- |
| `x86_64-unknown-linux-gnu` | Dagger (Linux container) |
| `aarch64-unknown-linux-gnu` | Dagger (Linux container) |
| `x86_64-unknown-linux-musl` | Dagger (Linux container) |
| `x86_64-pc-windows-msvc` | Windows runner (native MSVC) |
| `x86_64-apple-darwin` | macOS runner (native) |
| `aarch64-apple-darwin` | macOS runner (native) |

Create a release by pushing a tag:

```sh
git tag v0.1.0
git push origin v0.1.0
```

Add an optional `DAGGER_CLOUD_TOKEN` repository secret to enable cross-run
caching and traces.
