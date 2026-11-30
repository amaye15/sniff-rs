# Phase 2: `sniff-rs graph` honours `.gitignore` and `.sniff-rs-ignore`

## Goal

graphify honours `.gitignore`, so build output, virtual environments,
`node_modules` and other ignored files stay out of the graph. Today
`sniff-rs graph` reads every file under the input except its own built-in
skips (`.DS_Store`, `__pycache__`, notebook checkpoints, its own output
folders). Only `--include`/`--exclude` globs in the config file narrow it.

## Behaviour

- **Commands affected:** the graph family only. These are `graph`,
  `graph merge` inputs that are directories, the graph query commands
  (`explain`/`path`/`rank`/`search`/`neighbors`/`subgraph`/`communities`)
  on a data directory, and `mcp` on a data directory (if Phase 1a has
  merged when you start). Directory profiling (`sniff-rs DIR`, `--combine`)
  and `diff DIR` are not changed. Name this in the docs.
- **On by default.** `--no-ignore` turns it off. Config key:
  `[graph] ignore = false`. A flag wins over the config. Add `--no-ignore`
  to the help text of every affected command.
- **Ignore files read:**
  1. every `.gitignore` in the input tree;
  2. if the input is inside a git work tree, every `.gitignore` from the
     work-tree root down to the input folder, and `.git/info/exclude`;
  3. every `.sniff-rs-ignore` in the input tree. It uses the same syntax,
     and at the same level it takes precedence over `.gitignore`.

  Find the work-tree root by walking up for a `.git` directory or file
  (worktrees and submodules use a `.git` file). Don't run `git`. Global
  excludes (`core.excludesFile`) are not read; name this in the docs.
- **Semantics:** exactly gitignore(5) (https://git-scm.com/docs/gitignore):
  - blank lines; `#` comments; `\#` and `\!` escapes;
  - trailing spaces, unless escaped with `\`;
  - `!` negation;
  - "a file can't be re-included if its parent directory is excluded";
  - a leading or middle `/` anchors the pattern to the ignore file's
    directory;
  - a trailing `/` matches directories only;
  - `*` and `?` match anything except `/`;
  - character classes `[a-z]` and `[!a]`;
  - `**` in leading (`**/x`), trailing (`x/**`) and middle (`a/**/b`)
    positions;
  - the last match wins, and deeper files override shallower ones.

  Case: compare exactly; `core.ignorecase` is not read. A pattern line
  that git would treat as invalid is ignored, as git does.
- **Directory pruning.** An ignored directory is not descended into.
  This is what makes `node_modules` cheap.
- The ignore files themselves are still graphed if they aren't ignored,
  the same as git, which tracks `.gitignore`.
- **Cache.** The ignore rules change the set of files, not any one file's
  result, so the per-file cache key doesn't change. Check that a run
  after adding a `.gitignore` drops the ignored files' nodes.

## Implementation notes

- Find the walk the graph uses (`knowledge_graph::collect` and the walk
  helpers it calls; also see `collect_files_sorted` in `src/lib.rs`).
  Put the matcher in a new module file, `src/ignore_rules.rs`. Write the
  matcher yourself: no dependency. `regex_lite` is not needed; a glob
  matcher is simpler and faster.
- The walk order and the output order must not change for files that
  are not ignored.

## Oracle

The `gitignore` check in `tools/oracles` (see the executor protocol, step 4). It has two independent references: `git` (run as a subprocess) and
the `ignore` crate (ripgrep's gitignore matcher, `ignore::WalkBuilder`
with the global git config off). Where they disagree with each other,
git wins; list those cases in the history doc.
1. Generate 300 random trees with a seeded PRNG (depth up to 5, up to 60 files, names with
   dots, spaces, `#`, `!`, brackets, unicode). Put random `.gitignore`
   files at random levels. Write patterns from a grammar that covers every
   rule above, including escapes, trailing spaces, negations under
   excluded directories, and `**` in every position.
2. `git init` each tree. The expected file set is
   `git -c core.excludesFile=/dev/null ls-files --others --exclude-standard`.
   This lists the untracked files that are not ignored. The second
   expected set is what the `ignore` crate's walker yields.
3. The actual set is the files the graph reads. Add a hidden flag,
   `--list-files`, that prints the walked relative paths, one per line,
   and does nothing else. Keep it out of `--help` and say so in the
   history doc. The sets must be equal. Note: the graph's own skips
   (`.git`, `.DS_Store`, ...) apply as well, so leave those names out of
   the generated trees, or remove them from both sides.
4. Also test a tree where the input is a subfolder of the repository, so
   the parent `.gitignore` files and `.git/info/exclude` apply.
5. Break one rule in the matcher (for example, make a trailing `/` match
   files too) and show that the check fails.

## Tests

- Unit tests for the matcher, one per rule, using the examples in
  gitignore(5).
- An integration test on a committed fixture,
  `tests/fixtures/edge_graph_ignore/`:
  - nested `.gitignore` files, a negation, an ignored directory, a
    `.sniff-rs-ignore`;
  - check the nodes with and without `--no-ignore`.
  - The fixture's own `.gitignore` files must not hide fixture files
    from this repository's git. Check with `git status` that every
    fixture file is committed. If the repository's git would ignore one
    of them, rename the ignore files on disk and have the test copy the
    tree to a temporary directory and rename them there.

## Docs

- `README.md` graph section, `--help`, `CHANGELOG.md`.
- `docs/history/37-graph-ignore-files.md`.
