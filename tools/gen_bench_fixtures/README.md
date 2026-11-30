# gen_bench_fixtures: the benchmark data files

A Rust crate, separate from the sniff-rs build. It writes the files
`benches/fixtures/comparison_data.{csv,json,parquet,sqlite,xlsx}`. The
benchmark `benches/format_comparison.rs` reads them. It replaces a pandas
script (`generate.py`). No Python is involved.

```bash
cargo run --release --manifest-path tools/gen_bench_fixtures/Cargo.toml -- benches/fixtures
```

The argument is the output folder. The default is `benches/fixtures`.

## What it writes

The same 10,000 rows go to all five files. The columns are `id`, `name`,
`signup_date`, `amount`, `active`, `user_uuid` and `score`.

- NumPy's legacy `RandomState` (seed 42) supplied the random columns in the
  pandas script. This tool reproduces that generator on the `rand_mt`
  crate, so the rows are the same.
- CSV and JSON are the exact bytes that pandas wrote. A unit test compares
  them with the committed files.
- Parquet uses `arrow` and `parquet` (Snappy, one row group, dictionary
  encoding). SQLite uses `rusqlite` and the same `CREATE TABLE` text that
  pandas used. Excel uses `rust_xlsxwriter`.
- Parquet, SQLite and Excel files differ from the committed bytes, because
  the writers differ. `sniff-rs` gives the same output for the committed
  file and the new file in all five output modes.

Do not replace the committed files unless the data must change.

## Check

```bash
cargo test --manifest-path tools/gen_bench_fixtures/Cargo.toml
```

The tests check the generator against known NumPy values, and the CSV and
JSON output against the committed files.
