#!/usr/bin/env bash
# Selftest of tools/dev/ci-changes.sh: throwaway repositories and a fake gh.
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"; tmp=$(mktemp -d); fails=0
command -v cygpath >/dev/null 2>&1 && tmp=$(cygpath -m "$tmp")
ok(){ echo "ok $1"; }; bad(){ echo "FAIL $1"; printf '%s\n' "$text" | sed 's/^/     /'; fails=$((fails+1)); }
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL="$tmp/gitconfig"
printf '[core]\n\tautocrlf = false\n' > "$tmp/gitconfig"
cat > "$tmp/gh.sh" <<'EOF'
#!/bin/sh
[ -n "$FAKE_GH_FAILS" ] && exit 1
case "$*" in *'status=success'*) printf '%s\n' "$FAKE_BASE";; *) exit 1;; esac
EOF
chmod +x "$tmp/gh.sh"
export GH_BIN="$tmp/gh.sh" GITHUB_REPOSITORY=o/r FAKE_GH_FAILS='' FAKE_BASE=''

n=0
# fixture: a clone whose master holds one base commit with a code file; $base is that commit.
fixture(){
  n=$((n+1)); r="$tmp/$n/work"
  git init -q --bare -b master "$tmp/$n/origin.git"; git init -q -b master "$r"
  mkdir -p "$r/crates"; seq 1 30 > "$r/crates/a.rs"; git -C "$r" add -A; git -C "$r" commit -qm base
  git -C "$r" remote add origin "$tmp/$n/origin.git"; git -C "$r" push -q origin master
  base=$(git -C "$r" rev-parse HEAD); FAKE_BASE=$base; FAKE_GH_FAILS=''
}
commit(){ for f in "$@"; do mkdir -p "$r/$(dirname "$f")"; echo "$n $f" >> "$r/$f"; done; git -C "$r" add -A; git -C "$r" commit -qm change; }
# expect <label> <true|false> <args of ci-changes.sh>
expect(){
  label=$1; want=$2; shift 2
  text=$(cd "$r" && bash "$ROOT/tools/dev/ci-changes.sh" "$@" 2>&1); code=$?
  if [ "$code" = 0 ] && [ "$(printf '%s\n' "$text" | tail -n 1)" = "rust=$want" ]; then ok "$label"; else bad "$label (exit $code, wanted rust=$want)"; fi
}
pr(){ git -C "$r" switch -qc topic; commit "$@"; }

fixture; pr docs/x.md README.md tools/dev/x.sh .claude/settings.json .agents/skills/s/SKILL.md .github/workflows/native-nightly.yml .github/workflows/release.yml
expect 'pr: documents, tools, agent files and other workflows skip' false pull_request master
for f in crates/b.rs Cargo.lock .github/workflows/ci.yml assets/x.json tests/fixtures/x.bin rust-toolchain.toml deny.toml tools/dev/ci-changes.sh; do
  fixture; pr docs/x.md "$f"; expect "pr: $f runs everything" true pull_request master
done
fixture; pr docs/PARITY.md; expect 'pr: PARITY.md alone still skips' false pull_request master
fixture; git -C "$r" switch -qc topic; mkdir -p "$r/docs"; git -C "$r" mv crates/a.rs docs/a.rs; git -C "$r" commit -qm move
expect 'pr: a file moved out of crates/ runs everything' true pull_request master
fixture; pr docs/x.md; expect 'pr: unknown base branch runs everything' true pull_request nosuch
expect 'pr: missing base branch runs everything' true pull_request

fixture; commit docs/x.md task_on_progress.md; expect 'push: documents only since the last green run skip' false push
fixture; commit crates/b.rs; commit docs/x.md; expect 'push: code of a replaced or red run is still checked' true push
fixture; commit crates/b.rs; FAKE_BASE=$(git -C "$r" rev-parse HEAD); commit docs/x.md; expect 'push: code before the last green run is not repeated' false push
for f in docs/PARITY.md tools/dev/make-synthetic-raw.py; do
  fixture; commit "$f"; expect "push: Rust test input $f runs everything" true push
done
fixture; commit docs/x.md; FAKE_GH_FAILS=1; expect 'push: gh failure runs everything' true push
fixture; commit docs/x.md; FAKE_BASE=''; expect 'push: no green run runs everything' true push
fixture; commit docs/x.md; FAKE_BASE=0123456789012345678901234567890123456789; expect 'push: unknown base commit runs everything' true push
fixture; commit docs/x.md; FAKE_BASE=$(git -C "$r" rev-parse HEAD); expect 'push: nothing changed (a re-run) runs everything' true push
git -C "$r" reset -q --hard "$base"; expect 'push: base ahead of HEAD runs everything' true push
fixture; commit docs/x.md; expect 'manual run runs everything' true workflow_dispatch

rm -rf "$tmp"; if [ "$fails" -eq 0 ]; then echo 'selftest PASSED'; else echo "selftest $fails FAILED"; fi; exit "$fails"
