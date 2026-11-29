## Cloud-platform file compatibility

This tool never touches the network - no cloud SDKs, no credentials, no
`s3://`/`az://`/`gs://` URIs. "Cloud compatibility" here means something
narrower and more concrete: once a file produced by an AWS/Azure/GCP-native
data service has been downloaded locally, does it read the same as any
other file of that format? A deliberate pass was made checking exactly
that, empirically rather than by inspection - some things already worked
and just needed confirming, some formats needed a real fix (see the
design philosophy section above for the Avro logical-type, `\N`-sentinel,
and Parquet `chrono-tz`/Map-key entries).

**Already correct, verified rather than assumed:**

- **Parquet compression codecs** - Snappy (the near-universal default
  across Athena/Glue/EMR/BigQuery/Synapse), gzip, Brotli, LZ4, and Zstd all
  read correctly. The `parquet` crate's own `default` feature set already
  enables every codec (`snap`, `brotli`, `flate2-zlib-rs`, `lz4`, `zstd`),
  and this project's `Cargo.toml` never disables default features on it -
  confirmed by actually writing the same small dataset through pandas
  with each codec and reading every file back.
- **Legacy Parquet `INT96` timestamps** - still common from Hive/Athena/
  EMR-lineage writers despite being deprecated in favor of the logical
  `timestamp` type. Reads identically to a modern `INT64`-encoded
  timestamp column, confirmed by writing the same data both ways
  (`use_deprecated_int96_timestamps=True/False` in pyarrow) and diffing
  the output.
- **Parquet `DECIMAL128`** - unlike Avro's decimal (see below), this
  already renders correctly (`"123.45"`, `"-45.67"`, `"0.00"`) because it
  goes through Arrow's own mature `Decimal128Array` type, not a hand-
  rolled bridge - confirmed with the same positive/negative/zero values
  used to verify the Avro fix.

**Found broken and fixed** (both detailed in the design philosophy section
above): Avro's `timestamp-millis`/`-micros`/`-nanos` and their `local-*`
counterparts were being silently reduced to opaque epoch integers, and
`decimal` rendered as unusable Rust Debug output
(`"Decimal(Decimal { value: 12345, len: 2 })"`) instead of a real number -
both real risks for cloud-streaming Avro producers (Kinesis Firehose,
Event Hubs Capture, Pub/Sub) that lean on exactly these logical types.
`\N`, the literal NULL marker MySQL/Hive/Redshift `UNLOAD` all write in
text exports, is now recognized as a missing-value sentinel. A Parquet
Timestamp column carrying a *named* timezone (`"UTC"`, as opposed to a
raw numeric offset) - exactly what Spark/Hive writers commonly attach -
used to fail outright ("only offset based timezones supported without
chrono-tz feature"); the `arrow` dependency now enables `chrono-tz`
(three extra crates, checked before assuming it was expensive - see the
design philosophy section above). Separately, a Parquet/Arrow Map column
with non-string keys (`Map<Int32, T>`, a real, legal shape for a numeric-
code lookup table) used to fail the whole file's read, not just that one
column - fixed by isolating each nested column's own JSON conversion
rather than converting a batch's nested columns as one atomic unit. Any
Avro file compressed with Snappy - the default/most common codec for
Kafka- and Hadoop-pipeline-produced Avro specifically - failed outright
with every single one of this project's own real-world Snappy-compressed
test files (`apache-avro`'s `snappy` feature wasn't enabled); zstd-
compressed Avro had the identical gap. Both are now enabled - see the
design philosophy section above for the exact dependency-cost check.

**Not covered, and out of scope for this pass:** (Avro's `Duration`
logical type was left as a Debug-formatted fallback here; it now renders
as an ISO 8601 duration - see "Gap audit 2" below.) `BigDecimal` (Avro's newer, unscaled-in-the-schema
decimal variant) delegates to the `bigdecimal` crate's own `Display` impl,
which should already be correct since (unlike the fixed-scale `Decimal`)
it carries its own scale - but this specific path has lower verification
confidence than the rest of this section, since `fastavro` (the tool used
to generate every other test fixture here) doesn't support writing
`big-decimal` test data the way it does for `decimal`.
