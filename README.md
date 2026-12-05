# Cutleaf

Cutleaf is a fast, 100% offline desktop PDF workbench built with Rust, [Slint](https://slint.dev/), Poppler (`poppler-glib`), and [`lopdf`](https://crates.io/crates/lopdf). All PDF parsing, rendering, redaction, signing, and splitting run locally on your machine with zero telemetry or network requests.

## Features

- **View & Navigate:** Continuous vertical scrolling, fit-width and custom zoom (`25%`–`300%`), `Pages | Contents` sidebar (page thumbnails + clickable PDF table of contents), `Ctrl+F` text search with match highlights, and text selection/copy (`Ctrl+C`).
- **Organize Pages:** Merge multiple PDFs via file picker or OS drag-and-drop, reorder pages, rotate 90° left/right, duplicate, delete, or extract selected pages, with undo/redo (`Ctrl+Z` / `Ctrl+Shift+Z`).
- **Irreversible Redaction:** Draw redaction rectangles and export flattened rasterized pages (1500px wide) with underlying text and annotations stripped.
- **Signatures:** Draw freehand, type italic serif signatures, or upload a transparent PNG signature, then drag and resize on any page.
- **Batch Split & Compression:** Split PDFs every *N* pages, one file per page, or by page ranges, and compress streams on export.
- **Encrypted PDFs:** Unlock password-protected PDFs with in-memory-only password handling.
- **Light & Dark Themes:** Persistent theme, zoom, sidebar, and export-compression preferences.

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+O` | Open PDFs |
| `Ctrl+S` | Export PDF |
| `Ctrl+W` | Clear workspace |
| `Ctrl+F` | Find text |
| `Ctrl+C` | Copy selected text |
| `Ctrl+Z` / `Ctrl+Shift+Z` | Undo / Redo |
| `Tab` / `Enter` / `Space` | Navigate and activate controls |
| `Escape` | Close modal, popover, or search bar |

## Installation

Prebuilt binaries are published on the [GitHub Releases](https://github.com/sirzech30/cutleaf/releases) page. Download the latest archive for your platform, extract it, and run the `cutleaf` binary (or build from source below).

## System Requirements

Cutleaf dynamically links `poppler-glib`, `cairo`, `gobject-2.0`, and `glib-2.0` (discovered via `pkg-config` in `build.rs`).

Requires Rust **1.88** or newer.

### Linux (Debian/Ubuntu)

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libpoppler-glib-dev libcairo2-dev libglib2.0-dev
```

## Build & Run

```sh
cargo build --release
./target/release/cutleaf
```

Or run in development mode:

```sh
cargo run
```

## Settings Location

Preferences (`dark_mode`, `zoom_percent`, `compress_export`, `sidebar_open`) are stored locally in:

- **Linux:** `$XDG_CONFIG_HOME/cutleaf/settings.json` (or `~/.config/cutleaf/settings.json`)
- **Windows:** `%APPDATA%\cutleaf\settings.json`

## Project Layout

```text
src/
  main.rs               # Slint event loop, background workers, drag-and-drop, settings
  lib.rs                # Library crate root
  pdf/                  # lopdf-based inspect, merge/export, split, outlines, compression
  render/poppler.rs     # poppler-glib & Cairo FFI rendering, text search/selection, redaction PNGs
  state/workspace.rs    # Workspace page list, selection, redactions, signatures, undo/redo
ui/
  app.slint             # Slint UI layout, Light/Dark palette, modals, interactive overlays
  icons/                # Local SVG icons
tests/                  # Integration tests for inspect, export, redact/sign, and split
```

## Tests & Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo doc --no-deps
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development workflow, formatting, FFI safety, and pull request guidelines.

## Security

See [SECURITY.md](SECURITY.md) for reporting security vulnerabilities.

## License

Licensed under the MIT License (declared in [Cargo.toml](Cargo.toml)).
