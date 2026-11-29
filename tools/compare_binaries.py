#!/usr/bin/env python3
"""Run two sniff-rs binaries on every fixture and output mode, and on every
graph fixture folder, and report each run whose exit code, stdout or stderr
differs. Scratch file names in stderr are masked, since they change between
runs of one binary.

    python3 -I tools/compare_binaries.py OLD_BINARY NEW_BINARY tests/fixtures

Build OLD_BINARY from main first (the release build of the default
features), and copy it out of target/ - the next build overwrites it.
Every difference this reports must be one the change intends."""
import os, re, subprocess, sys

MODES = [["--output-format", "md"], ["--output-format", "json"],
         ["--output-format", "json-schema"],
         ["--output-format", "sql", "--sql-mode", "inline"],
         ["--output-format", "sql", "--sql-mode", "staging"]]
GRAPH_FLAGS = [[], ["--columns", "--people", "--geo", "--timeline"]]
SCRATCH = re.compile(rb"sniff-rs-[0-9]+-[0-9]+-[0-9]+(\.tmp)?|/var/folders/[^ \n]*|/tmp/[^ \n]*")


def run(binary, args):
    try:
        r = subprocess.run([binary, *args], capture_output=True, timeout=300)
    except subprocess.TimeoutExpired:
        return ("timeout", b"", b"")
    return (r.returncode, r.stdout, SCRATCH.sub(b"TMP", r.stderr))


def main():
    old, new, fixtures = sys.argv[1:4]
    runs, diffs = 0, []
    for name in sorted(os.listdir(fixtures)):
        path = os.path.join(fixtures, name)
        if os.path.isdir(path) and (name.startswith("edge_graph") or name == "edge_knowledge_graph"):
            for flags in GRAPH_FLAGS:
                runs += 1
                args = ["graph", path, "-", "--no-cache", *flags]
                a, b = run(old, args), run(new, args)
                if a != b:
                    diffs.append((name, args[3:], a[0], b[0]))
            continue
        for mode in MODES:
            runs += 1
            args = [path, "-", *mode]
            a, b = run(old, args), run(new, args)
            if a != b:
                diffs.append((name, mode[1:], a[0], b[0], "stdout" if a[1] != b[1] else "stderr"))
    print(f"{runs} runs, {len(diffs)} differ")
    for d in diffs:
        print(*d, sep="\t")
    return 1 if diffs else 0


if __name__ == "__main__":
    sys.exit(main())
