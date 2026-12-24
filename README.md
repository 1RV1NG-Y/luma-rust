# Luma · Rust + GPUI

A working Linux photo-library prototype, designed to become a full port of the
Python Luma app. Photos stay in their original folders. The Rust app owns a
separate SQLite catalog and thumbnail cache.

## Run

```bash
git clone https://github.com/1RV1NG-Y/luma-rust.git
cd luma-rust
cargo run --release
```

Choose **Add folder** to recursively index pictures. You can also pass folders:

```bash
cargo run --release -- /path/to/photos
```

The optimized executable is `target/release/luma-rust`. Use release builds when
judging image-processing performance. The included Cargo.lock and pinned GPUI
version make builds reproducible.

## Install as an application

```bash
python3 scripts/install.py
```

This builds the optimized executable, copies it to `~/.local/bin/luma-rust`, and
installs a **Luma Rust** application-menu entry and icon under `~/.local/share`
(respecting `XDG_DATA_HOME`). Launching it does not require Cargo or the checkout.
It uses the same Rust catalog/cache as previous runs, so your imported library
and edits remain available. Run the installer again after changes to update the
installed app. If the release build is already current, use `--skip-build`.

The app provides a draggable titlebar, minimize/maximize/close controls, and edge
and corner resizing. Double-click the titlebar or use the maximize button; GNOME's
Super+Up shortcut also remains available. Wheel scrolling uses the actual grid
viewport bounds and is clamped to the current row count after maximize/restore.

## Compare with your Python library

The Python catalog is normally at
`~/.local/share/Luma/Luma/library.sqlite3`. Start with an empty Rust catalog:

```bash
cargo run --release -- --import ~/.local/share/Luma/Luma/library.sqlite3
```

Or choose **Copy Python catalog** inside the app. Import uses SQLite's backup API,
so committed transactions still in the source WAL are included. It preserves
IDs, registered folders, albums, tags, titles, descriptions, ratings, favorites,
and missing records. The source connection is read-only. Changes in Rust do not
update the Python catalog, and the original image files are never changed.

Import is allowed only when the Rust catalog has no registered libraries or
photos. To try another snapshot without replacing existing Rust data:

```bash
cargo run --release -- --data-dir /tmp/luma-comparison --import /path/to/library.sqlite3
```

Original pictures must still be accessible at their cataloged paths. Valid Python
thumbnails are reused from `~/.cache/Luma/Luma/thumbnails` when newer than the
cataloged source modification time. Rust writes its own cache; the Python cache
is only read.

## Implemented

- Add and recursively scan image folders; rescan registered folders.
- Persist the catalog, favorite edits, and thumbnail files across launches.
- Browse all photos, favorites, registered libraries, and imported albums.
- Search filenames, titles, paths, and imported tags; sort by date or filename.
- Responsive virtualized grid, with paged SQLite queries rather than a UI item
  for every photo.
- Thumbnail generation on up to four workers, prioritizing the current viewport
  and dropping obsolete queued requests.
- A 64 MiB / 192-item decoded thumbnail cache with GPU texture eviction.
- Fixed 20-pixel tile gutters and clipped thumbnails, including portrait images.
- Native TurboJPEG decoding with scaled IDCT for thumbnails and native JPEG
  encoding; SIMD bilinear resizing and GPU channel preparation run on image
  workers. JPEG previews use the smallest native decode scale large enough for
  their target resolution.
- Background image viewer with immediate cached-thumbnail display, previous/next,
  wheel zoom, panning, and basic metadata. Up to three decoded previews are cached
  within 128 MiB to avoid decoding again when reopening recent pictures.
- EXIF image orientation, transparent-image flattening, and cache invalidation
  when scanned size/mtime/path changes.
- External rename reconciliation through filesystem identity; preserve virtual
  metadata and mark disappeared files missing after a successful complete scan.
- Command-line catalog import and indexing without opening a desktop window.

Supported: JPEG, PNG, WebP, GIF (first frame), BMP, TIFF.

| Shortcut | Action |
| --- | --- |
| Ctrl+O | Add folder |
| Ctrl+F | Focus search |
| ← / → | Previous / next image in viewer |
| F | Toggle viewer photo's favorite |
| + / − or mouse wheel | Zoom |
| 0 | Fit image |
| Drag | Pan zoomed image |
| Esc | Return to library |

Search uses GPUI's text-input interface, including clipboard operations,
selection, Unicode, and composition support.

## Storage and architecture

Linux defaults are `~/.local/share/luma-rust/library.sqlite3` and
`~/.cache/luma-rust/thumbnails`, respecting XDG environment overrides.
`--data-dir DIR` puts both catalog and thumbnail storage under that directory.

The code separates the reusable Rust library from the GPUI executable:

