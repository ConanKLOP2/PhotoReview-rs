# ADR-D-2026-12-24-startup-skip-redundant-work: Start-up skips three pieces of C# work that have no effect in Rust

- **Status:** Proposed, acted on (2026-12-24, optimisation package; no separate user confirmation).

## Context
1. `ShellWarmup.WarmSettingsParser` serialises and parses the default settings on a worker so that the C# JIT has compiled the parser before the real load. Native code has nothing to compile.
2. The C# `Context = new ShellStartupContext(...)` has no reader in the Rust shell (D-W8B6-22), yet building it cloned `AppSettings` on its own thread and kept the clone for the whole session.
3. `LanguageLoader` reads and parses the shipped `Languages\en.json` (81 KB) although the same catalog is embedded: English is always listed with the built-in names and the shipped English file is never an overlay.

## Decision
The shell no longer calls `warm_settings_parser` and no longer builds the context. `LanguageLoader` does not stat or read the file named `en.json` (ignoring case) in the shipped folder; the user folder is read as before. `warm_settings_parser`, `ShellStartupContext` and `build_startup_context` stay as tested library code.

## Consequences
Each start saves two threads, one `AppSettings` clone held for the session, one settings serialise/parse round trip, and one stat, read and parse of the shipped English file (also on every later `discover_languages` and `load`).

Differences from C#:
- The start-up mark `settingsParserWarm` is no longer emitted.
- A damaged or edited shipped `en.json` produces no warning.
- The shipped file is skipped by its name, so a shipped `en.json` whose `_meta.code` is another language is not listed. The shipped asset is synced from C# and declares `en`.

The parse of the embedded English catalog is unchanged.
