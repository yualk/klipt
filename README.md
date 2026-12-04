# <img src="static/klipt-icon.svg" alt="" width="36" height="36" align="absmiddle" />&nbsp; Klipt

Klipt is a fast, lightweight Windows app for trimming game recordings. Lossless
Trim copies video and audio without re-encoding. Klipt uses the system webview
and renders only a small part of the clip library at a time to keep resource
use down while you browse and preview clips.

For a different size or format, use Compress, Crop, GIF/WebP, or Audio only.

![Klipt previewing an Elden Ring clip](docs/media/klipt-trim.gif)

## Features

### Export modes
- **Trim (lossless)** – stream-copy the selected Region, no re-encode.
- **Compress** – re-encode to a target **file size** (MB, two-pass) or a **quality
  preset** (480p / 720p / 1080p / source). NVENC GPU encode with libx264 fallback,
  and a live progress bar streamed from FFmpeg.
- **Crop** – drag a rectangle over the preview to keep just that area of the frame
  (re-encodes via the Compress path; crop is applied before scaling).
- **GIF / WebP** – animated export of the Region: palette-optimised GIF or
  true-colour animated WebP, with configurable fps and width.
- **Audio only** – extract the Region's audio as **M4A** (AAC stream-copy, lossless
  and instant for ShadowPlay sources) or **MP3** (re-encoded via libmp3lame).
- Keep-or-drop the audio track on any video export.

### Timeline & playback
- **Drag across the timeline to select** the Region; in / out handles for fine-tuning;
  slide the whole Region without resizing it; `A` resets to the whole clip.
- Reopening a clip in the same session restores its last Region.
- Loop playback, scoped to the Region or the whole clip.
- Frame-stepping with a frame readout.
- Audio **waveform** overlay and a **filmstrip** you can hover-scrub for precise cuts.
- Scroll over the preview to adjust playback volume without changing exported audio.

### Library
- Recent-clips grid from your watched folder, virtualised so it stays fast on large
  libraries.
- **Search**, **sort** by date / name / size (with direction toggle), and filter by
  **game** and by **date** range.
- Card hover-preview scrubbing.
- Right-click a card to **Reveal in folder**, **Rename**, or **Delete**.
- Delete moves the original to the Recycle Bin with a one-click **Undo** to restore it.

### Settings & quality-of-life
- Configurable output location, naming template (`{name}` and `{action}`) and theme accent.
- Remembers your last export settings across sessions.
- Keyboard shortcuts in the editor:
  - `Enter` export · `Esc` back · `Space` play/pause
  - `I` / `O` set in / out · `A` select whole clip · `J` / `K` / `L` shuttle rewind / pause / forward
  - `←` `→` (or `,` `.`) step one frame

## Project references

- [Glossary](CONTEXT.md) and [working with domain terms](docs/agents/domain.md)
- [Architecture decisions](docs/adr/)
- [Issue workflow](docs/agents/issue-tracker.md) and [triage labels](docs/agents/triage-labels.md)

## Develop

Prerequisites: **Node**, **Rust** (`stable-x86_64-pc-windows-msvc`) + **VS C++ Build
Tools**, and **LLVM** (for `libclang`, used by bindgen to bind the in-process libav
decode path – install with `winget install LLVM.LLVM`; the default `C:\Program
Files\LLVM` is picked up automatically). FFmpeg is NOT required on PATH – the scripts
below download the pinned builds automatically.

```sh
npm install
powershell -ExecutionPolicy Bypass -File scripts/fetch-ffmpeg.ps1   # pinned slim GPL ffmpeg.exe sidecar (~97 MB)
powershell -ExecutionPolicy Bypass -File scripts/fetch-libav.ps1    # pinned LGPL shared libav* for the filmstrip (~90 MB)
npm run tauri dev
```

On Linux, use the shell counterparts (plus the usual Tauri v2 system packages –
webkit2gtk 4.1, gtk3, etc. – and `clang`/`libclang` for bindgen; export
`LIBCLANG_PATH="$(llvm-config --libdir)"` before building):

```sh
npm install
bash scripts/fetch-ffmpeg.sh   # pinned static GPL ffmpeg sidecar (BtbN linux64)
bash scripts/fetch-libav.sh    # pinned LGPL shared libav* for the filmstrip
npm run tauri dev
```

The staging scripts verify both FFmpeg downloads before installing them. No
system FFmpeg install is needed.

## Build

```sh
npm run tauri build
```

## Releasing

Run `npm run set-version -- <version>` before tagging. A matching `v<version>`
tag triggers a Windows installer build and creates a **draft**. Review the
installers on the [Releases page](https://github.com/uoRetr0/klipt/releases)
before publishing.