| Module | Responsibility |
| --- | --- |
| `model.rs` | Photos, collections, query/filter types |
| `catalog.rs`, `schema.sql` | SQLite persistence, import, scan reconciliation, pagination |
| `imaging.rs` | Bounded decoding, orientation, previews, disk thumbnails |
| `service.rs` | Catalog actor, worker scheduling, generation-tagged results |
| `ui.rs` | GPUI grid, collections, viewer, interaction state |
| `input.rs` | Reusable search text input |
| `main.rs` | Startup, CLI, application paths |

SQLite connections belong to the catalog worker. Neither decoding nor SQL queries
run on the UI thread. Catalog pages contain at most 120 records; the UI retains
at most eight pages. Image messages are bounded, thumbnail queues hold at most
96 jobs, and viewer requests replace pending work. Results carry generation IDs
so an obsolete search or viewer load cannot replace the current display. The grid
renderer is free of scheduling side effects: actual viewport ranges are reported
after layout, so GPUI's measurement of the first row cannot reset visible work.
Completions are drained in batches, and in-flight jobs stay marked active until
the UI accepts or discards the result.

The original Python schema is retained to make later migration and feature
parity easier. This is a foundation for the port, not a throwaway gallery demo.

## Prototype limits and next steps

- Album/tag/rating/title/description editing, bulk selection, drag and drop,
  filesystem rename, drive relinking, theme settings, and installer integration
  are not yet ported. Imported metadata is retained for those future features.
- The viewer limits previews to a 4096-pixel longest edge. Zoom percentages are
  relative to fit, not a claim of original-pixel resolution. A full port should
  add progressive/full-resolution or tiled loading.
- Decodes have a 256 MiB allocation limit **per worker**, separate from the
  thumbnail cache budget. Very large or malformed files may be rejected.
- Thumbnail files are currently retained on disk without a cleanup budget.
- EXIF orientation is honored, but scanning does not yet extract EXIF capture
  dates or camera information. Newly scanned dates fall back to file mtime.
- Indexing uses one transaction and runs to completion. It keeps the window
  responsive, but other catalog commands wait behind an active scan. A full
  port should add incremental scan batches, cancellation, and separate readers.
- Pagination currently uses LIMIT/OFFSET. For extremely large catalogs, measure
  deep scrolling and add indexed/keyset or rank-based access as appropriate.
- GPUI 0.2.2 is pre-1.0; keep framework upgrades explicit. `libc` is pinned to
  0.2.186 because GPUI's transitive xattr 0.2.3 uses a symbol removed in newer
  libc releases. Remove that pin after upgrading the affected dependency.

## Development and checks

```bash
cargo fmt --check
cargo test
cargo build --release
# Optional, if the Rust clippy component is installed:
cargo clippy --all-targets -- -D warnings
```

Tests cover paginated queries, literal search characters, EXIF orientation,
thumbnail size/transparency, external renames with metadata preservation,
missing/offline files, overlapping folder rejection, and WAL-aware snapshot
imports preserving albums/tags/descriptions while keeping the source independent.
GPUI mock-window tests cover horizontal and vertical gutters, grid scrolling,
viewport scheduling after scrolling, scrolling through maximize-sized windows and
restoration without worker-driven redraws, repeated viewer opening (both loading and
loaded states), immediate thumbnail display, wheel zoom, and keyboard navigation.
They do not open a desktop window or move the user's cursor.

For a repeatable synthetic 24-megapixel JPEG decoding comparison:

```bash
cargo run --release --example image_bench
```

The benchmark compares the earlier image-rs processing path with cold and cached
TurboJPEG thumbnails and viewer previews. It measures CPU processing, not GPU
uploads or desktop frame timing.

On this machine (optimized build, 2026-10-04, three iterations of a synthetic
6000 × 4000 JPEG), the revised path measured:

| CPU image-processing operation | Previous path | Revised path |
| --- | --- | --- |
| Cold thumbnail | 83.4 ms | 20.3 ms |
| Cached thumbnail | — | 0.5 ms |
| Viewer preview | 544.5 ms | 118.1 ms |

The revised timings include BGRA preparation on the worker; the previous timings
measure decoding and resizing only. Compression/content, format, and hardware
change these numbers; this is not a measurement of end-to-end viewer latency.


For a headless scan or import:

```bash
cargo run --release -- --scan-only --data-dir /tmp/luma-check /path/to/photos
```

GPUI requires a working graphics driver and desktop session. Both Wayland and
X11 backends are included. If Wayland initialization fails, test X11 with:

```bash
env -u WAYLAND_DISPLAY cargo run --release
```

On Debian/Ubuntu, typical build dependencies include a C/C++ toolchain,
`pkg-config`, `libxkbcommon-dev`, `libwayland-dev`, `libfontconfig1-dev`,
`libfreetype6-dev`, `libvulkan-dev`, libturbojpeg 3.x development files, and the
usual X11 development libraries. TurboJPEG is linked through pkg-config
(`pkg-config --modversion libturbojpeg`); older distributions may need a newer
libjpeg-turbo package.
This machine already had the required libraries.
