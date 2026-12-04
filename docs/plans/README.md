# Plans: graphify-gap program (2026-11)

The planner (Opus) writes one spec per phase in this folder. An executor
(a Sonnet subagent) builds each spec on its own branch. The planner
verifies the work and merges it. Only one executor runs at a time, and
phases run in the order of this table.

| Order | Phase | Spec | Depends on |
|---|---|---|---|
| 1 | 0b | `00b-readme-drift.md`: README lists every format; single-feature warnings | - |
| 2 | 0d-1 | `00d-no-python.md` part 1: CI, tests, release and benches without Python | - |
| 3 | 0d-2 | `00d-no-python.md` part 2: vector and fixture generators in Rust | 0d-1 |
| 4 | 0d-3 | `00d-no-python.md` part 3: the graph oracles in Rust | 0d-2 |
| 5 | 0c | `00c-graph-fuzz.md`: hostile-input fuzzing of the graph-era parsers | - |
| 6 | 1a | `01a-mcp-server.md`: `sniff-rs mcp`, a stdio MCP server | - |
| 7 | 1b | `01b-agent-files.md`: `sniff-rs agent init/install` | 1a |
| 8 | 2 | `02-ignore-files.md`: `.gitignore` and `.sniff-rs-ignore` | - |
| 9 | 3 | `03-incremental.md`: re-read only what changed; `--watch`; git hooks | 2 |
| 10 | 4 | `04-report-clustering.md`: surprising links, suggested questions, `--cluster-only`, `--exclude-hubs`, Leiden | - |
| 11 | 5a/5b/5c | `05-code-structure.md`: symbols, `calls`/`inherits`, rationale and citations | 4 |
| 12 | 6 | `06-exports.md`: SVG, markdown wiki, call flow, Neo4j push | 5 |

## Executor protocol (every phase)

Read `CLAUDE.md` first. Its rules and its "How to verify a change" list
apply to every phase. Rule 11 is the most important here: no Python
anywhere, and every tool and oracle is Rust. Then read your spec.

`X` below means
`cargo run -q --release --manifest-path tools/xtask/Cargo.toml --`
(see `tools/xtask/README.md`).

1. **Work only in your worktree and on your branch.** Do not push. Do not
   merge. Do not touch `main` or another worktree. Commit your work on
   your branch in logical commits.
2. **Baseline first.** Before you change code, run
   `cargo +nightly build --release`. Then copy `target/release/sniff-rs`
   to `$TMPDIR/sniff-rs.base`.
3. **Follow the spec.** If the spec is wrong, or a choice in it would
   change existing output in a way the spec does not name, stop. Report
   the problem and do not guess. If a choice does not change any
   behaviour that a user sees, decide it and record it in your report.
4. **Oracle before trust.**
   - Build the independent check the spec names as a subcommand of the
     Rust crate `tools/oracles` (`src/<check>.rs`, plus a line in its
     `main.rs` dispatch). Create the crate if it is missing: its own
     `Cargo.toml` with `publish = false` and an empty `[workspace]` table,
     as `tools/xtask` has, and a README listing each check and how to run
     it. A check runs the sniff-rs binary as a subprocess. Commit
     `Cargo.lock`.
   - Run it on generated inputs and on real files.
   - Break one expectation and show that the check fails.
   - You can add crates to `tools/oracles`, and read official
     documentation on the web. The product itself must not use the
     network, and you must not write Python.
5. **Verify all of these before you report:**
   - `cargo +nightly test --release`
   - `cargo test --release --no-default-features`
   - `cargo +nightly fmt --check`, and `cargo fmt --check` in each tool
     crate you add
   - the CI lint command in `CLAUDE.md`, and `cargo clippy` in each tool
     crate you add, with no warnings
   - `X features`, with zero problems
   - `X sweep target/release/sniff-rs tests/fixtures`, with zero problems
   - `X compare $TMPDIR/sniff-rs.base target/release/sniff-rs tests/fixtures`,
     where every difference is intended and explained

   Rebuild the full release binary (`cargo +nightly build --release`)
   before the last two steps, because the minimal build replaces it.
6. **Write the docs.**
   - `CHANGELOG.md` under `## [Unreleased]`.
   - A `docs/history/NN-*.md` record with what, why, verification numbers
     and what is not covered. Use the number your spec names.
   - `README.md` and `--help` if a user sees the change.
   - Do not edit `CLAUDE.md`. List the changes it needs in your report
     (for example, a new module file); the planner applies them at merge.
   - Write prose in ASD-STE100 Simplified Technical English.
7. **Privacy.** Do not read `~/Downloads/test-case` unless the spec asks
   for it. If it does, report only aggregates. Never print its paths or
   contents.
8. **Report**, as your final message:
   - the branch name and its commits;
   - what you built;
   - each verification step with its result and numbers;
   - every output difference from the baseline, and why it is intended;
   - deviations from the spec and why;
   - open questions.

   Do not claim a step passed unless you ran it and saw it pass.

## Backlog (small items found during phases)

- `FORMAT_CATALOG` says `vcf-variants` is "`--format` only", but a
  `.vcf` file that starts with `##fileformat=VCF` (or an extensionless
  file that does) is detected by content. `--list-formats` understates
  this. The README table already says it correctly. (Found in 0b.)
- Deep nesting in the code reader: 1,000,000 open `(` use 243 MB at peak
  (189 MB before 0c). The memory is linear in the input, but large.
  Decide whether the code reader caps its nesting depth. (Found in 0c.)
- `regex_lite` worst case: a hostile pattern in `.sniff-rs.toml` still
  costs text length × program size, with programs up to 20,000
  instructions. The user writes that file, so this is not urgent.
  (Found in 0c.)
- The default fuzz suite runs with a 2 s time budget for each call in
  CI's debug build. Watch for timing failures on slow runners. (Found in
  0c.) In 1a, `fuzz_image_metadata_jpeg` went over the budget twice
  (2.1 s and 2.4 s) on a machine with a load average of 100 to 200; it
  passed alone (0.7 to 1.0 s) and on CI.
- `actions/checkout@v4` runs on Node.js 20, which GitHub deprecated.
  Move the workflows to a version that uses Node.js 24. (Found in 0c.)
- Linking, communities, the report and the writes take 40 to 46 s of
  every graph run on 50,000 files, even after a one-file change (reading
  that change takes about 3.6 s). Incremental linking is the next large
  speed gain for `--watch` and the hooks. (Found in 3; numbers in
  history 38.)
