# ADR: `unsafe` in `pr-core` and `pr-imaging` is grandfathered, new `unsafe` stays in the FFI crates (P-64)

Date: 2026-10-31

Status: PROPOSED, acted on, no user confirmation yet (proposal row `P-64` in `docs/PROPOSED-DECISIONS.md`). It takes the recommended option of question 4 of `ST-PARITY-SYNC4-2026-10-31`.

## Context

`AGENTS.md` (Coding conventions) lets `unsafe` live only in the FFI crates `pr-platform-win`, `pr-turbojpeg`, `pr-libraw` (plus the test-only Win32 ProcessStatus helper). `tools/dev/unsafe-audit.py` enforces it: rule A (a `SAFETY:` comment within 3 lines) and rule B (`unsafe` outside the allowed crates), with exceptions in `tools/dev/unsafe-audit.baseline`. Two other crates already contain `unsafe`, carried by baseline rule B:

| Crate | Production `src` lines | Test lines | Sites |
|---|---|---|---|
| `pr-core` | 9 | 0 | `io/journal_compaction_files.rs` (3), `io/physical.rs` (4), `text/dotnet_path.rs` (2): `extern "system"` declarations and calls |
| `pr-imaging` | 6 | 12 | `cache/atomic_file.rs` (2), `pixel_memory.rs` (2), `pixels.rs` (2); tests in `tests/pixel_memory.rs` |

## Decision (option 1 in its smallest form)

- The 9 production lines of `pr-core` and 6 of `pr-imaging` are a **closed, grandfathered set**.
- **No new `unsafe` in `pr-core` or `pr-imaging`.** A new site needs an ADR or a user decision first and lives in `pr-platform-win` when it is a Windows call. The baseline is not widened.
- Existing sites should gain a `// SAFETY:` comment when touched; the set only shrinks.
- `AGENTS.md` (unsafe line) and `tools/dev/docs/unsafe-audit.md` state this in one sentence each.

Not done here: `tools/dev/unsafe-audit.py` (`ALLOWED` default) and `tools/dev/unsafe-audit.baseline` are not edited; that is a follow-up code lane. Moving the sites into `pr-platform-win` stays possible later.

## Consequences

Documentation matches the repository; reviewers have a rule for new `unsafe` in the two crates. Undo: restore the previous `AGENTS.md` and audit-doc wording and mark this ADR rejected.
