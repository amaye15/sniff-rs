## Benchmarking

```bash
cargo bench                                    # heuristic_engine + end_to_end (no features needed)
cargo bench --features parquet,sqlite,xlsx     # + format_comparison
cargo bench --bench heuristic_engine           # just one target
open target/criterion/report/index.html        # HTML report, after any run
```

`BENCHMARKS.md` (repo root) is a manually-updated log of past runs - no CI
runner behind this project, deliberately (see its own header for why: cross-
machine numbers aren't comparable anyway, and a committed, human-curated
log was judged more valuable here than automating something whose output
still needs a human to interpret). Append a new entry there after a
performance-relevant change, so it can be checked against a prior snapshot
on the same machine instead of relying on memory.

Three targets, each answering a different question, all via
[Criterion](https://docs.rs/criterion) (`[dev-dependencies]` only - never
touches the shipped binary or a consumer's build, the one place in this
project that reaches for a big, full-featured crate instead of hand-
rolling something leaner, since statistical rigor - variance, outlier
detection, regression comparison across runs - is exactly what a
benchmark needs and a `std::time::Instant` harness can't easily give it):

- **`benches/heuristic_engine.rs`** — "how fast is the type-detection
  logic itself?" Calls `suggest_ideal_type` directly, in-process, across a
  few realistic column shapes (UUIDs, integers, emails, and a high-
  cardinality free-text column - the actual worst case, since it has to
  fail *every* precise-grammar check before falling back to `String`) at
  10/1,000/100,000 values each. This is the one target that needed a
  public-API change (`suggest_ideal_type` is `pub` specifically for this,
  see above) - the alternative would be measuring it only through a full
  subprocess run, which buries the actual heuristic cost under process-
  spawn and file-I/O noise.
- **`benches/end_to_end.rs`** — "how does the CLI actually perform for a
  user?" Black-box, via `Command` against the compiled binary - the same
  approach `tests/integration.rs` already uses, and for the same reason
  (no assert_cmd dependency; keeping bench tooling as lean as the test
  tooling). CSV and JSON only, generated synthetically at 100/10,000/
  200,000 rows (written to a `tempfile::tempdir()`, never committed) -
  these two need no optional feature, so this target always runs.
- **`benches/format_comparison.rs`** — "which format does this tool read
  fastest, for the *same* data?" Not just the same row count -
  `tools/gen_bench_fixtures` (Rust; it replaced a pandas script)
  writes one set of rows to five formats at once (CSV/JSON/Parquet/SQLite/Excel), so the values are
  byte-identical across formats, not just similarly shaped. Gated behind
  `required-features = ["parquet", "sqlite", "xlsx"]` in `Cargo.toml`, so
  a plain `cargo bench` skips it rather than failing to build. A real
  run's own numbers on this repo's dev machine (10,000 rows, illustrative
  only - always reproduce locally before trusting a specific figure):
  SQLite and CSV read fastest (~14-15ms), Parquet close behind (~15ms),
  JSON slower (~22ms, the recursive per-record flattening path has more
  overhead than the flat-columnar readers), Excel slowest by a clear
  margin (~29ms, zip decompression plus XML parsing on top of everything
  else).
