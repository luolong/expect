"""Dagger CI pipeline for the `expect` Rust command-line tool.

Provides `fmt`, `clippy`, `lint`, `test`, `build` and `ci` functions that run
inside a Rust container. See `main.py` for the implementation.
"""

from .main import Expect as Expect
