#!/usr/bin/env bash
# Selftest of tools/dev/post-merge.sh: a throwaway repo with a bare origin, a fake gh and a fake process list.
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"; tmp=$(mktemp -d); fails=0
command -v cygpath >/dev/null 2>&1 && tmp=$(cygpath -m "$tmp")
ok(){ echo "ok $1"; }; bad(){ echo "FAIL $1"; printf '%s\n' "${text:-}" | sed 's/^/     /'; fails=$((fails+1)); }
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL="$tmp/gitconfig"
printf '[core]\n\tautocrlf = false\n' > "$tmp/gitconfig"
mkdir -p "$tmp/bin"
cat > "$tmp/bin/gh.sh" <<'EOF'
#!/bin/sh
case "$*" in 'pr view'*) cat "$FIX/view.json";; 'pr list'*) cat "$FIX/open.json";; *) exit 1;; esac
EOF
cat > "$tmp/bin/ps.sh" <<'EOF'
#!/bin/sh
cat "$FIX/procs.txt"
EOF
chmod +x "$tmp/bin"/*
export FIX="$tmp" GH_BIN="$tmp/bin/gh.sh" PS_BIN="$tmp/bin/ps.sh"

# fixture <name>: main checkout with the tool, a squash-merged branch "feat/x" in its own worktree, master moved on first.
fixture(){
  d="$tmp/$1"; o="$d/origin.git"; r="$d/main"; w="$r/.claude/worktrees/x"
  git init -q --bare -b master "$o"; git init -q -b master "$r"
  mkdir -p "$r/tools/dev"; cp "$ROOT/tools/dev/post-merge.sh" "$r/tools/dev/"
  printf 'one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n' > "$r/f.txt"; printf '.claude/\ntarget/\n' > "$r/.gitignore"
  git -C "$r" add -A; git -C "$r" commit -qm base; git -C "$r" remote add origin "$o"; git -C "$r" push -q origin master
  git -C "$r" worktree add -q "$w" -b feat/x
  sed -i 's/^one$/ONE/' "$w/f.txt"; git -C "$w" commit -qam change; git -C "$w" push -q origin feat/x
  head=$(git -C "$w" rev-parse HEAD)
  sed -i 's/^eight$/EIGHT/' "$r/f.txt"; git -C "$r" commit -qam other
  git -C "$r" merge -q --squash feat/x >/dev/null 2>&1; git -C "$r" commit -qm 'squash (#7)'; git -C "$r" push -q origin master
  merge=$(git -C "$r" rev-parse HEAD)
  view MERGED "$head" "$merge"; echo '[]' > "$tmp/open.json"; echo 'C:/Windows/explorer.exe explorer' > "$tmp/procs.txt"
}
view(){ printf '{"state":"%s","headRefName":"feat/x","headRefOid":"%s","baseRefName":"master","mergeCommit":{"oid":"%s"},"isCrossRepository":false}\n' "$1" "$2" "$3" > "$tmp/view.json"; }
tool(){ text=$(cd "$r" && bash tools/dev/post-merge.sh "$@" 2>&1); code=$?; }
intact(){ [ -d "$w" ] && git -C "$r" rev-parse -q --verify refs/heads/feat/x >/dev/null && git -C "$o" rev-parse -q --verify refs/heads/feat/x >/dev/null; }
# refused <label> <text expected in the output>: --apply must exit 1, say why and leave all three in place.
refused(){ tool 7 --apply; if [ "$code" = 1 ] && [[ "$text" == *"$2"* ]] && intact; then ok "$1"; else bad "$1 (exit $code)"; fi; }

fixture dry; tool 7
if [ "$code" = 0 ] && [[ "$text" == *'squash commit tree equals parent + head'*'dry-run'* ]] && intact; then ok 'dry-run changes nothing'; else bad "dry-run changes nothing (exit $code)"; fi
mkdir -p "$w/target"; : > "$w/target/a"; tool 7
if [[ "$text" == *'ignored files deleted with it: target/'* ]]; then ok 'ignored files are listed'; else bad 'ignored files are listed'; fi
tool 7 --apply
if [ "$code" = 0 ] && [ ! -d "$w" ] && ! git -C "$r" rev-parse -q --verify refs/heads/feat/x >/dev/null && ! git -C "$o" rev-parse -q --verify refs/heads/feat/x >/dev/null && git -C "$o" rev-parse -q --verify refs/heads/master >/dev/null; then ok 'apply removes worktree and both branches'; else bad "apply removes worktree and both branches (exit $code)"; fi
tool 7 --apply
if [ "$code" = 0 ] && [[ "$text" == *'nothing to remove'* ]]; then ok 'second run is a no-op'; else bad "second run is a no-op (exit $code)"; fi

fixture gone; git -C "$o" update-ref -d refs/heads/feat/x; tool 7 --apply
if [ "$code" = 0 ] && [[ "$text" == *'already gone'* ]] && [ ! -d "$w" ]; then ok 'remote branch already deleted'; else bad "remote branch already deleted (exit $code)"; fi

fixture open; view OPEN "$head" "$merge"; refused 'open PR is refused' 'not MERGED'
fixture lost; git -C "$r" commit -q --allow-empty -m x; echo extra >> "$r/f.txt"; git -C "$r" commit -qam extra; git -C "$r" push -q origin master
view MERGED "$head" "$(git -C "$r" rev-parse HEAD)"; refused 'merge commit without the head content is refused' 'does not hold exactly'
fixture unpushed_master; git -C "$r" commit -q --allow-empty -m local; view MERGED "$head" "$(git -C "$r" rev-parse HEAD)"; refused 'merge commit missing from origin/master is refused' 'is not on origin/master'
fixture used; echo '[{"number":9,"headRefName":"other","baseRefName":"feat/x"}]' > "$tmp/open.json"; refused 'branch used by an open PR is refused' 'open PR(s) 9'
fixture ahead; git -C "$w" commit -q --allow-empty -m more; refused 'unpushed local commit is refused' 'commits that are not in the PR head'
fixture pushed; git -C "$w" commit -q --allow-empty -m more; git -C "$w" push -q origin feat/x; git -C "$w" reset -q --hard "$head"; refused 'newer remote commit is refused' 'not at the merged head'
fixture dirty; : > "$w/new.txt"; refused 'untracked file is refused' 'uncommitted or untracked'
fixture locked; git -C "$r" worktree lock "$w"; refused 'locked worktree is refused' 'is locked'
fixture busy; printf 'cargo.exe cargo build --manifest-path %s/Cargo.toml\n' "$(git -C "$w" rev-parse --show-toplevel)" > "$tmp/procs.txt"; refused 'worktree in use is refused' 'running process'
fixture sibling; printf 'cargo.exe cargo build --manifest-path %s2/Cargo.toml\n' "$(git -C "$w" rev-parse --show-toplevel)" > "$tmp/procs.txt"; tool 7
if [ "$code" = 0 ]; then ok 'a sibling path does not count as in use'; else bad "a sibling path does not count as in use (exit $code)"; fi
fixture blind; : > "$tmp/procs.txt"; refused 'unreadable process list is refused' 'cannot be read'
fixture inside; text=$(cd "$w" && bash "$r/tools/dev/post-merge.sh" 7 --apply 2>&1); code=$?
if [ "$code" = 1 ] && [[ "$text" == *'this tool runs in'* ]] && intact; then ok 'current worktree is refused'; else bad "current worktree is refused (exit $code)"; fi
tool; a=$code; tool 7 --force
if [ "$a" = 2 ] && [ "$code" = 2 ]; then ok 'bad arguments exit 2'; else bad 'bad arguments exit 2'; fi

rm -rf "$tmp"; if [ "$fails" -eq 0 ]; then echo 'selftest PASSED'; else echo "selftest $fails FAILED"; fi; exit "$fails"
