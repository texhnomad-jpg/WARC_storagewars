# storagewars-rs

A fast, safe, all-in-one Rust desktop app for playing **Storage Wars** with `archive.org` `.warc` / `.warc.gz` files.

Combines defensive extraction of WARC files with an upgraded GPU-accelerated conveyor-belt & grid triage UI, plus live streaming extraction, undoable Recycle Bin, audio/video/archive previews, and FFmpeg video thumbnails.

<img width="1279" height="770" alt="image" src="https://github.com/user-attachments/assets/16135415-cc6e-45cc-b52c-88d0d59883a5" />


## Build & Run

```powershell
cargo run --release
```

Or pass a `.warc`, `.warc.gz`, or already-extracted folder directly:

```powershell
cargo run --release -- "C:\path\to\dump.warc.gz"
```

After compiling, you can grab `target\release\storagewars-rs.exe` and drag-and-drop any `.warc.gz` or folder onto it (or onto the open window).

## Key Features

- **Streaming WARC / multi-member WARC.GZ extractor** (`src/warc.rs`):
  - Handles HTTP chunked transfer encoding, magic-byte sniffing, and `RISKY_EXTS` / `RISKY_MAGIC` / `<html` / `<script` / `<svg` detection.
  - **Goodies-only by default**: skips HTML/JS/CSS/risky payloads without writing them to disk (optional `_quarantine/*.risky` toggle in `Filter` settings).
  - **Dimension & banner filtering**: fast header-only image dimension check skips `< 96x96` tracking pixels/icons and extreme spacer banners.
  - **Cross-WARC dedupe & resume**: reads/appends `manifest.csv` by SHA-256.
  - **Safe `.zip` peeking**: reads central directory only (never extracts) and warns if risky extensions are inside.
  - **FFmpeg video thumbnails**: generates `_thumbs/*.jpg` frames when `ffmpeg` is on `PATH`.
- **Comfy Triage UI** (`src/app.rs` + `src/media.rs`):
  - **Live results**: start browsing images while the WARC is still extracting.
  - **Layouts**: `1` Belt (5 slots), `2` 3×3 Grid, `3` 5×5 Grid, `G` cycle.
  - **Page Nuke**: press `Enter` in 3×3 or 5×5 grid mode to keep marked items and send the rest of the page to the undo buffer.
  - **32-step Undo (`Z` / `Left`)**: trashed items sit in a deferred buffer before hitting `trash::delete` (Recycle Bin), so accidental skips can be rescued immediately.
  - **Safe Mode**: toggle `Safe Mode (no trash)` to browse without deleting anything.
  - **Lightbox Zoom (`Right-click` or `F`)**: full-screen inspection with animated GIF playback, original URL, host, and dimensions.
  - **Other Goodies Tabs**: `Video` (thumbnails + `ffplay` launch), `Audio` (built-in `rodio` player), `Docs`, and `Archives` (with zip contents peek).
