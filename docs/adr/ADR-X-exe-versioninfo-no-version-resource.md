# ADR-X-exe-versioninfo: The Rust exe carries no VERSIONINFO resource (release builds may add one)

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `X-exe-versioninfo` in `docs/PARITY.md` ("Different"; D-W8B6-53; release-only RT_VERSION proposed by W10-R2, P-47)

## Context
The C# exe shows a product version in Properties. The Rust exe is linked with a manifest and icon only (`crates/pr-shell/build_support/res_writer.rs`: "No `VERSIONINFO`").

## Decision
Keep the W8 default: no `RT_VERSION` in ordinary builds. Add one only for release builds from a validated `vX.Y.Z` tag (`PHOTOREVIEW_RS_VERSION`) when W10-R1 ships (option B of D-W10release-3). Once the PE-parsing test `exe_version_resource_matches_tag` passes, the accepting ADR replaces the `Different` row by `Done`.

## Consequences
Properties shows no version until the release unit lands. A small resource writer (about 60 lines) and a test PE parser are needed. Local builds keep `0.0.0-dev` out of the exe. Never adding one (A) or adding to all builds (C) were not chosen. P-47 is still `PROPOSED`; the exact `VS_VERSIONINFO` layout and SmartScreen behaviour are unverified.
