# Codex scheduler

Run `bash tools/dev/codex-sched.sh run <worktree> <prompt-file> <out-file> [session-id]` for a foreground call. `status` lists slots/quota; `clean` reclaims dead slots.

Environment: `MAX_LANES` (default 2), `QUOTA_MAX` (95), `RESERVE` (10), `CALL_TIMEOUT` (2400 seconds), `USAGE_SCRIPT`, `CODEX_RUN`. Tests also use `PY_BIN`, `QUOTA_SLEEP_OVERRIDE`, `SLOT_SLEEP_OVERRIDE`, `HEARTBEAT_SECONDS`, and an isolated `SCHED_STATE_DIR`.

The owner's limit is 95 % of both the five hour window and the week. A weekly limit stops immediately with state quota and exit 1; only the five hour limit waits. The scheduler gates every call, reserves quota, waits for resets, and caps concurrent lanes.

Use it instead of calling `codex-run.sh` directly: workflow driver agents that return early kill the Codex process. This wrapper holds the lane until completion and resumes usage limited sessions.

Each lane holds one slot file `slot-N.lock` (pid, worktree, start time), created with bash `noclobber` so that exactly one caller wins; `mkdir` is not used because uutils `mkdir` before 0.11 (Ubuntu 26.04) can let two concurrent callers both succeed ([uutils#13970](https://github.com/uutils/coreutils/issues/13970)). A slot is reclaimed when its pid is gone, or when it named no pid for over a minute, and only under a `slot-N.lock.reap` guard. A guard left by a killed process blocks that one reclaim until `clean` removes it; only one `clean` runs at a time (`clean.lock`, deleted by hand if a `clean` was killed). The slot records the scheduler's pid only: if the scheduler is killed with SIGKILL, its running Codex call is not counted. On INT, TERM or HUP the slot is released after the call has ended (`KILL_AFTER`, 30 seconds, then SIGKILL).

Codex stdout is captured in <out-file>.jsonl and stderr in <out-file>.err. The final agent message must be written by Codex to <out-file>; a zero exit without that file fails. Usage-limit retries resume the stream's session at most three times with a continuation prompt. A heartbeat is printed every ten minutes during each call.
