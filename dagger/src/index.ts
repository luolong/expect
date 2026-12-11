import {
  argument,
  Container,
  dag,
  Directory,
  File,
  func,
  object,
} from "@dagger.io/dagger"

const RUST_IMAGE = "rust:1-slim-bookworm"
const CARGO_HOME = "/usr/local/cargo"
const SRC = "/src"
const CRATE = "expect"
const HOST_TARGET = "x86_64-unknown-linux-gnu"

// Release targets built in a container by this module.
const CONTAINER_TARGETS = [
  "x86_64-unknown-linux-gnu",
  "aarch64-unknown-linux-gnu",
  "x86_64-unknown-linux-musl",
]

function binaryName(target: string): string {
  return target.includes("windows") ? `${CRATE}.exe` : CRATE
}

@object()
export class Expect {
  /** A slim Rust container with the source and cargo caches. */
  @func()
  base(@argument({ defaultPath: "/" }) source: Directory): Container {
    return dag
      .container()
      .from(RUST_IMAGE)
      .withMountedCache(
        `${CARGO_HOME}/registry`,
        dag.cacheVolume("cargo-registry"),
      )
      .withMountedCache(`${CARGO_HOME}/git`, dag.cacheVolume("cargo-git"))
      .withMountedDirectory(SRC, source)
      .withMountedCache(`${SRC}/target`, dag.cacheVolume("cargo-target"))
      .withWorkdir(SRC)
  }

  /** A container with the cross toolchains for the Linux release targets. */
  @func()
  cross(@argument({ defaultPath: "/" }) source: Directory): Container {
    return this.base(source)
      .withEnvVariable("DEBIAN_FRONTEND", "noninteractive")
      .withExec(["apt-get", "update"])
      .withExec([
        "apt-get",
        "install",
        "-y",
        "--no-install-recommends",
        "gcc-aarch64-linux-gnu",
        "libc6-dev-arm64-cross",
      ])
      .withExec(["rustup", "target", "add", ...CONTAINER_TARGETS])
      // The musl target links against Rust's bundled self-contained musl,
      // which produces a fully static binary. Do not override its linker.
      .withEnvVariable(
        "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER",
        "aarch64-linux-gnu-gcc",
      )
  }

  /** Fail if any source file is not rustfmt-clean. */
  @func()
  async fmt(
    @argument({ defaultPath: "/" }) source: Directory,
  ): Promise<string> {
    return this.base(source)
      .withExec(["cargo", "fmt", "--all", "--", "--check"])
      .stdout()
  }

  /** Run clippy and fail on any warning. */
  @func()
  async clippy(
    @argument({ defaultPath: "/" }) source: Directory,
  ): Promise<string> {
    return this.base(source)
      .withExec([
        "cargo",
        "clippy",
        "--all-targets",
        "--all-features",
        "--",
        "-D",
        "warnings",
      ])
      .stderr()
  }

  /** Run all static checks: rustfmt and clippy. */
  @func()
  async lint(
    @argument({ defaultPath: "/" }) source: Directory,
  ): Promise<string> {
    return this.base(source)
      .withExec(["cargo", "fmt", "--all", "--", "--check"])
      .withExec([
        "cargo",
        "clippy",
        "--all-targets",
        "--all-features",
        "--",
        "-D",
        "warnings",
      ])
      .stderr()
  }

  /** Run the test suite. */
  @func()
  async test(
    @argument({ defaultPath: "/" }) source: Directory,
  ): Promise<string> {
    return this.base(source)
      .withExec(["cargo", "test", "--all-features", "--locked"])
      .stdout()
  }

  /** Quick pipeline: compile and run the tests. */
  @func()
  async ci(
    @argument({ defaultPath: "/" }) source: Directory,
  ): Promise<string> {
    return this.base(source)
      .withExec(["cargo", "build", "--locked"])
      .withExec(["cargo", "test", "--all-features", "--locked"])
      .withExec(["echo", "ci passed: build, test"])
      .stdout()
  }

  /** Compile a release binary for a container target triple and return it. */
  @func()
  build(
    @argument({ defaultPath: "/" }) source: Directory,
    target: string = HOST_TARGET,
  ): File {
    const binary = binaryName(target)
    return this.cross(source)
      .withExec([
        "cargo",
        "build",
        "--release",
        "--locked",
        "--target",
        target,
      ])
      .withExec([
        "sh",
        "-c",
        `mkdir -p /out && cp target/${target}/release/${binary} /out/${binary}`,
      ])
      .file(`/out/${binary}`)
  }
}
