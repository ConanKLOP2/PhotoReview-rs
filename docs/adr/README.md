# ADR index

Accepted records: `D59-decode-error-inner-hresult.md`, `D60-raw-orientation-test-helper.md`, `R0002-coexistence-with-csharp-app.md`, `R0003-concurrency.md`, `ADR-INV-journal-durability-recycle-ui-native-ci.md`, `ADR-I-07-preview-registration-recheck.md`, `ADR-S3-preload-factory-lifetime.md`; `ADR-D-2026-10-31-intentional-differences-from-fix-lanes.md` (DV-1..DV-22, the intentional differences of the 2026-10-31 fix lanes); `ADR-D-2026-11-10-mutation-gate-exclusions.md` (COM glue and Recycle Bin code outside the mutation gate, P-402/P-403); `ADR-D-2026-11-11-owner-deviations-of-2026-11-03.md` (OD-1..OD-6: percent text from NLS, preview cache read out of memory, FrameLog writer thread, prefetch lookup pool, update-result retry, duplicate keeper pre-check; P-92 A, P-150 A, P-301, P-74 C, P-321, P-191); `ADR-D-2026-12-03-security-hardening.md` (SH-1..SH-5: DLL search and Explorer path, import consent, Recovery retry reparse check, TurboJPEG and RAW thumbnail memory admission; P-467, P-483, P-486); `ADR-D-2026-12-05-external-editor-picker-failure.md` (proposed, acted on; P-488); `ADR-D-2026-12-05-number-culture-nls.md` (proposed, acted on; P-489); `ADR-D-2026-12-07-ui-review-contrast.md` (proposed, acted on; P-493, P-494); `ADR-D-2026-12-22-lightroom-features.md` (proposed, not implemented; rating, filtering, multi-photo compare and quick edit; P-495..P-508); `R0001-ui-framework.md` is proposed (see its header); the ten `ADR-D-*`, `ADR-F-*`, `ADR-X-*` drafts below are Proposed. The status of every file, checked 2026-10-26, is in the table at the end of this index.

Added 2026-12-28: [`ADR-D-2026-12-28-dng-and-hdr.md`](ADR-D-2026-12-28-dng-and-hdr.md) (proposed, acted on; P-613, P-614; PARITY rows `D-dng-export`, `D-hdr-jpeg`, `D-hdr-merge`). The other choices of that round are rows P-605..P-622 without a record of their own.

Added 2026-12-30: [`ADR-D-2026-12-30-journal-false-bom.md`](ADR-D-2026-12-30-journal-false-bom.md) (proposed, acted on; P-649; PARITY row `D-journal-false-bom`).

Added 2026-12-30: [`ADR-D-2026-12-30-tooltip-updates.md`](ADR-D-2026-12-30-tooltip-updates.md) (proposed, acted on; P-657; PARITY row `X-overlay-tooltips`).

Added 2027-01-02: [`ADR-D-2027-01-02-review-round-5.md`](ADR-D-2027-01-02-review-round-5.md) (proposed, acted on; P-664..P-677; PARITY rows `D-settings-save-session-only`, `D-r5-*`).

## Drafts for the "Different" rows of `PARITY-CLOSEOUT` (DOC-ADR-DRAFTS, status Proposed, not yet reviewed)

