#!/usr/bin/env python3
"""Fold the integration tests of one crate into a single test binary.

Cargo links every `crates/<crate>/tests/*.rs` file as its own executable. This script moves those files to
`tests/it/` and generates `tests/it/main.rs`, so they link once. Autotests stay on: a new `tests/y.rs` (for
example from another branch) still runs as its own binary until the script is run again.

A file stays a separate binary when it changes state that is global to the process (see ISOLATION), because
the tests of one binary share one process. Windows, COM, DPI and object counting are treated the
same way, as are files that could not compile or would lose tests when moved (path_reasons). Detection is textual and cannot see a global that production code
writes on a test's behalf: run the merged binary repeatedly and pass such files with --keep.

Usage: python -I tools/dev/merge-tests.py <crate> [--keep a,b] [--dry-run] [--root DIR]
"""
import argparse
import os
import re
import subprocess
import sys

MERGED = "it"

# (pattern, reason). Matched against the source with `//` comments removed.
ISOLATION = [
    (r"\bset_current_dir\b", "current directory"),
    (r"\benv::(?:set_var|remove_var)\b", "process environment"),
    (r"\bpanic::(?:set_hook|take_hook)\b", "panic hook"),
    (r"\bLocalizer::set_current\b|\bset_current_ui_culture\b|\bset_number_culture\b|\.reload_translations\(\)",
     "ambient localizer / UI culture"),
    (r"\bAppLog::global\(\)\s*\.\s*set_|\bcaptured_log\(\)", "global AppLog"),
    (r"\berror_log::configure\b", "configured error-log path"),
    (r"\b(?:set_active|apply_choice)\(|(?<![.\w])changed_handler_count\b", "active theme"),
    (r"\bremember_page\(", "remembered settings page"),
    (r"\bCreateToolhelp32Snapshot\b|\bGetProcessHandleCount\b", "counts threads or handles of the process"),
    (r"\bPhotoReviewPerf::log\(\)|\bPerfCsvListener::(?:try_start|start_for_test)", "process-wide perf listeners"),
    (r"\bDiagOptions::reset_for_tests\b", "process-wide diagnostic options snapshot"),
    (r"\bcurrent_exe\b|\bCARGO_BIN_EXE_", "spawns its own or a built executable"),
    (r"\bHWND\b|\bCreateWindowExW\b|\bRegisterClass(?:Ex)?W\b|\b(?:Get|Peek|Dispatch|Send|Post)MessageW\b|MainWindow|ShellWindow"
     r"|\bUiThread\b|\brun_modal\b|\bmessage_loop\b", "windows / message loop"),
    (r"\b(?:Co|Ole)(?:Un)?[Ii]nitialize(?:Ex)?\b|\bApartmentGuard\b|\bensure_apartment\b|[Aa]partment", "COM apartment / OLE"),
    (r"DpiAwareness|SetProcessDpi|SetThreadDpi|dpi_awareness|DpiContext|dpi_bootstrap", "DPI awareness"),
    (r"\blive_count\b|\b\w*handle_count\b|\bGetGuiResources\b|\blive_(?:state|window|object)\w*count",
     "counts process-wide objects"),
    (r"Clipboard|\bSetCursorPos\b|\bSendInput\b|\bSetForegroundWindow\b|\bSetFocus\b|\bSetCapture\b|\bSetKeyboardState\b"
     r"|\bSetWindowsHookEx\w*\b|\bShell_NotifyIcon\w*\b|\bSHFileOperation\w*\b|\bIFileOperation\b|\btimeBeginPeriod\b"
     r"|\bSystemParametersInfo\w*\b|\bSetDllDirectory\w*\b|\bSetDefaultDllDirectories\b|\bLoadLibrary\w*\b|\bdll_search\b",
     "process or desktop-wide Win32 state"),
    (r"\bwin32::dialog_native\b|\bactivation_context\b", "native dialog windows / activation context"),
    (r"\bWinHttpTransport\b", "real WinHTTP loopback with wall-clock deadlines"),
    (r"#!\[(?!cfg\(|allow\(|expect\()", "crate attribute"),
]

# A file whose name says it drives real windows.
NATIVE_STEM = re.compile(r"_(?:native|e2e)(?:_|$)")

# Files that need their own process for a reason no pattern can see: {(crate, stem): reason}.
KEEP = {
    ("pr-core", "q4_perf_timestamp_first_call"): "asserts the first timestamp call of the process",
    ("pr-core", "session_writer"): "measures wall-clock budgets; flaky beside thousands of parallel tests",
    ("pr-platform-win", "host_ui_dispatcher"): "production code creates a message window and registers its class",
    ("pr-platform-win", "w8_hostrerun_killers"): "production code creates a message window and registers its class",
    ("pr-platform-win", "host_frame_clock"): "frame clock threads and message delivery",
    ("pr-platform-win", "render_keep_alive"): "background thread and process-wide epoch",
    ("pr-platform-win", "shell_startup_warmup"): "warms process-wide graphics state",
    ("pr-platform-win", "thread_priority"): "process-wide worker thread and priorities",
}


