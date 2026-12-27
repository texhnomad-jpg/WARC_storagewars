# storagewars-rs

A fast, safe, all-in-one Rust desktop app for playing **Storage Wars** with `archive.org` `.warc` / `.warc.gz` files.

Combines defensive extraction of WARC files with an upgraded GPU-accelerated conveyor-belt & grid triage UI, plus live streaming extraction, undoable Recycle Bin, audio/video/archive previews, and FFmpeg video thumbnails.

<img width="1439" height="891" alt="image" src="https://github.com/user-attachments/assets/065e40bd-7d20-4aaa-9ab5-e812deaac03f" />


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
  - **Goodies-only by default (in-RAM pre-classification)**: buffers the first 8 KB in memory and skips HTML/JS/CSS/risky payloads *before* writing `.partial` to disk, avoiding unnecessary Windows Defender alerts (optional `_quarantine/*.risky` toggle in `Filter` settings).
  - **Progress & skip breakdown**: shows archive `%` read and why records were skipped (`HTTP!=200`, `web/risky`, `size`, `tiny/banner`) in both the UI and CMD console.
  - **Dimension & banner filtering**: fast header-only image dimension check skips `< 96x96` tracking pixels/icons and extreme spacer banners.
  - **Cross-WARC dedupe & resume**: reads/appends `manifest.csv` by SHA-256.
  - **Safe `.zip` peeking**: reads central directory only (never extracts) and warns if risky extensions are inside.
  - **FFmpeg video thumbnails**: generates `_thumbs/*.jpg` frames when `ffmpeg` is on `PATH` (with `00:00:00` fallback for short/weird MKV/FLV/MP4s), reattaches them on folder reload, and includes a **🔄 Reinit Thumbnails** button.
  - **Auto-trash WARC + `.txt` receipt** (optional in `⚙ Filter`): once extraction completes, sends the `.warc`/`.warc.gz` to the Recycle Bin and writes a matching `<filename>.txt` summary receipt in the same folder.
- **Comfy Triage UI** (`src/app.rs` + `src/media.rs`):
  - **Live results**: start browsing images while the WARC is still extracting.
  - **Layouts & smooth belt animation**: `1` Belt (5 slots), `2` 3×3 Grid, `3` 5×5 Grid, `G` cycle.
  - **One-handed arrow triage**: `Right` steps forward, `Down` keeps/flags the focused image, `Up` sends to `_keepers/favorites/`, `Left` undoes, `+`/`-` adjusts belt speed.
  - **Reverse Polarity (`🔄 Keep Default`)**: flip the workflow for normal folders—keep everything by default when stepping, and use Click / `Down` to flag bad files for deletion instead.
  - **Metadata & Peculiarities Alerts (`ℹ META` / `⚠ META`)**: automatically spots EXIF/GPS/XMP, PNG `tEXt`/`iTXt` chunks, GIF comments, format mismatches, and trailing/appended archives (like hidden ZIPs after JPEG EOI / PNG IEND). Filter by `exif`, `gps`, `trailing`, `zip`, etc. in the search box!
  - **Hotkeys tab (`⌨ Hotkeys`)**: lists every shortcut and lets you rebind any key (saved in `storagewars_config.json`).
  - **Action SFX (`🔊 Sounds`)**: assign external `.wav`/`.ogg`/`.mp3`/`.flac` files or folders to **Conveyor Step**, **Keep**, **Favorite ★**, **Trash / Nuke**, **Undo**, **Lightbox Zoom**, and **WARC Finished**—picks a random non-repeating clip per action and overlaps cleanly with Audio-tab music.
  - **Pitch Black dark mode**: low-glare OLED/night palette by default (toggle `🌙 Pitch Black` / `🌑 Dark` / `☀ Light`).
  - **Page Nuke (`Enter`)**: in 3×3 or 5×5 grid mode, keeps marked items and sends the rest of the page to the undo buffer.
  - **32-step Undo + Instant `Send to Trash` button**: trashed items sit in a deferred buffer before hitting the Recycle Bin (`Z` / `Left` rescues them), or click **`🗑 Send to Trash (N)`** in the top bar anytime to flush progress immediately.
  - **Safe Mode**: toggle `Safe Mode` to browse without trashing anything.
  - **Centered Lightbox Zoom (`Right-click` or `F`)**: full-screen centered overlay with animated GIF playback, original URL copy, Wayback Machine link, host, and dimensions.
  - **Other Goodies Tabs**: `Video` (thumbnails + `ffplay` launch), `Audio` (built-in `rodio` player), `Docs` (built-in pure-Rust **Safe Document Viewer** for `.pdf`, `.docx`, `.odt`, `.epub`, `.rtf`, `.txt`, `.csv` with PDF `/JavaScript` / `/OpenAction` / `/Launch` warnings), and `Archives` (with zip contents peek)—all with `⭐ Keep`, `☆ Fav`, and `🗑 Trash` buttons.
