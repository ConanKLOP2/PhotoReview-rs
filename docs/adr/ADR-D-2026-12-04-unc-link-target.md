# ADR: a link whose final target is a UNC path resolves to the UNC path

Date: 2026-12-04

Status: Accepted (standing instruction; `docs/PROPOSED-DECISIONS.md` row `P-467` item (2); no separate owner confirmation yet). The owner may reverse it with a follow-up PR.

PARITY row: `X-p467-unc-link-target`.

## Context

`GetFinalPathNameByHandle` answers `\\?\UNC\server\share\x` for a link whose target is on a share. .NET `FileSystem.GetFinalLinkTarget` cuts a fixed four characters when the link path was not extended, with no `UNC\` case, so C# `PhysicalFileSystem.ResolveIfReparsePoint` gets `UNC\server\share\x`, made absolute against the current directory. The Rust port copied this. C# decision `RP-LOW-ITEMS-01` (#546) says C# is not affected; the .NET source does not support that. This is from reading code only: no UNC link was created and neither application was run against one. The manual walk for an unreachable target already turns `\??\UNC\` into `\\` in both.

## Decision

`final_link_target` strips the extended prefix with `strip_nt_prefix`, so `\\?\UNC\server\share\x` becomes `\\server\share\x`. A link path that is itself extended keeps the extended spelling.

## Consequence

Rust and C# resolve such a link to different paths, so a containment check can answer differently (a link inside a photo folder on a share pointing back into it is inside for Rust). A target on a mapped network drive is also reported as UNC by the OS. No journal, session or config format changes.

Follow-up for the C# repository (not edited from here): verify `RP-LOW-ITEMS-01` item 2 against a real UNC symlink and fix `ResolveIfReparsePoint` if confirmed.
