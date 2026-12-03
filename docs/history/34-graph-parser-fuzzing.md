# 34: Hostile-input fuzzing of the graph parsers (phase 0c)

The format readers were fuzzed when they were built
(`20-dependency-footprint.md`). The parsers that the knowledge graph added
in graph phases 1 to 10 were tested against oracles, but nobody fuzzed them
as a set. Rule 6 of `CLAUDE.md` says that hostile input gives a clean error.
It never gives a panic, a hang, a stack overflow or an allocation that the
input size does not bound. This phase checks that rule for the 15 targets
of the spec (`docs/plans/00c-graph-fuzz.md`) and fixes what it finds.

Two executors did the work. The first wrote the harness and fixed 9
problems. A usage limit stopped it during its run of 20,000 inputs for each
target. The second finished the run, found 11 more problems, and corrected
one earlier fix (finding 21).

## What changed

- `src/fuzz_tests.rs` is a new test module (`#[cfg(test)]`). It holds the
  fuzz harness, 43 fuzz tests (45 targets: one test fuzzes three archive
  formats), 2 tests of the harness, 2 regression tests of the EPUB reader,
  and 6 timing probes that run by hand.
- The fixes are in `code_facts`, `regex_lite`, `knowledge_graph`
  (`formula_sheets`, the image hash, the EPUB reader) and the compound-file
  reader of `xlsx_support`. Each fix has a regression test with the input that
  failed. Each regression test fails on the code before the fix (see
  "Findings and fixes").
- The `.msg` reader gets three small changes, and `msg-check` (an oracle)
  is corrected and compares the sender too. See "The `.msg` recipients".
- Four new fixtures: `edge_msg_name_is_address.msg`,
  `malformed_msg_directory_name_length.msg`,
  `malformed_jpeg_wide_frame.jpg` and `malformed_png_long_stream.png`.

## The harness

`src/fuzz_tests.rs` has no dependency. It uses:

- a seeded generator (splitmix64);
- a mutator. It applies one to four mutations to a seed input: bit flips,
  truncation, insertion of random bytes, deletion of a span, duplication
  of a span, overwrite of 1, 2, 4 or 8 bytes with an integer that breaks
  length arithmetic (`0xFFFFFFFF`, `0x7FFFFFFF`, and others), long runs of
  one byte (up to 100,000), grammar tokens (`(`, `"`, `'`, `{`, `/*`,
  `\`, `` ` ``, `\u{`, and others, up to 10,000 times), and deep nesting
  (100, 1,000 or 10,000 levels of `(`, `[`, `{` or `<a>`);
- `catch_unwind` around each call;
- a time budget of 2 s for one call in a debug build.

An input is at most 256 KiB by default, and 1 MiB in the runs of 20,000
inputs (`SNIFF_FUZZ_MAX_INPUT`). CI runs the default suite in a debug
build with every test in parallel: with 1 MiB, two targets went over the
budget there (2.3 s and 2.5 s) on inputs that take 0.5 to 0.8 s alone.
With 256 KiB, two runs of the default suite passed, and the slowest call
took 1.45 s. Each target starts from real seed inputs (the
committed fixtures `edge_graph_*`, `edge_msg_*`, `edge_rtf_*`, and the parts
of the committed documents) and hand-written seeds. Each seed also runs once
with no change.

A failure names the target, the base seed, the iteration, the seed of the
input, the mutations, and a file that holds the exact input. These
variables control a run:

| Variable | Meaning |
|---|---|
| `SNIFF_FUZZ_ITERS` | Mutated inputs for each target (default 300) |
| `SNIFF_FUZZ_SEED` | Base seed (default: a fixed seed for each target) |
| `SNIFF_FUZZ_TRACE` | Print each input before it runs, and save it. After a hang, the file `sniff-fuzz-<target>-last.bin` in the temporary folder holds the input. |
| `SNIFF_FUZZ_REPLAY` | Run only the saved input in this file, three times, and print each time |
| `SNIFF_FUZZ_MAX_INPUT` | The most bytes of one input (default 262144) |
| `SNIFF_FUZZ_BUDGET_MS` | The time budget of one call in milliseconds (default 2000) |

A stack overflow is not a panic. It ends the test process, so it shows as
a crash of the whole run. No run crashed.

