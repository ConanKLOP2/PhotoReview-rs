# ADR: intentional differences from the security hardening of 2026-12-03

Date: 2026-12-03

Status: Accepted (standing instruction; recorded in `docs/PROPOSED-DECISIONS.md` rows `P-467`, `P-483`, `P-486`; no separate owner confirmation yet). The owner may reverse any item with a follow-up PR.

Why one file: all items answer findings of one review, SECURITY-REVIEW-2026-12-03, and each makes the Rust app behave differently from C#. AGENTS.md rule: an intentional behaviour difference needs an ADR and a `Different` row in `docs/PARITY.md`. No config, journal, session or pipe format changes.

## SH-1 DLL search and the Explorer launch (#780)

- PARITY row: `X-sec-dll-search`.
- Context: C# loads `mfplat.dll` without a search-path attribute, starts `explorer.exe` by bare name and sets no DLL directory.
- Decision: `mfplat.dll` is loaded with `LOAD_LIBRARY_SEARCH_SYSTEM32`; both Explorer launch sites use the full path under `%SystemRoot%` / `%windir%` (absolute values only, else `C:\Windows`); `main_entry` first calls `SetDllDirectoryW("")`.
- Consequence: a DLL in the current directory (often the photo folder) is no longer found by bare name. `SetDefaultDllDirectories` was not used because it would also drop `PATH`; SH-7 covers static imports.

## SH-2 Consent before a risky import (#782)

- PARITY row: `X-sec-import-consent`.
- Context: C# applies an imported settings or actions file without asking.
- Decision: a Yes/No question (default No) lists external editors whose path or arguments are new or changed, and new Move / Copy destinations or remembered "Move to" / "Copy to" folders on a network location. "No" cancels the whole import. A drive-letter device path with `..` segments, and any other non-drive device path, counts as a network location. `SettingsPresenter::import_settings_from`, which cannot ask, refuses such a file. Texts come from a Rust-side EN/VI table.
- Consequence: one extra step for files with such entries. The test is textual: a mapped network drive or a junction to a share is not recognised.
- Also applied to the first-run import of the C# `config.json` (P-490): see [R0002](R0002-coexistence-with-csharp-app.md).

## SH-3 Recovery retry repeats the reparse-point check (#782)

- PARITY row: `X-sec-recovery-retry-reparse`.
- Context: C# `RecoveryRetryService` creates the folder and moves or copies without repeating the containment check.
- Decision: when the journaled destination folder is textually inside the source folder, retry (single and group) runs `validate_no_escape_via_reparse_point` and fails with `DestinationOutsideSource` if it resolves outside.
- Consequence: an absolute destination typed by the user that lies textually inside the photo folder but resolves outside through a junction is also refused on retry.

## SH-4 TurboJPEG coefficient memory admission (#783)

- PARITY row: `X-sec-turbojpeg-coefficient-admission`. Item (3) of `P-467`, TurboJPEG path only (WIC: see SH-8).
- Context: C# counts only the scaled output; libjpeg-turbo keeps full-size coefficient buffers for progressive and multi-scan JPEGs.
- Decision: an estimate from the frame header's sampling factors is added to the admission; refusal is the non-fallbackable `MemoryAdmission`. Single-scan files take the old path.
- Consequence: under memory pressure Rust refuses a photo that C# would try to decode.

## SH-5 RAW embedded thumbnail admission (#783)

- PARITY row: `X-sec-raw-thumbnail-admission`.
- Context: the C# thumbnail path has no memory check.
- Decision: 96 MiB (three times the largest accepted thumbnail) of headroom is required between `libraw_open_wfile` and `libraw_unpack_thumb`.
- Consequence: a refusal under memory pressure; a floor, because LibRaw's C API does not report the declared size before unpacking. LibRaw stays in process (`media-2`). The gate watchdog is SH-6.

## Not differences

