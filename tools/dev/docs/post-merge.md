# post-merge

Purpose: after a PR was squash-merged, check that its content is in `origin/master`, then remove the worktree,
the local branch and the remote branch of that one PR. For a broad inventory use `janitor.sh`.

```bash
bash tools/dev/post-merge.sh <PR number>            # dry-run: prints the checks and the plan
bash tools/dev/post-merge.sh <PR number> --apply    # removes
```

Run it from a checkout other than the worktree that is going to be removed.

It refuses (exit 1, nothing changed) when:

- the PR is not `MERGED`, its base is not `master`, it comes from a fork, or the branch is `master`, `main`,
  `gh-pages` or `release*`;
- the merge commit is not on `origin/master`, or merging the PR head into the parent of that commit
  (`git merge-tree`) does not give exactly the tree of that commit. A squash that was changed while merging is
  refused too: compare it by hand;
- an open PR uses the branch as head or base;
- the local branch has commits that are not in the PR head, or the remote branch is not at the PR head;
- the worktree is the main checkout, the one the tool runs in, locked, missing, dirty or holding untracked
  files, referred to by a running process, or the process list cannot be read.

Ignored files (build output) are deleted with the worktree; the plan lists them. `target-*` directories outside
the worktree and `task_on_progress.md` are not touched. The remote delete carries a lease on the checked commit.
If a removal step fails, the later steps are not run (exit 1).

Needs git 2.38 or newer (`merge-tree --write-tree`), `gh` and PowerShell for the process list. A process that
only has the worktree as its working directory is not seen by the process check.

Override dependencies with `GIT_BIN`, `GH_BIN`, `PS_BIN`, `PY_BIN`.
Selftest: `bash tools/dev/test/post-merge-selftest.sh` (temporary repository, fake `gh` and process list).