The document targets write one part of a zip archive (`word/document.xml`,
`content.xml`, an EPUB chapter, and others) as mutated text into a new
archive that stores its entries without compression. This way the mutation
reaches the XML parser and is not lost in the deflate stream. A second set
of targets changes the bytes of the whole archive.

### Time under load

The tests of a suite run in parallel, and other programs share the
machine. A call that takes longer than the budget is timed up to three
more times, and the lowest time counts. One retime was not enough: at 300
inputs, in a suite run beside a build, 13 of the 45 targets failed on
time. One of those inputs showed a real problem (finding 10). The others
took 0.14 to 1.9 s when they ran alone (`SNIFF_FUZZ_REPLAY`).

The time budget finds a slow input, but it cannot tell a slow parser from
a busy machine. So each slow input was also replayed alone, and where that
gives a valid input of the same kind, at twice or four times its size.
Linear code takes about twice or four times as long.

### The timing probes

Six tests that are marked `#[ignore]` time the targets on hostile shapes at
two sizes. The ratio of the two times does not depend on the load of the
machine.

- `scaling_probe_*` (five tests) time each target on about 75 shapes (a
  long run of one grammar token, a long dotted call, nested strings, and
  others) at 10,000 and 40,000 bytes. Linear code takes about four times as
  long on the larger input. A shape that takes more than seven times as
  long, and more than 150 ms, is flagged.
- `scaling_probe_pairs` times a run of openers before a filler: 2,000 and
  8,000 openers (`(`, `("a" `, `f("a", `, and 17 others) before the same
  40,000 bytes (spaces, one long string literal, many short ones, and
  others). The input grows by at most 1.6 times. Code that reads the filler
  again for each opener takes about four times as long, and code that
  reads each opener again for each opener about sixteen times. The
  single-token probe cannot see these two costs.

Run a probe by hand, on a quiet machine:

```bash
cargo +nightly test --lib scaling_probe -- --ignored --nocapture --test-threads=1
```

## Targets

Every target ran 20,000 mutated inputs plus its seeds in one debug build
(overflow checks on), with 1 MiB inputs: 43 targets in one process with 6
threads (2,309 s), and the two config targets in a second process. The
product code of that run is the final code except the fix of finding 20. The
six targets that read an EPUB or a whole archive ran again after
finding 20, with 4 threads: no failure, and the slowest call took 1.84 s.
No input panicked, and no run crashed or hung. 14 targets had a call over
2 s (as the best of four tries) while the machine was loaded. Each of
those inputs ran again alone, and at twice its size where that is a valid
input of the same kind. One showed a real problem (finding 20). The
others were linear, large inputs (0.5 to 1 MiB) in a debug build, and took
the time shown in the last column when they ran alone.

The first executor's run of 20,000 inputs (on the code before findings 10
to 20) found findings 10, 15, 16, 18 and 19 as slow calls or a hang.

