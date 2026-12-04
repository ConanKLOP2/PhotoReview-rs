---
name: post-merge
description: Use after a PR was squash-merged, to verify content is in master and clean up the branch, worktree and target dirs.
---

Per AGENTS.md "Git" and "Build artifact hygiene". Input: the PR number or branch name.

1. From a checkout other than the PR's worktree, run the dry-run `bash tools/dev/post-merge.sh <n>` (docs: `tools/dev/docs/post-merge.md`). It checks that the PR is merged, that its content is in `origin/master`, and that no commit, uncommitted file, open PR or running process would be lost.
2. On `REFUSE`, stop and report the reason. Do not work around it with manual deletes.
3. Show the plan, then run it again with `--apply`.
4. Remove `target-*` dirs outside the worktree that this branch used, after making sure no `cargo`/`rustc`/`cargo-mutants` process uses them. Never kill processes you did not start.
5. Update `task_on_progress.md` (date, PR merged, next steps) and mention it; do not claim anything unverified.

For a broader inventory use `/janitor` instead. Report in Vietnamese.
