# expect
Command line tool to filter out expected input from stdin ant only print out the unexpected input.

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
