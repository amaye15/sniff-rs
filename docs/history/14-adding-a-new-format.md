## Adding a new format: a cookbook

Three questions determine the shape of a new reader:

1. **Is it naturally row-oriented and possibly nested** (a record format
   like Avro or MessagePack)? Decode each record to `serde_json::Value` (or
   bridge to one) and call `profile_json_records`. This is almost always
   the least code for a new format — see `columns_from_avro` or
   `columns_from_msgpack` for the pattern (both under ~40 lines including
   the value-conversion helper). If the format is naturally a single
   document rather than many records (TOML), or can be either depending on
   the file (YAML), see `columns_from_toml` / `columns_from_yaml` — profile
   a lone document as one record rather than inventing a fake row count,
   and pick the record list based on what's actually in the file (a
   top-level sequence vs. a top-level mapping vs., for formats that support
   it, a multi-document stream) rather than assuming one shape.
2. **Is it flat/columnar with no nesting** (a new spreadsheet-like format)?
   Build `Vec<ColumnInput>` (name, current_type, raw string values, total
   count) and map through `profile_column`. See `columns_from_xlsx` or
   `columns_from_fixed_width` — the latter also shows what to do when
   there's no delimiter or schema to read structure from: require it
   explicitly (`--widths`) rather than guess at column boundaries. If the
   format is binary with a runtime-only-known layout (no crate ships a
   generic dynamic value type for it), see `columns_from_npy` /
   `npy_value_to_string` for the pattern: decode by hand from the format's
   own type descriptor, and fall back to a hex dump for anything not
   representable as a simple value rather than fabricating one. If it's a
   fixed text grammar with no delimiter-based structure (a log format, a
   report with a known layout), see `weblog_support`/`syslog_support` for
   the pattern: one hand-rolled forward-scanning parser per variant (no
   `regex` dependency needed for a small, fixed number of known grammars -
   see the Dependency footprint section for why and how this was verified
   against the real `regex` crate before trusting it), split any compound
   fields into their own columns, decode any packed numeric codes against
   the format's own fixed lookup table rather than leaving them opaque,
   and hard-error with the line number on a line that doesn't match rather
   than skip or misparse it.
3. **Can one file hold multiple tables** (another embedded-database
   format, or anything with named sections/sheets/arrays)? Return
   `Vec<(String, Vec<ColumnProfile>)>` like `columns_from_sqlite`,
   `columns_from_xlsx`, `columns_from_ini`, or `columns_from_npz` and let
   `run()`'s `BTreeMap` unification handle the rest — don't special-case
   rendering.

Then, regardless of which shape:

- Add the dependency with `cargo add <crate> --optional`, and a named
  feature in `[features]` (`Cargo.toml`) using `dep:` syntax — never make a
  new format's dependency non-optional. Add it to `full = [...]` too.
- Add the reader function behind `#[cfg(feature = "...")]`, with a
  `#[cfg(not(feature = "..."))]` stub returning
  `bail!("... isn't compiled in - rebuild with --features ...")`.
- Add a variant to `InputFormat`, wire it into `detect_format` (both the
  `--format` override arm and the extension-inference arm), give it a label
  in `InputFormat::as_str`, and add a dispatch arm in `run()`.
- Build a small fixture, run it, and eyeball the output before trusting it —
  this project's whole history is heuristics that looked right and weren't
  (see "Design philosophy"). Then add a `tests/fixtures/` file and a
  `#[cfg(feature = "...")]`-gated test in `tests/integration.rs`.
- If the new dependency is heavy (anything pulling in more than a handful
  of transitive crates), budget real time for the first clean build —
  `arrow`+`parquet` alone take ~7-9 minutes from a cold cache in a
  constrained environment. Build in the background and poll rather than
  blocking; a first `cargo build` for a new heavy dependency can exceed a
  single command's time limit in some sandboxes.
