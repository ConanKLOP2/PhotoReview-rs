#!/usr/bin/env bash
# Small process/lock helpers shared by codex-pipeline.sh and unit-pr.sh and covered by test/proc-selftest.sh (review autopilot M5, M6).

# kill_tree <pid>: terminates the msys/POSIX descendants of <pid> first (a bash subshell defers its TERM trap until its foreground child
# exits, so the child must go first), then <pid> itself (TERM, then KILL when it is still alive after ~2 s). Only PIDs this script
# started are passed in; never kills by image name. Native Windows children (codex.exe, cargo.exe) are not visible to msys `ps` as
# children and are NOT reached; they end by their own timeout (known limitation, review autopilot M6).
_kids() { { ps -o pid= --ppid "$1" 2>/dev/null || ps -e 2>/dev/null | awk -v pp="$1" 'NR>1 && $2==pp{print $1}'; } | tr -d ' '; }
kill_tree() {
  local p="$1" c k i
  [ -n "$p" ] || return 0
  for c in $(_kids "$p"); do
    for k in $(_kids "$c"); do kill "$k" 2>/dev/null; done
    kill "$c" 2>/dev/null
  done
  kill "$p" 2>/dev/null
  for i in 1 2 3 4; do kill -0 "$p" 2>/dev/null || return 0; sleep 0.5; done
  kill -9 "$p" 2>/dev/null
  return 0
}

# A lock is one file holding the owner's pid, created with noclobber (an exclusive create inside bash). External `mkdir` is not used
# as a lock: uutils mkdir before 0.11 lets two concurrent callers both succeed (uutils/coreutils#13970). A lock DIRECTORY with a
# `pid` file, as older revisions of these scripts wrote it, is still understood so that it blocks while its owner lives.
lock_claim() { (set -o noclobber; printf '%s\n' "$2" > "$1") 2>/dev/null; }   # lock_claim <lock> <pid>
lock_owner() {   # lock_owner <lock>: prints the recorded pid, or nothing
  local f="$1" p=""
  [ -d "$f" ] && f="$f/pid"
  { IFS= read -r p < "$f"; } 2>/dev/null
  printf '%s' "$p"
}
lock_release() { [ "$(lock_owner "$1")" = "$2" ] && rm -rf -- "$1"; }          # lock_release <lock> <pid>: only the owner's own lock

# lock_stale <lock>: 0 when the lock is stale: its recorded pid is dead, or it names no pid and is over a minute old (the holder died
# between the create and the pid write). A fresh lock without a pid is NOT stale (the holder is probably about to write it). The pid
# is read again at the end: the lock may have changed hands while it was being judged.
lock_stale() {
  local l="$1" op
  [ -e "$l" ] || return 1
  op="$(lock_owner "$l")"
  case "$op" in
    ''|*[!0-9]*) [ -n "$(find "$l" -maxdepth 0 -mmin +"${LOCK_GRACE_MIN:-1}" 2>/dev/null)" ] || return 1;;
    *) kill -0 "$op" 2>/dev/null && return 1;;
  esac
  [ -e "$l" ] && [ "$(lock_owner "$l")" = "$op" ]
}

# lock_reclaim <lock>: removes a stale lock. Only the holder of the guard <lock>.reap may remove another process's lock, and it judges
# the lock again under that guard, so a lock claimed in the meantime is never removed or moved. Returns 0 when the caller may retry
# lock_claim. A guard left by a killed reclaimer is never removed automatically (that would reopen the race); it is reported.
lock_reclaim() {
  local l="$1" g="$1.reap" rc=1
  lock_stale "$l" || return 1
  if ! lock_claim "$g" "$BASHPID"; then
    lock_stale "$g" && echo "lock guard $g was left by a dead process; delete it by hand" >&2
    return 1
  fi
  if lock_stale "$l"; then rm -rf -- "$l" && rc=0; fi
  lock_release "$g" "$BASHPID"
  return "$rc"
}

# Paths the owned-files check ignores: Codex's own scratch files in the repo root and cargo target dirs (review autopilot L7: a root
# file merely named like `target.rs` or `.codex-x/` content is no longer exempt).
GATE_IGNORE_RE='^(\.codex-[^/]*$|target(-[^/]*)?/)'
