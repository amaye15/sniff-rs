# 37: `sniff-rs graph` honours `.gitignore` and `.sniff-rs-ignore` (phase 2)

graphify honours `.gitignore`, so build output, virtual environments and
`node_modules` stay out of its graph. Before this phase, `sniff-rs graph`
read every file under its input, except its own skips (`.git`,
`__pycache__`, `node_modules`, `.DS_Store`, its own output). Only the
`include` and `exclude` globs of the config file made the set smaller. The
spec is `docs/plans/02-ignore-files.md`.

## What changed

- `src/ignore_rules.rs` is a new module with no feature gate. It holds the
  parser of an ignore file, the glob matcher and the rules of one walk
  (`IgnoreRules`). No new dependency: the `ignore` crate is in
  `tools/oracles` only.
- `walk_files_sorted` in `src/lib.rs` is `collect_files_sorted` with an
  optional `IgnoreRules`. Without the rules it is the same walk, so
  directory profiling (`sniff-rs DIR`, `--combine`) and `diff DIR` do not
  change. With the rules, an ignored file is left out and an ignored
  folder is not walked. The walk order of the other files does not change.
- `knowledge_graph::collect` takes `CollectOptions::ignore`. The rules are
  on by default. `--no-ignore` or `ignore = false` under `[graph]` in
  `.sniff-rs.toml` (or `.sniff-rs.json`) turns them off, and the flag wins.
- The commands that walk a data folder for a graph apply the rules and
  take `--no-ignore`: `graph`, the queries `explain`, `path`, `rank`,
  `search`, `neighbors`, `subgraph`, `communities` (when `<INPUT>` is a
  directory), and `sniff-rs mcp` on a directory, also in its `rebuild`
  tool. `--no-ignore` is in the `OPTIONS:` section of each help text, so
  the completions name it.
- `graph merge` does not change and has no `--no-ignore`. A directory
  input of `graph merge` means the `graph.json` in it; `graph merge` walks
  no folder.
- `sniff-rs graph DIR --list-files` prints the relative paths (with `/`)
  of the files the graph would read, one on each line, in walk order, and
  exits 0. It applies the config file, `--include`, `--exclude` and
  `--no-ignore`, and reads no file, writes no output folder and no cache.
  It is a hidden flag for the oracle: it is not in `--help`, so it is not
  in the completions.
- When the rules skip every file, the error "no files found under ..."
  says how many files and folders the rules skipped and names
  `--no-ignore`.
- The ignore files are graphed like any other text file when no rule
  ignores them, as git tracks `.gitignore`.

## The rules

The rules come from these files. The walk up from the input to find the
root of the work tree stops at the nearest folder that holds `.git` (a
folder, or a file as in a linked worktree or a submodule). git itself is
not run.

| File | Where | Read when |
|---|---|---|
| `$GIT_COMMON_DIR/info/exclude` | the git directory of the work tree; `.git` may be a `gitdir:` file, and a `commondir` file may name the shared directory | the input is in a work tree |
| `.gitignore` | each folder from the root of the work tree down to the input | the input is in a work tree |
| `.gitignore` | each folder of the input | always |
| `.sniff-rs-ignore` | each folder of the input (not above it) | always |

Precedence, lowest first: `info/exclude`, then for each folder from the
top down its `.gitignore` and then its `.sniff-rs-ignore`. The last
pattern that matches decides. So a deeper file wins over a shallower one,
and in one folder a `.sniff-rs-ignore` line wins over a `.gitignore` line.
A folder is checked against the rules of the folders above it (not its
own), as git does. When a folder is ignored, the walk does not enter it,
so a file in it cannot be included again.

A folder below the input that holds its own `.git` is a nested
repository. In it, the `.gitignore` and `info/exclude` rules of the folders
above it stop, and its own `info/exclude` applies. This is what gitignore(5)
says ("up to the top-level of the working tree"), and what ripgrep does.
The `.sniff-rs-ignore` rules above it still apply, because they are not git
rules.

With the rules on, the walk does not enter a folder named `.git`. git never
looks there, and the graph skipped every file in it already.

## Decisions

