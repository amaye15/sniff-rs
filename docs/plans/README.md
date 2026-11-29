# Plans: graphify-gap program (2026-11)

The planner (Opus) writes one spec per phase in this folder. An executor
(a Sonnet subagent) builds each spec on its own branch. The planner
verifies the work and merges it.

| Phase | Spec | Depends on |
|---|---|---|
| 0b | `00b-readme-drift.md`: README lists every format, enforced by a test | - |
| 0c | `00c-graph-fuzz.md`: hostile-input fuzzing of the graph-era parsers | - |
| 1a | `01a-mcp-server.md`: `sniff-rs mcp`, a stdio MCP server | - |
| 1b | `01b-agent-files.md`: `sniff-rs agent init/install` | 1a |
| 2 | `02-ignore-files.md`: `.gitignore` and `.sniff-rs-ignore` | - |
| 3 | `03-incremental.md`: re-read only what changed; `--watch`; git hooks | 2 |
| 4 | `04-report-clustering.md`: surprising links, suggested questions, `--cluster-only`, `--exclude-hubs`, Leiden | - |
| 5a/5b/5c | `05-code-structure.md`: symbols, `calls`/`inherits`, rationale and citations | 4 |
| 6 | `06-exports.md`: SVG, markdown wiki, Neo4j push | 5 |

## Executor protocol (every phase)

Read `CLAUDE.md` first. Its rules and its "How to verify a change" list
apply to every phase. Then read your spec.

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
   - Build the independent check the spec names, and commit it in
     `tools/`.
   - Run it on generated inputs and on real files.
   - Break one expectation and show that the check fails.
   - You can install oracle tools (`pip install --user`, `npm`) and read
     official documentation on the web. The product itself must not use
     the network.
5. **Verify all of these before you report:**
   - `cargo +nightly test --release`
   - `cargo test --release --no-default-features`
   - `cargo +nightly fmt --check`
   - the CI lint command in `CLAUDE.md`
   - `python3 -I tools/check_features.py`
   - `python3 -I tools/sweep_fixtures.py target/release/sniff-rs tests/fixtures`,
     with zero problems
   - `python3 -I tools/compare_binaries.py $TMPDIR/sniff-rs.base target/release/sniff-rs tests/fixtures`,
     where every difference is intended and explained

   Rebuild the full release binary before the last two steps, because
   the minimal build replaces it.
6. **Write the docs.**
   - `CHANGELOG.md` under `## [Unreleased]`.
   - A `docs/history/NN-*.md` record with what, why, verification numbers
     and what is not covered.
   - `README.md` and `--help` if a user sees the change.
   - Do not edit `CLAUDE.md`. List the changes it needs in your report
     (for example, a new module file); the planner applies them at merge.
   - Phases run in parallel, so take the history file number your spec
     names, and keep your `CHANGELOG.md` entry to its own lines.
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
