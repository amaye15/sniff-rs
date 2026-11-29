# sniff-rs

A Rust CLI that profiles a data file and produces a data dictionary — one row
per column, with what type the data actually is, what type it *should* be,
missing %, sample values, and why. It reads CSV, TSV, JSON, JSON Lines,
Parquet, Arrow IPC/Feather, Avro, Excel, SQLite, MessagePack, TOML, YAML,
CBOR, INI, XML, fixed-width text, NumPy, Common/Combined Log Format access
logs, RFC 3164/5424 syslog, dBase, Stata, SAS7BDAT, SAS Transport (XPORT), SPSS, ORC, BSON,
Property List (plist), JSON5/JSONC, HAR (HTTP Archive), GeoJSON, MBOX,
vCard, iCalendar, Jupyter notebooks (.ipynb), PDF page text, VCF/BED/GFF/
FASTA/FASTQ/SAM genomics text, Weka ARFF, R serialized data (`.rds`/`.RData`),
NetCDF (classic and NetCDF-4), HDF5 and MATLAB v7.3 `.mat` files,
and the tables inside HTML and Markdown documents — any of
them gzip-, zstd-, bzip2- or xz-compressed too — plus
Delta Lake and Apache Iceberg tables (a directory profiled as one
logical table by resolving its own transaction log / metadata chain) —
and writes Markdown, this tool's own rich JSON, json-schema.org-standard
JSON, or a runnable SQL script that creates a properly-typed table per
table and casts a raw staging copy into it.

The point of the tool is schema extraction that doesn't trust anyone's
claims about the data — not the file extension, not the declared column
type, not the format's own type inference. It re-derives what's actually
there from the values themselves. See "Design philosophy" below; it's the
reason most of the code is shaped the way it is.

`sniff-rs diff <OLD> <NEW>` compares two already-generated
`--output-format json` dictionaries and flags schema drift
(added/removed/renamed columns, type changes, missing-% shifts),
classifying each change safe or breaking and, on request, generating a
review-first SQL script for the safe ones. See "Schema diff / drift
detection" below.

`sniff-rs graph <DIR>` builds a graphify-style knowledge graph across
every file in a folder, of every data type - joins, shared identifiers
(emails, DOIs, IBANs, ...), file references, similar wording, shared
schemas and names - and writes `graph.json`, `GRAPH_REPORT.md`, and
(with `--obsidian`) an Obsidian vault; `explain`/`path`/`rank` query it.
See "Knowledge graph" below.
