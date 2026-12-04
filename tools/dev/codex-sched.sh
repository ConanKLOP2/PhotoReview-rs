#!/usr/bin/env bash
set -u
SELF_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SELF_DIR/../.." && pwd)"
STATE="${SCHED_STATE_DIR:-$REPO/tools/autopilot/state/sched}"
MAX_LANES="${MAX_LANES:-2}"; QUOTA_MAX="${QUOTA_MAX:-95}"; RESERVE="${RESERVE:-10}"
CALL_TIMEOUT="${CALL_TIMEOUT:-2400}"; KILL_AFTER="${KILL_AFTER:-30}"; USAGE_SCRIPT="${USAGE_SCRIPT:-$REPO/tools/autopilot/codex-usage.sh}"
CODEX_RUN="${CODEX_RUN:-$REPO/tools/autopilot/codex-run.sh}"; PY="${PY_BIN:-python}"
mkdir -p "$STATE"
alive() { kill -0 "$1" 2>/dev/null; }
slot_id() { b=${1##*/}; b=${b#slot-}; printf '%s' "${b%.lock}"; }
# A slot is one file (pid, worktree, start time) created with noclobber, an exclusive
# create inside bash. External mkdir is not used as a lock: uutils mkdir before 0.11
# lets two concurrent callers both succeed (uutils/coreutils#13970).
claim() { (set -o noclobber; printf '%s\n' "$$" "${2:-}" "$(date +%s)" > "$1") 2>/dev/null; }
owner() { p=""; { IFS= read -r p < "$1"; } 2>/dev/null; printf '%s' "$p"; }
# Dead: the recorded pid is gone, or the file names no pid and is over a minute old. A
# fresh file without a pid is a claim still being written, so it counts as held. The pid
# is read again at the end: the file may have changed hands while it was being judged.
dead() {
  p=$(owner "$1")
  case "$p" in
    ''|*[!0-9]*) [ -f "$1" ] && [ -n "$(find "$1" -mmin +1 2>/dev/null)" ] || return 1;;
    *) if alive "$p"; then return 1; fi;;
  esac
  [ -f "$1" ] && [ "$(owner "$1")" = "$p" ]
}
release_if_mine() { [ -n "$1" ] && [ "$(owner "$1")" = "$$" ] && rm -f -- "$1"; }
release_slot() { release_if_mine "${SLOT:-}"; SLOT=""; }
# Only the holder of <slot>.reap may delete another process's slot, and it checks again
# under that guard, so a slot claimed in the meantime is never removed.
REAP=""; CLEAN=""
reap() {
  REAP="$1.reap"; reaped=1
  if claim "$REAP"; then
    if dead "$1"; then rm -f -- "$1" && reaped=0; fi
    release_if_mine "$REAP"
  fi
  REAP=""; return "$reaped"
}
CALL_PID=""; HEARTBEAT_PID=""
# A TERM sent to a subshell that has only just been forked can get lost (seen on Git Bash:
# an orphaned heartbeat), and a bare wait would then hang. Send it again, then use KILL.
stop_heartbeat() {
  i=0
  while kill "$HEARTBEAT_PID" 2>/dev/null; do
    i=$((i+1)); [ "$i" -lt 50 ] || { kill -9 "$HEARTBEAT_PID" 2>/dev/null || :; break; }
    sleep 0.1
  done
  wait "$HEARTBEAT_PID" 2>/dev/null || :
}
stop_call() {
  if [ -n "$HEARTBEAT_PID" ]; then stop_heartbeat; HEARTBEAT_PID=""; fi
  if [ -n "$CALL_PID" ]; then kill "$CALL_PID" 2>/dev/null || :; wait "$CALL_PID" 2>/dev/null || :; CALL_PID=""; fi
}
# The slot is released only after the call has ended, so no other lane starts beside it.
cleanup() { trap '' INT TERM HUP; stop_call; release_if_mine "$REAP"; release_if_mine "$CLEAN"; release_slot; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
usage_data() { bash "$USAGE_SCRIPT" "$QUOTA_MAX" 2>/dev/null | "$PY" -I -c 'import json,sys; d=json.load(sys.stdin); print("%s|%s|%s|%s"%(str(d.get("ok",False)).lower(),d.get("five_hour_used",""),d.get("five_hour_resets_at",""),d.get("weekly_used","")))' 2>/dev/null; }
quota_wait() {
  while :; do
    data=$(usage_data); ok=${data%%|*}; rest=${data#*|}; used=${rest%%|*}; rest=${rest#*|}; reset=${rest%%|*}; week=${rest#*|}
    if [ -n "$week" ] && awk -v w="$week" -v q="$QUOTA_MAX" 'BEGIN{exit !(w>=q)}'; then
      echo "SCHED: quota week used=$week max=$QUOTA_MAX stop"
      return 1
    fi
    allowed=0
    if [ "$ok" = true ] && [ -n "$used" ] && awk -v u="$used" -v r="$RESERVE" -v q="$QUOTA_MAX" 'BEGIN{exit !((u+r)<q)}'; then allowed=1; fi
    [ "$allowed" -eq 1 ] && return 0
    seconds="${QUOTA_SLEEP_OVERRIDE:-300}"
    if [ -z "${QUOTA_SLEEP_OVERRIDE:-}" ] && [ -n "$reset" ]; then epoch=$(date -d "$reset" +%s 2>/dev/null || true); now=$(date +%s); [ -n "$epoch" ] && seconds=$((epoch-now+120)); fi
    [ "$seconds" -lt 1 ] && seconds=1; [ "$seconds" -gt 1800 ] && seconds=1800
    echo "SCHED: quota unavailable (used=${used:-?} reset=${reset:-?}); sleeping ${seconds}s"; sleep "$seconds"
  done
}
acquire() {
  waited=0
  while :; do
    n=1; while [ "$n" -le "$MAX_LANES" ]; do
      # SLOT is set before the claim so that a signal arriving right after it still releases.
      SLOT="$STATE/slot-$n.lock"
      if claim "$SLOT" "$1" && [ "$(owner "$SLOT")" = "$$" ]; then return 0; fi
      if dead "$SLOT"; then reap "$SLOT" || :; fi
      SLOT=""
      n=$((n+1))
    done
    if [ "$waited" -eq 0 ]; then echo 'SCHED: waiting for a lane slot'; fi
    if [ $((waited % 300)) -eq 0 ] && [ "$waited" -gt 0 ]; then echo "SCHED: still waiting (${waited}s); see 'codex-sched.sh status' and 'clean'"; fi
    sleep "${SLOT_SLEEP_OVERRIDE:-30}"; waited=$((waited+30))
  done
}
thread_id() { "$PY" -I -c 'import json,sys
for line in open(sys.argv[1],encoding="utf-8",errors="replace"):
 try: d=json.loads(line)
 except Exception: continue
 if d.get("type")=="thread.started":
  x=d.get("thread_id") or d.get("thread",{}).get("id")
  if x: print(x); break' "$1" 2>/dev/null; }
contains_quota() { grep -Eiq 'rate.?limit|usage.?limit|quota' "$1" 2>/dev/null; }
run_task() {
  wt="$1" pf="$2" out="$3" sid="${4:-}"; rc=0; state=ok; resumes=0
  acquire "$wt"
  while :; do
    if ! quota_wait; then state=quota; rc=1; break; fi
    # Each invocation has its own stream and errors. Never accept a stale final
    # message from a previous attempt as evidence of successful completion.
    rm -f -- "$out"
    timeout -k "$KILL_AFTER" "$CALL_TIMEOUT" bash "$CODEX_RUN" "$wt" "$pf" "$out" "$sid" > "$out.jsonl" 2> "$out.err" &
    CALL_PID=$!
    (
      sleeper=""
      trap '[ -z "$sleeper" ] || kill "$sleeper" 2>/dev/null; exit 0' TERM INT
      while :; do
        sleep "${HEARTBEAT_SECONDS:-600}" & sleeper=$!
        wait "$sleeper" || exit 0
        echo "SCHED: heartbeat session=${sid:-pending} out=$out"
      done
    ) &
    HEARTBEAT_PID=$!
    wait "$CALL_PID"; rc=$?; CALL_PID=""
    stop_call
    [ -n "$sid" ] || sid=$(thread_id "$out.jsonl")
    if [ "$rc" -eq 0 ]; then if [ -f "$out" ]; then state=ok; else state=failed; rc=1; fi; break; fi
    if { contains_quota "$out.jsonl" || contains_quota "$out.err"; } && [ "$resumes" -lt 3 ] && [ -n "$sid" ]; then
      resumes=$((resumes+1)); state=quota
      pf="$out.resume.prompt"; printf '%s\n' 'CONTINUE: the previous call was cut by the usage limit; check git status/diff and finish the task' > "$pf"; continue
    fi
    state=failed
    break
  done
  release_slot; echo "SCHED: $state rc=$rc session=${sid:-none} out=$out"
  [ "$state" = ok ] && return 0; return 1
}
case "${1:-}" in
  run) [ "$#" -ge 4 ] || { echo 'usage: codex-sched.sh run <worktree> <prompt-file> <out-file> [session-id]' >&2; exit 2; }; run_task "$2" "$3" "$4" "${5:-}";;
  status) for f in "$STATE"/slot-*.lock; do [ -f "$f" ] || continue; { IFS= read -r p; IFS= read -r w; IFS= read -r start; } < "$f" 2>/dev/null; case "${start:-}" in ''|*[!0-9]*) age='?';; *) age=$(($(date +%s)-start));; esac; if dead "$f"; then a=no; else a=yes; fi; echo "slot $(slot_id "$f"): pid=${p:-?} alive=$a age=${age}s worktree=${w:-?}"; p="" w="" start=""; done; usage_data | "$PY" -I -c 'import sys; s=sys.stdin.read().strip(); print("quota: "+(s or "unavailable"))';;
  clean)
    # One clean at a time: two could each remove a guard the other had just seen replaced.
    CLEAN="$STATE/clean.lock"
    if ! claim "$CLEAN"; then echo "clean already running (pid $(owner "$CLEAN")); if it was killed, delete $CLEAN" >&2; CLEAN=""; exit 1; fi
    # A guard left by a killed reaper blocks reclaiming its slot; remove dead guards first.
    for g in "$STATE"/slot-*.lock.reap; do [ -f "$g" ] || continue; if dead "$g"; then rm -f -- "$g"; echo "removed guard ${g##*/}"; fi; done
    for f in "$STATE"/slot-*.lock; do [ -f "$f" ] || continue; if dead "$f" && reap "$f"; then echo "removed $(slot_id "$f")"; fi; done
    release_if_mine "$CLEAN"; CLEAN="";;
  *) echo 'usage: codex-sched.sh {run|status|clean}' >&2; exit 2;;
esac