| Spec target | Fuzz target | Seeds | Inputs | Result of the run (debug) | Alone | Findings |
|---|---|---|---|---|---|---|
| Code lexers, every `Lang` | `code_python` | 6 | 20,006 | slow call 2.6 s | 0.55 to 0.60 s | 5, 6, 10 to 14, 21 |
| | `code_js` | 7 | 20,007 | slow call 2.2 s | 0.64 to 0.75 s | 5, 10 to 14 |
| | `code_java` | 3 | 20,003 | slow call 2.0 s | 0.40 to 0.42 s | 5, 10 to 14 |
| | `code_go` | 1 | 20,001 | ok, 128 s | | 5, 10 to 14 |
| | `code_rust` | 3 | 20,003 | slow call 3.2 s | 0.44 to 0.46 s | 5, 10 to 14 |
| | `code_r` | 3 | 20,003 | slow call 2.8 s | 1.00 to 1.07 s | 5, 10 to 14 |
| | `code_sql` | 14 | 20,014 | slow call 4.7 s | 1.09 to 1.38 s | 7 |
| `looks_like_sql`, `sql_refs`, `sql_columns` | `sql_scanner` | 14 | 20,014 | ok, 205 s | | 7 |
| Address lists, names | `people_facts` | 110 | 20,110 | slow call 3.4 s | 0.64 to 0.69 s | |
| SQL DDL scanner | `sql_ddl` | 12 | 20,012 | ok, 148 s | | |
| Regex engine | `regex_lite_patterns` | 157 | 20,157 | slow call 2.7 s | 0.74 to 0.75 s | 8, 19 |
| | `regex_lite_text` | 151 | 20,151 | slow call 2.1 s | 0.70 to 0.72 s | 9 |
| Content scan | `content_scan` | 6 | 20,006 | slow call 2.4 s | 1.08 to 1.14 s (twice the input: 1.74 to 2.53 s) | |
| git log parser | `git_log` | 3 | 20,003 | ok, 46 s | | |
| Image metadata | `image_meta_jpeg` | 8 | 20,008 | slow call 2.6 s | 1.28 to 1.30 s | 16 |
| | `image_meta_png` | 10 | 20,010 | ok, 490 s | | 18 |
| | `image_meta_webp` | 1 | 20,001 | ok, 96 s | | |
| | `image_meta_tiff` | 1 | 20,001 | ok, 62 s | | |
| Image hash | `image_hash_png` | 10 | 20,010 | ok, 845 s | | 18 |
| | `image_hash_jpeg` | 8 | 20,008 | ok, 163 s | | 16, 17 |
| Audio tags | `audio_mp3` | 5 | 20,005 | ok, 62 s | | |
| | `audio_mp4` | 1 | 20,001 | ok, 45 s | | |
| | `audio_flac` | 1 | 20,001 | ok, 61 s | | |
| | `audio_ogg` | 1 | 20,001 | ok, 60 s | | |
| | `audio_opus` | 1 | 20,001 | ok, 41 s | | |
| Document text | `docx_text` | 2 | 20,002 | slow call 2.1 s | 0.59 to 0.94 s | |
| | `docx_properties` | 2 | 20,002 | ok, 223 s | | |
| | `pptx_text` | 2 | 20,002 | ok, 236 s | | |
| | `pptx_relationships` | 2 | 20,002 | ok, 190 s | | |
| | `odf_content` | 2 | 20,002 | ok, 790 s | | |
| | `odf_meta` | 2 | 20,002 | ok, 742 s | | |
| | `epub_chapter` | 2 | 20,002 | slow call 2.5 s; after the fix ok, slowest call 1.84 s | 1.03 to 1.44 s (twice: about 2.2 times) | 20 |
| | `epub_package` | 1 | 20,001 | slow call 2.4 s; after the fix ok, slowest call 0.91 s | 1.7 to 3.3 s; 0.1 s after the fix | 20 |
| | `epub_container` | 1 | 20,001 | ok, 296 s; after the fix ok, 169 s | | 20 |
| | `zip_docx`, `zip_odt`, `zip_epub` (whole archives) | 1 each | 20,001 each | ok, 100 s, 104 s, 68 s | | 20 |
| | `rtf` | 4 | 20,004 | ok, 171 s | | |
| Outlook `.msg` | `outlook_msg` | 6 | 20,006 | ok, 72 s | | 1 to 4 |
| Graph JSON | `graph_json` | 6 | 20,006 | ok, 203 s | | |
| | `json_stream` | 2 | 20,002 | ok, 116 s | | |
| Config file | `config_toml` | 1 | 20,001 | ok, 78 s | | |
| | `config_json` | 1 | 20,001 | ok, 48 s | | |
| Links file | `links_file` | 4 | 20,004 | ok, 28 s | | |
| Formula refs | `formula_references` | 3 | 20,003 | ok, 91 s | | 15 |

The column "Alone" is the time of the slow input in three runs alone
(`SNIFF_FUZZ_REPLAY`), on the final code.

## Findings and fixes

"Harness" means a fuzz target found it, "probe" a timing probe, and
"review" a reading of the code while a nearby finding was fixed. Times are
for a debug build unless the text says "release". For findings 10 to 21,
each regression test was run on the code before the fix (or the input on
the baseline binary) and failed there, except where the text says
otherwise. For findings 1 to 9, the end-to-end numbers come from the
baseline binary, and the rest from the record of the first executor.

### Found and fixed by the first executor

