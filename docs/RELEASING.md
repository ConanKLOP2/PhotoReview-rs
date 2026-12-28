# Releasing PhotoReviewRs

Implementation: W10-R4 (native inputs), W10-R2 (required version resources), W10-R3
(dependency audit), then W10-R1 (manual publication). See
[release policy](adr/ADR-W10-release.md) and [proposed decisions](PROPOSED-DECISIONS.md).

## Current publication blockers

The workflow is deliberately fail closed until a maintainer completes these inputs:

1. Obtain libjpeg-turbo-native-windows 3.0.0 from the HTTPS URL in the fetch script;
   review the package and its `lib/net6.0/Turbojpeg.dll` against the baseline DLL pin.
   Replace the explicit blocking text in `native/turbojpeg.package.sha256` with the
   measured package SHA-256. Never use a DLL
   hash as a package hash.
2. Replace the incomplete native TurboJPEG notice with reviewed complete 3.0.0 licence
   texts, including IJG/zlib, and review the LibRaw source offer. The synced third-party
   notices are adapted from read-only C# baseline `7eaee2a2` for Rust paths/exe name;
   they do not purport to cover all Cargo crates. The application licence is the root
   `LICENSE` (All Rights Reserved, owner-confirmed 2026-12-03); Cargo metadata declares
   `LicenseRef-AllRightsReserved`. CompanyName/LegalCopyright resource fields remain omitted.
3. Validate English and Vietnamese selection in the built release. Set each boolean in
   `native/release-review.json` to true only after its named review actually passes.
4. Measure the first Rust release exe and record reviewed plausible min/max bounds and
   the immutable source commit in `native/release-size.json`. Null bounds are fatal;
   do not copy C# AOT size limits or derive bounds from the exe being verified at runtime.
   The recorded 6,032,640..12,065,280 range (75%..150% of an initial 8,043,520-byte build)
   came from uncommitted changes: remeasure the actual tag and record its immutable
   source identity before publication.
5. cargo-deny (pinned 0.19.9) runs in `ci.yml` on Cargo/`deny.toml` changes and nightly:
   `cargo deny --locked check --config deny.toml advisories licenses bans sources --deny unmaintained --deny unsound`.
   Confirm the latest CI audit is green on the release commit; do not ignore advisories.

LibRaw pins, LGPL/CDDL texts and notice were imported using `git show` at the baseline;
the source package is fetched by hash and kept under ignored `target/release-inputs`.
The package includes source and buildfiles as well as native binaries. Legal sufficiency
still needs review. Never add DLLs to Git. Local native testing can continue to use the
existing [stage-native script](../tools/dev/stage-native.ps1); hosted release runners use
the pinned fetcher and do not need the C# checkout.

## AI tools

The zip holds `PhotoReviewAi.exe` (built from `pr-ai-worker`), `onnxruntime.dll` 1.24.4, `DirectML.dll` 1.15.4 and their
licence files; no model. The workflow runs `PhotoReviewAi.exe check` in the staged folder, which loads both DLLs.
`onnxruntime.dll` imports `MSVCP140.dll`, `MSVCP140_1.dll`, `VCRUNTIME140.dll` and `VCRUNTIME140_1.dll` (`DirectML.dll`
imports none of them). The zip ships none of the four: like the app and `libraw.dll`, the AI tools use the Microsoft Visual
C++ 2015-2022 x64 runtime of the machine. The `check` step cannot notice a machine without it, because the hosted runner
has it installed. The worker is linked with `/DEPENDENTLOADFLAG:0x800` like the app, so a `vcruntime140.dll` beside it is
not used (`pr-ai-worker` test `exe_imports`, run by the workflow on the shipped exe). The flag does not cover what
`onnxruntime.dll` and `DirectML.dll` themselves import (the `MSVCP140*` DLLs, `dbghelp.dll`, `d3d12.dll` and so on), as with
`libraw.dll`: a copy planted beside the app can still be loaded. The worker has no version resource and no size bounds.
Before a release:

