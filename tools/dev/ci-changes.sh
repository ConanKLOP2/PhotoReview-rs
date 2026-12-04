#!/usr/bin/env bash
# Decides whether the Rust jobs of .github/workflows/ci.yml are needed. Prints the reason, then `rust=true` or `rust=false`
# as the last line. Every doubt means `rust=true`. Selftest: tools/dev/test/ci-changes-selftest.sh.
#
#   ci-changes.sh pull_request <base branch>   changes of the pull request against its base
#   ci-changes.sh push                         changes since the last SUCCESSFUL push run of ci.yml on master, so that a
#                                              red, cancelled or replaced run never lets its code go unchecked
#   ci-changes.sh <any other event>            always rust=true
#
# Needs the full history, and for `push` also GITHUB_REPOSITORY, GH_TOKEN and `actions: read`.
set -u
GH_BIN=${GH_BIN:-gh}
done_(){ echo "$2"; echo "rust=$1"; exit 0; }

event=${1:-}
case "$event" in
  pull_request)
    [ -n "${2:-}" ] || done_ true 'No base branch given'
    git fetch -q --no-tags origin "$2" || done_ true "Cannot fetch the base branch $2"
    range="origin/$2...HEAD"
    ;;
  push)
    base=$("$GH_BIN" api "repos/${GITHUB_REPOSITORY:-}/actions/workflows/ci.yml/runs?branch=master&event=push&status=success&per_page=1" \
      --jq '.workflow_runs[0].head_sha // empty') || done_ true 'Cannot read the last successful master run'
    [ -n "$base" ] || done_ true 'No successful master run found'
    git merge-base --is-ancestor "$base" HEAD 2>/dev/null || done_ true "Last successful master run $base is not behind HEAD"
    echo "Comparing with the last successful master run: $base"
    range="$base..HEAD"
    ;;
  *) done_ true "Event '$event' always runs everything";;
esac

# --no-renames: a file moved out of crates/ must still show its old path.
files=$(git -c core.quotepath=false diff --no-renames --name-only "$range") || done_ true "Cannot list the changes of $range"
[ -n "$files" ] || done_ true 'No changed files found'
echo "$files"

# Not Rust relevant: docs/, tools/ (scripts, oracle sources, autopilot), markdown anywhere, agent files and the other workflows.
other=$(printf '%s\n' "$files" | grep -vE '^(docs/|tools/|\.claude/|\.agents/)|\.md$|^\.github/workflows/(native-nightly|release)\.yml$')
# This script decides what is skipped, so a change of it runs everything.
forced=$(printf '%s\n' "$files" | grep -E '^tools/dev/ci-changes\.sh$')
# Files under docs/ and tools/ that Rust tests read (ui_parity_map, pr-libraw include_str!). Pull requests
# skip the Rust jobs for them, so the master run is where a break shows: it must not be skipped.
inputs=''
[ "$event" = push ] && inputs=$(printf '%s\n' "$files" | grep -E '^(docs/PARITY\.md$|tools/dev/make-synthetic-raw\.py$)')
needed=$(printf '%s\n%s\n%s\n' "$other" "$forced" "$inputs" | grep -v '^$')
if [ -n "$needed" ]; then
  echo 'Rust jobs needed because of:'
  done_ true "$needed"
fi
done_ false 'Only files that no Rust job reads changed: Rust jobs skipped'