- **git's code, not only its manual.** The parser and the matcher follow
  `dir.c` and `wildmatch.c`. The manual leaves these cases out:
  - A line is cut at a NUL byte. A UTF-8 byte order mark at the start of
    a file is skipped. One carriage return before the line end is removed.
  - Only spaces are trailing white space. A tab stays in the pattern.
  - Matching is on bytes: `?` matches one byte (not one character), and
    the classes `[:alpha:]` and so on hold ASCII bytes only. `[:space:]`
    is tab, line feed, carriage return and space (git's own table, not the
    C library's; the oracle's probe 0 shows that git does not match `\v`
    and `\f`).
  - A pattern git treats as invalid never matches, and the other lines of
    the file still count: an unclosed `[` (also `[]` and `[!]`), an
    unknown `[:name:]`, and a pattern that ends in a backslash.
  - `**` is special only after the start of the pattern or a `/`, and
    before the end, a `/` or `\/`. Any other run of stars is one `*`. This
    is also true right after the literal start of a pattern: `q/x**/y` is
    `q/x*/y`, and git 2.52 keeps `q/xa/b/y` for it. (A first reading of
    `dir.c`, which gives only the part after the literal start to
    `wildmatch`, said the opposite. The oracle's probes showed git's
    answer, and the matcher follows git.)
  - `**\/x` (an escaped slash after `**`) is any bytes, then `/x`: unlike
    `**/x`, it does not match `x` itself.
  - A file larger than 100 MiB is not read: git 2.52 does not read it
    either (the oracle's last probe). A `.gitignore` or `.sniff-rs-ignore`
    that is a symbolic link is not read, because "Git does not follow
    symbolic links when accessing a .gitignore file in the working tree"
    (gitignore(5), NOTES). `info/exclude` is read through a link.
- **The input folder is always walked.** When a rule above the input
  ignores the input folder itself (or a folder between it and the root),
  git lists nothing in it. sniff-rs walks the folder that you name and
  applies the rules below it, as ripgrep does. The common case is a data
  folder that the repository's `.gitignore` names: with git's answer the
  default graph of that folder would be empty. The oracle compares these
  inputs with git on a copy in which the path to the input is re-included
  (see "Verification"). This is a choice the spec does not name: see
  "Open question" below.
- **Paths.** The matcher works on `/`-separated paths relative to the
  folder of the ignore file, on every OS. A name that is not UTF-8 is
  matched as its lossy UTF-8 string (each bad byte is U+FFFD, three
  bytes), so a pattern such as `?.txt` does not match it the way git
  matches the raw bytes. macOS does not allow such names; Linux does.
- **Case.** Names must match in case. `core.ignorecase` is not read. git
  sets it to true when it makes a repository on a file system that
  ignores case (the default on macOS and Windows), so git there can ignore
  `Build/` with the pattern `build/`; sniff-rs does not.
- **Not read:** the global excludes file (`core.excludesFile`, by default
  `~/.config/git/ignore`), `$GIT_DIR` and `$GIT_WORK_TREE`, and the index
  (a file that git tracks is ignored by sniff-rs when a rule matches it;
  git does not ignore a tracked file).
- **Cache.** The rules change which files are read, not what one file
  reads as, so the per-file cache key does not change. A run after a new
  `.gitignore` drops the nodes of the ignored files (integration test
  `graph_a_cached_run_after_a_new_gitignore_drops_the_ignored_files`). The
  cache already reads every file again when the set of file names changes.

## The matcher

A glob is compiled to a list of steps: a byte, `?`, a class (a 256-bit
set), `*` (any bytes but `/`), `**` at the end (any bytes), and `**/` as
two steps (a start step that goes on to the loop or skips it, and a loop
that reads any bytes and ends at a `/`). The match runs the steps as a set
of states over the path, one byte at a time (a non-deterministic
automaton). It does not backtrack, so a pattern with many `*` is never
exponential. The live states stay in a window that grows by a few states
for each byte, so one match costs at most (path length) x (the smaller of
the pattern length and a few times the path length) steps. Runs of `**/`
are merged into one, because they match the same paths.

The compiler is linear in the length of the pattern. git looks for the `]`
of each `[:` inside a bracket expression with a new scan, so a line of
`[[:[:[:...` costs (line length)^2 in git. The fuzz run found this: one
20 KB line took 0.6 s in a debug build. sniff-rs makes a table of the next
`]` once for each pattern, which gives the same answer.

A literal pattern is compared directly, and a name pattern `*literal` is a
test of the end of the name, as in git.

## Verification

### The oracle: `oracles gitignore-check`

`tools/oracles/src/gitignore_check.rs` compares `sniff-rs graph DIR
--list-files` with two references:

- the real `git` program (2.52.0 here): `git ls-files --others
  --exclude-standard -z`, with `core.excludesFile=/dev/null`,
  `core.ignorecase=false`, and no global or system configuration;
- the `ignore` crate 0.4.35 (ripgrep's walker, `git_global(false)`,
  `require_git(true)`, hidden files on).

sniff-rs must agree with git. git does not read `.sniff-rs-ignore`, so the
references run on a copy of each tree in which a folder's `.gitignore`
holds its own lines and then those of its `.sniff-rs-ignore` (the
precedence that sniff-rs gives them). A subfolder input is only chosen
where no `.sniff-rs-ignore` sits above it. When git ignores the subfolder
itself, git runs on one more copy, in which a `!/NAME/` line at the end of
the parent's `.gitignore` re-includes each folder on the path to the
input; that line matches only that folder, so every rule inside the input
stays the same.

The generated inputs (seed 2026):

- 300 random trees: up to 12 folders 5 deep, up to 60 files, names with
  dots, spaces, `#`, `!`, `[`, `]`, `{`, `}`, `*`, `?`, `\`, `é`, `日本`,
  emoji; `.gitignore` files at random levels (root 80 %, other folders
  45 %), `.sniff-rs-ignore` files, a `.git/info/exclude` (30 %), and a
  nested repository in 45 trees. The pattern grammar covers each rule:
  anchors, trailing `/`, negation (also of a file under an excluded
  folder), `*`, `?`, classes and POSIX classes, `**` in every position and
  not next to `/`, escapes, trailing spaces, escaped spaces and tabs,
  comments, blank lines, CRLF, a byte order mark, NUL, invalid patterns,
  braces. The whole tree and one subfolder (235 inputs, 63 of them ignored
  by git) are compared.
- The pattern phase: 29 fixed probes (one for each rule that this record
  states) and 1,000 random ignore files of 1 to 3 lines over one tree of
  169 files (with control characters, trailing white space and escapes
  in the names).

| Run | Comparisons | Files kept by git | Files ignored by git | sniff-rs differs from git |
|---|---|---|---|---|
| generated, final binary | 1,564 | 167,623 | 19,614 | 0 |
| `--break` (trailing `/` removed from what git sees), no pattern phase | 535 | 8,037 | 3,844 | 147 (exit 1) |

Real trees (git: every tracked or untracked file, less the tracked files
that the rules ignore):

| Input | Files | sniff-rs | `ignore` crate |
|---|---|---|---|
| `tests/fixtures` | 885 | same | same |
| the repository root (a linked worktree: `.git` is a `gitdir:` file, `info/exclude` comes through `commondir`) | 1,118 | same | same |
| `tools` (input inside the work tree; `/tools/*/target` comes from the root `.gitignore`) | 62 | same | same |

With `--break` on `tests/fixtures` (one file dropped from the git set) the
check fails.

**The oracle found three errors during this phase**, each fixed before the
final run:

1. `**/` could take its "no folder" step after it read bytes, so `a/**/b`
   matched `a/xb`. On the binary with this error, two probes and one
   random pattern file differed from git (the unit test that compares the
   matcher with a port of `wildmatch` failed too).
2. A first reading of `dir.c` said that a `**` right after the literal
   start of a pattern is special. git 2.52 says no (`probe/q/x**/y` keeps
   `probe/q/xa/b/y`).
3. In the first full run, one comparison failed because the reference
   for an input that git ignores was the `ignore` crate, which reads `{`
   as a brace group. The git-based reference above replaced it.

**Where the `ignore` crate differs from git** (77 of the 1,564
comparisons; git is right in each, and sniff-rs follows git):

| Cause | Cases |
|---|---|
| braces: the crate reads `{a,b}` as alternatives (and rejects an unclosed `{`); git reads `{` and `}` as letters | 62 |
| a NUL byte in a line: git ends the pattern there | 8 |
| `**//`: the crate ignores folders with it; git matches nothing | 2 |
| `**\/x`: an escaped slash after `**` | 2 |
| `[:space:]`: the crate also matches `\v` and `\f` | 1 |
| an unclosed `[` (`**/[b.html`): git never matches it | 1 |
| an ignore file over 100 MiB: git does not read it | 1 |

With `require_git(false)`, the crate also applied the rules above a nested
repository inside it; with `require_git(true)` it stops there, as git does.

### Unit, integration and fuzz tests

- `src/ignore_rules.rs` has 27 unit tests: one for each rule of the
  PATTERN FORMAT section of gitignore(5), its examples, line ends, the
  rules of a walk (precedence, a file under an excluded folder, the work
  tree above the input, an ignored input, a nested repository, a `gitdir:`
  file with `commondir`, an ignore file that is a symbolic link), and
  `the_matcher_agrees_with_a_port_of_git_wildmatch`: 200,000 random short
  patterns and paths, the set-of-states matcher against a direct port of
  git's backtracking `dowild`.
- `tests/integration.rs`: six tests on `tests/fixtures/edge_graph_ignore`
  (`--list-files`, the nodes of `graph.json` with and without
  `--no-ignore`, the work tree above the input with `info/exclude`, a
  nested repository, an ignored input, the config key, the error when
  every file is ignored, a cached run after a new `.gitignore`, a query
  command, `sniff-rs mcp` with `--no-ignore` and its `rebuild` tool, the
  help texts and the completions).
- The fixture keeps its ignore files as `_gitignore` and
  `_sniff-rs-ignore`: a real `.gitignore` in it would make this
  repository's git ignore fixture files. The tests copy the tree and
  rename them. `git status --ignored` lists all 20 fixture files as
  untracked, none as ignored, before the commit.
- Fuzzing (`src/fuzz_tests.rs`): `fuzz_ignore_file` (the ignore file is
  the input, matched against 8 paths) and `fuzz_ignore_paths` (the path is
  the input, cut at 16 KiB, against fixed rules), plus
  `ignore_rules_take_linear_time_on_hostile_patterns` (20,000 `*a`,
  20,000 `**/a/`, 100,000 `[`, 100,000 `[:`, a 1 MiB literal, 50,000
  lines). In a debug build with `SNIFF_FUZZ_ITERS=20000`: 20,011 and
  20,008 inputs, no panic, slowest calls 0.21 s and 0.15 s. The first such
  run found the `[:` scan (see "The matcher").

### The builds and the baseline

| Step | Result |
|---|---|
| `cargo +nightly test --release --no-fail-fast` | 984 library tests pass (16 ignored), 933 integration tests pass |
| `cargo test --release --no-default-features --no-fail-fast` | 662 library tests pass (13 ignored), 370 integration tests pass |
| `cargo +nightly fmt --check`; `cargo fmt --check` in `tools/oracles` | clean |
| the CI lint (`clippy --all-targets -D warnings`); `clippy --all-targets -D warnings` in `tools/oracles` | no finding |
| `cargo test` in `tools/oracles` | 93 pass |
| `xtask features` | 39 features checked, 0 with problems |
| `xtask sweep target/release/sniff-rs tests/fixtures` | 3,780 runs (exit 0: 3,133, exit 1: 647), 0 problems |
| `xtask compare` (baseline: `main` at 8ede8c7) | 3,717 runs, 0 differ |

## Output differences

`xtask compare` finds no difference. No graph fixture holds a
`.gitignore`, and the root `.gitignore` of the repository hides no graph
fixture file (see "Pitfall"). The new fixture `edge_graph_ignore` keeps
its ignore files under other names, so both binaries read all its files.
Outside the fixtures, the output changes where a `.gitignore`,
`.git/info/exclude` or `.sniff-rs-ignore` ignores files of the graphed
folder: those files are no longer nodes. The error for a folder whose
every file is ignored is new.

## Pitfall

The tests, `xtask compare` and `xtask sweep` graph fixture folders inside
this repository, so the repository's root `.gitignore` and the
`.git/info/exclude` of the person who runs them apply. The root
`.gitignore` (`/target`, `/tools/*/target`, `__pycache__/`) hides no
graph fixture file: its only rule that matches inside `tests/fixtures` is
`__pycache__/`, a folder that the graph skipped already. A pattern such as
`*.csv` in a developer's own `info/exclude` would change those graph runs.

## Open question

- The input folder is always walked (see "Decisions"). If the planner
  wants git's answer instead (an ignored input gives an empty graph), the
  change is small: in `IgnoreRules::for_input`, check each folder from the
  root down to the input against the rules above it.

## Not covered

- `core.excludesFile`, `core.ignorecase`, `$GIT_DIR`, the index and the
  sparse-checkout patterns are not read.
- A `.gitignore` that git reads from the index (a skip-worktree file that
  is not on disk) is not read.
- A nested repository is any folder that holds `.git`. git also checks
  that the `.git` is a valid repository.
- Names that are not UTF-8 are matched as lossy strings (see "Paths").
- The oracle's trees hold no symbolic links and run on macOS only. A unit
  test covers a `.gitignore` that is a symbolic link (Unix). The
  integration tests run on Windows in CI.