- keep the pre-release `ai-models-v1`, which `assets/ai/models.json` points at: never replace its files, never make it the
  latest release (the update check would offer it), and give changed models a new tag;
- get legal advice on the training data before the app is sold ([ADR](adr/ADR-D-2026-12-26-local-ai.md)).

## Assistant server

The zip holds `PhotoReviewMcp.exe` (built from `pr-mcp`, see [assistant access](ASSISTANT-ACCESS.md)). The workflow builds
it on its own, fails when that changes `PhotoReviewRs.exe`, checks its static imports and `/DEPENDENTLOADFLAG:0x800`
(`pr-mcp` test `exe_imports`, on the shipped exe) and runs `PhotoReviewMcp.exe check` in the staged folder. It is never
started without `check` there: it would wait on standard input. It has no version resource and no size bounds.

Before the first release with it, the owner checks by hand with the built exe: connect Claude Code and Claude Desktop
once, and in each list a test folder, ask for one preview and set one rating (on copies of test photos). Also check that a
junction below a listed folder is refused.

With a real Claude Desktop connection, also: does `photoreview_status` report blocked changes (`changes_blocked`), and,
when it does not, where does a new collection land (does the app show it, or did it go to a private copy of `AppData`)?

## Photo analysis

Before the first release with it, the owner checks by hand, with their own key and consent (never done by an agent):

1. Turn on **Enable diagnostic logging** in Settings, then describe one photo with each model. Compare `in=` and `out=` of
   the `analysis request` lines in `logs\app.log` with the estimate and change the assumed output in
   `pr_core::analysis::models` when it is off by more than half.
