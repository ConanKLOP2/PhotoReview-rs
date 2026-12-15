# union-merge: which shared files may use `merge=union`

Decision: **no file is union-merged yet**. `.gitattributes` only carries the comment that records this.
A union merge keeps both sides of a clash and NEVER reports a conflict, so a wrong result is silent.

Replay evidence (`git merge-file` with and without `--union`; the selftest proves the same behaviour in a temp repo):
- Only `docs/PARITY.md` had real merge commits touching a file on both sides (8 of 34 merges): union identical to the resolved result in 7, differs in 1. PRs are squash-merged, so the other files have none.
- Parallel replay of consecutive squash commits: pure appends are safe (PROPOSED-DECISIONS 17/17, contracts/README 24/24, task_on_progress 30/31, PARITY 11/11); in-place row edits often differ (PROPOSED-DECISIONS 4 of 10, contracts/README 1 of 9, SYNC-LEDGER 1 of 3, task_on_progress 21 of 30, PARITY 22 of 103), with duplicated rows.
- Real failure shape: an edited row kept next to its old version.

Why none: every file has in-place row edits; where an edit meets another change nearby, union keeps the stale row.
Pure appends are always safe, so if the team stops editing rows in place the policy can be revisited.

To enable a file later: add `<path> merge=union` to `.gitattributes` and the path to the approved list in `tools/dev/test/union-merge-selftest.sh`.
Risk if enabled: always re-read the merged file (look for duplicated or stale rows); `docs/PARITY.md` must never be listed.
Check: `bash tools/dev/test/union-merge-selftest.sh` (needs real git; env `GIT_BIN` overrides the binary).
