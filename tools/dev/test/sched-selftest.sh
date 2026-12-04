#!/usr/bin/env bash
set -u
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
SCHED="$ROOT/tools/dev/codex-sched.sh"
T=$(mktemp -d)
fails=0
check() { if [ "$1" = "$2" ]; then echo "PASS: $3"; else echo "FAIL: $3 expected=$2 actual=$1"; fails=$((fails+1)); fi; }
trap 'rm -rf "$T"' EXIT
export SCHED_STATE_DIR="$T/slots" USAGE_SCRIPT="$T/usage" CODEX_RUN="$T/run"
export T CALLS="$T/calls" USAGE_STATE="$T/usage-state" ACTIVE="$T/active"
export QUOTA_SLEEP_OVERRIDE=1 SLOT_SLEEP_OVERRIDE=1 CALL_TIMEOUT=60
cat > "$USAGE_SCRIPT" <<'EOF'
#!/usr/bin/env bash
if [ "${WEEK:-0}" -ge 95 ]; then
  echo '{"ok":true,"five_hour_used":10,"five_hour_resets_at":"2099-01-01 00:00","weekly_used":95,"weekly_resets_at":"2099-01-07 00:00"}'
elif [ -f "$USAGE_STATE" ] && [ "$(cat "$USAGE_STATE")" -gt 0 ]; then
  n=$(cat "$USAGE_STATE"); echo $((n-1)) > "$USAGE_STATE"
  echo '{"ok":false,"five_hour_used":99,"five_hour_resets_at":"2099-01-01 00:00","weekly_used":10,"weekly_resets_at":"2099-01-07 00:00"}'
  exit 1
else
  echo '{"ok":true,"five_hour_used":10,"five_hour_resets_at":"2099-01-01 00:00","weekly_used":10,"weekly_resets_at":"2099-01-07 00:00"}'
fi
EOF
# Intentionally not executable: the real usage script requires bash on Windows.
chmod -x "$USAGE_SCRIPT"
cat > "$CODEX_RUN" <<'EOF'
#!/usr/bin/env bash
sid="${4:-}"
printf 'call|%s|%s\n' "$sid" "$2" >> "$CALLS"
if [ -n "$sid" ]; then
  [ "$sid" = same-session ] || exit 42
  grep -q '^CONTINUE:' "$2" || exit 43
fi
echo '{"type":"thread.started","thread_id":"same-session"}'
case "${MODE:-ok}" in
 resume|fail3|stderr)
  if [ "$MODE" = fail3 ] || [ -z "$sid" ]; then
    if [ "$MODE" = stderr ]; then echo 'usage limit reached' >&2
    else echo '{"type":"error","message":"usage limit reached"}'; fi
    exit 1
  fi;;
 serial)
  if ! (set -o noclobber; : > "$ACTIVE") 2>/dev/null; then echo overlap >> "$CALLS"; exit 44; fi
  echo start >> "$CALLS"
  # Keep the slot until the other lane has reported that it waits (bounded).
  i=0; while ! grep -qs 'waiting for a lane slot' "$T/o1.log" "$T/o2.log" && [ "$i" -lt 150 ]; do sleep 0.1; i=$((i+1)); done
  echo end >> "$CALLS"; rm -f "$ACTIVE";;
 hold)
  sleep 30;;
 term)
  # Records, when told to stop, whether the lane still holds its slot.
  trap 'if [ -f "$SCHED_STATE_DIR/slot-1.lock" ]; then echo held; else echo released; fi > "$T/at-term"; kill "$s" 2>/dev/null; exit 1' TERM
  sleep 30 & s=$!; : > "$T/ready"; wait "$s";;
 steal)
  printf '%s\n' "$FOREIGN" other 0 > "$SCHED_STATE_DIR/slot-1.lock";;
 failure) echo 'sandbox failure' >&2; exit 7;;
 missing) echo '{"type":"turn.completed","usage":{}}'; exit 0;;
