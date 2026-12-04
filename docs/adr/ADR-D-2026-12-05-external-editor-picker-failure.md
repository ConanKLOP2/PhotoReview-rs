# ADR-D-2026-12-05: a failed executable picker of "Add more editors..." is warned in place

Status: Proposed, acted on (2026-12-05, standing "run end to end" instruction; part of the P-488 fix, no separate user confirmation yet).

## Context

C# `Win32SecondaryWindowPort.PromptAddExternalEditor` (baseline `6b14662f`) calls `IShellFileDialog.PickOpenFile`; a `COMException` leaves the method and reaches
the guard of the calling command. The Rust seam `SecondaryWindowDialogs::pick_executable` returns `Option<String>` and cannot pass a failure on.

## Decision

`ProductionSecondaryWindowDialogs::pick_executable` logs `File dialog failed (0x........)`, shows the same warning as the Browse button of the editor manager
(title `dialog.settingsOpenFailed.title`, message = system text of the `HRESULT`) and answers `None`.

## Consequences

The user sees the failure and no editor is added. Proof: `crates/pr-shell/tests/startup_external_editors.rs`
(`pick_executable_failure_logs_the_hresult_warns_and_answers_none`).

## Undo

Widen the seam to return a `Result` and let the command guard report it.
