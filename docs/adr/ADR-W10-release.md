# W10 release policy (proposed, P-54 through P-56)

Date: 2026-10-29. Scope: D-W10release-1 through D-W10release-8.
Implemented recommendations, not maintainer approval of legal or signing inputs.

- Independent canonical `vX.Y.Z` tags select the exact peeled commit; components must fit Win32 unsigned 16-bit version fields. Publication is manual dispatch only; no PR or push trigger, tag creation, CI bypass, release overwrite or credentials in tracked files.
- First release is unsigned; no signing dependency or secret. Release notes disclose unsigned status and coexistence/recovery rules.
- P-47's no-version rule is superseded only for explicit release builds: `PHOTOREVIEW_RS_RELEASE=1` requires `PHOTOREVIEW_RS_VERSION=X.Y.Z` and emits RT_VERSION. Ordinary builds, including `cargo build --release`, keep the no-version policy. Version fields and manifest/icon are tested against the linked PE. Company/copyright fields await reviewed project text (P-55); never invent a year or owner.
- cargo-deny 0.19.9 is installed with `cargo install --locked` (not an application dependency). Nightly 03:00 UTC, dispatch and master pushes audit the graph; PRs audit when Cargo files, deny policy or CI policy change. The deny job succeeds without installing on unrelated PRs and participates in `build-test`. Vulnerabilities, unsound, unmaintained and yanked dependencies fail; duplicate versions warn.
- The shell's update checker stays explicitly `None`: no HTTP request or C# download link. Do not activate the HTTP lane until a Rust feed is verified. Full R5 coexistence matrices are separate work.
- Bundle the exact LibRaw 0.22.2 source/binary archive as `LibRaw-SOURCE.zip`, hash it independently and name its pin in release notes. It is downloaded into ignored build inputs, never tracked as a DLL. Native loaders stay dynamic, absolute executable siblings; neither PATH nor cwd is a fallback.
- Package both catalogs under `Languages`. Vietnamese selection in the release still needs runtime proof; the review flag blocks publication until supplied.
- Smoke defaults on and failure is fatal (isolated root, 60-second bound). A maintainer may disable runner smoke only with explicit machine evidence in `smoke_result`, included in release notes.

Publication stays blocked by incomplete review flags, TurboJPEG package pin and licence texts, application LICENSE and the measured exe-size policy. These are intentional gates. See the P rows and the eight contract decisions for alternatives.