esac
echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
echo '{"type":"turn.completed","usage":{}}'
printf 'done\n' > "$3"
EOF
printf prompt > "$T/prompt"
# The timeout only guards against a hang; it is wide because a loaded Windows machine is slow.
run() { timeout 120 bash "$SCHED" run "$T/wt" "$T/prompt" "$T/$1" > "$T/$1.log" 2>&1; }
: > "$CALLS"
MODE=serial MAX_LANES=1 CALL_TIMEOUT=60 run o1 & p1=$!
MODE=serial MAX_LANES=1 CALL_TIMEOUT=60 run o2 & p2=$!
wait "$p1"; check "$?" 0 'lane one exits ok'
wait "$p2"; check "$?" 0 'lane two exits ok'
events=$(grep -E '^(start|end|overlap)$' "$CALLS" | tr '\n' ' ')
check "$events" 'start end start end ' 'MAX_LANES=1 serializes actual call lifetimes'
grep -q 'waiting for a lane slot' "$T"/o[12].log; check "$?" 0 'second lane really waited'
: > "$CALLS"
MODE=resume run o3; check "$?" 0 'usage-limited call resumes successfully'
check "$(grep -c '^call|' "$CALLS")" 2 'one initial call and one resume'
grep -q '^call|same-session|.*o3.resume.prompt$' "$CALLS"; check "$?" 0 'same session and resume prompt passed in arguments'
grep -q 'SCHED: ok.*session=same-session' "$T/o3.log"; check "$?" 0 'session comes from stdout thread.started'
grep -q 'thread.started' "$T/o3.jsonl"; check "$?" 0 'stdout stream captured'
check "$(cat "$T/o3")" done 'final message is separate from stream'
grep -q 'thread.started' "$T/o3.log"; check "$?" 1 'Codex stream not printed'
: > "$CALLS"
MODE=fail3 run o4; check "$?" 1 'three failed resumes return failure'
check "$(grep -c '^call|' "$CALLS")" 4 'at most three resumes after initial call'
check "$(grep -c '^call|same-session|' "$CALLS")" 3 'all retries use same session'
grep -q 'SCHED: failed' "$T/o4.log"; check "$?" 0 'exhausted resumes state failed'
echo 1 > "$USAGE_STATE"
MODE=ok run o5; check "$?" 0 'five hour quota recovers'
grep -q 'sleeping 1s' "$T/o5.log"; check "$?" 0 'five hour quota waits using override'
: > "$CALLS"
WEEK=95 run o6; check "$?" 1 'weekly quota exits one'
grep -q 'SCHED: quota week.*stop' "$T/o6.log"; check "$?" 0 'weekly stop explained'
grep -q 'SCHED: quota rc=1' "$T/o6.log"; check "$?" 0 'weekly final state quota'
grep -q sleeping "$T/o6.log"; check "$?" 1 'weekly quota never sleeps'
check "$(wc -l < "$CALLS")" 0 'weekly quota never calls Codex'
echo 99999999 > "$SCHED_STATE_DIR/slot-1.lock"
MAX_LANES=1 MODE=ok run o7; check "$?" 0 'dead-pid slot reclaimed by acquire'
check "$(find "$SCHED_STATE_DIR" -name 'slot-*' | wc -l)" 0 'completed call releases reclaimed slot'
# Waits (bounded) until a command succeeds.
until_ok() { i=0; while ! "$@" 2>/dev/null && [ "$i" -lt 300 ]; do sleep 0.1; i=$((i+1)); done; "$@" 2>/dev/null; }
# env resets SIGINT disposition before bash, unlike a bare asynchronous bash.
MODE=hold HEARTBEAT_SECONDS=0.1 CALL_TIMEOUT=60 env --default-signal=INT bash "$SCHED" run "$T/wt" "$T/prompt" "$T/o8" > "$T/o8.log" 2>&1 & lane=$!
until_ok grep -q heartbeat "$T/o8.log"; kill -INT "$lane"; wait "$lane"
check "$?" 130 'actual SIGINT exits 130'
check "$(find "$SCHED_STATE_DIR" -name 'slot-*' | wc -l)" 0 'SIGINT releases slot'
grep -q heartbeat "$T/o8.log"; check "$?" 0 'heartbeat emitted during active call'
MODE=missing run o9; check "$?" 1 'zero exit without final message fails'
grep -q 'SCHED: failed' "$T/o9.log"; check "$?" 0 'missing output final state failed'
echo stale > "$T/o10"
MODE=missing run o10; check "$?" 1 'stale output cannot hide missing final message'
MODE=failure run o11; check "$?" 1 'ordinary CLI error fails'
grep -q 'SCHED: failed rc=7' "$T/o11.log"; check "$?" 0 'non-quota error never reported ok'
check "$(cat "$T/o11.err")" 'sandbox failure' 'stderr captured separately'
MODE=stderr run o12; check "$?" 0 'quota errors on stderr also resume'
MODE=term CALL_TIMEOUT=60 bash "$SCHED" run "$T/wt" "$T/prompt" "$T/o13" > "$T/o13.log" 2>&1 & lane=$!
until_ok test -f "$T/ready"; kill -TERM "$lane"; wait "$lane"
check "$?" 143 'SIGTERM exits 143'
check "$(cat "$T/at-term")" held 'slot stays held until the call is told to stop'
check "$(find "$SCHED_STATE_DIR" -name 'slot-*' | wc -l)" 0 'SIGTERM releases slot'