1. **Compound file: a directory name length over 64, or odd, panicked**
   (harness, `outlook_msg`). The reader sliced the 128-byte entry to
   `name_len - 2` bytes ("range end index 24927 out of range for slice of
   length 128"), and `chunks(2)` gave a one-byte chunk. Such an entry is
   now an unused slot. The input is committed as
   `malformed_msg_directory_name_length.msg`. The baseline binary exits
   with code 101 on it; the new one gives a clean error (exit 1). Tests:
   `the_file_that_the_fuzz_run_found_gives_no_panic`, the integration test
   `malformed_msg_directory_name_length_does_not_panic`.
2. **Compound file: a sector chain that comes back to a sector** (review)
   was read again once for each entry of the FAT: with 1 MiB sectors,
   256 GiB from a 2 MiB file. A sector is in a chain once; a second visit
   is an error. Test: `a_sector_chain_that_loops_is_an_error`.
3. **Compound file: a DIFAT chain that points to itself** (review), with a
   count of 4 billion in the header, was read 4 billion times. A loop is an
   error. Test: `a_difat_chain_that_loops_is_an_error`.
4. **Compound file: one FAT sector listed many times** (review) built a FAT
   of that sector times the count. A sector listed twice is an error. Test:
   `a_fat_sector_listed_twice_is_an_error`.
5. **Code: a run of `\u{` in a string** (harness, the token `\u{` 10,000
   times, every language) made `unescape` look for the `}` once for each
   `\u{`: time grew with the square of the run. The position of the next
   `}` is now kept. Tests: `a_run_of_unicode_escape_openers_takes_linear_time`,
   and `unescape_gives_what_the_first_version_gave` (4,000 random strings
   against a copy of the first version). End to end (release), a
   Python file with 150,000 `\u{` in one string: the baseline did not
   finish in 60 s; the new binary takes 0.16 s.
6. **Python: a run of adjacent string literals** (the record of the first
   executor does not say which tool) copied the joined
   string for each piece. The join is now in place. Test:
   `a_run_of_adjacent_python_literals_takes_linear_time`.
7. **SQL: many `{{` with no `}}`, or many `{%` with no `{{`** (harness, the
   target `code_sql` did not finish) made `dbt_pass` search to the end of
   the text for each opener. A search that finds nothing is not done
   again. Tests: `dbt_markers_in_long_runs_take_linear_time`, and
   `dbt_pass_gives_what_the_first_version_gave` (4,000 random strings).
   End to end (release), a SQL file of 100,000 `{{`: the baseline did not
   finish in 60 s; the new binary takes 0.13 s.
8. **Regex: nested repeats of an empty group** (the record does not say
   which tool) such as `(?:(?:(?:){100}){100}){100}`: the
   compiler counted 100 to the power of the depth, and the size cap never
   applied. A body that emits nothing is not repeated. Test:
   `nested_repeats_of_an_empty_body_compile_at_once`. End to end, a
   `.sniff-rs.toml` with a five-level pattern of this kind: the baseline
   binary did not finish in 60 s; the new one gives the clean error "matches
   the empty string, so it would find nothing" in 0.12 s (release).
9. **Regex: `a*b|a` over a long run of `a`** (the probe
   `scaling_probe_regex_matches_many` holds this pattern): each search read the
   rest of the text, so `find_all` took time that grew with the square of
   the text (the record of the first executor: 10,000 `a` took 38 s). `find_all` now has a budget of 16 passes of
   the program over the text, and keeps the matches it found when the
   budget is gone. Test:
   `a_pattern_that_keeps_a_thread_alive_does_not_make_find_all_quadratic`.

### Found and fixed by the second executor

10. **Code: a long string inside many open parentheses** (harness,
    `code_rust`, and the pair probe). The call engine looked for the first
    path in the strings of every frame, also of bare parentheses, which
    only pass their strings up, so a long string was trimmed again at each
    level. The input that `code_rust` found (101 KB: 1,000 `(`, 100,000
    spaces, one backtick) took 0.87 s, and four copies of it 17 to 24 s.
    2,000 `(` before a 40,000-byte string took 8 to 14 s. The first path
    is now looked for only by the calls that use it. The input now takes
    0.007 s. The engine alone, 1,000 and 2,000 `(` before 40,000
    spaces in a string: 68 s and 133 s, now 0.017 s and 0.013 s. End to
    end (release), 20,000 `(` before a 400,000-byte string: the baseline did
    not finish in 60 s; the new binary takes 0.12 s.
11. **Code: nested bare parentheses that hold a string** (pair probe):
    `("a" ("a" ("a" ...`. Each level copied all the strings of the level
    inside it: 2,000 levels took 2.3 to 8.9 s with the short fillers. The strings now move as one
    block that keeps the argument index and keyword of the place where the
    parenthesis closes, and the largest block stays in place, so a string
    moves a number of times that grows with the logarithm of the count.
    The engine alone (a copy of the first one in the tests, against the new
    one): 1,000 and 2,000 levels took 12.7 s and 44.6 s, now 0.023 s and
    0.010 s. End to end (release), 100,000 levels: the baseline did not
    finish in 60 s; the new binary takes 0.23 s.
12. **Code: paths that nested Neutral calls name** (review, while fixing
    finding 11): `(Path("a.csv") (Path("a.csv") ...` copied the waiting
    paths at each level in the same way. The longer list now stays in
    place. End to end (release): 30,000 and 120,000 levels took 2.14 s and
    more than 60 s, now 0.11 s and 0.40 s.
13. **Code: a long dotted call** (review): `call_name` built `a.a.a...a(`
    by putting each part in front of the rest. The engine alone: 10,000 and
    20,000 parts took 0.19 s and 0.70 s, now 0.024 s and 0.082 s. End to end
    (release), 200,000 parts: the baseline took 46.6 s, the new binary
    0.99 s.
14. **Code: `Path(...).open(` with no `)` after it** (review): the search
    for the mode string went from each such call to the next `)`, or to
    the end of the file. A table built once for a file now gives where
    each search stops. End to end (release), `Path(x].open(` 20,000 and
    80,000 times: 7.1 s and more than 60 s, now 0.29 s and 0.59 s. A string
    after each call ends each search at once, so `Path("a.csv"].open(` was
    never slow.

    For findings 10 to 14, a copy of the first engine stays in the tests.
    On 3,000 random token mixes, 4,000 random nested expressions (a third
    of them cut short, which leaves frames open), 22 hand-written nested
    cases and every code fixture, in six languages, the two engines give
    the same accesses, imports and SQL strings
    (`the_engine_gives_what_the_first_version_gave`). Breaking the order of
    either merge makes that test fail. Test of the time:
    `deep_frames_and_long_chains_take_linear_time`.
15. **Formula references: `#[` never ended** (harness,
    `formula_references`). The skip of an error name such as `#REF!` did
    not move past a `[`, which is not a name character. The first
    executor's run of 20,000 inputs was still in this loop after 4.5 hours
    (iteration 1893, input seed 14968263386026622545, 25 bytes). A spreadsheet
    with such a formula hung the graph. The first character is now always
    skipped. Test: `an_error_name_before_a_bracket_ends` (the 25 bytes of
    that input).
16. **JPEG image hash: blocks decoded after the data ran out** (harness,
    `image_hash_jpeg`; `image_meta_jpeg` found the same cause with another
    file of 21,401 bytes, 2.1 to 3.6 s). After the
    data of a scan ends, the decoder reads zero bits, as libjpeg does for a
    cut file. A 12,027-byte file whose header says 65,535 pixels wide
    decoded about 220,000 blocks so: 4.6 to 8.1 s. The header can ask for
    400 million pixels, and a file can hold many scans (review): with the
    limit below removed, a 2,130-byte file with 200 empty scans did not
    finish in 30 s. The decoder now
    counts the blocks that start with no bit of data left (a block of a
    valid scan never does), and allows 4,096 of them plus 8 for each byte of
    scan data read. Past that, the picture has no hash. A block read from
    zero bits always decodes the same way, so its result is kept and used
    again. For a typical JPEG (8 to 16 bytes of data for each block) the
    limit is reached only when about 99% of the data is gone. Tests: `a_frame_far_larger_than_its_data_stops_soon` (the exact
    input, committed as `malformed_jpeg_wide_frame.jpg`),
    `many_empty_scans_stop_soon`.
17. **JPEG image hash: the DC sum overflowed** (review). A DC table whose
    code for zero bits means a 16-bit difference gives -65,535 for each
    block, and the sum passed `i32::MIN` after 32,769 blocks: "attempt to
    add with overflow" in a debug build. The sum saturates, and the mean of
    a block is computed in 64 bits. The result is the same whenever there
    was no overflow. Test: `dc_differences_that_overflow_saturate`.
18. **PNG image hash: the stream was inflated past the picture** (harness,
    `image_meta_png`). The rows threw away the data after the last row, but
    the inflation went on to the end of the stream: up to about 1,000 bytes
    for each byte of the file. The input (10,344 bytes) took 0.42 s; it has
    a broken IDAT length, so the rest of the file was its stream, and the
    end of the file was an error after about 10 MB. The rows now refuse
    data after the last row, which ends the inflation (0.03 s). A valid PNG
    has no data after its last row, so its result does not change. A file
    with data after the picture now keeps the picture, also when that data
    is broken or cut (libpng also reads such a file). Tests:
    `a_stream_that_goes_on_after_the_picture_stops_there` (52 MB from
    325 KB: 12.9 s before, the same picture now) and
    `the_png_that_the_fuzz_run_found_ends_with_its_picture` (the exact
    input, committed as `malformed_png_long_stream.png`; no picture before).
19. **Regex: buffers made for each search** (harness, `regex_lite_patterns`:
    6.9 s in the first executor's run). Each search made two thread lists of
    the size of the program, and `find_all` starts one search for each
    match, so this work was the text length times the program size, outside
    the step budget. `find_all` now makes them once. The input (a pattern of
    257 characters over 3,000 characters of text) took 2 to 6 s, now 0.7 to
    1.0 s; the rest is the 16-pass budget. The lists now live for a whole
    `find_all`, so their position counter can reach the top of `u32`; it
    then clears and counts again. Tests:
    `a_thread_list_counts_again_when_its_counter_is_full`,
    `reused_buffers_give_the_same_matches`.
20. **EPUB: a chapter named many times in the spine** (harness,
    `epub_package`, in the run of 20,000 inputs: input seed
    10594067974401670367, 318,149 bytes). The package names `section0001`
    in 1,035 spine entries, and the reader read, parsed and kept that
    chapter each time: 1.7 to 3.3 s alone, and twice the input 3.5 to
    10 s. A small, highly compressed EPUB can name one large chapter
    thousands of times, so work and memory grew with the product of the
    two sizes. A valid spine names an item once (EPUBCheck reports a
    repeat as OPF-034), so the reader now reads each chapter path once, at
    its first place. The spine also looked up each entry with a search of
    the whole manifest (review); the first item of each id is now kept in a
    map, which gives the same item. The input now takes 0.1 s. Tests:
    `an_epub_spine_that_repeats_a_chapter_reads_it_once` (on the old reader
    every line came twice), `a_long_epub_manifest_is_read_in_linear_time`
    (40,000 items; over its limit on the old reader).
21. **A correction to finding 5.** Its fix also capped the hex digits of an
    escape at 16, which changed a `\u{...}` escape with 17 or more digits
    (valid in JavaScript, which allows leading zeros). The digit check now
    stops at the first byte that is not a hex digit and accepts what
    `from_str_radix` accepts, so every escape reads as before. The random
    comparison with the first version now includes `+`, runs of 20 zeros
    and runs of 9 `F`.

## The `.msg` recipients

Phase 0d-3 found that three of the eight real `.msg` files of the
`msg_parser` crate (`test_email.msg`, `test_email_1.msg`, `test_email_2.msg`)
gave fewer `To` recipients in sniff-rs than `msg-check` read from the
recipient table. The planner's hypothesis was: no `PR_SMTP_ADDRESS`
(0x39FE), an Exchange address of type `EX` with no `@`, and a display name
that is an address, which `address_list` then drops.

**The hypothesis is wrong for these files, and sniff-rs does not drop a
recipient of the message.** A throwaway lister with the `cfb` crate printed
every recipient storage at any depth, with its type (0x0C15), display name
(0x3001), address type (0x3002), address (0x3003), SMTP address (0x39FE)
and 0x5FF6:

- In each of the three files, every recipient storage in the root has an
  SMTP address. `PR_DISPLAY_TO` (0x0E04) names one `To` recipient, and the
  root has one storage of type To.
- The recipient that seemed to be dropped (`marirs@outlook.com` in
  `test_email.msg`, `application-testing@outlook.com` in the other two) is
  in a storage such as
  `/__attach_version1.0_#00000000/__substg1.0_3701000D/__recip_version1.0_#00000000`.
  That is a recipient of an embedded message (an attachment), not of the
  message itself. Its display name is its address, which is why it looked
  like the case of the hypothesis.
- `msg-check` read every `__recip_version1.0_#` storage with `walk()` of
  the `cfb` crate, so it counted those too. With that filter put back, the
  three files differ exactly as phase 0d-3 reported (`3 files, 3 differ`).
  `msg_parser` mixes the two messages in the same way: its `to` list holds
  the recipient of the embedded message.

The fix is in the oracle: `msg-check` reads only the recipient storages in
the root of the file. The check also compares the sender now. The `From`
address of sniff-rs must be one that the root holds for the sender
(0x5D01, 0x0C1F, a name 0x0C1A that is an address) or for the person the
message is sent for (0x5D02, 0x0065, 0x0042), and `From` must have an
address when the file holds one.

### Changes in the `.msg` reader

The spec also asks for the other properties that can hold an address. The
first executor found three cases where an address is in the file and the
reader did not use it. They change the output only for a message of this
shape:

1. **A display name that is an address is the address.** A person without
   an SMTP address (the Exchange address is a path such as
   `/o=Org/ou=Group/cn=Recipients/cn=id`) can show the address as the
   display name. The header was `To: "a@b.org"` (a quoted name with no
   address), and the mail reader dropped it. It is now `To: a@b.org`. The
   test is `is_email` on the display name.
2. **The sender is the first of the sender and the represented sender that
   has an address.** A message with a sender name and an `EX` address, and
   an SMTP address of the represented sender (`0x5D02`), gave
   `From: "Name"` with no address, because the second pair was never read.
3. **An empty `0x39FE` or `0x5D01` stream does not hide the next field.**
   An empty SMTP stream counted as an SMTP address and hid a valid `0x3003`
   address. A recipient with no other address can also take the address
   that its display text (`0x5FF6`, `"Name" <address>`) holds.

What the lister found in the eight real files and the four committed
files: no file has a `PidLidEmail*` named property (LIDs 0x8080 to 0x80A3
in the name map), so there is nothing to read there. `0x5FF6` holds an
address in `test_email_2.msg` only, and there every recipient also has
`0x39FE`. Two real files (`attachment.msg`, `test_email_2.msg`) have a
sender and a represented sender with an `EX` address and no SMTP address
in 0x5D01 or 0x5D02, so `From` is the name only. `0x5D0A` holds an address
in six of the eight files, and in those two it looks like the sender's
address. But this phase found no definition of 0x5D0A in Microsoft's
property list (MS-OXPROPS) or its MAPI documentation, so what it means is
a guess, and it is not used (rule 5).

The fixture `edge_msg_name_is_address.msg` (made by `msg-fixtures`) has a
recipient and a `Cc` whose display names are addresses and that have no
SMTP address, a recipient with a name only, and a sender with an `EX`
address only. Its profile is `To: reader@example.org, "Pat Lee"`,
`Cc: copy@example.org` and `From: "Old Sender"`. The baseline binary gives
`"reader@example.org"` and `"copy@example.org"` as quoted names, and
`msg-check` reports both (`to: table {"reader@example.org"} vs sniff-rs {}`).

## Verification

- **Baseline.** `main` at 009fffb, built with `cargo +nightly build
  --release` in a separate worktree, and the binary copied out.
- **Fuzz runs.** All 45 targets at 20,000 inputs in a debug build (see
  "Targets"): no panic, no crash, no hang. The default suite (300 inputs)
  passed twice in a full parallel run.
- **End to end, baseline against new (release, 60 s limit).** The inputs
  of findings 5, 6, 7, 8, 10, 11, 12, 13 and 14: the baseline did not
  finish in 60 s on eight of them and took 46.6 s on the ninth; the new
  binary takes 0.12 to 0.99 s. The exact numbers are in each finding.
- **Equivalence.** The new call engine against a copy of the first one
  (findings 10 to 14), the new `unescape` and `dbt_pass` against the first
  versions (findings 5, 7, 21), and reused regex buffers against new ones
  (finding 19). The committed regex vectors, checked against the `regex`
  crate, still pass.
- **Oracles.**
  - `msg-check`: the four committed `.msg` files and the eight real files
    of the `msg_parser` crate agree (`4 files, 0 differ`, `8 files, 0
    differ`), with the new sender comparison. `--break`: `1 differ`, exit
    status 1. With the baseline binary: `edge_msg_name_is_address.msg`
    differs. With the recipient filter of 0d-3: the three real files
    differ, as 0d-3 reported.
  - `images-check` (the image hash decoders): 150 of 150 PNG planes exact,
    135 of 135 JPEG block-mean planes within 2 levels (worst 0.75; 15
    corrupt encoder files left out, as in 0d-3), 96 of 96 copies hashed,
    254 `looks_like` links, all between copies. `--break`: 2 problems.
  - `formula-refs-check`: `ok (60 workbooks, 1034 formula cells, 1157 sheet
    references)`. `--break`: `1 workbook(s) differ`.
  - The `tools/oracles` crate: `fmt`, `clippy` with no warning, and 84
    tests pass.
- **Builds and tests.** `cargo +nightly test --release`: 929 library tests
  (16 ignored) and 900 integration tests pass. `cargo test --release
  --no-default-features` (stable): 607 library tests (13 ignored) and 337
  integration tests pass, with no warning. `cargo +nightly fmt --check`
  and the CI lint pass.
- **`xtask compare`** against the baseline: 3,715 runs, 9 differ, all on
  the two new `.msg` fixtures, all intended:
  - `edge_msg_name_is_address.msg` (md, json, json-schema, sql inline):
    `To` is `reader@example.org, "Pat Lee"` and `Cc` is
    `copy@example.org`, where the baseline had the addresses as quoted
    names. The schema of `Cc` gains `"format": "email"`.
  - `malformed_msg_directory_name_length.msg` (all five modes): exit code
    101 (a panic) becomes 1, with the clean error "not an Outlook .msg
    message (it has no property stream)".

  No other fixture and no graph folder changes. The JPEG and PNG fixtures
  are not data files, and both binaries give the same error for them.
- **`xtask sweep`**: 3,774 runs (exit code 0: 3,132; exit code 1: 642), 0
  problems.
- **`xtask features`**: 39 features checked, 0 with problems.

## Not covered

- **The regex engine is linear in the text, with a large factor.** A
  search is a Pike VM: its time is the text length times the threads that
  are alive, and a thread is an instruction of the program (at most
  20,000). `find_all` stops after 16 passes of the program over the text.
  A hostile `.sniff-rs.toml` pattern near the size cap over a large text
  can still take a long time (the bound is 16 x text length x (program
  size + 8) steps). A lazy DFA would remove the program-size factor. When
  the budget stops a search, the matches after that point are not
  reported.
- **Deep nesting in code costs memory.** Each open bracket keeps a frame
  until it closes. A code file of 1,000,000 `(` peaks at 243 MB (release;
  the baseline: 189 MB, because its frames were smaller). The 2 MiB limit
  of the code reader bounds this, but a depth cap would bound it better.
  The time stays near linear: 0.37 s for 1,000,000 `(`.
- **Inflation can still be about 1,000 times the file.** A PNG whose
  header asks for a large picture can fill it from a small deflate
  stream. The work stops at the last row now, but up to that row it is
  bounded by the picture size and by about 1,032 bytes for each byte of
  data, not by the file size alone.
- **Timing is not a proof.** The time budget and the probes find slow
  shapes that a run or a probe makes. A shape that none of them makes is
  not covered. The machine of this phase ran other heavy programs (load
  averages of 40 to 150 on 10 cores), so the times in this file vary by
  up to five times between runs. Ratios are steadier, and the findings
  rest on ratios and on the first version against the new one.
- **The `.msg` sender.** Two real files have a sender with an `EX` address
  only; `From` keeps the name only. 0x5D0A is not used (see above). A
  message sent on behalf of another person keeps the order of the first
  version: the sender first, then the represented sender. RFC 5322 puts
  the represented person in `From` and the sender in `Sender`, which the
  reader does not write.
- **The scaling probes run by hand.** They are `#[ignore]` tests, because
  their timing needs a quiet machine.
