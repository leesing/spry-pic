# SpryPic

> Local batch image compression & watermarking for Windows — native performance, no bloat.

[![License: MIT](https://img.shields.io/badge/license-MIT-3b82f6.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-lightgrey.svg)](#download)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![No telemetry](https://img.shields.io/badge/no%20network-no%20upload-22c55e.svg)](#privacy)

[中文 README](README.md)

A Windows app for batch image compression and watermarking, built with **Rust + egui/eframe** and pure native GPU rendering — no Electron, no WebView2, no .NET. It never touches the network and runs from a single exe.

## Size · footprint · performance

| | |
|---|---|
| Size | Installer ≈ **5.5 MB**; portable single exe **11 MB** — no runtime to install |
| Dependencies | No Electron / WebView2 / .NET; one Rust-built exe |
| Memory | ≈ **80 MB** private working set at idle (measured here, including the OpenGL driver and system fonts) |
| Rendering | Native GPU drawing via egui + OpenGL, instant start; virtualized queue, thumbnails and previews decoded in the background |
| Encoders | All real encoders: JPEG via mozjpeg-rs (progressive + trellis, 30–55% smaller than libjpeg baseline at equal quality), WebP via libwebp, PNG via oxipng + libdeflate, lossy PNG via median-cut palette quantization |
| Batch | Parallel worker pool (4 threads by default, 1–16 tunable), per-image progress and savings |
| Text | DirectWrite glyph rasterization for crisp small Chinese text; light/dark follows Windows, accent color and UI font selectable |

| Light | Dark |
|---|---|
| ![](docs/screenshot-light.png) | ![](docs/screenshot-dark.png) |

## Recent highlights

### 1.3.0 (current)

- **Bilingual UI (Simplified Chinese / English)**: every label, error message, dialog, preset and toast goes through one dictionary (`src/i18n.rs` + `src/i18n_en.tsv`). Follows the system language by default; switchable under Settings → Language, applied instantly and persisted; fixed-width English controls tuned separately.
- **Watermarks no longer inflate files**: “watermark only” no longer re-encodes at maximum quality; compress + watermark steps quality down (floor 70) to stay within the original size, and says so honestly in the result note if it still cannot fit.
- **GIF & folder-cap notices**: GIFs that only export their first frame are flagged when added and when processing starts; folders over 500 images or 4 levels deep report exactly what was skipped; dropped folders expand recursively.
- **Fixes**: the two “Follow system” segmented controls (appearance and language) no longer interfere; settings scrollbar stays inside the dialog; About dialog no longer clips its last rows; English “Reset to defaults” button and caption no longer overflow.

### 1.2.0

- **UI rebuilt to the design spec**: equal-width side panels (24%, 300–400 px); five collapsible cards on the right (Compress / Resize / Watermark / Output / Other) with 0.18 s transitions and SVG source icons; redesigned bottom bar (Original / Output / Saved, progress with ETA, four-state primary button: Start → Pause → Resume → Re-run); queue status icons, sort/filter popover, preview toolbar with zoom, DirectWrite text rasterization.
- Closing while processing pauses and asks first; “Saved” counts finished items only; resize switch moved to the card header.

### 1.0.0

- **Watermarking**: text or image watermark, 9-grid placement, opacity, rotation, tiling/spacing, margins, colors; `{name}` `{date}` placeholders for text; “watermark only, no compression” with live preview.
- **Complete batch pipeline**: quality or target-size compression, output format (keep / JPEG / PNG / WebP), resize, EXIF carry-over, file-name templates, output folder and conflict policy, presets, pause/resume, crash-safe session, write preflight.

## Feature overview

- **Two compression modes**: by quality (0–100, 100 = lossless) or target size (KB); quick quality chips 45 / 68 / 78 / 90 / 100
- **Output formats**: keep original / JPEG / PNG / WebP, each with a one-line usage note
- **Before/after compare**: drag the divider between original and result, with real sizes, saved ratio and elapsed time
- **Resize**: percent / long edge / fixed width or height / custom W×H, with lock aspect ratio and no-upscale
- **EXIF carry-over**: orientation normalized, dimensions rewritten, camera / lens / date / GPS preserved
- **No size inflation where possible**: same-format re-encodes fall back to original bytes; watermarked output steps quality down (cross-format guard still being extended, see `docs/BUG_1.3_size_guard_cross_format.md`)
- **File-name templates**: `{name} {suffix} {index} {date} {width} {height} {foldername}` with safe sanitizing
- **Settings + presets**: parameters persist; built-in presets plus your own
- **Pause / resume / safe close**: primary button becomes Pause; Space toggles start/pause/resume; closing mid-run asks first; queue saved to `session.txt` for crash recovery
- **Write preflight**: read-only or Controlled Folder Access blocked output folders are caught before starting, with one-click “Use app folder”

## Download

| Form | File | Notes |
|---|---|---|
| Installer | `SpryPic-Setup-1.3.0.exe` | Inno Setup package, installs to `Program Files\SpryPic` (or per-user without admin), Start menu entry, optional desktop shortcut, clean upgrade/uninstall |
| Portable | `SpryPic.exe` | Single file; config lives next to the exe |

Current version: **1.3.0**. Downloads: [Releases](https://github.com/leesing/spry-pic/releases) (installer and portable attached).

**SHA-256 (1.3.0)**

`
SpryPic-Setup-1.3.0.exe  80756E4773EA23B87F754A5040404CD2A2627C7F2041F9615154EFDD04B8C635
SpryPic.exe              01F929849CE4BA6C29664368F04786AED26173A7154F96A167B54F2C28F0B51F
`

**Requirements**: Windows 10 / 11 (x64). No .NET, no WebView2.

## Quick start

1. Drop images or a whole folder into the window (or use **Add images / Add folder**)
2. Pick compression level, output format and save location on the right
3. Click **Start compress**, then **Open output folder** when done

Command line (batch / scripting):

```bash
SpryPic.exe <images or folders>...              # import and wait
SpryPic.exe --auto <images or folders>...       # import and start right away
SpryPic.exe --resize-width 1200 --auto ...      # uniform width 1200
SpryPic.exe --resize-long-edge 1920 ...         # long edge 1920
SpryPic.exe --out D:/export --auto ...          # explicit output folder
```

## Build

```bash
cargo run --release                      # run
powershell -File installer\build.ps1     # build the installer (dist\installer\)
```

Requires Rust stable with the MSVC toolchain; packaging needs Inno Setup 6 (located automatically).

## Privacy

No network requests, no telemetry, no update checks. All file reads and writes happen locally.

## Sponsor

If this tool saves you time, you can buy me a coffee. Early sponsorships go entirely toward LLM tokens — much of the polish in this project was ground out token by token.

<p align="center">
  <img src="docs/sponsor-alipay.jpg" width="340" alt="Alipay sponsor QR code">
</p>

<p align="center">Scan with Alipay · 冷月(**星)</p>

## License

MIT — see [LICENSE](LICENSE).