# --- slot lock ---
S="$SCHED_STATE_DIR"; L="$S/slot-1.lock"
slots() { find "$S" -name 'slot-*' | wc -l; }
# Runs a lane against a prepared state, in the background, until it reports that it waits.
start_waiting() {
  MAX_LANES=1 MODE=ok run "$1" & lane=$!
  i=0
  while ! grep -q 'waiting for a lane slot' "$T/$1.log" 2>/dev/null && [ "$i" -lt 200 ]; do sleep 0.1; i=$((i+1)); done
  grep -q 'waiting for a lane slot' "$T/$1.log"; check "$?" 0 "$2: lane waits"
}
finish() { wait "$lane"; check "$?" 0 "$1: lane runs once the slot is free"; check "$(slots)" 0 "$1: nothing left behind"; }

# An mkdir that never refuses an existing directory (uutils/coreutils#13970).
mkdir -p "$T/bin"; REAL_MKDIR=$(command -v mkdir)
printf '#!/usr/bin/env bash\nexec "%s" -p "$@"\n' "$REAL_MKDIR" > "$T/bin/mkdir"; chmod +x "$T/bin/mkdir"
printf '%s\n' "$$" held 0 > "$L"
PATH="$T/bin:$PATH" start_waiting l1 'non-exclusive mkdir'
check "$(owner_line=; IFS= read -r owner_line < "$L"; echo "$owner_line")" "$$" 'non-exclusive mkdir: live slot kept'
rm -f "$L"; finish 'non-exclusive mkdir'

: > "$L"
start_waiting l2 'claim without pid yet'
[ -f "$L" ] && [ ! -s "$L" ]; check "$?" 0 'claim without pid yet: not stolen'
rm -f "$L"; finish 'claim without pid yet'

echo 99999999 > "$L"; echo "$$" > "$L.reap"
start_waiting l3 'reap guard held'
check "$(cat "$L")" 99999999 'reap guard held: dead slot left to the guard holder'
rm -f "$L.reap"; finish 'reap guard held'

: > "$L"; touch -d '5 minutes ago' "$L"
MAX_LANES=1 MODE=ok run l4; check "$?" 0 'old empty slot reclaimed'

FOREIGN=$$ MAX_LANES=1 MODE=steal run l5; check "$?" 0 'call with a replaced slot exits ok'
check "$(head -n 1 "$L")" "$$" 'release leaves a slot owned by another pid'
rm -f "$L"

