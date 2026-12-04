# 38: Incremental graphs, `graph --watch` and `graph hook` (phase 3)

graphify has `--update`, `watch` and git hooks. Before this phase,
`sniff-rs graph` kept a per-file cache in `OUTPUT/.sniff-rs-cache`, but
every cache key held a hash of every file name in the input (the `names`
value in `collect`). One added, removed or renamed file read every file
again, because a text's file references are found against the set of
names. The spec is `docs/plans/03-incremental.md`.

## What changed

- **Re-read only what changed.** The cache key has no hash of the file
  names now. Each cache entry keeps a `ScanRecord`
  (`src/knowledge_graph.rs`), so the result is good for any set of names:
  - `names_fp`: a hash of the names of the run that read the file (the
    names that `KnownFiles` keeps: lowercase, 3 characters or more, with a
    `.`; a name with whitespace by its last word);
  - `words`: the hashes (FNV-1a, 64 bits) of every lowercase word that the
    scan looked up as a file name (`content_scan::WordLog`, filled in
    `ref_token`), sorted, at most 8,192; past that the entry is
    *saturated* and holds none;
  - `names`: the names of that run whose lookup word has a hash in
    `words`, sorted.
- **When a cached entry is used.** Its key (path, size, modified time,
  build, `--samples`, the options that change one file's result) must
  match, its checksum must be good, and its side files must be as they
  were (below). Then the names of this run are compared with the record
  (`ScanRecord::check`):
  - the same `names_fp`, or the same names for its `words`: reused as it
    is;
  - only names removed: reused, and the references to the removed names
    are dropped (`drop_removed_refs`). A reference list that is full
    (`content_scan::MAX_REFS`, 256) and loses a reference is scanned
    again, because a new scan can find a reference that the list had no
    room for;
  - a name added whose lookup word is in `words`, or a saturated record
    and other names: the file is read again ("re-scanned for new
    names").
- **Linking already drops a removed name.** `link_references` looks a
  reference up by its last path component in the names of the files of
  the run and skips it when no file has that name. So a stale reference
  links to nothing. The cache drops it anyway, so that a cached `KgFile`
  is equal to one that a run with no cache reads.
- **The summary line.** A run with the cache prints
  `cache: R reused, S re-scanned for new names, N read` to stderr after
  the files are read. `R` counts the files taken from the cache (a
  content hash may have been added), `S` the files read again because the
  names changed, and `N` the files with no usable entry (new, renamed,
  changed, damaged entry, changed side file). A run with no cache prints
  no such line. The progress lines do not change.
- **`CACHE_FORMAT` is 8.** An entry is a line with the FNV-1a hash of the
  rest (16 hex digits), then the JSON document. An entry of format 7 has
  no such line, so it is read again and never misread. A damaged entry
  (a flipped bit, a cut end, a wrong count) fails the checksum or the
  parse, and the file is read again and the entry written again.
- **`sniff-rs graph DIR OUT --watch [--interval SECS]`** (`watch_graph` in
  `src/lib.rs`). It builds once, then lists the input every interval
  (default 2 s, from 0.5 to 3600) with the walk of the build
  (`knowledge_graph::watch_listing`: `select_paths`, so the same
  `walk_files_sorted`, ignore rules and globs), as (relative path, size,
  modified time). When the listing changed, it waits until two listings
  one interval apart are the same, then builds again with the cache and
  prints one line, for example:

  ```
  2026-12-05T14:03:22Z rebuilt: 1 file changed (1 added, 0 modified, 0 removed); cache: 1 reused, 1 re-scanned for new names, 1 read; 9 nodes, 7 links; 0.04 s
  ```

  The time is UTC (`std` has no time zone). The first build prints its
  usual lines (progress, cache, status); the builds after it print the
  one line only. A failed build prints `... rebuild failed: ...: <error>`
  and the watch goes on; the next change builds again. When the input
  cannot be listed (it was removed), the error is printed once. The
  output folder holds the marker file, so the walk skips it; a
  `--cache-dir` under the input is left out of the listing. A Delta Lake
  or Iceberg table folder is one entry, with a hash of its tree.
  `--watch` with OUTPUT_DIR `-` is an error, and so is `--interval`
  without `--watch`. The config file is read once, at the start.
- **`sniff-rs graph hook install|uninstall [DIR] [OUT] [--dry-run]`**
  (`src/graph_hook.rs`). See "The hook block" below.
- **Atomic writes.** `write_atomically` (`src/lib.rs`) writes a file to
  `.sniff-rs-tmp-<process id>-<name>` in the same folder and renames it.
  `graph` and `graph merge` write `graph.json`, `GRAPH_REPORT.md`,
  `unlinked.json`, each export, the marker file and each note of the
  Obsidian vault this way. A cache entry is written to
  `<entry>.tmp<process id>` and renamed, as before. At the start of each
  build, `remove_stale_temp_files` removes the files of the
  `.sniff-rs-tmp-<digits>-<name>` pattern in the output folder (and in the
  vault): those of its own process, and those that nothing wrote for 10
  minutes. A run that writes at the same time keeps its own, so two runs
  at once (two hooks) can do the same work twice but leave no half
  file. There is no lock file. The data is not synced to the disk: the
  rename protects against a run that stops, not against a power cut.

## Every set-dependent field of `KgFile`

The spec asks for each result that depends on the set of files, not on
the file alone.

| Field | Depends on | How the cache handles it |
|---|---|---|
| `text.refs`, and `content.refs` of each column in `tables` | the names of all files (`KnownFiles`) | the `ScanRecord` above |
| `hash` (for `duplicate_of`) | the sizes of all files (`same_size_paths`): only a file that shares its size with another gets one | the entry keeps a hash once it is worked out. A cached file that needs one and has none gets it from its bytes, with no read of the content, and the entry is written again. A file that does not need one gets none in the graph, though its entry may keep one |
| `tables`, `kind`, `error` of a SQLite database | its write-ahead log `<db>-wal` (`DbFile::open`) | *side file*, below |
| `tables`, `kind`, `error` of a dBASE table with memo fields | its memo file (`.dbt`, `.DBT`, `.fpt`, `.FPT`, same stem) | *side file*, below |
| everything of a Delta Lake or Iceberg table | every file in the table folder (the walk gives the folder as one entry) | the key holds a hash of the tree of the folder (`tree_fingerprint`) |
| `people` with role `git-author`, `changes_with` | the git history | not cached: `attach_git_history` runs after the cache, as before |
| the files of `--db` | a running database | not cached, as before |
| `mtime`, `places`, `days`, `meta`, `code`, `image_hash`, `sheet_refs`, the rest of `tables` and `text` | the file alone (and options in the key: `--samples`, `--people`, `--geo`, `--geo-cell`, `--timeline`, the config file's identifier patterns) | the key |

**Side files.** A reader that looks for a file beside its input calls
`note_side_file` (`src/lib.rs`), whether the file is there or not:
`sqlite_support::DbFile::open` for the `-wal` log, and
`dbase_support::MemoFile::open` for each memo name it tries. While the
cache reads a file it logs these paths (`SideFileLog`). The entry keeps
each one under the root, relative, with what was there (kind, size,
modified time, or nothing). The entry is used only when each side file is
as it was. A reader of a decompressed copy looks beside the copy, in a
temporary folder, so such a path is not kept. A side path under the root
that is not UTF-8 cannot be found again, so the file gets no entry.

Before this phase, the hash of every name read every file again when a
side file was added, removed or renamed, but not when it changed (a WAL
that grew, a memo file written again), and not when a file changed two
folders down in a table folder (the folder's own modified time stays).
Those were stale results of a cached run. They are fixed here, as the
invariant needs.

## Decisions

- **One "re-scan" is a read.** A reference is found deep in a reader (a
  CSV cell, a JSON value, a line of text), so a file is scanned again by
  a read of the file. `S` counts those reads apart from `N`.
- **`S` counts more than new names.** A full reference list that loses a
  reference, and a saturated record when the names changed, are counted
  in `S` too, as they are scans because the names changed.
- **A saturated record is scanned again on any change of the names**,
  also when names were only removed. The spec drops the references in
  that case; but a saturated record keeps no names, so it cannot tell a
  removal from an addition. More than 8,192 distinct dotted words in one
  file is rare.
- **The names of the record are strings, the words are hashes.** A hash
  collision in `words` makes a scan that was not needed, never a missed
  one. The names are compared as strings, so a collision of two names
  cannot hide an added name. When the names of a record would be more
  than 8,192, the record is saturated too, which bounds an entry.
- **No cache line without a cache** (`--no-cache`, or OUTPUT_DIR `-`
  with no `--cache-dir`): the line says what the cache did.
- **`--watch`:** `std` polling only, no `notify` crate. Ctrl-C has the
  default signal behaviour (the process ends); the atomic writes make
  that safe. The output of a build has no progress lines after the first
  build, because one line per file of a large folder at each change is
  noise; the one line per build replaces them.
- **Stale temporary files** are those of the exact pattern, of this
  process or untouched for 10 minutes. `std` cannot ask whether another
  process is alive.
- **`graph hook` parsing** follows `graph merge`: `hook` as the first
  argument of `graph` is the subcommand, so a folder named `hook` is
  graphed as `./hook` (the help says so).

## The hook block

`graph hook install` finds the hooks folder with `git -C DIR rev-parse
--show-toplevel`, then `git -C TOP rev-parse --git-path hooks`. git runs
at the top of the work tree because a relative `core.hooksPath` starts
there, and git runs hooks there (githooks(5)). A unit test checks a
subfolder, a relative and an absolute `core.hooksPath`, and a linked
worktree (which shares the hooks of the main repository).

For `post-commit`, `post-merge` and `post-checkout`:

- No hook: one is made with `#!/bin/sh` and the block, mode `0755`.
- A hook whose first line is a `#!` line that runs `sh`, `bash` or `zsh`
  (directly or through `env`): the block goes at its end; a block that is
  there is replaced in place; the same block is kept. The mode bits stay,
  with the execute bits set.
- Anything else (no `#!` line, `node`, `perl`, `dash`), a hook that is
  not UTF-8, or damaged markers: refused with the reason, and no hook is
  changed (all three are checked before one is written).
- A hook that is a symbolic link (a hook manager): the block goes into the
  file it links to, and the link stays.

The block of `post-commit` (DIR and OUT are absolute paths, quoted for
`sh` with `'` as `'\''`; on Windows with `/`):

```sh
# sniff-rs:begin
# Builds the knowledge graph again in the background; the last run's
# output is in hook.log. "sniff-rs graph hook uninstall" removes this.
if command -v sniff-rs >/dev/null 2>&1; then
  ( unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE; mkdir -p 'OUT' && nohup sniff-rs graph 'DIR' 'OUT' >'OUT/hook.log' 2>&1 & ) || true
else
  ( mkdir -p 'OUT' && echo "sniff-rs was not found on PATH, so the graph was not built" >>'OUT/hook.log' ) 2>/dev/null || true
fi
# sniff-rs:end
```

- `sniff-rs` runs by name, so a Homebrew or cargo upgrade does not break
  the hook.
- The build runs in a subshell in the background, so git does not wait.
  Each command ends in success (`|| true`), so a hook that runs with
  `set -e` goes on, and `post-checkout` (whose status becomes the status
  of `git checkout`) ends in 0.
- `GIT_DIR` and the like are unset for the build, so a `--git` run (from
  the config file) finds the repository of DIR, not the one git set for
  the hook.
- `hook.log` holds the output of the last run only (`>`): the progress
  lines of a large folder would make a log that grows at each commit.
- In `post-checkout` the body runs only when the third argument is `1` (a
  branch checkout, not a checkout of files).
- `uninstall` removes the block. A hook that holds only a `#!` line and
  blank lines after that is deleted. Install then uninstall gives back a
  hook as it was (with a final newline added when it had none).
- OUT must be missing, empty, or a folder that `sniff-rs graph` wrote, as
  for `sniff-rs graph`. A folder that holds only `hook.log` counts as
  empty now (`knowledge_graph::may_write_into`), for `graph` and `graph
  merge` too: the block makes OUT and opens its log before `sniff-rs`
  starts. The integration test that commits in a fresh repository found
  this: the first version refused the folder that its own block made.

## Verification

### The oracle: `oracles incremental-check`

`tools/oracles/src/incremental_check.rs` runs the sniff-rs binary. The
reference is a run with `--no-cache`: after each change, `sniff-rs graph IN
A` (with the cache) and `sniff-rs graph IN B --no-cache` must write
byte-identical `graph.json` and `GRAPH_REPORT.md`.

The check also has its own model of the cache, written from the spec, and
compares it with the cache line of the run with the cache:

- a file is read when the model has no entry for its path with its size
  and modified time (new, renamed, copied, modified, touched);
- else it is scanned again when a name was added since its last read or
  scan, and the last whitespace-separated word of the lowercase name is
  one of the words of the file;
- else it is reused.

The model finds the words of a file in its whole text by the reference
rule (split at whitespace and at ``" ' ` ( ) [ ] { } < > , ; = | ! ? *``,
keep a token of 3 to 512 bytes with a `.`, cut `. : , ; ! ?` from its end
and `.` `/` from its start, take the last path component, lowercase,
keep it at 3 bytes or more). The generator makes this exact: no CSV header
or JSON key holds a `.`, and a copy or a rename keeps the extension. (The
first small run failed on that: Markdown copied to a `.json` name fails
to parse and is not scanned, so the model expected a scan that sniff-rs
rightly did not do. The outputs were the same; the generator was wrong.)

Generated trees (seed 2026): 40 trees of 6 to 13 files at the start,
names from a pool of 16 to 31 (single names, multi-word names such as
`plan 3.md` beside `3.md`, upper-case names, folders 3 deep), texts in
`.txt`, `.md`, `.csv`, `.json`, `.js`, `.go`, `.rs` and `.sql` that name
files by name, path, `./`, another case and with trailing punctuation,
names that do not exist yet, dotted noise (`v1.2`, `e.g.`, `os.path`).
Each tree gets 30 random steps: add a file (14 %), add a file whose name a
text already holds (20 %), modify (16 %), touch (5 %), delete (12 %),
rename (12 %), byte-identical copy (10 %), make two files the same size
(11 %). Each write gets a new modified time, one second later.

| Run | Runs of sniff-rs | States compared | Byte-identical | Cache lines as the model says | Files reused / re-scanned / read | Exit |
|---|---|---|---|---|---|---|
| final binary | 2,480 | 1,240 | 1,240 | 1,240 | 14,607 / 1,281 / 1,508 | 0 |
| `--break` (the model expects no scan for new names) | | | | 40 trees fail at the first scan | | 1 |
| a build with a deliberate fault (an added name is never scanned for; built from a copy of the source, then deleted) | | 40 trees fail | | | | 1 |

The faulty build fails on the outputs themselves: a `references` link
that a run with no cache has is missing (for example `"references": 20`
against `22` in `graph.json`).

Real folders (the copy of each folder gets 30 steps: delete, rename,
copy, touch, a new Markdown file that names a file and a file that comes
later, the file it names). The words of a real file are not known, so the
check compares the outputs and the number of files read with the new and
changed files.

| Folders | States | Byte-identical | Reused / re-scanned / read | Failures |
|---|---|---|---|---|
| the 11 graph fixture folders (`edge_graph_*`, `edge_knowledge_graph`: audio, code, columns, geo and time, ignore files, image metadata, images, lineage, people, sources) | 341 | 341 | 5,225 / 8 / 400 | 0 |
| `docs` and `src` of this repository | 62 | 62 | 4,582 / 1 / 191 | 0 |

### The cost

`tools/gen_scale files OUT 50000` (50,000 files in 200 folders, 195 MB),
the default build, on a 10-core laptop that other work kept busy (load
average 9 to 14; an earlier round at load 10 to 80 gave the same picture).
Each binary ran on its own copy of the tree, in this order: a cold run
(empty cache), a warm run, a run after one new text file
(`d000/added_note_*.txt`, which no text names), and a run after one line
was added to one CSV file. "Reads done" is the time of the last progress
line, when every file was read; the rest of the run makes the links, the
communities and the report, and writes the outputs.

| Run | Before (main at `f2e30f6`): reads done / whole run | After: reads done / whole run | Cache line after |
|---|---|---|---|
| cold | 23.6 s / 64.1 s | 21.3 s / 63.8 s | 0 reused, 0 re-scanned, 50,000 read |
| warm | 4.3 s / 47.3 s | 3.3 s / 46.6 s | 50,000 reused, 0, 0 |
| after adding one file | **27.7 s** / 67.4 s | **3.6 s** / 47.6 s | 50,000 reused, 0 re-scanned, 1 read |
| after modifying one file | 3.0 s / 44.4 s | 3.9 s / 50.3 s | 50,000 reused, 0 re-scanned, 1 read |

- Before, one new file read all 50,001 files again (27.7 s); now it reads
  one, and the reading takes as long as a warm run.
- The links, the communities, the report and the writes take about 40
  to 46 s of each run, before and after, for 70,303 nodes and 1,029,466
  links. That part runs over the whole graph each time, as the spec
  expects; it is now most of a run after a small change. Making it
  incremental is a later phase.
- Peak memory is about 1 GB in both (905 to 1,078 MB). The cache is 313 MB
  in both: the words and names of an entry are small next to its column
  profiles.
- One poll of `--watch` lists the tree as `--list-files` does: 0.2 to
  0.35 s for these 50,000 files.

### Unit, integration and fuzz tests

- `src/graph_cache_tests.rs` (a test module of `knowledge_graph`): each
  test compares a cached collect with a collect with no cache, file by
  file, and checks the counts: a new name scans only the files whose words
  hold it (also a multi-word name by its last word); a removed name needs
  no scan; a full reference list (256 + 20 names) that loses a name in it
  is scanned, one past its end is not; a saturated entry (8,202 words) is
  scanned at any change of the names; a content hash is added without a
  read and left out of the graph when the file no longer shares its size;
  five damaged entries (a flipped bit, a cut end, no checksum line, empty,
  a good checksum over another format) are read and written back good;
  the `ScanRecord` round trip and its three answers; a SQLite `-wal` that
  comes and changes; a dBASE memo file that comes and goes; a Parquet file
  removed two folders down in a Delta table; the stale temporary files.
- `content_scan`: the word log holds each word looked up (and only
  inside a guard), it saturates past 8,192, and each reference a scan
  finds is `still_names` under the same names.
- `graph_hook`: quoting, the shebang rule, install (create, append,
  replace, keep, refuse) and uninstall (delete, remove, keep, refuse),
  install then uninstall gives the hook back, the block, and
  `hooks_dir` against real `git` (a subfolder, a relative and an absolute
  `core.hooksPath`, a linked worktree, a folder outside a repository). The
  last test is skipped when git is missing or a global `core.hooksPath`
  is set.
- `tests/integration.rs` (9 tests): the cache line through additions and
  removals, with the outputs equal to `--no-cache` and no temporary file
  left; a stale temporary file removed by the next run; the checks of
  `--watch` and `--interval`; a `--watch` child (interval 0.5 s, 60 s at
  most for each wait, killed at the end) that builds again after an
  addition (with a scan for the new name), a change, a removal of every
  file (a failed build, and the watch goes on) and a new file, and does
  not build when nothing changed; a watch with its output folder inside
  the input; `graph hook` install and uninstall in a fresh repository
  (`--dry-run`, a user's hook kept byte for byte, a hook that is not a
  shell script, an OUT that sniff-rs did not write); a real `git commit`
  in a fresh repository with `sniff-rs` on the PATH, which runs the hook
  and builds the graph in the background; the block with no `sniff-rs` on
  the PATH (one line in `hook.log`, exit 0, nothing on stderr; Unix only);
  the completions. The hook tests are skipped when git is missing.
- `fuzz_graph_cache_entry` (`src/fuzz_tests.rs`): each input is written as
  the cache entry of a CSV file, which is then read through the cache. The
  file must come out as a run with no cache reads it. The seeds are a good
  entry and seven entries with a good checksum that the reader must still
  refuse (another `CACHE_FORMAT`, a count of 2^64, words out of order,
  8,193 words, a side file of the wrong shape, names out of order, an
  unknown kind). In a debug build with `SNIFF_FUZZ_ITERS=20000`: 20,008
  inputs, no failure, slowest call 0.18 s.

### The builds and the baseline

| Step | Result |
|---|---|
| `cargo +nightly test --release --no-fail-fast` | 1,006 library tests pass (16 ignored), 942 integration tests pass |
| `cargo test --release --no-default-features --no-fail-fast` (rustc 1.98.0) | 681 library tests pass (13 ignored), 379 integration tests pass |
| `cargo +nightly fmt --check`; `cargo fmt --check` in `tools/oracles` | clean |
| the CI lint (`clippy --all-targets -D warnings`); `clippy --all-targets -D warnings` in `tools/oracles` | no finding |
| `cargo test` in `tools/oracles` | 97 pass |
| `xtask features` | 39 features checked, 0 with problems |
| `xtask sweep target/release/sniff-rs tests/fixtures` | 3,780 runs (exit 0: 3,133, exit 1: 647), 0 problems |
| `xtask compare` (baseline: `main` at `f2e30f6`) | 3,717 runs, 0 differ |

The first run of the minimal build failed three of the new integration
tests: they used a `.md` file, and without the `markdown` feature a `.md`
file is a Markdown table that fails to read, so it is not scanned. They
use a `.txt` file now. The first full run failed the test that commits in
a fresh repository (see "The hook block").

## Output differences

`xtask compare` finds no difference: its graph runs use `--no-cache` and
OUTPUT_DIR `-`, so they print no cache line, and `graph.json` and
`GRAPH_REPORT.md` do not change. The oracle shows that a cached run
writes what a run with no cache writes. The differences that a user sees,
each one intended:

- A run with the cache prints one more stderr line, after the progress
  lines: `cache: R reused, S re-scanned for new names, N read`.
- A cached run after a change reads fewer files, so its progress lines
  are the same but come faster.
- A cached run after a change to a side file (a SQLite `-wal`, a dBASE
  memo file) or inside a Delta Lake or Iceberg folder gives the new
  result. Before, it could give the old one.
- An output folder that holds only `hook.log` is accepted.
- During a run, the output folder can hold `.sniff-rs-tmp-<pid>-<name>`
  files for a moment.
- `graph --help` has `--watch`, `--interval`, the `graph hook` line and
  the note on folders named `merge` or `hook`; its `--no-cache` text
  changed. `graph hook --help` is new. The completion scripts have
  `--watch`, `--interval`, `graph hook`, its actions and `--dry-run`.
- An old cache (format 7) is read again once.

## Not covered

- **The rest of a build is not incremental.** The links, the communities
  and the report are made from the whole graph at each run (see "The
  cost", above). Only the reading of the files is incremental.
- **A change with the same size and modified time** is not seen, as
  before: the key holds the size and the modified time, not a hash of the
  content. On a file system with a coarse clock, a change within the same
  second that keeps the size is missed.
- **Other side files.** The two readers that look beside their input
  (SQLite, dBASE) note what they look for. A new reader that reads another
  file must call `note_side_file` too, or a cached run can keep an old
  result. The fixtures, the generated trees and `src`/`docs` found no
  other case.
- **`--watch` reads the config file once**, at the start. A change to
  `.sniff-rs.toml` needs a new watch. The listing is the files of the
  walk: a change to a `.gitignore` that the walk reads is seen (it is a
  file of the walk), but a change to `.git/info/exclude`, to a
  `.gitignore` above the input or to an ignored ignore file is seen only
  at the next change of a file.
- **Polling cost.** Each poll walks the input and reads the metadata of
  each file: about as long as `--list-files` (see "The cost"). A long
  interval is the answer for a very large folder.
- **Concurrent runs** (two hooks at once) do the same work twice. The
  prune of the cache by one run can remove an entry that the other run
  just wrote; the next run reads that file again. No file is left half
  written.
- **Durability.** The outputs are not synced to the disk before the
  rename.
- **`hook.log`** holds the output of the last run. Two hook runs at once
  write into it at the same time.
- **One block for each hook file.** A second `install` for another folder
  of the same repository replaces the block. A shared `core.hooksPath`
  for several repositories runs the block of the last install in each.
- **Windows.** Git for Windows runs hooks with its own `sh`, so the block
  is the same, with `/` in its paths; there are no mode bits to set. The
  tests of `--watch` and of `graph hook` (also the test that commits and
  waits for the graph) run on Windows only in CI; they were run on macOS
  here. The test of a missing `sniff-rs` runs on Unix only (it runs the
  hook with `/bin/sh`).
