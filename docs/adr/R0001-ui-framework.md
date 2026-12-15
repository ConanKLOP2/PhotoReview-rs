# R0001: UI framework

**Status:** Proposed, direction chosen (P-06: Win32 + Direct2D/DirectWrite through `windows-rs`). The Phase 0 spike shows the architecture is fast enough; one gate is still open (windowed p95, see Decision). egui and Slint were not spiked: P-06 replaced them after C# moved to Win32 + Direct2D (C# ADR 0010).

## Context

C# uses WPF (C# ADR 0002). The top priority is photo-switching and rendering speed; the UI also has ~10 windows (Main, Settings, Recovery, ActionProfiles, BatchReview, ClickZoomCustomDialog, Diagnostics, Benchmark, ...), Vietnamese text input, keyboard-first navigation, zoom in source pixels (C# ADR 0008), side-by-side Compare and fullscreen.

## Candidates

| Option | For | Against |
|---|---|---|
| **eframe/egui + wgpu** (favoured) | Image = GPU texture, cheap zoom/pan/compare; dialogs are fast to build; one process, no webview | Non-native look; immediate mode redraws need care to stay idle; accessibility via AccessKit is limited |
| Slint | Declarative, native-looking, good tooling | Custom zoom/pan canvas harder; less control over texture upload path |
| Tauri / webview | Familiar web UI | Pixel path through webview works against the speed priority; rejected unless spikes surprise |
| windows-rs + WinUI/Win32 | Fully native | Very slow to build ~10 windows; rejected for a fast port |

## Spike protocol (same for each candidate, ~1 day each)

1. Open a large JPEG folder (fixture paths in `work/diag/fixtures.local.json` of the C# repo), arrow-key switching with a 1-ahead/1-behind preload, Fit + source-pixel zoom with wheel and drag pan.
2. Measure switch time p50/p95 and first frame with the same profile as `PhotoReview.Benchmark.Cli`, same machine, fixture and viewport. Record idle CPU.
3. Check Vietnamese input (Unikey/Windows IME) in a text box, DPI scaling at 150%, and fullscreen on a second monitor.

## Decision

**Direction: Win32 window + Direct2D/DirectWrite via `windows-rs` (P-06). Status stays Proposed until the windowed p95 gate below is re-measured on an attended machine.**

### What the spike is

`cargo run -p pr-app --release --features ui-spike --bin r0001-spike -- <folder> [--measure N] [--interval-ms MS] [--size WxH] [--full]` (`crates/pr-shell/src/spike`, window host `crates/pr-platform-win/src/spike_ui.rs`; both behind the `ui-spike` feature; all spike `unsafe` is in `spike_ui.rs`, each block has `// SAFETY:`).
It decodes with the production `WicDirectDecoder` into `PixelBuffer`, switches with Left/Right (1-ahead/1-behind preload on 2 workers), Fit + source-pixel zoom (wheel, nearest above 100%), drag pan, `F` fit, `1` 100%, and draws through Direct3D 11 + DXGI flip swap chain + Direct2D (legacy `ID2D1HwndRenderTarget` with `PHOTOREVIEW_RS_SPIKE_BACKEND=hwnd`) with DirectWrite text. A blocking `GetMessageW` loop repaints only after `InvalidateRect`. `--measure N` drives N switches and prints p50/p95. `--generate <dir> <count> [WxH]` writes synthetic JPEGs through WIC. Fit uses a viewport-sized preview; full resolution is decoded on the first zoom (`--full` decodes everything at full size).

### Measured (2026-10-18)

Core i7-9750H, 32 GB, Windows 11, Intel UHD 630 + RTX 2080 Max-Q, release build, client 1600x900, 40 JPEGs of 6000x4000 (24 MP), 100 cyclic switches. "switch" = key handler start to `EndDraw` + `Present` returned.

| Measurement | Result |
|---|---|
| Switch, preloaded (250 ms between keys, 100% hit), windowed | p50 5.3 ms; p95 416..512 ms over 3 runs because 9..29% of frames stall about 510 ms inside `EndDraw` (not in `Present`) |
| Same, Direct2D target bitmap without swap chain (`BACKEND=offscreen`) | p50 0.47 ms, p95 0.66 ms |
| Same, WARP software adapter | p50 about 0.7 ms |
| Same, NVIDIA adapter (Optimus) | p50 0.9 ms, stalls of about 300 ms in about 20% of frames |
| Held key (40 ms between keys) | hit rate 26..29%; a miss costs p50 150 ms, which is the decode (p50 115 ms, p95 165 ms per 24 MP image, 2 workers) |
| Preview bitmap upload | p50 0.6 ms |
| `--full` (24 MP bitmap drawn scaled to fit) | p50 77 ms per frame on the UHD 630: use a viewport-sized preview for Fit |
| First zoom (full-resolution decode + upload, synchronous) | 380..490 ms; later zoom/pan frames p50 0.1..1.7 ms |
| First frame (process start to first image drawn) | 180..240 ms |
| Idle CPU (3 s) | 0.000 s CPU (under 0.5% of a core) |
| Repo fixtures (`wic-direct`, `turbojpeg`; tiny images) | switch p50 1.6..1.7 ms, same stall pattern |

Reference: C# S3 F1 final p95 is 8.5 ms with 98.6% hit rate (C# ADR 0002); other fixtures and a WPF harness, so indicative only. GPU completion is not measured.

### Reading

- UI cost is not the bottleneck: draw + submit is below 1 ms, idle CPU is zero, zoom/pan frames are a few ms. A held key is limited by decode throughput (as in C#).
- The windowed p95 is not under 8.5 ms because of the 300..510 ms `EndDraw` stalls. They vanish offscreen and with WARP and appear with the HWND target, the flip swap chain, both GPUs and activated or not windows, so the cause is in the present/compositor path of this unattended laptop, not the drawing code (not isolated further).
- The numbers support the direction, not yet the status. Re-measure on an attended machine with the display on and the window in front: `r0001-spike <24 MP folder> --measure 100 --interval-ms 250` (also with `PHOTOREVIEW_RS_SPIKE_ADAPTER=0|1|warp`). If p95 stays above 10 ms, next steps are a waitable swap chain (`DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`) and a DirectComposition visual. Set Status to Accepted once the windowed p95 is under 8.5 ms.

### Not tested

Vietnamese IME input in a text box, DPI scaling at 150%, fullscreen on a second monitor, Compare side by side, the ~10 secondary windows, text box and menu controls (native look needs Win32 controls or custom drawing; the main unmeasured risk), RAW/HEIC, cold-cache disk reads, GPU memory per full-resolution bitmap, egui and Slint.

### Consequences

- Wave 8 contracts are written for Win32 + Direct2D/DirectWrite in `pr-app`, with all `unsafe` in `pr-platform-win` (`spike_ui.rs` is a starting point, not production code).
- The Fit path draws a viewport-sized preview and decodes full resolution only on zoom; upload the next bitmap while idle.
- The feature-gated spike is deleted when the real viewer replaces it.
