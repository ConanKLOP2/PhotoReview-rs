# ADR-D-2026-12-05: the number culture is read from Windows NLS, not from ICU

Status: Proposed, acted on (2026-12-05, standing "run end to end" instruction; part of the P-489 fix, no separate user confirmation yet).

## Context

C# (baseline `6b14662f`) formats numbers with `CultureInfo.CurrentCulture`, whose data .NET takes from ICU, with the user's Windows overrides. The Rust shell never
published a culture, so every number was invariant (P-489). Rust has no culture library.

## Decision

`ShellStartup::run` reads the six `NumberCulture` fields once with `GetLocaleInfoEx` for the user locale (`shell_startup::locale::user_number_culture`) and publishes them
with `pr_l10n::localizer::set_number_culture`. An empty or missing field keeps its invariant value. A change of the Windows regional settings applies at the next start.
Files (config, journal, session, pipe, perf CSV, log) do not use this value.

## Consequences

NLS and ICU may disagree for some cultures (negative sign such as U+2212 or bidi marks, NaN and infinity symbols, a few decimal separators); the differences were not
measured against the C# app. Same precedent as the percent pattern (`D-percent-text-nls`). Proof: `crates/pr-shell/tests/ui_smoke_number_culture.rs`,
`crates/pr-platform-win/tests/shell_startup_locale.rs`.

## Undo

Remove the `set_number_culture` call in `ShellStartup::run` (every number is invariant again), or replace `number_culture_of` with an ICU lookup.
