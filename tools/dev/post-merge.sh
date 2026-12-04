#!/usr/bin/env bash
# Verify that one merged PR is in origin/master, then remove its worktree, local branch and remote branch.
# Dry-run by default. Docs: tools/dev/docs/post-merge.md
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
usage(){ echo 'usage: post-merge.sh <PR number> [--apply]' >&2; exit 2; }
pr=''; apply=0
for x in "$@"; do
  case "$x" in
    --apply) apply=1;;
    ''|*[!0-9]*) usage;;
    *) [ -z "$pr" ] || usage; pr=$x;;
  esac
done
[ -n "$pr" ] || usage
export ROOT PR="$pr" APPLY=$apply BASH_BIN="${BASH:-bash}"
export GIT_BIN=${GIT_BIN:-git} GH_BIN=${GH_BIN:-gh} PS_BIN=${PS_BIN:-powershell.exe}
"${PY_BIN:-python}" -I - <<'PY'
import json, os, re, subprocess, sys

E = os.environ
PR, APPLY = E['PR'], E['APPLY'] == '1'

def native(p):
    if os.name == 'nt' and re.match(r'^/[A-Za-z]/', p):
        p = p[1].upper() + ':' + p[2:]
    return p

ROOT = native(E['ROOT'])

def key(p):
    return os.path.normcase(os.path.realpath(native(p))).replace('\\', '/').rstrip('/')

