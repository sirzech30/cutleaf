# Contributing to Cutleaf

Thank you for considering contributing to Cutleaf!

## Development Setup

1. Install the system libraries listed in [README.md](README.md) for your platform (Linux `apt-get` or Windows MSYS2 `UCRT64`).
2. Ensure you have Rust 1.88+ (`rustup update stable`).
3. Verify the local test suite passes before making changes:

```sh
cargo test
```

## Before Opening a Pull Request

Run formatting, lints, tests, and doc checks locally (CI runs these on Linux and Windows):

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo doc --no-deps
```

## Guidelines

- Keep changes focused and include unit or integration tests in `tests/` for bug fixes and new PDF operations.
- Any `unsafe` block (such as FFI calls in `src/render/poppler.rs`) must include a `// SAFETY:` comment explaining the invariants upheld.
- For UI changes in `ui/app.slint`, preserve Light/Dark theme contrast, keyboard focus rings (`ActionButton`), and `Escape` handling.
- Keep Cutleaf 100% offline: do not introduce telemetry, analytics, or network calls.