2. A wrong key, a wrong `ANTHROPIC_WORKSPACE_ID`, no network, and **Stop** during a request.
3. The `cmdkey` command of [photo analysis](PHOTO-ANALYSIS.md#set-it-up) stores a key the app accepts.
4. The panel with real answers and a comparison, at 100, 150 and 200 % in English and Vietnamese.
5. Read the price and data retention pages again.
6. One real analysis with a valid key: compare its cost in the panel (and the month record) with what the Console shows.

## Build and verify locally

Use Windows PowerShell 5.1 with `powershell -NoProfile -ExecutionPolicy Bypass -File`
for the scripts. Set `CARGO_TARGET_DIR` to this worktree's target directory,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=line-tables-only`, then set
`PHOTOREVIEW_RS_RELEASE=1` and `PHOTOREVIEW_RS_VERSION=X.Y.Z` for the explicit release.

```powershell
cargo build --release --locked -p pr-shell
cargo build --release --locked -p pr-ai-worker
cargo build --release --locked -p pr-mcp
$env:PHOTOREVIEW_RS_RESOURCE_EXE = Join-Path $env:CARGO_TARGET_DIR 'release/PhotoReviewRs.exe'
cargo test -p pr-shell --locked --test build_version_info --test build_res_writer --test exe_resources --test exe_dll_imports
$env:PHOTOREVIEW_RS_AI_EXE = Join-Path $env:CARGO_TARGET_DIR 'release/PhotoReviewAi.exe'
cargo test -p pr-ai-worker --locked --test it -- exe_imports
$env:PHOTOREVIEW_RS_MCP_EXE = Join-Path $env:CARGO_TARGET_DIR 'release/PhotoReviewMcp.exe'
cargo test -p pr-mcp --locked --test exe_imports
./tools/fetch-release-native.ps1
./tools/fetch-release-native.ps1 -Verify
./tools/stage-release.ps1 -Version X.Y.Z
./tools/verify-release-native.ps1 -ReleaseDirectory release-stage -Version X.Y.Z
./tools/pack-release.ps1 -Tag vX.Y.Z
```

`-Verify` is offline and read-only. Both package pins must be valid before download;
package hashes precede extraction; every archive name is checked before any entry is
written; every DLL hash precedes staging. No fallback to a system DLL exists. The stage
verifier enforces a complete file allowlist, pinned DLL/source hashes, exact notice and
catalog bytes, measured exe-size policy, icon/manifest types and actual PE version.
Packing compares zip file entries to the verified stage and writes SHA256SUMS for the
three exes, DLLs, source archive and zip. The source archive inside the zip is a durable source
asset; release notes identify its exact upstream name/hash.

Run `tools/dev/test/release-selftest.ps1`, `tools/dev/test/release-workflow-selftest.ps1` and
`tools/dev/test/ci-workflow-selftest.ps1` through the same PowerShell command. Packaging selftests use owned temporary packages
and substitute PE metadata only; linked PE checks live in `exe_resources`. This does not
prove native loading or a GUI smoke on a release runner. Selftests contain no real photo
or Recycle Bin operations. PowerShell smoke and local verification commands must be run
with bounds; the workflow has job and smoke timeouts.

## Dispatch

Create an independently governed Rust release tag only after its commit's latest
`build-test` passes. Dispatch **Release PhotoReviewRs** with that existing tag and
`run_smoke=true`. No tag push triggers publication. API errors, absent checks, a newer
failed/pending check and an existing release are all fatal. A completed `skipped`
`build-test` (left by the nightly schedule, which runs only the audit) is ignored: the
newest other run decides, and a commit with only skipped runs is refused. The tagged checkout must
equal the checked peeled SHA. All action references are pinned.

The workflow has two jobs. `build` (`contents: read`, `checks: read`) validates, checks out
with `persist-credentials: false`, builds, tests, smokes, packs, and uploads the zip,
`SHA256SUMS` and the release-notes head as an artifact. `publish` alone has
`contents: write`; it has no checkout and runs no repository script: it downloads the
artifact, checks again that the tag still points at the built commit and that no release
exists, and creates the release. A draft release is visible only to a writing token, so a
draft with this tag is caught by `publish`, not by `build`.

If the hosted runner cannot create a Direct2D window, run the same staged exe's `--smoke`
on a maintainer desktop with an isolated data root and paste the command, version/hash,
machine and successful exit into `smoke_result` while selecting `run_smoke=false`.
The script checks that evidence text is present; a maintainer remains responsible for
its truth. The zip changes no registry/associations. Finish pending undo/recovery in
the application that started it; Rust and C# retain separate data roots.

## Owner checks of the second-screen, output, video and colour round

Nobody tried any of these on hardware. Use copies of photos.

- [ ] Second monitor: mixed DPI, unplug and replug, sleep and wake, another refresh rate, a 4K screen.
- [ ] Print on paper: margins, colour, a contact sheet and a picture package; open a photo book and a web gallery.
- [ ] Import from a real card reader; follow a folder while a camera maker's program saves into it.
- [ ] Monitor colour management and soft proof on a wide-gamut screen, also with Windows automatic colour management on.
- [ ] A DNG export and an HDR merge opened in Lightroom Classic, darktable and RawTherapee.
- [ ] A JPEG HDR on an HDR screen.
- [ ] Phone and camera clips: sound, 4K, HDR, vertical video, a missing codec, a Windows N edition without the Media Feature Pack.
- [ ] Faces and upscaling with the real models: thresholds, quality, time, memory. The upscale file is made with [`tools/models`](../tools/models/README.md) and installed from file; publish it only after this check and a decision.
- [ ] A DCP camera profile and the calibration sliders compared with Lightroom on real RAW files.
- [ ] Every new panel and dialog at 100, 150 and 200 %, in English and Vietnamese.
- [ ] Legal reading before selling: the Adobe Gain Map licence (no one has read its full text), face data law, training data of the face and upscale models.
- [ ] Run the manual "Native decoders" workflow on the release commit; the ignored native unit tests under `src/` (among them the video player's) run in no CI job.
