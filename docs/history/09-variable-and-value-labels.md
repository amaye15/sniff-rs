## Variable and value labels (Stata, SAS7BDAT, SPSS)

Prompted by the last open item from the earlier report ("description
field vs new field"), settled with best judgement: **the variable label
is the column's `description`, and value labels are one `notes` entry** -
no new `ColumnProfile` field, so every other output stays byte-identical
and no renderer or JSON consumer changes shape. `description` was always
documented as "left for a human" because no heuristic should guess what a
column means; a label is the file's author saying exactly that, so
filling it from a label doesn't break the rule, it's the case the rule
was waiting for. A coded column reads as codes to type detection (`sex`
resolves to `i64`), and the label table is the only place the file says
what the codes mean, which is why they go in the notes next to that
verdict. `apply_variable_labels` (shared, feature-gated to the three
formats) does the attaching: `value labels: 1 = male; 2 = female; 3 =
other`, at most 20 entries then `... N more`, each label cut at 60
characters, and an empty label or no labels adds nothing.

- **Stata**: `read_schema` now reads the variable-label and
  value-label-name arrays instead of skipping them (`Schema` struct, with
  the `<map>`'s value-labels offset for the XML releases 117+; a binary
  file's tables follow its records, so the offset is data start plus
  `observation_count * row_len`). `read_value_labels` reads each table
  (`u32` length, name, 3 padding bytes, then count, text length, offsets,
  `i32` values, text; wrapped in `<value_labels>`/`<lbl>` from 117) with
  its own bounds checks, and a table that doesn't parse costs the notes,
  never the profile. From release 113 the top of the `long` range is
  Stata's missing values, and a label can name one, so `0x7FFFFFE5..` shows
  as `.`, `.a`..`.z` as Stata writes them. Releases 102-107 use another
  layout and get variable labels only.
- **SAS7BDAT**: the column-format subheader holds the label's text
  reference right after the format's (offset 40, or 52 in a 64-bit file -
  the `sas7bdat` crate's own layout); the label is trimmed of trailing
  padding only, since a leading space was typed. Value labels live in a
  separate `.sas7bcat` catalog, so there are none to read.
- **SPSS**: the type-2 record's label is kept raw until the file's
  encoding is known; type 3/4 records now yield `(value, text)` pairs per
  variable (a type 4 record's indexes are 1-based positions among the
  type 2 records, continuation slots included).

Verified against three independent readers: for Stata the `dta` crate's
own schema and `ValueLabelTable` (`stata_labels_match_the_dta_crate_and_
pyreadstat`, run over the XML 117/118 and binary 113/114 layouts and an
edge file with 25 labels, non-ASCII text, and an over-long label); for
SAS the `sas7bdat` crate's `ColumnMeta::label` plus pyreadstat across the
whole 30-file pandas corpus (25 readable ones matched, 5 with labels; two
of them are vendored as fixtures); for SPSS `ambers`' `SpssMetadata`
(both `.sav` and `.zsav`). The fixtures are `edge_stata_labels_*.dta`,
`sas7bdat_pandas_airline`/`_cars.sas7bdat` (pandas, BSD-3-Clause - see
`sas7bdat_PROVENANCE.md`), and `edge_spss_labels.sav`/`.zsav`.