- Forward pipe `FILE_FLAG_FIRST_PIPE_INSTANCE` (#781, `P-485`): matches C#; a local .NET 10 probe showed `NamedPipeServerStreamAcl.Create` already refuses an existing pipe, so the review's "same as C#" mark for `ipc-net-1` was inaccurate.
- CI audit and release job split (#779, `P-484`): workflows only.

## SH-6 RAW full-decode gate: waiters give up on a hung holder

- PARITY row: `X-sec-raw-gate-watchdog`. Item `media-3` of the review.
- Context: C# `FullDecodeGate.cs` has no time limit: a LibRaw call that never returns keeps the only slot until restart. A hung native call cannot be killed safely.
- Decision: when the holder has held the slot for more than 300 s (monotonic clock), a queued waiter, and every later one, gets the existing `Busy` error with the preload-queue text, and one warning per holder is logged. The holder is not touched; at or below the limit nothing changes.
- Consequence: a viewer decode, which C# never refuses, can now fail with `Busy`. A real decode longer than 300 s makes waiters give up while it still completes. Suspended time may count. The hung thread and its memory stay until restart; SH-9 covers the zoom gate.

## SH-7 Static imports from System32 only

- PARITY row: `X-sec-dependent-load-flag`. Completes SH-1 for static imports (`unsafe-supply-2`, `P-483`).
- Context: a release build imported DLLs that are not KnownDLLs (`version.dll`, `winhttp.dll`, `uxtheme.dll`, `d2d1.dll`, `VCRUNTIME140.dll`), which the loader searched for in the application folder first. C# sets no restriction.
- Decision: `pr-shell/build.rs` links `PhotoReviewRs.exe` (every profile, MSVC) with `/DEPENDENTLOADFLAG:0x800`. The bare-name run-time loads of `dwmapi.dll`, `shlwapi.dll`, `user32.dll` and `comctl32.dll` use `LoadLibraryExW` with the same flag (the `comctl32` v6 activation context still applies). `libraw.dll` and `turbojpeg.dll` are loaded by absolute path. `tests/exe_dll_imports.rs` fails on a missing flag, an unreviewed static import or a delay load; the release workflow runs it on the shipped exe.
- Consequence: a system DLL or `vcruntime140.dll` beside the exe is no longer used; the Visual C++ runtime must be in System32 (the zip ships none).
- Not covered: dependencies of `libraw.dll` (`MSVCP140.dll`, `VCRUNTIME140_1.dll`) and run-time loads by other modules (codecs, shell extensions) still search the application folder. Windows older than 10 1607 ignores the flag.

## SH-8 WIC coefficient memory admission

- PARITY row: `X-sec-wic-coefficient-admission`. Completes `media-1` for the default WicDirect path (supersedes "The WIC path is unchanged" of SH-4).
- Context: C# `WicDirectDecoder` counts only the output bitmap. Measured through WIC (12000x8400 flat JPEG, decode width 1500): peak commit grew about 9 MB for baseline, 586 MB for progressive 4:4:4, 297 MB for progressive 4:2:0, 586 MB for sequential multi-scan 4:4:4; 20000x20000 progressive 4:2:0 grew 1158 MB. WIC keeps full-size coefficients, also for a scaled decode.
- Decision: the SH-4 estimate moved to `pr_imaging::jpeg_coefficients` and is shared. `WicDirectDecoder` walks the JPEG headers and, after the C# output guard and before any pixel is read, requires coefficients + 2 x output to fit when the two together reach 128 MiB; refusal is the non-fallbackable `MemoryAdmission`. The walk skips non-marker bytes as libjpeg does, for TurboJPEG too. Only the walk through the WicDirect source reader is limited, to 64 MiB; reaching the limit before the first scan header admits the decode as a progressive 4:4:4 frame of the size WIC reports.
- Consequence: under memory pressure Rust refuses a progressive or multi-scan photo that C# would try; baseline JPEG and other formats are admitted as before. A file with more than 64 MiB before its first scan header is refused when the assumed buffers do not fit, even if baseline.
- Not covered: a four-component progressive frame behind the limit is under-estimated; concurrent decodes are admitted one by one (as C#); the embedded thumbnail (4 MP) and the app's cache files are unchanged.

## SH-9 Original (zoom) decode gate: waiters give up on a hung holder

- PARITY row: `X-sec-original-gate-watchdog`. Item `media-3` of the review; supersedes the last "Not covered" sentence of SH-6.
- Context: C# `PreviewImageService.DecodeOriginalAsync` waits on `_originalDecodeGate` (one token) with only the caller's cancellation; a hung original decode blocks every later zoom decode until restart. The Rust port did the same.
- Decision: when the holder has held the slot for more than 300 s (monotonic clock, injectable for tests), a waiting request, and every later one that finds it still held, fails with the existing `Busy` decode error, one warning per holder logged. The holder is not touched; a cancelled request still ends as cancelled; a RAM-cache hit never reaches the gate; the two viewer slots are unchanged.
- Consequence: the zoom keeps the preview, as after any failed original decode (no retry for that navigation). A real decode longer than 300 s makes waiters give up while it completes; time queued in the RAW full-decode gate counts. The hung thread and slot stay until restart; hung preview decodes on the viewer slots have no limit.
