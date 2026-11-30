# Phase 3: incremental graphs, `--watch`, and git hooks

Depends on Phase 2 (ignore files), because the watcher must use the same
file set.

## Problem

`sniff-rs graph` keeps a per-file cache in `OUTPUT/.sniff-rs-cache`,
keyed by path, size and modified time. But every cache key also holds a
hash of *every file name* in the input (see `collect` in
`src/knowledge_graph.rs`, the `names` value, which has the comment "A
file added, removed or renamed re-reads everything"). This is needed
because a text's file references are matched against the set of known
file names (`content_scan::KnownFiles`). As a result, adding one file to
a 50,000-file folder re-reads all 50,000 files. graphify has `--update`,
`watch` and git hooks; this phase gives sniff-rs the same.

## Part 1: re-read only what changed

**Invariant.** For any sequence of file changes, a cached run's
`graph.json` and `GRAPH_REPORT.md` are byte-identical to a cold run
(`--no-cache`) on the same files. This is not negotiable. The oracle
checks it.

Design: remove the name-set hash from the key, and make each cached
result valid for any name set.

- A reference is found when a text holds a known file name, matched by
  its last whitespace-separated word, lowercase (see `KnownFiles::new`
  and the reference scanner).
- Store per file, in its cache entry:
  1. the references it found, as now;
  2. the name set it was scanned against, as a fingerprint;
  3. the hashes of every lowercase word in its text that could be the
     last word of a file name (a word containing `.`). Cap this at 8,192
     hashes. Past the cap, store "saturated" instead.
- On a later run, a cached entry is reused when its path, size and
  modified time match. Then:
  - **Names removed since the scan:** drop the references to them at
    link time. Check that linking already does this; if not, make it do
    so.
  - **Names added since the scan:** if the last word of any new name has
    its hash in the entry's word set, or the entry is saturated, re-scan
    that file. Otherwise reuse it.
- **Other set-dependent results.** Check every field in `KgFile` for one
  that depends on the set of files. Known: `same_size_paths` decides
  which files get a content hash for `duplicate_of`. Cache the content
  hash whenever it is computed. When an entry has no hash but now needs
  one, compute only the hash, without re-reading the file's content.
  - Find any other such dependence and handle it the same way.
  - List what you found in the history doc.
- Bump `CACHE_FORMAT`.
- Print one summary line to stderr after collecting:
  `cache: R reused, S re-scanned for new names, N read`. Progress lines
  stay as they are.

The linking, community and report steps still run over the whole graph
each time. That is expected; say so in the docs, and measure it (below).

## Part 2: `sniff-rs graph DIR [OUT] --watch [--interval SECS]`

- Build once. Then poll the input tree every `--interval` seconds
  (default 2, from 0.5 to 3600). Use the same walk and ignore rules, and
  list (path, size, modified time). Use `std` only.
- When the listing changes, wait until it has been stable for one
  interval, then rebuild with the cache.
- Write the outputs atomically: write each to a temporary name in the
  same directory, then rename it. A reader (`sniff-rs mcp`, an editor)
  then never sees a half-written `graph.json`.
- After each rebuild, print one line: the time, the files changed, the
  cache summary, the node and link counts, and the elapsed time.
- The output folder is never watched, even when it is inside the input.
- Ctrl-C ends the watch. A failed rebuild prints the error and keeps
  watching.
- `--watch` with output `-` is an error.

## Part 3: `sniff-rs graph hook install|uninstall [DIR]`

- Finds the repository with `git rev-parse --git-path hooks` (git is
  required; say so). This respects `core.hooksPath` and worktrees.
- Adds a marked block (`# sniff-rs:begin` ... `# sniff-rs:end`) to
  `post-commit`, `post-merge` and `post-checkout`:
  - Create a hook with `#!/bin/sh` if it is missing.
  - Append to an existing hook.
  - Make the hook executable.
  - Refuse a hook that isn't a shell script (no `sh`/`bash`/`zsh`
    shebang).
- The block runs `sniff-rs graph <dir> <out>` in the background with
  `nohup`, redirecting output to `<out>/hook.log`, so git is never slowed
  down. `<dir>` and `<out>` are the absolute paths given at install time,
  quoted safely for `sh`. For `post-checkout`, run only on a branch
  checkout (the third argument is `1`).
- `uninstall` removes our block. It deletes a hook file only if our
  block was all it held, besides the shebang. Idempotent.
- `--dry-run` prints what would change.

## Oracle

The `incremental` check in `tools/oracles` (see the executor protocol, step 4). The cold run (`--no-cache`) is the reference.
1. Make 40 random trees with a seeded PRNG (CSV, JSON, Markdown and text files that name
   each other, code files, byte-identical copies, same-size files).
2. Apply 30 random steps to each tree: add, modify (with a modified-time
   bump), delete, rename, add a file whose name another file's text
   already mentions, and make two files the same size.
3. After each step, run `graph` with the cache into `A`, and
   `--no-cache` into `B`. `graph.json` and `GRAPH_REPORT.md` must be
   byte-identical.
4. Check from the summary line that only the expected files were read or
   re-scanned. Compute the expected set independently in the oracle.
5. Break the invariant on purpose (for example, never re-scan for new
   names) and show that the check fails.

Watch and hooks: integration tests with a temporary directory. Hooks need
`git`; skip those tests when `git` is missing, as the existing `--git`
tests do.

## Measure

On a 50,000-file tree made by the Rust port of `gen_scale` (Phase 0d,
`tools/gen-scale`), measure these and put the
numbers in the history doc:
- a cold build;
- a warm build;
- a build after adding one file, before and after this phase;
- a build after modifying one file, before and after this phase.

## Docs

- README graph section, `--help` (graph and the hook subcommand),
  `CHANGELOG.md`.
- `docs/history/38-incremental-graph.md`.
