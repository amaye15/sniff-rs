# Phase 0c: hostile-input fuzzing of the graph-era parsers

## Problem

The format readers were fuzzed when they were built (bit flips and
truncations, debug build, recorded in `docs/history/20-dependency-footprint.md`).
The parsers the knowledge graph added in graph phases 1 to 10 were tested
against oracles, but most were never fuzzed as a set. Rule 6 of
`CLAUDE.md` says hostile input gives a clean error: never a panic, a
hang, a stack overflow, or an allocation that the input size does not
bound.

## Targets

Each target is a function that takes bytes or text from a file. Find the
exact entry points with `grep`; the names below are where to start.

| Target | Where | Entry point |
|---|---|---|
| Code lexers, every `Lang` | `src/code_facts.rs` | `analyze(lang, src)`, `looks_like_sql` |
| Address lists, names | `src/people_facts.rs` | `address_list`, `name_key`, `property_param` |
| SQL DDL scanner | `src/sql_ddl.rs` | `parse_str` |
| Regex engine | `src/regex_lite.rs` | `Regex::new` (hostile patterns), `find_all` (hostile text) |
| Content scan | `src/content_scan.rs` | the per-text scanner the graph calls (identifiers, words, file references, CJK pairs) |
| git log parser | `src/git_history.rs` | `parse_log` |
| Image metadata | `src/knowledge_graph.rs`, `mod image_meta` | EXIF/XMP from JPEG, PNG, WebP, TIFF |
| Image hash | `mod image_hash` | the PNG and JPEG decoders |
| Audio tags | `mod audio_meta` | ID3v1/v2, MP4, FLAC, Ogg |
| Document text | `mod doc_text` | RTF, ODF, EPUB, DOCX/PPTX |
| Outlook `.msg` | `msg_to_rfc822` (find it) | the OLE2 message reader |
| Graph JSON | `knowledge_graph::from_json`, `json_support::stream_object_members` | a mutated `graph.json` |
| Config file | `load_graph_config` (`src/lib.rs`) | a mutated `.sniff-rs.toml` and `.sniff-rs.json` |
| Links file | the `--links` reader (find it) | a mutated links JSON |
| Formula refs | `formula_sheets` (find it) | hostile spreadsheet formula text |

## What to build

1. Add `src/fuzz_tests.rs`, a `#[cfg(test)]` module declared in `lib.rs`.
   Give it a small seeded PRNG: a xorshift or splitmix, with no
   dependency.
2. Write one test per target. Each test starts from real seed inputs:
   committed fixtures under `tests/fixtures/` (for example
   `edge_graph_*`, `edge_graph_images`, `edge_graph_audio`,
   `edge_graph_code`), plus small hand-written seeds. It applies random
   mutations:
   - bit flips;
   - truncation at random points;
   - byte insertion and deletion;
   - duplication of a random span;
   - for text targets, insertion of grammar tokens (`(`, `"`, `'`, `{`,
     `/*`, `\`, `` ` ``, very long runs, and deep nesting: 10,000 `(` or
     `[`).
3. Each mutated input runs through `std::panic::catch_unwind`. A panic
   fails the test, and the failure message holds the seed and the
   mutation, so the case can be reproduced.
4. Iterations: 300 per target by default, so the whole suite stays under
   about 60 s in a debug build. The environment variable `SNIFF_FUZZ_ITERS`
   overrides the count. Run each target with at least 20,000 iterations
   once, in a debug build (overflow checks on), and report the counts.
5. Time and memory:
   - Give each call a time budget: 2 s for one call in a debug build. Fail
     with the seed if a call runs longer. Measure with `Instant`; you
     can't stop the call, so a hang shows as a test timeout. Keep inputs
     under 1 MB so that a slow call stands out.
   - For `regex_lite`, also test pattern-size bombs: `a{1000}{1000}`,
     nested groups 10,000 deep, `(((a*)*)*)*` against 100,000 characters.
     Compiling a pattern must have a size cap. If none exists, add one,
     as a clean `RegexError`. Matching must stay linear.
6. Fix every panic, hang and unbounded allocation you find:
   - The fix gives a clean error or a safe partial result, whichever that
     parser already does for bad input.
   - Each fix gets a small regression test with the exact input that
     failed.
   - Don't change behaviour on valid input.

## Verification

- `xtask compare` must report 0 differences. The fixes are for
  hostile input only, which no committed fixture holds. If a fixture
  output changes, explain why, or undo the change.
- Run the standard checks in `docs/plans/README.md`.
- In the report, give a table of targets, iterations run, and findings.

## Docs

- `CHANGELOG.md`, `[Unreleased]` / Fixed: one line per real finding.
- `docs/history/34-graph-parser-fuzzing.md`: the method, the iteration
  counts, each finding and its fix.

## Also: `.msg` recipients that are dropped (found in 0d-3)

`msg-check` in `tools/oracles` found that three real `.msg` files from the
`msg_parser` crate's data folder (`test_email.msg`, `test_email_1.msg`,
`test_email_2.msg`) give fewer `To` recipients in sniff-rs than their
recipient tables hold. In two of them, the dropped recipient is the
sender, and its display name equals its email address. A `.eml` file with
the same headers keeps both addresses, so the loss is in
`msg_to_rfc822` (`src/xlsx_support.rs`).

The planner's hypothesis, which you must check before you fix anything:
- The recipient storage has no `PR_SMTP_ADDRESS` (0x39FE).
- Its `PR_EMAIL_ADDRESS` (0x3003) is an Exchange DN of type `EX`, with no
  `@`, so it is rejected.
- `msg_mailbox` then gets a name and no address, and writes `"name"`, a
  quoted display name with no address.
- The display name is itself an email address, and `address_list`
  downstream sees a group or name with no address and drops it.

Fix the cause you find. For this hypothesis, the fix is: when there is no
usable address but the display name is a valid email address (use
`is_email`), use the display name as the address. Also check the other
MAPI properties that can hold the SMTP address of a recipient or sender
(for example `PidTagRecipientDisplayName` 0x5FF6, the `PidLidEmail*`
named properties, and the sender's 0x5D01/0x5D02), and use them if they
are present.

Verify with `cargo run --release --manifest-path tools/oracles/Cargo.toml
-- msg-check` on the committed files and on the eight real files (see
`tools/oracles/README.md`): the `To` lists must match the recipient
tables. This fix changes output only for `.msg` files with this shape;
`xtask compare` must name each changed fixture, if any, and the history
doc must say why.
