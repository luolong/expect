"""CI and release pipeline for the `expect` Rust command-line tool.

Stages:

    dagger call ci   --source=.                       # quick: compile + test
    dagger call test --source=.                       # tests only
    dagger call lint --source=.                       # rustfmt + clippy
    dagger call build --source=. --target=<triple> \
        export --path=./expect                        # release binary

Linux targets are cross-compiled inside a container. macOS and Windows (MSVC)
targets are built on native runners by the release workflow, because they need
host toolchains that are not available in a Linux container.
"""

from typing import Annotated

import dagger
from dagger import DefaultPath, dag, function, object_type

RUST_IMAGE = "rust:1-slim-bookworm"
CARGO_HOME = "/usr/local/cargo"
SRC = "/src"
CRATE = "expect"

HOST_TARGET = "x86_64-unknown-linux-gnu"

# Release targets built in a container by the Dagger module.
CONTAINER_TARGETS = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
]

Source = Annotated[dagger.Directory, DefaultPath("/")]


def _binary_name(target: str) -> str:
    return f"{CRATE}.exe" if "windows" in target else CRATE


@object_type
class Expect:
    """Build, test and package the `expect` CLI."""

    @function
    def base(self, source: Source) -> dagger.Container:
        """A slim Rust container with the source and cargo caches."""
        return (
            dag.container()
            .from_(RUST_IMAGE)
            .with_exec(["rustup", "component", "add", "clippy", "rustfmt"])
            .with_mounted_cache(
                f"{CARGO_HOME}/registry", dag.cache_volume("cargo-registry")
            )
            .with_mounted_cache(f"{CARGO_HOME}/git", dag.cache_volume("cargo-git"))
            .with_mounted_directory(SRC, source)
            .with_mounted_cache(f"{SRC}/target", dag.cache_volume("cargo-target"))
            .with_workdir(SRC)
        )

    @function
    def cross(self, source: Source) -> dagger.Container:
        """A container with the cross toolchains for all release targets."""
        return (
            self.base(source)
            .with_env_variable("DEBIAN_FRONTEND", "noninteractive")
            .with_exec(["apt-get", "update"])
            .with_exec(
                [
                    "apt-get",
                    "install",
                    "-y",
                    "--no-install-recommends",
                    "gcc-aarch64-linux-gnu",
                    "libc6-dev-arm64-cross",
                ]
            )
            .with_exec(["rustup", "target", "add", *CONTAINER_TARGETS])
            # The musl target links against Rust's bundled self-contained musl,
            # which produces a fully static binary. Do not override its linker.
            .with_env_variable(
                "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER",
                "aarch64-linux-gnu-gcc",
            )
        )

    @function
    async def fmt(self, source: Source) -> str:
        """Fail if any source file is not rustfmt-clean."""
        return await self.base(source).with_exec(
            ["cargo", "fmt", "--all", "--", "--check"]
        ).stdout()

    @function
    async def clippy(self, source: Source) -> str:
        """Run clippy and fail on any warning."""
        return await self.base(source).with_exec(
            ["cargo", "clippy", "--all-targets", "--all-features", "--", "-D", "warnings"]
        ).stderr()

    @function
    async def lint(self, source: Source) -> str:
        """Run all static checks: rustfmt and clippy."""
        return await (
            self.base(source)
            .with_exec(["cargo", "fmt", "--all", "--", "--check"])
            .with_exec(
                ["cargo", "clippy", "--all-targets", "--all-features", "--", "-D", "warnings"]
            )
            .stderr()
        )

    @function
    async def test(self, source: Source) -> str:
        """Run the test suite."""
        return await self.base(source).with_exec(
            ["cargo", "test", "--all-features", "--locked"]
        ).stdout()

    @function
    async def ci(self, source: Source) -> str:
        """Quick pipeline: compile and run the tests."""
        return await (
            self.base(source)
            .with_exec(["cargo", "build", "--locked"])
            .with_exec(["cargo", "test", "--all-features", "--locked"])
            .with_exec(["echo", "ci passed: build, test"])
            .stdout()
        )

    @function
    async def build(
        self, source: Source, target: str = HOST_TARGET
    ) -> dagger.File:
        """Compile a release binary for a container target triple and return it.

        Only the Linux targets in CONTAINER_TARGETS are buildable here; macOS
        and Windows (MSVC) are built on native runners by the release workflow.
        """
        binary = _binary_name(target)
        return await (
            self.cross(source)
            .with_exec(
                ["cargo", "build", "--release", "--locked", "--target", target]
            )
            .with_exec(
                [
                    "sh",
                    "-c",
                    f"mkdir -p /out && cp target/{target}/release/{binary} /out/{binary}",
                ]
            )
            .file(f"/out/{binary}")
        )