def read(path):
    with open(path, encoding="utf-8", newline="") as fh:
        return fh.read()


def write(path, text):
    with open(path, "w", encoding="utf-8", newline="") as fh:
        fh.write(text)


def isolation_reasons(text):
    code = re.sub(r"(?m)//.*$", "", text)
    return [reason for pattern, reason in ISOLATION if re.search(pattern, code)]


def harness_off(crate_dir):
    """Names of [[test]] targets with `harness = false`."""
    manifest = read(os.path.join(crate_dir, "Cargo.toml"))
    out = set()
    for block in re.split(r"(?m)^\s*\[", manifest):
        if block.startswith("[test]]") and re.search(r"(?m)^\s*harness\s*=\s*false", block):
            name = re.search(r'(?m)^\s*name\s*=\s*"([^"]+)"', block)
            if name:
                out.add(name.group(1))
    return out


def helper_dirs(tests):
    """Directories under tests/ that hold shared modules (not targets of their own)."""
    out = {}
    for name in sorted(os.listdir(tests)):
        path = os.path.join(tests, name)
        if name == MERGED or not os.path.isdir(path) or os.path.isfile(os.path.join(path, "main.rs")):
            continue
        files = sorted(f[:-3] for f in os.listdir(path) if f.endswith(".rs"))
        if files:
            out[name] = files
    return out


ATTRS = r"(?P<attrs>(?:[ \t]*#\[(?!path\b)[^\n]*\]\r?\n)*)"


PATH_ATTR = re.compile(r'#\[path\s*=\s*"([^"]+\.rs)"\]')


def module_sources(path, seen):
    """Source of `path` and of every helper module it pulls in from a tests directory."""
    text = read(path)
    out = [text]
    here = os.path.dirname(path)
    refs = [os.path.join(here, ref) for ref in PATH_ATTR.findall(text)]
    for name in re.findall(r"(?m)^[ \t]*(?:pub )?mod (\w+);", text):
        refs += [os.path.join(here, name + ".rs"), os.path.join(here, name, "mod.rs")]
    for ref in refs:
        ref = os.path.normpath(ref)
        if ref not in seen and os.path.isfile(ref) and "tests" in ref.split(os.sep) and os.path.dirname(ref) != here:
            seen.add(ref)
            out += module_sources(ref, seen)
    return out


def path_reasons(tests, stem, sources):
    """Reasons that come from what a file includes by `#[path]`."""
    out = []
    for ref in PATH_ATTR.findall(sources[stem]):
        if ref.startswith("../src/"):
            code = re.sub(r"(?m)//.*$", "", read(os.path.normpath(os.path.join(tests, ref))))
            if re.search(r"(?<![\w$])crate::", code):
                out.append("includes a src module that names `crate::`")
        elif (ref.startswith("../../") and os.path.isfile(os.path.join(tests, ref))
              and "macro_export" in read(os.path.join(tests, ref))):
            out.append("includes an exported macro that expands at the crate root")
    # Including a file that has tests runs them a second time under this binary; keep both as they are.
    for other, text in sources.items():
        for a, b in ((stem, other), (other, stem)):
            if f'#[path = "{b}.rs"]' in sources[a] and "#[test]" in sources[b]:
                out.append(f"shares the tests of {b}.rs" if a == stem else f"its tests also run in {a}.rs")
    return sorted(set(out))


def names_module(code, name, sub):
    """Whether `code` refers to `name::sub`, directly or in a (nested) use list `name::{..., sub::...}`."""
    for m in re.finditer(r"\b" + name + r"::", code):
        rest = code[m.end():]
        if re.match(sub + r"\b", rest):
            return True
        if rest.startswith("{"):
            depth = 0
            for end, ch in enumerate(rest):
                depth += (ch == "{") - (ch == "}")
                if depth == 0:
                    break
            if re.search(r"\b" + sub + r"\b", rest[:end]):
                return True
    return False


