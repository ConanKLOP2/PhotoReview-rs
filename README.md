# PhotoReviewRs

Rust rewrite of [PhotoReview](https://github.com/ConanKLOP2/PhotoReview), a Windows photo review app (Explorer order,
fast switching, Compare, recoverable Move/Copy/Delete with Undo, camera RAW). Goal: identical behaviour, at least
equal speed. The C# app stays in use alongside this one; the two never share data (see `docs/adr/R0002`).

**Status:** under construction, not usable yet (Waves 1 to 10 are on master except the conditional W8-12j, but parity is not closed, see `bash tools/dev/parity.sh stats`; attended measurements, the RAW corpus and the release review are open; the two-week trial comes later). Current state: [`task_on_progress.md`](task_on_progress.md). Plan: [`docs/PLAN.md`](docs/PLAN.md).

## Requirements

- Windows 10/11 x64
- Rust (rustup, MSVC toolchain); `rust-toolchain.toml` selects the version
- Visual Studio Build Tools with "Desktop development with C++" (MSVC linker + Windows SDK)

## Build and test

```powershell
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Survey view (Rust only)

Two to four photos side by side. A shortcut or action you bound to one of these keys keeps its own meaning.

| Key | Effect |
|---|---|
| `S` | mark or unmark the photo for the survey (at most four) |
| `N` | open the survey (the marked photos, else this one and the next ones), or close it |
| Left, Right, click | select a photo |
| Backspace | take the selected photo out of the survey (no file changes) |
| Esc | close the survey |
| Rating keys (with rating on) | rate the selected photo; with Shift, then select the next one |

The file actions work on the selected photo. Details: [the ADR](docs/adr/ADR-D-2026-12-22-lightroom-features.md).

## Shared assets

Language catalogs and test fixtures come from the C# repo:

```powershell
./tools/sync-from-csharp.ps1 -CSharpRepo ..\PhotoReview -Commit origin/master
./tools/sync-from-csharp.ps1 -Check
```
