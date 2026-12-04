# ADR: intentional differences from the security hardening of 2026-12-03

Date: 2026-12-03

Status: Accepted (standing instruction; recorded in `docs/PROPOSED-DECISIONS.md` rows `P-467`, `P-483`, `P-486`; no separate owner confirmation yet). The owner may reverse any item with a follow-up PR.

Why one file: all items answer findings of one review, [SECURITY-REVIEW-2026-12-03](../reviews/SECURITY-REVIEW-2026-12-03.md), and each makes the Rust app behave differently from C#. AGENTS.md rule: an intentional behaviour difference needs an ADR and a `Different` row in `docs/PARITY.md`. No config, journal, session or pipe format changes.

## SH-1 DLL search and the Explorer launch (#780)

- PARITY row: `X-sec-dll-search`.
- Context: C# loads `mfplat.dll` without a search-path attribute, starts `explorer.exe` by bare name (shell execute) and sets no DLL directory.
- Decision: `mfplat.dll` is loaded with `LOAD_LIBRARY_SEARCH_SYSTEM32`; both Explorer launch sites use the full path under `%SystemRoot%` / `%windir%` (absolute values only, else `C:\Windows`) with the same argument string; `main_entry` first calls `SetDllDirectoryW("")`.
- Consequence: a DLL in the current directory (often the photo folder) is no longer found by bare name, also for in-process codecs and shell extensions.
- Not covered: the application folder is still searched first (static imports; `/DEPENDENTLOADFLAG:0x800` not set). `SetDefaultDllDirectories` was not used because it would also drop `PATH`. Other bare-name system DLL loads are unchanged.

## SH-2 Consent before a risky import (#782)

- PARITY row: `X-sec-import-consent`.
- Context: C# applies an imported settings or actions file without asking.
- Decision: a Yes/No question (default No) lists external editors whose path or arguments are new or changed, and new Move / Copy destinations or remembered "Move to" / "Copy to" folders on a network location. "No" cancels the whole import. The settings file is read once. A drive-letter device path with `..` segments, and any other non-drive device path, counts as a network location. `SettingsPresenter::import_settings_from`, which cannot ask, refuses such a file. Texts come from a Rust-side EN/VI table; no catalog key was added.
- Consequence: one extra step for files that carry such entries; others import as before.
- Not covered: the test is textual, so a mapped network drive or a junction to a share is not recognised.
- Also applied to the first-run import of the C# `config.json` (P-490): see [R0002](R0002-coexistence-with-csharp-app.md).

## SH-3 Recovery retry repeats the reparse-point check (#782)

- PARITY row: `X-sec-recovery-retry-reparse`.
- Context: C# `RecoveryRetryService` creates the folder and moves or copies without repeating the containment check.
- Decision: when the journaled destination folder is textually inside the source folder, retry (single and group) runs `validate_no_escape_via_reparse_point` and fails with `DestinationOutsideSource` if it resolves outside.
- Consequence: the journal stores only the joined path, so an absolute destination typed by the user that lies textually inside the photo folder but resolves outside through a junction is also refused on retry.

## SH-4 TurboJPEG coefficient memory admission (#783)

- PARITY row: `X-sec-turbojpeg-coefficient-admission`. This is item (3) of `P-467`, for the TurboJPEG path only.
- Context: C# counts only the scaled output. libjpeg-turbo keeps full-size coefficient buffers for progressive and multi-scan JPEGs.
- Decision: an estimate from the frame header's sampling factors is added to the admission; refusal is the non-fallbackable `MemoryAdmission`. Single-scan files take the old path.
- Consequence: under memory pressure Rust refuses a photo that C# would try to decode. The WIC path is unchanged.

## SH-5 RAW embedded thumbnail admission (#783)

- PARITY row: `X-sec-raw-thumbnail-admission`.
- Context: the C# thumbnail path has no memory check.
- Decision: 96 MiB (three times the largest accepted thumbnail) of headroom is required between `libraw_open_wfile` and `libraw_unpack_thumb`.
- Consequence: a refusal under memory pressure. It is a floor, not the file's declared size, which LibRaw's C API does not report before unpacking.
- Not covered: LibRaw stays in process (`media-2`); `FullDecodeGate` has no watchdog.

## Not differences

