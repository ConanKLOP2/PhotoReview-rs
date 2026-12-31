# Documentation Index

One row per document (or per folder where a folder is one document set). Check the links with
`python -I tools/dev/doc-links.py` (selftest: `bash tools/dev/test/doc-links-selftest.sh`).

## Rules, state and plans

| File | Purpose | Read |
|---|---|---|
| [`../AGENTS.md`](../AGENTS.md) | Rules: language, priorities, coexistence, tests, git, deletion and secrets, Windows shell traps, PRs | Every session |
| [`../CLAUDE.md`](../CLAUDE.md) | Claude Code entry point: points to `AGENTS.md`, `task_on_progress.md` and this index, repeats the language rule | Every session |
| [`MUTATION-AND-SIZING.md`](MUTATION-AND-SIZING.md) | Full text of the `AGENTS.md` rules on mutation testing, parallel agents and sizing them | Before a mutation run or before starting parallel agents |
| [`../task_on_progress.md`](../task_on_progress.md) | Current state and next steps | Every session |
| [`../README.md`](../README.md) | Project summary, status and links to the plan | First visit to the repo |
| [`PLAN.md`](PLAN.md) | Phases, gates, stack (Vietnamese) | Planning / picking next work |
| [`LIGHTROOM-PLAN.md`](LIGHTROOM-PLAN.md) | Lightroom-style features (rating, library, compare, edit): shared design, ordered PRs, open decisions; state of the second and third rounds (ADRs of 2026-12-26); what the round of 2026-12-28 leaves out; what the AI tools ([ADR](adr/ADR-D-2026-12-26-local-ai.md)), Auto and the portrait tools ([ADR](adr/ADR-D-2026-12-27-portrait-and-auto.md)) leave out | Before working on any of these features |
| [`LIGHTROOM-GAPS-PLAN.md`](LIGHTROOM-GAPS-PLAN.md) | What is still missing compared with Lightroom, in proposed order, and what needs the owner | Before starting one of those features |
| [`WORKSPACE-PLAN.md`](WORKSPACE-PLAN.md) | Switchable workspace layout (panels, grid, filmstrip, sliders): decisions, ordered PRs W1 to W17, defaults | Before working on the workspace layout |
| [`DEVELOP-PLAN.md`](DEVELOP-PLAN.md) | More Develop controls, curve, turn, straighten, History panel: formulas, file format, ordered PRs D1 to D16 | Before working on edits or their rendering |
| [`MULTISELECT-PLAN.md`](MULTISELECT-PLAN.md) | Selecting several photos and batch actions: safety rules, types, ordered PRs S1 to S13 | Before working on selection or batch actions |
| [`CRATE-SPLIT-PLAN.md`](CRATE-SPLIT-PLAN.md) | Build times measured on 2026-12-31, the plan to split the big crates (ordered steps, expected gains, what is not worth doing) | Before changing crate boundaries or chasing build time |
| [`MULTI-AGENT-PLAN.md`](MULTI-AGENT-PLAN.md) | Waves, work units, model per unit, prompts, gates (Vietnamese) | Before launching agents |
| [`MULTI-MACHINE.md`](MULTI-MACHINE.md) | Several machines porting in parallel: ownership, claims (`tools/autopilot/claim.sh`), branches, shared files | Before starting work on a second machine |
| [`PROPOSED-DECISIONS.md`](PROPOSED-DECISIONS.md) | Unconfirmed proposals (P-nn) that were acted on; the user may reverse any row | Before changing a rule or repeating a decision |
| [`LESSONS.md`](LESSONS.md) | Rules learned from the parallel Codex port | Before launching Codex lanes or cleanup |

## Port status and parity

