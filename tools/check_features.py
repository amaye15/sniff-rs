#!/usr/bin/env python3
"""Check that each Cargo feature builds on its own, with no warnings:
`cargo +nightly check --no-default-features --features <f>` for every
feature in Cargo.toml except `default` and `full`.

    python3 -I tools/check_features.py            # all features
    python3 -I tools/check_features.py pdf xlsx   # only these"""
import re, subprocess, sys


def features():
    text = open("Cargo.toml").read()
    section = text.split("[features]", 1)[1].split("\n[", 1)[0]
    names = re.findall(r"^([A-Za-z0-9_-]+)\s*=", section, re.M)
    return [n for n in names if n not in ("default", "full")]


def main():
    names = sys.argv[1:] or features()
    bad = 0
    for f in names:
        r = subprocess.run(["cargo", "+nightly", "check", "--all-targets", "--no-default-features",
                            "--features", f, "--message-format", "short"],
                           capture_output=True, text=True)
        lines = [l for l in r.stderr.splitlines() if re.match(r"^\S+:\d+:\d+: (warning|error)", l)]
        if r.returncode or lines:
            bad += 1
            print(f"FEATURE {f}: {'build failed' if r.returncode else str(len(lines)) + ' warnings'}")
            for l in lines[:10]:
                print("   ", l)
    print(f"{len(names)} features checked, {bad} with problems")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