- Forward pipe `FILE_FLAG_FIRST_PIPE_INSTANCE` (#781, `P-485`): this matches C#. According to a local .NET 10 probe reported in #781, `NamedPipeServerStreamAcl.Create` with one server instance already refuses an existing pipe, so the review's "same as C#" mark for `ipc-net-1` was inaccurate.
- CI audit and release job split (#779, `P-484`): workflows only.

## SH-6 RAW full-decode gate: waiters give up on a hung holder

- PARITY row: `X-sec-raw-gate-watchdog`. Item `media-3` of the review; supersedes the "`FullDecodeGate` has no watchdog" line of SH-5.
- Context: C# `FullDecodeGate.cs` has no time limit: a LibRaw call that never returns keeps the only slot, and every later full decode waits until the app is restarted. A hung native call cannot be killed safely.
- Decision: when the current holder has held the slot for more than 300 s (monotonic clock), a queued waiter, and every later one, gets the existing `Busy` error with the preload-queue text, and one warning per holder is written to the log. The holder is not touched; when it releases, the gate works as before. At or below the limit nothing changes.
- Consequence: a viewer decode, which C# never refuses, can now fail with `Busy` (its text says "background decode"). A real decode longer than 300 s would make waiters give up while it still completes. Time the machine spends suspended may count toward the limit.
- Not covered: the hung thread and its memory stay until restart, and the file it decodes is not retried by requests that joined its load. A hung zoom (original) decode also keeps the one-slot original-decode gate of `PreviewImageService`, which has no time limit, so later zoom decodes still wait.

## SH-7 Static imports from System32 only

- PARITY row: `X-sec-dependent-load-flag`. Completes the "Not covered" line of SH-1 for the static imports of the exe (`unsafe-supply-2`, `P-483`).
- Context: C# sets no such restriction. A release build of the Rust exe imported DLLs that are not KnownDLLs (for example `version.dll`, `winhttp.dll`, `uxtheme.dll`, `d2d1.dll`, `VCRUNTIME140.dll`), which the loader searched for in the application folder first.
- Decision: `pr-shell/build.rs` links `PhotoReviewRs.exe` (every profile, MSVC) with `/DEPENDENTLOADFLAG:0x800` (`LOAD_LIBRARY_SEARCH_SYSTEM32`). The remaining bare-name run-time loads of `dwmapi.dll`, `shlwapi.dll`, `user32.dll` and `comctl32.dll` use `LoadLibraryExW` with the same flag; the `comctl32` version 6 redirection of the activation context still applies. `libraw.dll` and `turbojpeg.dll` are still loaded by absolute path with their own flags. `tests/exe_dll_imports.rs` fails when the flag is missing, when a static import outside the reviewed list appears, or when a delay load appears; the release workflow runs it on the shipped exe.
- Consequence: a copy of a system DLL or of `vcruntime140.dll` placed beside the exe is no longer used. The release zip ships none, so the Visual C++ runtime must be installed in System32, as an installation of the zip already needed unless the user added a copy by hand.
- Not covered: the dependencies of `libraw.dll` (`MSVCP140.dll`, `VCRUNTIME140_1.dll`; modules already loaded are reused) and bare-name loads made at run time by other modules (codecs, shell extensions, system DLLs) still search the application folder. `SetDefaultDllDirectories` is still not used. Windows versions older than 10 1607 ignore the flag.

## SH-8 WIC coefficient memory admission

- PARITY row: `X-sec-wic-coefficient-admission`. Completes `media-1` for the default WicDirect path (supersedes "The WIC path is unchanged" of SH-4).
- Context: C# `WicDirectDecoder` counts only the output bitmap. Measured on Windows 11 through WIC (WPF `BitmapImage`, synthetic flat JPEG 12000x8400, decode width 1500): peak commit grew by about 9 MB for baseline, 586 MB for progressive 4:4:4, 297 MB for progressive 4:2:0 and 586 MB for sequential multi-scan 4:4:4; 20000x20000 progressive 4:2:0 grew by 1158 MB. This matches the estimate of SH-4: WIC keeps the full-size coefficients, also for a scaled decode.
- Decision: the SH-4 estimate moved to `pr_imaging::jpeg_coefficients` and is shared. `WicDirectDecoder` walks the JPEG headers (over the caller's bytes, or through its source read window) and, after the C# output guard and before any pixel is read, requires coefficients + 2 x output to fit when the two together reach 128 MiB; refusal is the existing non-fallbackable `MemoryAdmission` of the output guard. The walk now skips non-marker bytes as libjpeg does, for TurboJPEG too. Bytes already in memory (TurboJPEG, and WicDirect with caller bytes) are walked to their end. Only the walk through the WicDirect source reader is limited, to 64 MiB; reaching the limit before the first scan header is its own state, not "no frame": the decode is admitted as a progressive 4:4:4 frame of the size WIC reports (or, when the frame header was already seen, as a multi-scan frame with its components).
- Consequence: under memory pressure Rust refuses a progressive or multi-scan photo that C# would try to decode. Baseline JPEG and other formats are admitted as before.
- Limit case: a file with more than 64 MiB in front of its first scan header, decoded from the source reader, is refused when the assumed buffers would not fit, even if it is baseline.
- Not covered: if the limit is reached before the frame header, a four-component progressive frame behind it is under-estimated (three components are assumed). Concurrent decodes are admitted one by one (as the C# guard does). Other WIC readers (the embedded thumbnail, limited to 4 MP, and the app's own cache files) are unchanged.

## SH-9 Original (zoom) decode gate: waiters give up on a hung holder

- PARITY row: `X-sec-original-gate-watchdog`. Item `media-3` of the review; supersedes the last sentence of "Not covered" in SH-6.
- Context: C# `PreviewImageService.DecodeOriginalAsync` waits on `_originalDecodeGate` (one token) with only the caller's cancellation: an original decode that never returns keeps the token, and every later zoom decode waits until the app is restarted. The Rust port did the same.
- Decision: when the current holder has held the slot for more than 300 s (monotonic clock, injectable for tests), a waiting request, and every later one that finds the slot still held, fails with the existing `Busy` decode error, and one warning per holder is written to the service log. The holder is not touched; when its decode ends, the gate works as before. At or below the limit nothing changes; a cancelled request still ends as cancelled; a RAM-cache hit never reaches the gate. The two viewer slots are unchanged.
- Consequence: C# never refuses an original decode. In Rust the zoom then keeps the preview, as after any failed original decode (error logged, no retry for that navigation). A real decode longer than 300 s would make waiters give up while it still completes. A decode that spends the time queued in the RAW full-decode gate counts as holding this slot. Time the machine spends suspended may count toward the limit.
- Not covered: the hung thread, its memory and the slot stay until the decode ends or the app restarts, so no zoom detail is available meanwhile. Hung preview decodes on the viewer slots have no limit.