| File | Purpose | Read |
|---|---|---|
| [`PARITY.md`](PARITY.md) | Feature/INV checklist C# to Rust | Before porting anything |
| [`SYNC-LEDGER.md`](SYNC-LEDGER.md) | C# baseline and C# PRs to port | When the C# repo moved |
| [`WAVE-8-PLAN.md`](WAVE-8-PLAN.md) | Wave 8 plan (App/UI): unit table with dependency column (read by `tools/dev/dashboard.sh` and `tools/autopilot`) | Before Wave 8 units |
| [`../contracts/README.md`](../contracts/README.md) | Wave rosters, lead decisions, one contract per work unit (`contracts/W<wave>-<n>.md`) | Before porting a unit |

## Architecture, build and operations

| File | Purpose | Read |
|---|---|---|
| [`ASSISTANT-ACCESS.md`](ASSISTANT-ACCESS.md) | Assistant access (MCP): the tools of `PhotoReviewMcp.exe`, turning it on, connecting Claude Code and Claude Desktop, what leaves the PC, limits | Before changing `pr-mcp` or its panel, or when connecting an AI app |
| [`PHOTO-ANALYSIS.md`](PHOTO-ANALYSIS.md) | Photo analysis through the Claude API, for users: storing the key, what is sent, cost and limit, messages | Before changing `pr_core::analysis` or its panel |
| [`../tools/models/README.md`](../tools/models/README.md) | Making the upscale model file (not published) | Before trying the enlargement or publishing the model |
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | Crates, dependency direction, how the pieces fit | Before touching crate boundaries |
| [`DEVELOPING.md`](DEVELOPING.md) | Prerequisites, build, test and gate commands | Setting up a machine |
| [`RELEASING.md`](RELEASING.md) | Manual release gates, pinned native inputs, selftests, outstanding reviews | Before a release |
| [`RUNBOOK-AUTOPILOT.md`](RUNBOOK-AUTOPILOT.md) | Operator runbook for the Codex pipeline (`tools/autopilot/`) | Before running or debugging the pipeline |
| [`../tools/autopilot/README.md`](../tools/autopilot/README.md) | Autopilot kit: pipeline scripts, state files | Before running the pipeline scripts |
| [`../tools/autopilot/CODEX-RULES.md`](../tools/autopilot/CODEX-RULES.md) | The rules every Codex call receives | Before writing a Codex prompt or pack |
| [`../tools/autopilot/loop-prompt.md`](../tools/autopilot/loop-prompt.md) | Prompt of the autopilot loop (tick steps) | Before changing the loop |
| [`../tools/dev/README.md`](../tools/dev/README.md) | Developer tools table (`status.sh`, `janitor.sh`, `dashboard.sh`, `parity.sh`, ...), docs in `tools/dev/docs/`, matching skills | Before cleaning worktrees or using a dev tool |
| [`../tools/dev/SCHED.md`](../tools/dev/SCHED.md) | Codex scheduler `codex-sched.sh`: lanes, quota limit, environment | Before running several Codex calls |
| [`../tools/dev/hooks/README.md`](../tools/dev/hooks/README.md) | Claude Code hooks and how to register them | Before enabling or changing hooks |
| [`../tests/golden-inputs/README.md`](../tests/golden-inputs/README.md) | Oracle/golden workflow (`tools/oracle.ps1`) | Writing tests against C# behaviour |
| [`../tests/fixtures/README.md`](../tests/fixtures/README.md) | Image fixtures and decode-quality metrics (Vietnamese) | Writing image or decoder tests |

## Decisions and reviews

| File | Purpose | Read |
|---|---|---|
| [`adr/`](adr/) | Architecture decision records (R0001 UI framework, R0002 coexistence, R0003 concurrency and C# to Rust mapping, unit and `Different`-row ADRs); list in [`adr/README.md`](adr/README.md) | Relevant area; R0003 before any port |
| [`reviews/BACKLOG.md`](reviews/BACKLOG.md) | Review findings merged into one backlog with Codex prompts | Before fixing a review finding or picking cleanup work |

C# spec docs (read from the C# repo, not copied): `docs/architecture.md`, `docs/APP-MECHANISMS-VI.md`, `docs/adr/0001-0009`.