def used_helpers(helpers, merged_dir):
    """The part of `helpers` that the merged files (and the helpers they use) refer to."""
    texts = [read(os.path.join(merged_dir, f)) for f in os.listdir(merged_dir) if f.endswith(".rs") and f != "main.rs"]
    used = {}
    while texts:
        code = re.sub(r"(?m)//.*$", "", texts.pop())
        for name, files in helpers.items():
            for sub in files:
                if sub == "mod" or files == ["mod"]:
                    hit = re.search(r"\bcrate::" + name + r"\b", code)
                else:
                    # Also `use crate::support;` followed by `support::main_env::...`.
                    hit = re.search(r"\bcrate::" + name + r"\b", code) and names_module(code, name, sub)
                if hit and sub not in used.get(name, []):
                    used.setdefault(name, []).append(sub)
                    texts.append(read(os.path.join(os.path.dirname(merged_dir), name, sub + ".rs")))
    return {name: sorted(used[name]) for name in helpers if name in used}


def rewrite(text, stem, helpers, shared_files):
    """Point a moved file at the shared modules of main.rs and fix its relative paths."""
    dirs = "|".join(map(re.escape, helpers)) or r"(?!)"
    shared = "|".join(map(re.escape, shared_files)) or r"(?!)"

    # #[path = "common/x.rs"] mod y;
    def path_mod(m):
        # `dir/mod.rs` is the module `dir` itself.
        target, last = (m["dir"], m["dir"]) if m["file"] == "mod" else (f'{m["dir"]}::{m["file"]}', m["file"])
        alias = "" if m["name"] == last else " as " + m["name"]
        return f'{m["attrs"]}use crate::{target}{alias};'

    text = re.sub(
        r'(?m)^#\[path\s*=\s*"(?P<dir>' + dirs + r')/(?P<file>\w+)\.rs"\]\r?\n' + ATTRS + r"mod (?P<name>\w+);",
        path_mod, text)
    text = re.sub(
        r'(?m)^' + ATTRS + r'#\[path\s*=\s*"(?P<dir>' + dirs + r')/(?P<file>\w+)\.rs"\]\r?\nmod (?P<name>\w+);',
        path_mod, text)
    # #[path = "shared.rs"] mod shared;  and  mod helper_dir;
    text = re.sub(r'(?m)^#\[path\s*=\s*"(' + shared + r')\.rs"\]\r?\nmod \1;', r"use crate::\1;", text)
    text = re.sub(r"(?m)^(?:pub )?mod (" + dirs + r");", r"use crate::\1;", text)
    # mod support { pub mod a; pub mod b; }
    text = re.sub(r"(?m)^mod (" + dirs + r") \{(?:\s*(?:#\[[^\]\n]*\]\s*)*(?:pub )?mod \w+;)+\s*\}",
                  r"use crate::\1;", text)
    # A `#[path]` module outside tests/ stays declared by its file; only its path changes below.
    for m in re.finditer(r"(?m)^[ \t]*(?:pub )?mod \w+;", text):
        before = text[:m.start()].rstrip().rsplit("\n", 1)[-1]
        if not before.startswith("#[path"):
            sys.exit(f"merge-tests: {stem}.rs: unsupported module declaration `{m.group(0).strip()}`")

    # `crate::` used to mean this file.
    keep = set(helpers) | set(shared_files)
    text = re.sub(r"(?<![\w$])crate::(\w+)",
                  lambda m: m.group(0) if m[1] in keep else f"crate::{stem}::{m[1]}", text)

    # A module that was declared only because a helper needs it leaves an unused import behind.
    for name in helpers:
        line = re.compile(r"(?m)^(?:#\[[^\n]*\]\r?\n)*use crate::" + name + r";\r?\n")
        rest = re.sub(r"(?m)//.*$", "", line.sub("", text))
        if not re.search(r"(?<![\w:])" + name + r"\b", rest):
            text = line.sub("", text)
        for sub in helpers[name]:
            line = re.compile(r"(?m)^use crate::" + name + "::" + sub + r";\r?\n")
            rest = re.sub(r"(?m)//.*$", "", line.sub("", text))
            if not re.search(r"(?<![\w])" + sub + r"\b", rest):
                text = line.sub("", text)

    # The file moved one level down.
    text = re.sub(r'(#\[path\s*=\s*"|\binclude(?:_str|_bytes)?!\(\s*")(?!/|[A-Za-z]:)', r"\1../", text)
    return text


