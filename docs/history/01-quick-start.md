## Quick start

```bash
cargo +nightly build --release                  # the default: every format + SIMD (nightly required)
cargo build --release --no-default-features     # minimal stable build: CSV/TSV/JSON/JSONL, fixed-width, gzip

./target/release/sniff-rs data.csv
./target/release/sniff-rs events.jsonl out.md --samples 5
./target/release/sniff-rs warehouse.db - --output-format json | jq .
./target/release/sniff-rs data.csv.gz                       # gzip decompressed transparently
./target/release/sniff-rs ./data/ --output-dir ./dictionaries/  # batch mode - see below
./target/release/sniff-rs graph ./data/ --obsidian            # knowledge graph + Obsidian vault
```

`cargo +nightly test` covers the default (every-format) build; `cargo test
--no-default-features` covers the minimal stable one. See "Testing" below.
A clean build takes seconds, not minutes - there are no dependencies to
compile (measured: about 9 s for the full build, 5 s for the minimal one,
on a 10-core machine).

**The default build requires a nightly toolchain**, by deliberate project
decision (commit `af7abbe`): `default = ["full"]`, and `full` includes
`simd`, which uses `std::simd` (portable SIMD, still unstable - stable
Rust fails with E0554). Every reader is still hand-rolled pure `std` with
zero runtime dependencies, and `--no-default-features` is the
stable-compatible escape hatch. Much of this file's history predates
that decision and describes `simd` as an opt-in extra and `cargo build`
as a stable CSV/JSON-only build - read those passages with that in mind.
SIMD accelerates the CSV reader's byte scan and the XML/`.xlsx`/`.ods`/
JSON/JSON5/plist byte-window scanners - a real, consistent win for XML/
spreadsheet files, but for CSV only when fields run long (short-field CSVs
measure *slower*); see the Performance section's own write-up for the
full, honest numbers.