| PARITY row | Draft or existing record |
|---|---|
| X-exe-versioninfo | [`ADR-X-exe-versioninfo-no-version-resource.md`](ADR-X-exe-versioninfo-no-version-resource.md) |
| F-06 (group compensation) | [`ADR-F-06-group-compensation-panic.md`](ADR-F-06-group-compensation-panic.md) |
| F-12 (PowerLossSafe thread) | [`ADR-F-12-no-thread-hop-power-loss-safe.md`](ADR-F-12-no-thread-hop-power-loss-safe.md) |
| X-bench-cli-batch | [`ADR-X-bench-cli-batch-bench-cli-output-differences.md`](ADR-X-bench-cli-batch-bench-cli-output-differences.md) |
| X-image-presenter-stat-cancel | [`ADR-X-image-presenter-stat-cancel-presenter-stat-cancel-is-no-event.md`](ADR-X-image-presenter-stat-cancel-presenter-stat-cancel-is-no-event.md) |
| X-image-presenter-ownership | [`ADR-X-image-presenter-ownership-presenter-owns-its-collaborators.md`](ADR-X-image-presenter-ownership-presenter-owns-its-collaborators.md) |
| X-viewer-state-notify | [`ADR-X-viewer-state-notify-viewer-state-change-sets.md`](ADR-X-viewer-state-notify-viewer-state-change-sets.md) |
| D-actions-unknown-operation | [`ADR-D-actions-unknown-operation-config-json-unknown-operation.md`](ADR-D-actions-unknown-operation-config-json-unknown-operation.md) |
| D-presentation-sink-cross-thread | [`ADR-D-presentation-sink-cross-thread-presentation-sink-not-send.md`](ADR-D-presentation-sink-cross-thread-presentation-sink-not-send.md) |
| X-exe-panic-exit | [`ADR-X-exe-panic-exit-escaped-panic-exits-101.md`](ADR-X-exe-panic-exit-escaped-panic-exits-101.md) |
| D-config-paths, P-07, P-14, D-13, D-15 (all `Different (R0002)`) | No new draft: already decided by the accepted [`R0002-coexistence-with-csharp-app.md`](R0002-coexistence-with-csharp-app.md) (separate data root `PhotoReviewRs`, own mutex/pipe names, own language and export folders). |

## Status of every record (checked 2026-12-09 against `origin/master` 772c058c)

Each file states its status in its first lines. "PROPOSED-DECISIONS" is `docs/PROPOSED-DECISIONS.md`.

