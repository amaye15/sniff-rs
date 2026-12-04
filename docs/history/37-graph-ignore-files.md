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
    C library's).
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
  - A file larger than 100 MiB is not read, as git does since 2.40. A
    `.gitignore` or `.sniff-rs-ignore` that is a symbolic link is not
    read, because git does not follow a symbolic link to a `.gitignore` in
    the work tree. `info/exclude` is read through a link.
- **The input folder is always walked.** When a rule above the input
  ignores the input folder itself (or a folder between it and the root),
  git lists nothing in it. sniff-rs walks the folder that you name and
  applies the rules below it, as ripgrep does. The common case is a data
  folder that the repository's `.gitignore` names: with git's answer the
  default graph of that folder would be empty. The oracle compares these
  inputs with the `ignore` crate. This is a choice the spec does not name:
  see "Open question" below.
- **Paths.** The matcher works on `/`-separated paths relative to the
  folder of the ignore file, on every OS. A name that is not UTF-8 is
  matched as its lossy UTF-8 string (each bad byte is U+FFFD, three
  bytes), so a pattern such as `?.txt` does not match it the way git
  matches the raw bytes. macOS does not allow such names; Linux does.
- **Case.** Names must match in case. `core.ignorecase` is not read. git
  on macOS and Windows sets it to true in a new repository, so git there
  can ignore `Build/` with the pattern `build/`; sniff-rs does not.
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

The numbers are in "Verification numbers" below.

## Open question

- The input folder is always walked (see "Decisions"). If the planner
  wants git's answer instead (an ignored input gives an empty graph), the
  change is one line in `IgnoreRules::for_input`: check each folder from
  the root down to the input against the rules above it.

## Not covered

- `core.excludesFile`, `core.ignorecase`, `$GIT_DIR`, the index and the
  sparse-checkout patterns are not read.
- A `.gitignore` that git reads from the index (a skip-worktree file that
  is not on disk) is not read.
- A nested repository is any folder that holds `.git`. git also checks
  that the `.git` is a valid repository.
- Names that are not UTF-8 are matched as lossy strings (see "Paths").