echo 99999999 > "$S/slot-1.lock"; printf '%s\n' "$$" wt-live 0 > "$S/slot-2.lock"; : > "$S/slot-3.lock"
: > "$S/slot-4.lock"; touch -d '5 minutes ago' "$S/slot-4.lock"
echo 99999999 > "$S/slot-5.lock"; echo 99999999 > "$S/slot-5.lock.reap"
bash "$SCHED" status > "$T/status.log" 2>&1
grep -q "^slot 1: pid=99999999 alive=no" "$T/status.log"; check "$?" 0 'status shows a dead slot'
grep -q "^slot 2: pid=$$ alive=yes .*worktree=wt-live" "$T/status.log"; check "$?" 0 'status shows a live slot'
grep -q "^slot 3: pid=? alive=yes" "$T/status.log"; check "$?" 0 'status counts a fresh empty slot as held'
bash "$SCHED" clean > "$T/clean.log" 2>&1; check "$?" 0 'clean exits ok'
check "$(cd "$S" && ls | tr '\n' ' ')" 'slot-2.lock slot-3.lock ' 'clean keeps only held slots'


# The slot changes hands between the first look and the reap guard: the re-check keeps it.
rm -f "$S"/*; mkdir -p "$T/shim-date" "$T/shim-find" "$T/shim-rm"
REAL_DATE=$(command -v date); REAL_FIND=$(command -v find); REAL_RM=$(command -v rm)
export LIVE=$$
cat > "$T/shim-date/date" <<EOF
#!/usr/bin/env bash
[ -f "\$SCHED_STATE_DIR/clean.lock" ] && printf '%s\n' "\$LIVE" new 0 > "\$SCHED_STATE_DIR/slot-1.lock"
exec "$REAL_DATE" "\$@"
EOF
# A guard changes hands while it is being judged: it is read again before the verdict.
cat > "$T/shim-find/find" <<EOF
#!/usr/bin/env bash
out=\$("$REAL_FIND" "\$@")
case "\$1" in *.reap) printf '%s\n' "\$LIVE" > "\$1";; esac
printf '%s\n' "\$out"
EOF
# TERM arrives while the reap guard is held.
cat > "$T/shim-rm/rm" <<EOF
#!/usr/bin/env bash
"$REAL_RM" "\$@"
case "\${!#}" in */slot-1.lock) kill -TERM "\$PPID";; esac
EOF
chmod +x "$T"/shim-*/*

echo 99999999 > "$L"
PATH="$T/shim-date:$PATH" bash "$SCHED" clean > "$T/clean2.log" 2>&1
check "$(head -n 1 "$L")" "$$" 'reap re-checks the slot under the guard'
rm -f "$S"/*

: > "$L.reap"; touch -d '5 minutes ago' "$L.reap"
PATH="$T/shim-find:$PATH" bash "$SCHED" clean > "$T/clean3.log" 2>&1
check "$(head -n 1 "$L.reap")" "$$" 'a guard that changed hands is kept'
rm -f "$S"/*

echo 99999999 > "$L"
PATH="$T/shim-rm:$PATH" bash "$SCHED" clean > "$T/clean4.log" 2>&1
check "$?" 143 'TERM during a reap exits 143'
check "$(ls "$S")" '' 'TERM during a reap leaves no guard or clean lock'

echo "$$" > "$S/clean.lock"; echo 99999999 > "$L"
bash "$SCHED" clean > "$T/clean5.log" 2>&1; check "$?" 1 'a second clean refuses to run'
[ -f "$L" ] && [ -f "$S/clean.lock" ]; check "$?" 0 'a refused clean changes nothing'
rm -f "$S"/*

printf '\n' > "$L"; touch -d '5 minutes ago' "$L"
MAX_LANES=1 MODE=ok run l6; check "$?" 0 'old slot without a readable pid reclaimed'

if [ "$fails" -eq 0 ]; then echo 'selftest PASSED'; else echo "selftest $fails FAILED"; fi
exit "$fails"