def run(args, cwd=ROOT, timeout=120):
    if args[0].endswith('.sh'):
        args = [E['BASH_BIN']] + args
    try:
        return subprocess.run(args, cwd=cwd, capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as e:
        return subprocess.CompletedProcess(args, 127, '', str(e))

def stop(msg):
    print('REFUSE: ' + msg)
    print('nothing was changed')
    sys.exit(1)

def git(*a, cwd=ROOT):
    return run([E['GIT_BIN'], *a], cwd)

def must(*a, cwd=ROOT):
    p = git(*a, cwd=cwd)
    if p.returncode:
        stop('git %s failed: %s' % (' '.join(a), p.stderr.strip()))
    return p.stdout.strip()

def gh(*a):
    p = run([E['GH_BIN'], *a])
    if p.returncode:
        stop('gh %s failed: %s' % (' '.join(a), p.stderr.strip()))
    try:
        return json.loads(p.stdout)
    except ValueError:
        stop('gh %s did not print JSON' % ' '.join(a))

def has_commit(sha):
    return git('cat-file', '-e', sha + '^{commit}').returncode == 0

def is_ancestor(a, b):
    return git('merge-base', '--is-ancestor', a, b).returncode == 0

# 1. the PR
info = gh('pr', 'view', PR, '--json', 'state,headRefName,headRefOid,baseRefName,mergeCommit,isCrossRepository')
if info.get('state') != 'MERGED':
    stop('PR %s is %s, not MERGED' % (PR, info.get('state')))
branch, head = info.get('headRefName') or '', info.get('headRefOid') or ''
merge = (info.get('mergeCommit') or {}).get('oid') or ''
if info.get('baseRefName') != 'master':
    stop('base of PR %s is %s, not master' % (PR, info.get('baseRefName')))
if info.get('isCrossRepository'):
    stop('PR %s comes from a fork' % PR)
if not branch or not head or not merge:
    stop('gh did not report head branch, head commit and merge commit')
if branch in ('master', 'main', 'gh-pages') or branch.startswith('release'):
    stop('branch %s is never deleted' % branch)

# 2. the content is in master
must('fetch', '-q', 'origin', 'master')
if not has_commit(head):
    git('fetch', '-q', 'origin', 'refs/pull/%s/head' % PR)
if not has_commit(head):
    stop('head commit %s is not available locally' % head)
if not has_commit(merge) or not is_ancestor(merge, 'refs/remotes/origin/master'):
    stop('merge commit %s is not on origin/master' % merge)
if is_ancestor(head, merge):
    how = 'head is an ancestor of the merge commit'
else:
    # Squash: merging the head into the parent of the merge commit must give exactly the tree of the merge commit.
    p = git('merge-tree', '--write-tree', merge + '^', head)
    want = must('rev-parse', merge + '^{tree}')
    got = p.stdout.split('\n', 1)[0].strip()
    if p.returncode or got != want:
        stop('squash commit %s does not hold exactly the content of head %s; compare them by hand' % (merge[:10], head[:10]))
    how = 'squash commit tree equals parent + head'
print('PR %s MERGED  branch %s  head %s  merge %s (%s)' % (PR, branch, head, merge, how))

# 3. nothing else uses the branch, and no commit would be lost
opened = gh('pr', 'list', '--state', 'open', '--limit', '1000', '--json', 'number,headRefName,baseRefName')
users = [str(x['number']) for x in opened if branch in (x.get('headRefName'), x.get('baseRefName'))]
if users:
    stop('open PR(s) %s use branch %s' % (', '.join(users), branch))

q = git('rev-parse', '--verify', '-q', 'refs/heads/' + branch)
local = q.stdout.strip() if q.returncode == 0 else ''
if local and local != head and not is_ancestor(local, head):
    stop('local branch %s is at %s and has commits that are not in the PR head' % (branch, local))

remote = ''
for line in must('ls-remote', '--heads', 'origin', 'refs/heads/' + branch).splitlines():
    sha, ref = line.split('\t')
    if ref == 'refs/heads/' + branch:
        remote = sha
if remote and remote != head:
    stop('remote branch %s is at %s, not at the merged head' % (branch, remote))

# 4. the worktree
entries = []
for block in must('worktree', 'list', '--porcelain').split('\n\n'):
    lines = block.strip().splitlines()
    if lines and lines[0].startswith('worktree '):
        entries.append((lines[0][9:], lines[1:]))
trees = [(p, attrs, i) for i, (p, attrs) in enumerate(entries) if 'branch refs/heads/' + branch in attrs]

def process_text():
    p = run([E['PS_BIN'], '-NoProfile', '-Command',
             "$ErrorActionPreference='Stop'; Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ExecutablePath) $($_.CommandLine)\" }"], timeout=60)
    if p.returncode or not p.stdout.strip():
        return None
    return p.stdout.replace('\\', '/').lower()

remove = []
for path, attrs, index in trees:
    if index == 0:
        stop('branch %s is checked out in the main checkout %s' % (branch, path))
    here, cwd, wt = key(ROOT), key(os.getcwd()), key(path)
    if here == wt or cwd == wt or cwd.startswith(wt + '/'):
        stop('%s is the worktree this tool runs in; run it from another checkout' % path)
    if any(a.split(' ')[0] == 'locked' for a in attrs):
        stop('worktree %s is locked' % path)
    if not os.path.isdir(path):
        stop('worktree %s is registered but missing; run git worktree prune after checking why' % path)
    dirty = must('status', '--porcelain', '--untracked-files=all', cwd=path)
    if dirty:
        stop('worktree %s has uncommitted or untracked files:\n%s' % (path, dirty))
    procs = process_text()
    if procs is None:
        stop('the process list cannot be read, so %s may be in use' % path)
    plain = path.replace('\\', '/').lower()
    forms = [plain]
    if re.match(r'^[a-z]:/', plain):
        forms.append('/' + plain[0] + plain[2:])
    if any(re.search(re.escape(f) + r'(?![\w.-])', procs) for f in forms):
        stop('a running process refers to %s' % path)
    ignored = [l[3:] for l in must('status', '--porcelain', '--ignored', cwd=path).splitlines() if l.startswith('!! ')]
    remove.append((path, ignored))

# 5. plan, then apply
steps = []
for path, ignored in remove:
    print('WORKTREE  remove %s' % path)
    if ignored:
        print('          ignored files deleted with it: %s' % ', '.join(ignored))
    steps.append(('worktree', ['worktree', 'remove', path]))
if local:
    print('LOCAL     delete branch %s (was %s)' % (branch, local))
    steps.append(('local branch', ['branch', '-D', branch]))
if remote:
    print('REMOTE    delete origin/%s (was %s)' % (branch, remote))
    # The lease makes the delete fail if somebody pushed to the branch after the check above.
    steps.append(('remote branch', ['push', '--force-with-lease=refs/heads/%s:%s' % (branch, remote), 'origin', ':refs/heads/' + branch]))
else:
    print('REMOTE    origin/%s is already gone' % branch)
if not steps:
    print('nothing to remove')
    sys.exit(0)
if not APPLY:
    print('dry-run: nothing was changed; add --apply to remove')
    sys.exit(0)
for name, args in steps:
    p = git(*args)
    if p.returncode:
        print('FAILED: %s: %s' % (name, p.stderr.strip()))
        print('later steps were not run')
        sys.exit(1)
    print('removed ' + name)
print('done; update task_on_progress.md; target-* directories outside the worktree are not touched')
PY
