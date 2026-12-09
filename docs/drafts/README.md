# Drafts: proposed files not yet applied

This folder holds the remaining proposal. W10-R1/R3 have adapted implementations in `.github/workflows` and root `deny.toml`; their original drafts moved to `docs/archive/drafts/` as historical inputs, not runnable release instructions. P-54..P-56 and the [release runbook](../RELEASING.md) record the implemented recommendations and publication blockers. The RAW corpus draft still requires its named decisions. Earlier check reports live in [`../archive/drafts/`](../archive/drafts/) (`ci-draft-check.md`: syntax and action check, 2026-10-23).

| File | Purpose | Proposed by | Decision needed to apply it |
|---|---|---|---|
| `release.yml` | Adopted in #329 as `.github/workflows/release.yml`; the draft is archived in [`../archive/drafts/`](../archive/drafts/) | #172, contract `W10-R1` | none (implemented) |
| `ci-deny-job.yml`, `deny.toml` | Adopted in #329 as the root `deny.toml` and the cargo-deny steps of `ci.yml` (pinned cargo-deny 0.19.9); drafts archived in [`../archive/drafts/`](../archive/drafts/) | #172, contract `W10-R3` | none (implemented) |
| [`raw-corpus-workflow.yml.md`](raw-corpus-workflow.yml.md) | Manual RAW corpus workflow (YAML inside Markdown on purpose) porting the C# `raw-corpus.yml` concept | #173, contract `W10-N3` | Owner consent to download the corpus; P-51 (variable names: the env block must follow it, nothing reads `PHOTOREVIEW_RS_RAW_CORPUS_DIR`); `tools/dev/stage-native.ps1` exists (W10-N1, #303; the draft calls it as `tools/stage-native.ps1`), but `tools/fetch-raw-samples.ps1` and `tools/verify-raw-samples.ps1` are not yet in the repo; pin `actions/checkout` by SHA instead of `@v4`. |

Output folders that contracts name under `docs/drafts/` (`bench-attended/`, `bench-parity/`, contracts `W10-B2`, `W10-B3`) do not exist yet; they are created when the attended benchmark runs are recorded.