def main_rs(helpers, shared_files, modules, lints=()):
    out = [
        "//! All integration tests of this crate that can share one process, linked as one binary.",
        "//! Generated by tools/dev/merge-tests.py; run it again instead of editing the module list by hand.",
        "//! A file that changes process-global state stays a binary of its own in `tests/`.",
        "",
    ]
    if lints:
        out += ["// Some modules compile their own copy of a `src` file, as they did when each was a binary.",
                f"#![allow({', '.join(lints)})]", ""]
    for name, files in helpers.items():
        if files == ["mod"]:
            out += [f'#[path = "../{name}/mod.rs"]', f"mod {name};"]
        else:
            out += [f'#[path = "../{name}"]', f"mod {name} {{"] + [f"    pub mod {f};" for f in files] + ["}"]
    out += [f"mod {name};" for name in shared_files]
    out.append("")
    out += [f"mod {name};" for name in modules]
    return "\n".join(out) + "\n"


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("crate")
    ap.add_argument("--keep", default="", help="comma-separated file stems that stay separate binaries")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--root", default=os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
    a = ap.parse_args(argv)
    root = os.path.abspath(a.root)
    crate_dir = os.path.join(root, "crates", a.crate)
    tests = os.path.join(crate_dir, "tests")
    if not os.path.isdir(tests):
        sys.exit(f"merge-tests: {tests} does not exist")
    merged_dir = os.path.join(tests, MERGED)

    helpers = helper_dirs(tests)
    stems = sorted(f[:-3] for f in os.listdir(tests) if f.endswith(".rs"))
    sources = {s: read(os.path.join(tests, s + ".rs")) for s in stems}
    # Files another test file includes by path are shared modules, not test files.
    included = set()
    for text in sources.values():
        included.update(m for m in re.findall(r'(?m)^#\[path\s*=\s*"(\w+)\.rs"\]', text) if m in sources)

    keep = {k for k in a.keep.split(",") if k}
    unknown = keep - set(stems)
    if unknown:
        sys.exit("merge-tests: --keep names no file in tests/: " + ", ".join(sorted(unknown)))
    no_harness = harness_off(crate_dir)
    separate, move = {}, []
    for stem in stems:
        closure = module_sources(os.path.join(tests, stem + ".rs"), set())
        reasons = isolation_reasons("\n".join(closure)) + path_reasons(tests, stem, sources)
        if NATIVE_STEM.search(stem):
            reasons.append("native / end-to-end file name")
        if stem in no_harness:
            reasons.append("harness = false")
        if stem in keep:
            reasons.append("--keep")
        if (a.crate, stem) in KEEP:
            reasons.append(KEEP[a.crate, stem])
        if reasons:
            separate[stem] = reasons
        else:
            move.append(stem)
    for stem, reasons in separate.items():
        print(f"separate {stem}: {', '.join(reasons)}")
    print(f"merge-tests: {len(move)} file(s) move to tests/{MERGED}/, {len(separate)} stay separate")
    if a.dry_run:
        return 0

    old_shared = []
    if os.path.isdir(merged_dir):
        main_path = os.path.join(merged_dir, "main.rs")
        # The shared block is the one before the last (the module list).
        blocks = read(main_path).strip().split("\n\n") if os.path.isfile(main_path) else []
        old_shared = [m for b in blocks[:-1]
                      for m in re.findall(r"(?m)^mod (\w+);", re.sub(r"(?m)^#\[path[^\n]*\n[^\n]*(?:\n|$)", "", b))]
    shared_files = sorted((included & set(move)) | set(old_shared))
    rewritten = {s: rewrite(sources[s], s, helpers, shared_files) for s in move}
    os.makedirs(merged_dir, exist_ok=True)
    for stem in move:
        dest = os.path.join(merged_dir, stem + ".rs")
        if os.path.exists(dest):
            sys.exit(f"merge-tests: tests/{MERGED}/{stem}.rs already exists")
        subprocess.run(["git", "-C", root, "mv", os.path.join(tests, stem + ".rs"), dest], check=True)
        if rewritten[stem] != sources[stem]:
            write(dest, rewritten[stem])

    # A separate binary that shares a module with the merged one now finds it under it/.
    for stem in separate:
        path = os.path.join(tests, stem + ".rs")
        text = sources[stem]
        for name in shared_files:
            text = text.replace(f'#[path = "{name}.rs"]', f'#[path = "{MERGED}/{name}.rs"]')
        if text != sources[stem]:
            write(path, text)

    modules = sorted(f[:-3] for f in os.listdir(merged_dir)
                     if f.endswith(".rs") and f != "main.rs" and f[:-3] not in shared_files)
    main_path = os.path.join(merged_dir, "main.rs")
    src_refs = [(f, ref) for f in modules for ref in PATH_ATTR.findall(read(os.path.join(merged_dir, f + ".rs")))
                if "/src/" in ref]
    lints = []
    if len(src_refs) != len({ref for _, ref in src_refs}):
        lints.append("clippy::duplicate_mod")
    if any(ref.endswith(f"/{f}.rs") for f, ref in src_refs):
        lints.append("clippy::module_inception")
    write(main_path, main_rs(used_helpers(helpers, merged_dir), shared_files, modules, lints))
    # Orders the module list the way `cargo fmt --check` wants it.
    subprocess.run(["rustfmt", "--edition", "2024", main_path], check=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
