# SpryPic

> Fast local batch image compression and watermarking for Windows — native, small, no uploads.

[![License: MIT](https://img.shields.io/badge/license-MIT-3b82f6.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-lightgrey.svg)](#build)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Chinese README: [README.md](README.md)

SpryPic is a desktop batch image compressor and watermarker for Windows, written in **Rust with native CPUI widgets
(pure CPU rendering)** — no Electron, WebView2 or .NET. Fully offline: no network access, no telemetry. One green exe.

> **2.1.0** builds on the 2.0.0 CPUI native interface (pure CPU rendering, replaced 1.x egui/OpenGL) with a true 1:1 detail
> preview layer, ICC colour management, AVIF polish and PNG effort levels. The 1.x egui edition stays available at tag `v1.3.0`.

## Highlights

- **Sizes**: installer ≈ 6.8 MB; portable exe ≈ 17.5 MB.
- **Rendering**: CPUI 0.4.3 software rendering (Windows GDI presentation); no GPU driver dependency.
- **Encoders**: real encoders for every format — mozjpeg-rs (progressive + trellis + 2-pass Huffman) for JPEG,
  libwebp (`method=5`, sharp YUV, lossless alpha) for WebP, oxipng preset 3 with invisible-RGB cleanup for lossless PNG,
  median-cut palette quantization (quantette) for lossy PNG, coefficient-level lossless JPEG recompression via mozjpeg
  transcode, and AVIF via `ravif` (pure-Rust rav1e, speed 10).
- **Parallel batch**: worker pool (default 4 threads, 1–16), per-item progress and savings.
- **Preview**: dual-layer before/after view with a draggable round handle, wheel zoom, pan; DCT-scaled JPEG previews with an LRU cache, true 1:1 detail layer on demand and ICC-managed colours (2.1.0).
- **Live watermark preview**: right-side layer recomputed in the background as you edit watermark settings.
- **Queue**: compact two-line rows (name + path), smooth scrolling with auto-follow that yields to manual scroll, animated status icons,
  per-line tooltips, thumbnails decoded by magic bytes (mislabelled `.png` JPEGs still get thumbnails).
- **Dark mode**: readable corner badges, visible slider tracks, black switch knobs in both states, automatic accent lifting/darkening for contrast.
- **i18n**: Simplified Chinese, Traditional Chinese and English.
- **Themes**: light/dark follow the system; accent color and UI font are configurable.

## What's new in 2.1.0

- **True 1:1 preview + ICC**: zoom is relative to original pixels (100% = 1 image pixel per physical screen pixel; click the percentage or press `1` / `0` to toggle 1:1 and fit). A full-resolution detail layer loads on demand past the 1600 px base preview (≤36 MP in full; larger JPEGs capped near 4096 px with a note) for the original, result and live watermark preview. Embedded ICC profiles are converted to sRGB via `moxcms`.
- **AVIF polish**: ICC profile written as `colr(prof)` (read back exactly by Pillow/libavif); target-size search now uses 6 probes like JPEG/WebP; pausing during an AVIF encode explains that the current image finishes first.
- **PNG effort levels** (Other → PNG effort, CLI `--png-effort 0|1|2`): Fast (oxipng preset 1) / Standard (preset 3) / Max (preset 5), always pixel-lossless. On a 1320×820 UI screenshot PNG: Fast 214.6 KB / 0.5 s, Standard 203.4 KB / 1.4 s, Max 196.8 KB / 10.2 s (source 258.6 KB).
- **UI polish**: comparison handle pinned to the preview's vertical centre with divider/badges anchored to the visible picture; smaller helper text and bolder card sub-headings; switch tracks aligned with slider ends; custom width/height on two rows with a responsive top bar for narrow windows; locked aspect ratio links width/height using the selected image; primary button returns to the initial label when the checked set switches to new pending images.

## Compression upgrades in 2.0.0

- Target-size search no longer collapses to very low quality when the budget hugs the next quality step.
- WebP tuning via `WebPConfig`: `method=5`, `use_sharp_yuv`, `alpha_quality=100` (about −40% size at q65 on the benchmark sample).
- Lossless PNG now uses `oxipng` preset 3 plus `optimize_alpha` (4–6%+ smaller on real PNGs, up to ~14% on stamps with transparent backgrounds).
- ICC profiles are passed through for JPEG (APP2), PNG (iCCP) and WebP (ICCP), even across format changes and with EXIF stripped.
- Size guard extended: high-quality JPEG falls back from 4:4:4 to 4:2:0 when that is smaller; cross-format conversions (e.g. JPEG→WebP)
  also fall back in quality so the output never grows, and lossless PNG output larger than the source is labelled in the result note.

## Features

- Quality mode (0–100, 100 = lossless) and target-size mode (KB), with quick presets.
- Output format: keep / JPEG / PNG / WebP / AVIF.
- Resize: percent / long edge / exact box / custom width & height, lock aspect ratio, never upscale.
- Watermark: text or image, 9-grid placement, opacity, rotation, tiling & spacing, margin, color, `{name}` / `{date}` tokens, system font picker, watermark-only mode.
- EXIF (orientation reset, dimensions rewritten) and ICC pass-through.
- Anti-inflation guard for same-format, watermarked, resized and cross-format outputs.
- Filename templates, presets, pause/resume, session restore, output-directory write self-check, single instance, drag & drop.

## Encoding & performance upgrades in 2.0.0

- Real format is detected by magic bytes across encoding too: a 4K ".png" that is actually JPEG drops from 20.1s to 1.0s and gets a `.jpg` output.
- Thumbnails use downscaled decoding: JPEG DCT scaling, streaming PNG sampling, direct BMP row reads and scaled WebP decoding.
- Pausing/stopping aborts in-flight work immediately (cooperative cancel), workers sleep on a condvar (idle CPU ≈ 0) and the working set is trimmed.
  Changing settings/concurrency while paused rewrites pending jobs and resizes the pool; remaining items finish with the new settings.
- JPEG coefficient-level lossless recompression (Other → JPEG lossless / `--jpeg-lossless`): 3.6–9.8% smaller on real JPEGs, pixels byte-identical.
- AVIF output via `ravif` with preview decoding via `avif-decode`.

## Build

Requires Rust stable, MSVC C toolchain (`mozjpeg-sys`) and **NASM** on PATH for `rav1d` assembly.
```bash
cargo build --release      # -> target/release/SpryPic.exe
cargo test --release

# installer (Inno Setup 6; optional signing env vars documented in installer/build.ps1)
powershell -ExecutionPolicy Bypass -File installer\build.ps1
```

## Acknowledgements

SpryPic stands on the shoulders of excellent open-source projects (all third-party code and assets remain under their own licenses):

- **UI**: [CPUI](https://github.com/DEEIX-AI/cpui) (all UI since 2.0, pure CPU rendering), [egui](https://github.com/emilk/egui) (1.x UI, kept at tag `v1.3.0`)
- **Encoders / image processing**:
  - [mozjpeg](https://github.com/mozilla/mozjpeg), [mozjpeg-rs](https://github.com/imazen/mozjpeg-rs), [mozjpeg-sys](https://github.com/kornelski/mozjpeg-sys): lossy JPEG encoding and coefficient-level lossless recompression
  - [libwebp](https://chromium.googlesource.com/webm/libwebp) via [libwebp-sys2](https://github.com/qnighy/libwebp-sys2-rs): WebP encode / decode
  - [oxipng](https://github.com/oxipng/oxipng), [libdeflate](https://github.com/ebiggers/libdeflate): lossless PNG optimisation
  - [rav1e](https://github.com/xiph/rav1e) via [ravif](https://github.com/kornelski/cavif-rs), and [rav1d](https://github.com/memorysafety/rav1d) via [avif-decode](https://github.com/kornelski/avif-decode): AVIF encode / decode
  - [image-rs/image](https://github.com/image-rs/image), [zune-image](https://github.com/etemesi254/zune-image) (zune-jpeg), [png](https://github.com/image-rs/image-png): generic decoding and DCT-scaled JPEG decode
  - [quantette](https://github.com/IanManske/quantette), [palette](https://github.com/Ogeon/palette): lossy PNG palette quantization
- **Algorithm reference**: [Caesium / libcaesium](https://github.com/Lymphatus/libcaesium) (Apache-2.0) — benchmark and source of ideas for JPEG lossless recompression, ICC pass-through, PNG palette quantization and the anti-inflation guard. Our implementation is independent and copies none of its code; see `docs/CAESIUM_RESEARCH.md`.
- **Fonts & icons**: see `assets/`; copyrights belong to their respective authors.

## Sponsor

If SpryPic saves you time, you can buy me a coffee. Early donations go entirely toward LLM tokens — much of the polish in this project was ground out token by token with DeepSeek.

<p align="center">
  <img src="docs/sponsor-alipay.jpg" width="340" alt="Alipay sponsor QR code">
</p>

<p align="center">Scan with Alipay · 冷月(**星)</p>

## License

MIT — see [LICENSE](LICENSE).
