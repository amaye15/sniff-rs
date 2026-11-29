#!/usr/bin/env python3
"""Run one sniff-rs binary on every fixture and output mode and report any
panic (exit code 101 or "panicked" on stderr) or run past the time limit.
A clean error (exit code 1) is not a failure.

    python3 -I tools/sweep_fixtures.py BINARY tests/fixtures"""
import collections, os, subprocess, sys

MODES = [["--output-format", "md"], ["--output-format", "json"],
         ["--output-format", "json-schema"],
         ["--output-format", "sql", "--sql-mode", "inline"],
         ["--output-format", "sql", "--sql-mode", "staging"]]


def main():
    binary, fixtures = sys.argv[1:3]
    codes, bad = collections.Counter(), []
    for name in sorted(os.listdir(fixtures)):
        path = os.path.join(fixtures, name)
        jobs = ([["graph", path, "-", "--no-cache", "--columns", "--people", "--geo", "--timeline"]]
                if os.path.isdir(path) else [[path, "-", *m] for m in MODES])
        for args in jobs:
            try:
                r = subprocess.run([binary, *args], capture_output=True, timeout=300)
            except subprocess.TimeoutExpired:
                bad.append(("TIMEOUT", name, args[1:]))
                continue
            err = r.stderr.decode("utf-8", "replace")
            if r.returncode == 101 or "panicked" in err:
                bad.append(("PANIC", name, args[1:], err[-400:]))
            codes[r.returncode] += 1
    print("exit codes:", dict(codes), "| problems:", len(bad))
    for b in bad:
        print(*b, sep="\t")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
