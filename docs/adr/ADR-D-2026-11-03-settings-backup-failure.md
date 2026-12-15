# ADR-D-2026-11-03-settings-backup-failure: Save is refused when the backup of a newer-build config.json fails (P-66)

- **Status:** Accepted. Owner confirmed option A of `P-66` in `docs/PROPOSED-DECISIONS.md` (2026-11-01); code merged in PR #530 (`be6b278`, BACKLOG G27).
- **PARITY row:** `D-settings-newer-backup-failure` in `docs/PARITY.md`
- **Decision owner:** owner

## Context
When `config.json` was written by a newer build (`newer_file_on_disk` set at load), `SettingsStore::save` copies it to a `.newer-` backup before overwriting it with version 4, dropping unknown fields. C# `SettingsStore.BackupNewerConfig` is best effort: if the copy fails, C# still writes version 4.

## Decision
In `crates/pr-core/src/settings/store.rs`, `backup_newer_config` returns `io::Result<()>`. If the existence check, backup name pick or copy fails, it logs a warning and returns the error; `persist` maps it to `SettingsSaveError::Io` and returns before writing. The newer file stays untouched and `newer_file_on_disk` stays set; the flag is cleared only after the atomic write succeeds, so the next Save retries the backup. Pruning of old backups only logs and never blocks the save.

## Consequences
- Unknown fields of a newer build are never silently lost; while the backup keeps failing, the user cannot save settings (nothing is lost).
- Rust differs from C# only on this failure path.
- Not chosen: B keep the C# best effort; C keep settings in memory only.
- Undo: restore the early returns so `backup_newer_config` returns `()` and `persist` clears the flag regardless.
- Tests: `crates/pr-core/tests/settings_store.rs`: `save_when_newer_backup_fails_refuses_to_overwrite_and_reports_the_error`, `save_after_failed_newer_backup_retries_the_backup_and_keeps_the_unknown_fields_there`, `save_when_backup_succeeds_but_write_fails_keeps_the_flag_for_the_next_save`.
- Sources: `docs/PROPOSED-DECISIONS.md` row `P-66`; `FIX-G27-CONFIG-2026-11-01`; PR #530.
