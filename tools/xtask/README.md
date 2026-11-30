# xtask: verification helpers

A small `std`-only Rust crate, separate from the sniff-rs build. Run it
from the repository root:

```bash
X="cargo run -q --release --manifest-path tools/xtask/Cargo.toml --"
$X compare OLD_BINARY NEW_BINARY tests/fixtures   # every difference must be intended
$X sweep   BINARY tests/fixtures                  # 0 problems required
$X features                                       # every feature builds alone, no warnings
$X features pdf xlsx                              # only these features
$X homebrew VERSION SUMS_FILE                     # the Homebrew formula for a release, on stdout
```

- `compare` runs both binaries on every fixture in the five output modes
  (md, json, json-schema, sql inline, sql staging), and on every graph
  fixture folder (`edge_graph*`, `edge_knowledge_graph`) with default and
  all opt-in graph flags. It reports each run whose exit code, stdout or
  stderr differs, with the first differing line. Scratch file names and
  temporary paths in stderr are masked, since they change between runs.
  The exit status is 1 if anything differs.
- `sweep` runs one binary on every fixture in the five modes, and runs
  `graph` with every opt-in flag on each folder. It reports panics (exit
  101 or "panicked"), crashes (a signal) and runs over 300 s. A clean
  error (exit 1) is not a problem.
- `features` runs `cargo +nightly check --all-targets --no-default-features
  --features <f>` for each feature in `Cargo.toml` except `default` and
  `full`, and reports any warning or failure. Set `XTASK_TOOLCHAIN` to
  use a toolchain other than `nightly`.
- `homebrew` renders `dist/homebrew/sniff-rs.rb` for one release. SUMS_FILE is
  the output of `sha256sum` on the four `.tar.gz` archives. The command
  sets the version and each `sha256`. It fails when an archive has no
  checksum. The release workflow runs it.
- `--jobs N` sets the number of parallel runs for `compare` and `sweep`.
  The default is the number of CPUs.

**Baseline.** Before you change code, build `main` with
`cargo +nightly build --release` and copy `target/release/sniff-rs` out
of `target/`. The next build replaces it, and the minimal
(`--no-default-features`) build replaces the full one.
