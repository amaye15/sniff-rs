# gen_scale: synthetic inputs for the scale numbers

A Rust crate, separate from the sniff-rs build. It makes the inputs behind
the scale numbers in `docs/history/31-connect-everything-roadmap.md`
(Phase 10). It replaces `tools/gen_scale.py`. No Python is involved.

```bash
G="cargo run --release --manifest-path tools/gen_scale/Cargo.toml --"
$G files  OUT_DIR 50000       # 50,000 small files in 200 folders
$G tables OUT_DIR 1000 100    # 1,000 SQLite files of 100 tables each
$G tables OUT_DIR 1 10000     # one SQLite file of 10,000 tables
```

- `files` writes CSV, JSONL, Markdown and text files. They share 20,000
  customer e-mail addresses, so the graph has about one link for each
  mention.
- `tables` gives each table an `id` column and three of twelve shared
  column names, so a few key names belong to thousands of tables.

The Python script drew from `random.Random(7)` (files) and
`random.Random(11)` (tables). This tool reproduces that generator: MT19937
from the `rand_mt` crate with Python's seeding, and the algorithms of
CPython's `random()`, `randrange()`, `sample()` and `choices()`. The unit
tests check it against known values of Python's `random` module.

Then measure with `sniff-rs`, for example:

```bash
/usr/bin/time -l sniff-rs graph OUT_DIR OUT_DIR.graph
/usr/bin/time -l sniff-rs rank OUT_DIR/db00000.sqlite
```

There is no oracle for the scale numbers, because the point is time and
memory. `docs/history/33-no-python.md` records the counts that this tool's
inputs give.

## Check

```bash
cargo test --manifest-path tools/gen_scale/Cargo.toml
```