| File | Status | Match with PROPOSED-DECISIONS |
|---|---|---|
| `R0001-ui-framework.md` | Proposed (direction chosen, windowed p95 gate open) | P-06 PROPOSED, spike done 2026-10-18 |
| `R0002-coexistence-with-csharp-app.md` | Accepted (2026-10-14) | no P row |
| `R0003-concurrency.md` | Accepted (2026-10-14) | no P row |
| `D59-decode-error-inner-hresult.md` | Accepted (2026-10-17, owner: user) | P-32 CONFIRMED by user 2026-10-17 |
| `D60-raw-orientation-test-helper.md` | Accepted (2026-10-17) | no P row; unrelated to the contract decision "D60 Wiring done by the lead" of Wave 7 in `contracts/README.md` and P-35 |
| `ADR-INV-journal-durability-recycle-ui-native-ci.md` | Accepted by the project lead 2026-10-23 | P-52 (Q1, Q2, Q7 of Q1-Q8), accepted as proposed |
| `ADR-I-07-preview-registration-recheck.md` | Accepted (2026-10-26, intentional concurrency difference) | no P row; PARITY row `D-preview-registration-cache-recheck` |
| `ADR-S3-preload-factory-lifetime.md` | Accepted and implemented (#225, 2026-10-24) | no P row |
| the ten `ADR-D-*`, `ADR-F-*`, `ADR-X-*` drafts listed above | Proposed (drafts by DOC-ADR-DRAFTS, not accepted by the lead) | no P row names them; they are tracked by `PARITY-CLOSEOUT` ("Different" rows) |
| [`ADR-D-2026-10-31-intentional-differences-from-fix-lanes.md`](ADR-D-2026-10-31-intentional-differences-from-fix-lanes.md) | Accepted (2026-10-31, standing instruction; owner may reverse any item) | P-58 and P-59 (and P-57 for DV-11); PARITY rows F-01..F-06 service, F-18, F-13, F-04, P-03, P-05, W4-14c, I-07, X-settings-ui-pages, X-host-shell-window-messages, X-duplicate-cleanup, X-folder-load; DV-13..DV-22 (DV-22 = update repository, P-61, row P-09): S-64, INV-11, X-http-transport, I-15b, I-02b, X-zoom-detail, X-image-presenter, X-sibling-navigator, X-startup-options-run, X-startup-composition-root, X-main-window-lifecycle, F-23 |
| [`ADR-D-2026-10-31-recycle-c2-shell-outcome.md`](ADR-D-2026-10-31-recycle-c2-shell-outcome.md) | Accepted (2026-10-31, standing instruction; native confirmation pending) | P-62 (DV-23); PARITY row P-03 |
| [`ADR-W10-release.md`](ADR-W10-release.md) | Proposed, recommendations implemented with publication blocked pending input reviews | P-54..P-56, D-W10release-1..8; release-only supersession of P-47 |
| [`ADR-D-2026-10-31-bench-host.md`](ADR-D-2026-10-31-bench-host.md) | Proposed, acted on (2026-10-31, no user confirmation yet) | P-60; leaf crate `pr-bench-win` with `WindowsEngineHost` |
| [`ADR-D-2026-10-31-raw-share-delete.md`](ADR-D-2026-10-31-raw-share-delete.md) | Accepted (2026-10-31, standing instruction; real RAW corpus not run) | P-63 (DV-24); PARITY rows I-15b / INV-8 and the LibRaw decoder |
| [`ADR-D-2026-10-31-unsafe-policy.md`](ADR-D-2026-10-31-unsafe-policy.md) | Proposed, acted on (2026-10-31, no user confirmation yet) | P-64; `AGENTS.md` unsafe line; baseline rule B sites of `pr-core` and `pr-imaging` |
| [`ADR-D-2026-11-11-owner-deviations-of-2026-11-03.md`](ADR-D-2026-11-11-owner-deviations-of-2026-11-03.md) | Accepted (2026-11-11, owner decisions of 2026-11-03, code merged in #625..#628, #631, #632; P-331 is a record only) | P-92 A, P-150 A, P-301, P-74 C, P-321, P-191 (P-331 closed); PARITY rows `D-percent-text-nls`, `D-preview-cache-read-oom`, `D-framelog-writer-thread`, `D-prefetch-lookup-pool`, `D-update-result-retry`, `D-duplicate-cleanup-keeper-precheck` |
| [`ADR-D-2026-12-03-security-hardening.md`](ADR-D-2026-12-03-security-hardening.md) | Accepted (2026-12-03, standing instruction; no separate owner confirmation) | P-467 item (3), P-483, P-486; PARITY rows `X-sec-dll-search`, `X-sec-import-consent`, `X-sec-recovery-retry-reparse`, `X-sec-turbojpeg-coefficient-admission`, `X-sec-raw-thumbnail-admission` |
| [`ADR-D-2026-12-04-unc-link-target.md`](ADR-D-2026-12-04-unc-link-target.md) | Accepted (2026-12-04, standing instruction; no separate owner confirmation) | P-467 item (2); PARITY row `X-p467-unc-link-target` |
| [`ADR-D-2026-12-05-external-editor-picker-failure.md`](ADR-D-2026-12-05-external-editor-picker-failure.md) | Proposed, acted on (2026-12-05, no user confirmation yet) | P-488; PARITY row `D-external-editor-picker-failure` |
| [`ADR-D-2026-12-05-number-culture-nls.md`](ADR-D-2026-12-05-number-culture-nls.md) | Proposed, acted on (2026-12-05, no user confirmation yet) | P-489; PARITY row `D-number-culture-nls` |
| [`ADR-D-2026-12-07-ui-review-contrast.md`](ADR-D-2026-12-07-ui-review-contrast.md) | Proposed, acted on (2026-12-07, no user confirmation of the values yet) | P-493, P-494; PARITY rows `D-ui-list-row-readability`, `X-ios-theme-contrast` |
| [`ADR-D-2026-12-07-dialog-scroll-bar-theme.md`](ADR-D-2026-12-07-dialog-scroll-bar-theme.md) | Proposed, acted on (2026-12-07, no user confirmation yet) | P-493, P-494; PARITY row `X-dialogs-scrollbar-theme` |
| [`ADR-D-2026-12-07-settings-ui-divergences.md`](ADR-D-2026-12-07-settings-ui-divergences.md) | Proposed, acted on (2026-12-07, no user confirmation yet) | P-493; PARITY rows `D-ui-settings-captions`, `D-ui-settings-shortcut-hint`, `D-ui-settings-row-alignment`, `D-ui-settings-check-grid`, `D-ui-settings-zoom-key-names`, `D-ui-settings-key-box-names`, `D-ui-action-profiles-key-names`, `D-ui-settings-long-text`, `D-ui-settings-ram-slider`, `D-ui-settings-minimum-width` |
| [`ADR-D-2026-12-07-main-overlay-divergences.md`](ADR-D-2026-12-07-main-overlay-divergences.md) | Proposed, acted on (2026-12-08, no user confirmation yet) | P-493; PARITY rows `D-ui-main-status-panel`, `D-ui-main-error-state`, `D-ui-compare-status-room` |
| [`ADR-D-2026-12-08-ui-review-leftovers.md`](ADR-D-2026-12-08-ui-review-leftovers.md) | Proposed, acted on (2026-12-08, no user confirmation yet) | P-493; PARITY rows `D-ui-list-dialog-selection`, `D-ui-compare-status-room`, `D-ui-empty-drop-hint` |
| [`ADR-D-2026-12-08-dialog-edit-rounded-border.md`](ADR-D-2026-12-08-dialog-edit-rounded-border.md) | Proposed, acted on (2026-12-08, no user confirmation yet) | P-494; PARITY row `D-ui-edit-rounded-border` |
| [`ADR-D-2026-12-07-ui-review-lists.md`](ADR-D-2026-12-07-ui-review-lists.md) | Proposed, acted on (2026-12-07, no user confirmation yet) | P-493; PARITY rows `D-ui-prompt-text-start`, `D-ui-batch-review-columns`, `D-ui-benchmark-columns`, `D-ui-benchmark-empty-state`, `D-ui-zoom-error-border`, `D-ui-external-editor-row-tip`, `D-ui-recovery-path-box` |
| [`ADR-D-2026-12-08-journal-warning-stays.md`](ADR-D-2026-12-08-journal-warning-stays.md) | Proposed, acted on (2026-12-08, no user confirmation yet) | P-493; PARITY row `D-journal-notice-stays` |
| [`ADR-D-2026-12-22-lightroom-features.md`](ADR-D-2026-12-22-lightroom-features.md) | Proposed (2026-12-22, standing instruction; sidecar carrying implemented and on by default, the rest partly; no user confirmation yet) | P-495..P-508; each plan PR adds its own `Different` rows |
| [`ADR-D-2026-12-24-workspace-layout.md`](ADR-D-2026-12-24-workspace-layout.md) | Proposed (2026-12-24, layout requested by the owner; names and defaults not confirmed) | P-513..P-516; PARITY row `D-ws-w1-types` |
| [`ADR-D-2026-12-24-image-area.md`](ADR-D-2026-12-24-image-area.md) | Proposed, acted on (2026-12-24, no user confirmation yet) | no P row, no PARITY row: no image area is set yet, so no behaviour differs |
| [`ADR-D-2026-12-24-workspace-panels.md`](ADR-D-2026-12-24-workspace-panels.md) | Proposed, acted on (2026-12-24, no user confirmation yet) | plan step W6; PARITY row `D-ws-w6-panels` |
| [`ADR-D-2026-12-24-workspace-histogram-folders.md`](ADR-D-2026-12-24-workspace-histogram-folders.md) | Proposed (2026-12-24, computing halves of W12 and W13; not wired) | PARITY row `D-ws-w13-histogram-folders` |
| [`ADR-D-2026-12-26-local-ai.md`](ADR-D-2026-12-26-local-ai.md) | Proposed, acted on (2026-12-26, choices not confirmed) | P-556..P-563; PARITY rows `D-ai-*` |
| [`ADR-D-2026-12-27-portrait-and-auto.md`](ADR-D-2026-12-27-portrait-and-auto.md) | Proposed, acted on (2026-12-27, choices not confirmed) | P-564..P-568, P-571; PARITY rows `D-auto-*`, `D-lr2-portrait-brushes` |
| [`ADR-D-2026-12-27-assistant-access.md`](ADR-D-2026-12-27-assistant-access.md) | Proposed, acted on (2026-12-27, choices not confirmed) | P-573..P-577, P-584, P-586, P-587, P-594..P-600, P-602..P-604; PARITY rows `D-mcp-*`, `X-mcp-*`, `R-mcp-exe`, `X-metadata-write-lock` |
| [`ADR-D-2026-12-27-photo-analysis-api.md`](ADR-D-2026-12-27-photo-analysis-api.md) | Proposed, acted on (2026-12-27, choices not confirmed) | P-578..P-583, P-585, P-592, P-593; PARITY rows `D-photo-analysis-api`, `D-analysis-consent`, `R-analysis-stores`, `X-analysis-*` |
| [`ADR-D-2026-12-27-bursts.md`](ADR-D-2026-12-27-bursts.md) | Proposed, acted on (2026-12-27, choices not confirmed) | P-601; PARITY row `D-bursts` |
| [`ADR-D-2026-12-27-checked-file-identity.md`](ADR-D-2026-12-27-checked-file-identity.md) | Accepted (2026-12-27, owner decision) | P-473..P-476; PARITY rows `X-copy-rollback-ownership`, `X-language-read-cap`, `X-thumb-identity` |
| [`ADR-D-2026-12-24-develop-controls.md`](ADR-D-2026-12-24-develop-controls.md) | Proposed (2026-12-24, goal asked for by the owner; implemented; choices not confirmed) | P-517, P-518; each plan PR adds its own `Different` rows |
| [`ADR-D-2026-12-24-multi-select.md`](ADR-D-2026-12-24-multi-select.md) | Proposed (2026-12-24, goal asked for by the owner; implemented; choices not confirmed) | P-519, P-520; each plan PR adds its own `Different` rows |
| [`ADR-D-2026-12-25-less-cpu-and-ram.md`](ADR-D-2026-12-25-less-cpu-and-ram.md) | Proposed, acted on (2026-12-25, goal asked for by the owner; choices not confirmed) | P-521..P-523; PARITY rows `X-os-name-filter`, `X-compare-hash-skip`, `S-13`, `D-disk-prune-headroom`, `X-zoom-burst-delay`, `X-startup-explorer-prefetch`, `D-dev-render-cancel`, `X-minimised-release` |
| [`ADR-D-2026-12-25-detail-colour-vignette.md`](ADR-D-2026-12-25-detail-colour-vignette.md) | Proposed, acted on (2026-12-25, features approved by the owner; choices not confirmed) | PARITY row `D-dev-new-values` |
| [`ADR-D-2026-12-25-keywords.md`](ADR-D-2026-12-25-keywords.md) | Proposed, acted on (2026-12-25, feature approved by the owner; choices not confirmed) | PARITY row `D-meta-keywords-write` |
| [`ADR-D-2026-11-03-file-action-gate-token.md`](ADR-D-2026-11-03-file-action-gate-token.md) | Accepted (owner chose option C, 2026-11-03) | P-71 option C; PARITY row `D-file-action-gate-token` |
| [`ADR-D-2026-11-03-settings-backup-failure.md`](ADR-D-2026-11-03-settings-backup-failure.md) | Accepted (owner confirmed option A, 2026-11-01) | P-66; PARITY row `D-settings-newer-backup-failure` |
| [`ADR-R-12-blank-rename-source.md`](ADR-R-12-blank-rename-source.md) | Accepted (2026-10-26, standing instruction, W9-R1 D-W9R-12) | no P row (P-49 covers D-W9R-1..14); see PARITY and `WAVE-9-PLAN` |
| [`ADR-D-2026-12-26-local-adjustments.md`](ADR-D-2026-12-26-local-adjustments.md) | Proposed, acted on (2026-12-26, choices not confirmed) | PARITY rows `D-lr2-locals-*`, `D-lr2-spot-*`, `D-lr2-brush`, `D-lr2-neutral` |
| [`ADR-D-2026-12-26-presence-and-lens.md`](ADR-D-2026-12-26-presence-and-lens.md) | Proposed, acted on (2026-12-26, choices not confirmed; patent check open) | PARITY rows `D-lr2-clarity`, `D-lr2-dehaze-texture`, `D-lr2-lens*` |
| [`ADR-D-2026-12-26-raw-sensor-develop.md`](ADR-D-2026-12-26-raw-sensor-develop.md) | Proposed, acted on (2026-12-26, choices not confirmed) | PARITY rows `D-lr2-raw-*` |
| [`ADR-D-2026-12-26-library.md`](ADR-D-2026-12-26-library.md) | Proposed, acted on (2026-12-26, choices not confirmed) | PARITY rows `D-lr2-library-*`, `D-lr2-saved-filters`, `D-lr2-list-*` |
| [`ADR-D-2026-12-26-versions.md`](ADR-D-2026-12-26-versions.md) | Proposed, acted on (2026-12-26, choices not confirmed) | PARITY rows `D-lr2-versions*` |
| [`ADR-D-2026-12-26-blend-and-panorama.md`](ADR-D-2026-12-26-blend-and-panorama.md) | Proposed, acted on (2026-12-26, choices not confirmed) | PARITY rows `D-lr2-blend`, `D-lr2-panorama` |
| [`ADR-D-2026-12-26-curves-grading-grain.md`](ADR-D-2026-12-26-curves-grading-grain.md) | Proposed, acted on (2026-12-26, choices not confirmed) | P-546; PARITY rows `D-lr3-curve-*`, `D-lr3-grading-*`, `D-lr3-grain-core` |
| [`ADR-D-2026-12-26-range-masks.md`](ADR-D-2026-12-26-range-masks.md) | Proposed, acted on (2026-12-26, choices not confirmed) | P-547; PARITY rows `D-lr3-range-*` |
| [`ADR-D-2026-12-26-perspective.md`](ADR-D-2026-12-26-perspective.md) | Proposed, acted on (2026-12-26, choices not confirmed) | P-548; PARITY rows `D-lr3-perspective-*`, `D-lr3-*upright*` |
| [`ADR-D-2026-12-26-export-formats.md`](ADR-D-2026-12-26-export-formats.md) | Proposed, acted on (2026-12-26, choices not confirmed) | P-549, P-550; PARITY rows `D-lr3-export-*`, `D-lr3-watermark`, `D-lr3-publish-content` |
| [`ADR-D-2026-12-26-photo-text-metadata.md`](ADR-D-2026-12-26-photo-text-metadata.md) | Proposed, acted on (2026-12-26, choices not confirmed) | P-551, P-552; PARITY rows `D-lr3-xmp-text`, `D-lr3-text-writer`, `D-lr3-info-panel`, `D-lr3-metadata-template`, `D-lr3-export-texts` |
| [`ADR-D-2026-12-26-settings-to-xmp.md`](ADR-D-2026-12-26-settings-to-xmp.md) | Accepted (2026-12-26, owner decision; implementation details not confirmed) | P-543, P-555, replaces part of P-506; PARITY row `D-lr3-settings-xmp` |
| [`ADR-D-2026-12-26-lens-profiles.md`](ADR-D-2026-12-26-lens-profiles.md) | Accepted (2026-12-26, owner decisions; rules not confirmed) | P-544, P-545, P-553, P-554; PARITY rows `D-lr3-lens-database`, `D-lr3-dng-profile` |
| [`ADR-D-2026-12-29-develop-key-values.md`](ADR-D-2026-12-29-develop-key-values.md) | Proposed, acted on (2026-12-29, choices not confirmed) | P-637 to P-639; PARITY rows `D-develop-key-values`, `D-curve-double-click` |
| [`ADR-D-2026-12-28-dng-and-hdr.md`](ADR-D-2026-12-28-dng-and-hdr.md) | Proposed, acted on (2026-12-28, choices not confirmed) | P-613, P-614; PARITY rows `D-dng-export`, `D-hdr-jpeg`, `D-hdr-merge` |
