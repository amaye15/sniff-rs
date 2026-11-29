# Phase 0b: the README lists every format, and a test keeps it true

## Problem

The README's opening paragraph names an older set of formats. About 15
are missing: Weka ARFF, R data, HTML and Markdown tables, NetCDF, HDF5,
MATLAB v7.3, VCF variants, BED, GFF/GTF, FASTA, FASTQ, SAM, and
`.eml`/`.msg`, plus the XML family extensions. Nothing tests the README,
so it drifts each time a format is added. `--help` is already guarded by
`help_text_mentions_every_catalog_format` in `src/format_catalog_tests.rs`.

## What to build

1. In `README.md`, add a section `## Supported formats`. It is a table
   with one row per entry of `FORMAT_CATALOG` (`src/lib.rs`, `struct
   FormatInfo`), in catalog order. Columns:
   - the `--format` name in backticks;
   - the extensions it auto-detects (or "by content", or "`--format`
     only", or "directory");
   - the Cargo feature, or "always".

   A container table follows it: the `containers` list that
   `--list-formats --output-format json` prints.
2. Rewrite the README's opening paragraph so the format list it names is
   accurate. Keep it short and point to the table.
3. Add a unit test in `src/format_catalog_tests.rs`,
   `readme_lists_every_catalog_format`:
   - Load the README with `include_str!("../README.md")`.
   - Assert that for every `FORMAT_CATALOG` entry, the README holds a
     table row whose first cell is exactly `` `name` ``.
   - The failure message says which format is missing and where to add
     it.
4. Add the same test for the container list, if the container list is a
   static in the code (find where `--list-formats` builds `containers`).
5. Check every command in the README's code blocks that does not need a
   network, a server or a private file. Run each one against
   `tests/fixtures` (substitute a fixture path for the example path). Fix
   any command that is wrong, for example a flag that changed. Record
   what you checked in your report.

## Verification

- Make the new test fail: remove one row from the table, run the test,
  then restore the row.
- Run the standard checks in `docs/plans/README.md`. This phase changes
  no binary output, so `compare_binaries.py` must report 0 differences.

## Docs

- `CHANGELOG.md`, under `[Unreleased]` / Fixed: "README lists every format."
- No `docs/history` record is needed.

## Also: single-feature build warnings

`python3 -I tools/check_features.py` reports dead-code warnings that
already exist on `main`, in four single-feature builds:
- `parquet`: `stream_parquet_rows`;
- `cjk`: `decode`;
- `sas7bdat`: `format_spec_name` and `kind_label`;
- `markdown`: `MAX_COLUMNS`, `MAX_SPAN`, `SPAN_BUDGET`,
  `MAX_TABLE_DEPTH`, `push_text` and `ENTITIES` in `doctable_support`.

Fix each one by gating the item on the features that use it
(`#[cfg(any(feature = "a", feature = "b"))]`). Use a narrow
`#[allow(dead_code)]` with a one-line reason only when gating would be
wrong. At the end, `check_features.py` must report 0 problems.
