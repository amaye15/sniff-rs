
use super::*;

/// One field of a Delta table's own resolved schema, in the table's
/// real declared column order (partition columns included, in their
/// own natural position - Delta's `metaData.schema` already lists
/// every column, partition or not, so there's no reordering to do).
struct DeltaField {
    /// The logical column name - what's reported as this column's
    /// own name in the output, regardless of column mapping mode.
    name: String,
    /// The name to actually look for in a live data file's own
    /// decoded Parquet row. Identical to `name` unless the table has
    /// `delta.columnMapping.mode` set to `"name"` or `"id"` (a real,
    /// if less common, Delta feature that lets a column be renamed
    /// without physically rewriting every existing data file) - in
    /// that case every data file's own physical column name is a
    /// generated `col-<uuid>` string, carried on each schema field's
    /// own `metadata."delta.columnMapping.physicalName"`, resolved
    /// once here so the rest of this reader never needs to know
    /// column mapping is even in play.
    physical_name: String,
    /// The Spark/Delta type name verbatim (`"long"`, `"string"`,
    /// `"double"`, `"timestamp"`, ...) - used as this column's
    /// `current_type`, the same "declared type is a hint, not the
    /// truth" role every other format's own declared-type field
    /// already plays (dBase's field-type byte, SQLite's column
    /// affinity, Parquet's physical type) - `ideal_type` is still
    /// independently re-derived from the real values regardless.
    spark_type: String,
    is_partition: bool,
}

/// One live data file's own per-file metadata, resolved from whichever
/// `add` action last (re-)introduced it - a file's `partitionValues`
/// (keyed by *logical* column name; Delta always represents a
/// partition value as a string, `None` meaning a genuinely null
/// partition value, regardless of that column's own logical type,
/// since the value never round-trips through a typed Parquet cell at
/// all) and its deletion vector, if any (a Delta feature marking
/// individual *rows* within the file as logically deleted via a
/// separate bitmap - see `deletion_vector_rows`).
struct DeltaFileEntry {
    partition_values: BTreeMap<String, Option<String>>,
    deletion_vector: Option<DeletionVector>,
}

/// An `add` action's `deletionVector` descriptor (Delta protocol,
/// "Deletion Vectors"): where the bitmap lives and how long it is.
struct DeletionVector {
    /// `u` (a file named by a UUID), `i` (inline), or `p` (a path).
    storage_type: String,
    path_or_inline: String,
    offset: Option<u64>,
    size: usize,
}

impl DeletionVector {
    fn from_json(v: &JsonValue) -> Result<Self> {
        Ok(DeletionVector {
            storage_type: v
                .get("storageType")
                .and_then(JsonValue::as_str)
                .context("deletionVector has no storageType")?
                .to_string(),
            path_or_inline: v
                .get("pathOrInlineDv")
                .and_then(JsonValue::as_str)
                .context("deletionVector has no pathOrInlineDv")?
                .to_string(),
            offset: v
                .get("offset")
                .and_then(JsonValue::as_i64)
                .and_then(|o| u64::try_from(o).ok()),
            size: v
                .get("sizeInBytes")
                .and_then(JsonValue::as_i64)
                .and_then(|n| usize::try_from(n).ok())
                .context("deletionVector has no sizeInBytes")?,
        })
    }
}

const Z85_ALPHABET: &[u8; 85] =
    b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?&<>()[]{}@%$#";

/// Z85 (ZeroMQ RFC 32): five characters per big-endian 4-byte group -
/// the encoding Delta uses for a deletion vector's UUID and inline data.
fn z85_decode(s: &str) -> Result<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(5) {
        bail!("Z85 text length {} isn't a multiple of 5", b.len());
    }
    let mut out = Vec::with_capacity(b.len() / 5 * 4);
    for chunk in b.chunks(5) {
        let mut v: u64 = 0;
        for &c in chunk {
            let d = Z85_ALPHABET
                .iter()
                .position(|&a| a == c)
                .with_context(|| format!("{:?} isn't a Z85 character", c as char))?;
            v = v * 85 + d as u64;
        }
        let v = u32::try_from(v).context("Z85 group overflows 32 bits")?;
        out.extend_from_slice(&v.to_be_bytes());
    }
    Ok(out)
}

/// Cap on one deletion vector's serialized size.
const MAX_DV_BYTES: usize = 256 * 1024 * 1024;

/// The row positions a deletion vector marks deleted. The bitmap is a
/// `RoaringBitmapArray`: magic 1681511377, a u64 count, then per
/// 32-bit bucket a u32 key and a standard portable-format Roaring
/// bitmap. A file-backed vector sits at `offset` in its file as a
/// big-endian u32 size, the bitmap, and a big-endian CRC-32, which is
/// checked. Verified against delta-rs, whose `deletion_vectors()`
/// reads the same hand-built vectors to the same rows.
fn deletion_vector_rows(
    dv: &DeletionVector,
    table_dir: &Path,
) -> Result<HashSet<u64, FxBuildHasher>> {
    if dv.size > MAX_DV_BYTES {
        bail!(
            "deletion vector of {} bytes is out of a sane range",
            dv.size
        );
    }
    let bytes = match dv.storage_type.as_str() {
        "i" => {
            let mut b = z85_decode(&dv.path_or_inline)?;
            if b.len() < dv.size {
                bail!("inline deletion vector is shorter than its sizeInBytes");
            }
            b.truncate(dv.size);
            b
        }
        "u" | "p" => {
            let path = if dv.storage_type == "u" {
                let s = &dv.path_or_inline;
                if s.len() < 20 {
                    bail!("deletion vector reference {s:?} is too short for a UUID");
                }
                let (prefix, encoded) = s.split_at(s.len() - 20);
                let u = z85_decode(encoded)?;
                let hex: String = u.iter().map(|b| format!("{b:02x}")).collect();
                let uuid = format!(
                    "{}-{}-{}-{}-{}",
                    &hex[0..8],
                    &hex[8..12],
                    &hex[12..16],
                    &hex[16..20],
                    &hex[20..32]
                );
                table_dir
                    .join(prefix)
                    .join(format!("deletion_vector_{uuid}.bin"))
            } else {
                let raw = &dv.path_or_inline;
                match raw.strip_prefix("file://") {
                    Some(rest) => PathBuf::from(percent_decode(rest)),
                    None if raw.contains("://") => bail!(
                        "deletion vector at {raw:?} is on remote storage - this tool only reads local files"
                    ),
                    None => PathBuf::from(raw),
                }
            };
            read_dv_file(&path, dv.offset.unwrap_or(1), dv.size)
                .with_context(|| format!("failed to read deletion vector {path:?}"))?
        }
        other => bail!("unknown deletion vector storage type {other:?}"),
    };
    parse_roaring_bitmap_array(&bytes)
}

fn read_dv_file(path: &Path, offset: u64, size: usize) -> Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut word = [0u8; 4];
    f.read_exact(&mut word)?;
    let stored = u32::from_be_bytes(word) as usize;
    if stored != size {
        bail!("the file records {stored} bytes where the log says {size}");
    }
    let mut data = vec![0u8; size];
    f.read_exact(&mut data)?;
    f.read_exact(&mut word)?;
    if u32::from_be_bytes(word) != crc32(&data) {
        bail!("CRC-32 mismatch - the deletion vector is corrupt");
    }
    Ok(data)
}

fn parse_roaring_bitmap_array(b: &[u8]) -> Result<HashSet<u64, FxBuildHasher>> {
    let mut pos = 0usize;
    let take = |pos: &mut usize, n: usize| -> Result<&[u8]> {
        let s = b
            .get(*pos..*pos + n)
            .context("deletion vector bitmap is truncated")?;
        *pos += n;
        Ok(s)
    };
    let u32_le = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    if u32_le(take(&mut pos, 4)?) != 1_681_511_377 {
        bail!("deletion vector doesn't start with the RoaringBitmapArray magic number");
    }
    let count = u64::from_le_bytes(take(&mut pos, 8)?.try_into().unwrap());
    let mut rows: HashSet<u64, FxBuildHasher> = HashSet::default();
    for _ in 0..count {
        let key = u64::from(u32_le(take(&mut pos, 4)?));
        let rest = &b[pos..];
        let used = parse_roaring32(rest, |low| {
            rows.insert(key << 32 | u64::from(low));
        })?;
        pos += used;
    }
    Ok(rows)
}

/// One portable-format 32-bit Roaring bitmap (the RoaringFormatSpec):
/// calls `on_value` for each member and returns the bytes consumed.
fn parse_roaring32(b: &[u8], mut on_value: impl FnMut(u32)) -> Result<usize> {
    let mut pos = 0usize;
    let take = |pos: &mut usize, n: usize| -> Result<&[u8]> {
        let s = b
            .get(*pos..*pos + n)
            .context("Roaring bitmap is truncated")?;
        *pos += n;
        Ok(s)
    };
    let u16_le = |s: &[u8]| u16::from_le_bytes([s[0], s[1]]);
    let cookie = {
        let s = take(&mut pos, 4)?;
        u32::from_le_bytes([s[0], s[1], s[2], s[3]])
    };
    let (n, run_flags) = if cookie & 0xFFFF == 12347 {
        let n = (cookie >> 16) as usize + 1;
        let flags = take(&mut pos, n.div_ceil(8))?.to_vec();
        (n, Some(flags))
    } else if cookie == 12346 {
        let s = take(&mut pos, 4)?;
        (u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize, None)
    } else {
        bail!("not a portable Roaring bitmap (cookie {cookie:#x})");
    };
    if n > 65_536 {
        bail!("Roaring bitmap claims {n} containers");
    }
    let mut headers = Vec::with_capacity(n);
    for _ in 0..n {
        let s = take(&mut pos, 4)?;
        headers.push((u16_le(&s[0..2]), usize::from(u16_le(&s[2..4])) + 1));
    }
    if run_flags.is_none() || n >= 4 {
        take(&mut pos, 4 * n)?; // container offsets, not needed read in order
    }
    for (i, &(key, card)) in headers.iter().enumerate() {
        let high = u32::from(key) << 16;
        let is_run = run_flags
            .as_ref()
            .is_some_and(|f| f[i / 8] & (1 << (i % 8)) != 0);
        if is_run {
            let runs = usize::from(u16_le(take(&mut pos, 2)?));
            for _ in 0..runs {
                let s = take(&mut pos, 4)?;
                let start = u32::from(u16_le(&s[0..2]));
                let len = u32::from(u16_le(&s[2..4]));
                for v in start..=start + len {
                    on_value(high | v);
                }
            }
        } else if card > 4096 {
            let bits = take(&mut pos, 8192)?;
            for (w, word) in bits.chunks(8).enumerate() {
                let mut x = u64::from_le_bytes(word.try_into().unwrap());
                while x != 0 {
                    let t = x.trailing_zeros();
                    on_value(high | (w as u32 * 64 + t));
                    x &= x - 1;
                }
            }
        } else {
            let vals = take(&mut pos, 2 * card)?;
            for v in vals.chunks(2) {
                on_value(high | u32::from(u16_le(v)));
            }
        }
    }
    Ok(pos)
}

/// The result of replaying every commit in `_delta_log/` in order -
/// a checkpoint's own rows first (if one was found and used), then
/// every JSON commit strictly newer than it: the table's current
/// schema and its current live file set.
struct DeltaTableState {
    schema: Vec<DeltaField>,
    live_files: BTreeMap<String, DeltaFileEntry>,
}

/// Accumulates schema/live-file state one action at a time -
/// `apply_action` is the single place both a JSON commit line and a
/// checkpoint Parquet row ultimately fold their own actions through,
/// so the two genuinely different physical encodings of "the same
/// five action kinds" (see `apply_action`'s own doc comment) can
/// never drift into two independently-maintained interpretations of
/// what an `add`/`remove`/`metaData` action actually means.
#[derive(Default)]
struct DeltaLogAccumulator {
    schema: Option<Vec<DeltaField>>,
    live_files: BTreeMap<String, DeltaFileEntry>,
}

/// RFC 3986 percent-decoding for a Delta `add`/`remove` action's own
/// `path` field - the protocol's spec explicitly permits (and real
/// writers use) a URL-encoded relative path whenever it would
/// otherwise contain characters unsafe for a bare path segment (most
/// commonly `%3D` for `=` in a Hive-style partition directory name
/// like `date%3D2024-01-01`, or `%20` for a space). Invalid or
/// incomplete escapes are left byte-for-byte as-is rather than
/// guessed at - a real path segment containing a literal, un-escaped
/// `%` is rare but not impossible, and misreading it would be worse
/// than leaving it alone.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A Spark/Delta schema JSON `"type"` value is either a bare string
/// (every primitive type - `"long"`, `"string"`, `"boolean"`, ...) or
/// a nested JSON object/array for a struct/array/map column. Only the
/// primitive shape carries a real, specific type name worth reporting
/// as `current_type`; a nested one is labeled by its own outer shape
/// instead (`"struct"`/`"array"`/`"map"`), matching this phase's own
/// disclosed "not recursively flattened yet" scope.
fn spark_type_label(type_value: &JsonValue) -> String {
    if let Some(s) = type_value.as_str() {
        return s.to_string();
    }
    match type_value {
        JsonValue::Array(_) => "array".to_string(),
        JsonValue::Object(m) => m
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or("struct")
            .to_string(),
        _ => "unknown".to_string(),
    }
}

/// Parses one `metaData` action's own `schemaString` field - a JSON
/// *string* whose own content is itself a JSON document (Spark's
/// standard `StructType` shape: `{"type":"struct","fields":[{"name":
/// ...,"type":...,"nullable":...,"metadata":{...}},...]}`) - into this
/// module's own flat `DeltaField` list, in the schema's own declared
/// order. `partition_columns` (the sibling `partitionColumns` action
/// field, a plain JSON array of column-name strings) marks which of
/// those fields are partition columns. `schemaString` is always
/// literal embedded JSON text - whether it came from a JSON commit
/// line or a checkpoint Parquet row's own string column - so a
/// field's own `metadata."delta.columnMapping.physicalName"` is
/// always a plain, native JSON object here, never the Parquet-Map-
/// as-array-of-kv-structs shape `apply_action`'s own `partitionValues`
/// handling has to account for.
fn parse_delta_schema(
    schema_string: &str,
    partition_columns: &HashSet<String>,
) -> Result<Vec<DeltaField>> {
    let schema_doc =
        json_support::from_str(schema_string).context("metaData.schemaString isn't valid JSON")?;
    let fields = schema_doc
        .get("fields")
        .and_then(JsonValue::as_array)
        .context("metaData.schemaString has no top-level \"fields\" array")?;
    let mut out = Vec::with_capacity(fields.len());
    for field in fields {
        let name = field
            .get("name")
            .and_then(JsonValue::as_str)
            .context("a schema field is missing its own \"name\"")?
            .to_string();
        let physical_name = field
            .get("metadata")
            .and_then(|m| m.get("delta.columnMapping.physicalName"))
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| name.clone());
        let spark_type = field
            .get("type")
            .map(spark_type_label)
            .unwrap_or_else(|| "unknown".to_string());
        let is_partition = partition_columns.contains(&name);
        out.push(DeltaField {
            name,
            physical_name,
            spark_type,
            is_partition,
        });
    }
    Ok(out)
}

/// Delta's own `map<string,string>` action fields (`add.
/// partitionValues`, `metaData.configuration`) decode as a native
/// JSON *object* when read from a JSON commit line, but as a JSON
/// *array* of `{"key":..., "value":...}` objects when the same
/// logical field is read out of a checkpoint Parquet row instead -
/// this project's own hand-rolled Parquet reader reconstructs a Map
/// column this way (see `ReaderNode`'s own doc comment), confirmed
/// directly against a real `deltalake`-generated checkpoint file
/// before being relied on here. Any code reading one of these fields
/// from *either* source needs to handle both shapes - this is the
/// one place that does, so nothing downstream has to know which
/// shape it actually got.
fn normalize_string_map(v: &JsonValue) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    if let Some(obj) = v.as_object() {
        for (k, val) in obj.iter() {
            out.insert(k.clone(), val.as_str().map(str::to_string));
        }
    } else if let Some(arr) = v.as_array() {
        for entry in arr {
            if let Some(key) = entry.get("key").and_then(JsonValue::as_str) {
                let value = entry
                    .get("value")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string);
                out.insert(key.to_string(), value);
            }
        }
    }
    out
}

/// Applies one Delta log action to an in-progress `DeltaLogAccumulator`.
/// Only `metaData`/`add`/`remove` ever change the live schema or file
/// set; `protocol`/`commitInfo`/`txn`/`cdc`/`domainMetadata`/`sidecar`,
/// or any future action a writer added, are safe to ignore. This is
/// the single place both a JSON commit line's own action (`{"add":
/// {...}}`, one native JSON object per line) and a checkpoint Parquet
/// row's own action (one row per action, `add`/`remove`/`metaData`/...
/// as sibling nested-struct columns, at most one non-null per row -
/// see `apply_checkpoint_row`) ultimately fold through, so the two
/// genuinely different physical encodings of the same action kinds
/// can never drift into two independently-maintained interpretations
/// of what an action actually means.
fn apply_action(
    acc: &mut DeltaLogAccumulator,
    action_name: &str,
    action_value: &JsonValue,
) -> Result<()> {
    match action_name {
        "metaData" => {
            let schema_string = action_value
                .get("schemaString")
                .and_then(JsonValue::as_str)
                .context("metaData action has no \"schemaString\"")?;
            let partition_columns: HashSet<String> = action_value
                .get("partitionColumns")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            acc.schema = Some(parse_delta_schema(schema_string, &partition_columns)?);
        }
        "add" => {
            let path = action_value
                .get("path")
                .and_then(JsonValue::as_str)
                .context("add action has no \"path\"")?
                .to_string();
            let partition_values = action_value
                .get("partitionValues")
                .map(normalize_string_map)
                .unwrap_or_default();
            let deletion_vector = match action_value.get("deletionVector") {
                Some(v) if !v.is_null() => Some(DeletionVector::from_json(v)?),
                _ => None,
            };
            acc.live_files.insert(
                path,
                DeltaFileEntry {
                    partition_values,
                    deletion_vector,
                },
            );
        }
        "remove" => {
            if let Some(path) = action_value.get("path").and_then(JsonValue::as_str) {
                acc.live_files.remove(path);
            }
        }
        _ => {}
    }
    Ok(())
}

/// One decoded row of a Delta checkpoint Parquet file - exactly one
/// of its own `add`/`remove`/`metaData`/`protocol`/`txn`/
/// `domainMetadata`/`sidecar` nested-struct columns is non-null per
/// row (confirmed directly against a real `deltalake`-generated
/// checkpoint's own schema) - applied through the identical
/// `apply_action` a JSON commit line's own action already goes
/// through.
fn apply_checkpoint_row(acc: &mut DeltaLogAccumulator, row: JsonValue) -> Result<()> {
    let JsonValue::Object(map) = row else {
        bail!("expected each Delta checkpoint row to decode to an object");
    };
    for (action_name, action_value) in map.iter() {
        if !action_value.is_null() {
            apply_action(acc, action_name, action_value)?;
        }
    }
    Ok(())
}

/// One checkpoint filename's own resolved version (and, for a
/// multi-part checkpoint, its `(part, total_parts)`) - `None` for
/// anything that isn't a real checkpoint file at all (a commit file,
/// a `.crc` sidecar, `_last_checkpoint` itself). Single-part:
/// `<20-digit version>.checkpoint.parquet`; multi-part: `<20-digit
/// version>.checkpoint.<part>.<total>.parquet` - both real, documented
/// Delta filename conventions.
fn parse_checkpoint_filename(name: &str) -> Option<(i64, Option<(u32, u32)>)> {
    let segments: Vec<&str> = name.split('.').collect();
    match segments.as_slice() {
        [version, "checkpoint", "parquet"] => version.parse().ok().map(|v| (v, None)),
        [version, "checkpoint", part, total, "parquet"] => {
            let version = version.parse().ok()?;
            let part = part.parse().ok()?;
            let total = total.parse().ok()?;
            Some((version, Some((part, total))))
        }
        _ => None,
    }
}

/// Finds the latest usable Delta checkpoint, if any - `_last_checkpoint`
/// first (the sidecar JSON a real writer maintains specifically to
/// avoid a directory scan: `{"version": N, "parts": P}`, `parts`
/// omitted or `1` for a single-part checkpoint), falling back to a
/// directory scan (the highest version any real checkpoint file on
/// disk actually names) if that sidecar is missing, unreadable, or
/// names files that don't actually exist. Single-part is resolved
/// robustly (verified present before being trusted); multi-part is
/// best-effort (whatever parts of that version are actually found on
/// disk, in part order, even if the set turns out to be incomplete -
/// still strictly more replay coverage than ignoring the checkpoint
/// entirely).
fn find_checkpoint(log_dir: &Path) -> Result<Option<(i64, Vec<PathBuf>)>> {
    if let Ok(content) = fs::read_to_string(log_dir.join("_last_checkpoint"))
        && let Ok(doc) = json_support::from_str(&content)
        && let Some(version) = doc.get("version").and_then(JsonValue::as_i64)
    {
        let parts = doc
            .get("parts")
            .and_then(JsonValue::as_i64)
            .unwrap_or(1)
            .max(1);
        let version_str = format!("{version:020}");
        let files: Vec<PathBuf> = if parts == 1 {
            vec![log_dir.join(format!("{version_str}.checkpoint.parquet"))]
        } else {
            (1..=parts)
                .map(|p| {
                    log_dir.join(format!(
                        "{version_str}.checkpoint.{p:010}.{parts:010}.parquet"
                    ))
                })
                .collect()
        };
        if files.iter().all(|f| f.is_file()) {
            return Ok(Some((version, files)));
        }
    }

    // No usable `_last_checkpoint` sidecar - fall back to a plain
    // directory scan for whatever real checkpoint file(s) are
    // actually present, taking the highest version found.
    let mut by_version: BTreeMap<i64, Vec<(u32, PathBuf)>> = BTreeMap::new();
    for entry in fs::read_dir(log_dir).with_context(|| format!("failed to read {log_dir:?}"))? {
        let path = entry
            .with_context(|| format!("failed to read a directory entry in {log_dir:?}"))?
            .path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some((version, part_info)) = parse_checkpoint_filename(name) {
            let part = part_info.map(|(p, _)| p).unwrap_or(1);
            by_version.entry(version).or_default().push((part, path));
        }
    }
    let Some((&version, files)) = by_version.iter().next_back() else {
        return Ok(None);
    };
    let mut files = files.clone();
    files.sort_by_key(|(p, _)| *p);
    Ok(Some((version, files.into_iter().map(|(_, p)| p).collect())))
}

/// Resolves the table's current schema and live file set: a real
/// checkpoint's own rows first (if one is found and usable - see
/// `find_checkpoint`), then every `_delta_log/*.json` commit strictly
/// newer than that checkpoint's own version, in order (or every
/// commit in the log, from the very start, if no checkpoint was
/// found at all) - folding `metaData`/`add`/`remove` actions into one
/// final `DeltaTableState` via the shared `apply_action`.
fn resolve_delta_log(table_dir: &Path) -> Result<DeltaTableState> {
    let log_dir = table_dir.join("_delta_log");
    let mut acc = DeltaLogAccumulator::default();

    let checkpoint_version = match find_checkpoint(&log_dir)? {
        Some((version, files)) => {
            for file in &files {
                if !file.is_file() {
                    // Best-effort multi-part: a genuinely missing
                    // part just means this checkpoint's own replay is
                    // incomplete for whatever it would have carried -
                    // the JSON commits replayed below (every commit
                    // strictly newer than this checkpoint's version)
                    // are still applied on top regardless.
                    continue;
                }
                parquet_support::stream_parquet_rows(file, None, |row| {
                    apply_checkpoint_row(&mut acc, row)
                })
                .with_context(|| format!("failed to read Delta checkpoint file {file:?}"))?;
            }
            Some(version)
        }
        None => None,
    };

    let mut commit_files: Vec<(i64, PathBuf)> = fs::read_dir(&log_dir)
        .with_context(|| format!("failed to read {log_dir:?}"))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("failed to read directory entries in {log_dir:?}"))?
        .into_iter()
        .map(|e| e.path())
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            if !is_delta_commit_filename(name) {
                return None;
            }
            let version: i64 = name[..20].parse().ok()?;
            Some((version, p))
        })
        .filter(|(version, _)| checkpoint_version.is_none_or(|cv| *version > cv))
        .collect();
    // Zero-padded, fixed-width version numbers - lexicographic order
    // is numeric order - but sorting on the already-parsed version
    // directly is clearer than relying on that again here.
    commit_files.sort_by_key(|(version, _)| *version);

    for (_, commit_path) in &commit_files {
        let content = fs::read_to_string(commit_path)
            .with_context(|| format!("failed to read {commit_path:?}"))?;
        for (line_no, line) in content.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let action = json_support::from_str(line).with_context(|| {
                format!(
                    "{commit_path:?} line {}: not a valid JSON action",
                    line_no + 1
                )
            })?;
            let JsonValue::Object(obj) = action else {
                bail!(
                    "{commit_path:?} line {}: expected a JSON object naming one action",
                    line_no + 1
                );
            };
            for (action_name, action_value) in obj.iter() {
                apply_action(&mut acc, action_name, action_value).with_context(|| {
                    format!("{commit_path:?}: while applying a \"{action_name}\" action")
                })?;
            }
        }
    }

    let schema = acc.schema.with_context(|| {
            format!(
                "no metaData action found anywhere in {log_dir:?} - can't resolve a schema for this Delta table"
            )
        })?;
    Ok(DeltaTableState {
        schema,
        live_files: acc.live_files,
    })
}

/// Streams the table's live rows in file order, each as one value per
/// schema field (`Null` where absent) - data columns looked up by
/// physical name, partition columns filled from the file's
/// `partitionValues`, and rows a deletion vector marks deleted
/// skipped. `on_row` returns `false` to stop early. `nrows` bounds the
/// *table's* total across every file, skipping any remaining files
/// once reached. Returns the number of rows produced. Shared by
/// profiling and `--sql-mode inline`, so both see the same rows.
fn stream_delta_rows(
    table_dir: &Path,
    state: &DeltaTableState,
    nrows: Option<usize>,
    mut on_row: impl FnMut(Vec<JsonValue>) -> Result<bool>,
) -> Result<usize> {
    // Looked up by *physical* name - the name actually present in a
    // live data file's own decoded Parquet row, which only differs
    // from a field's logical `name` when `delta.columnMapping.mode`
    // is in play (see `DeltaField::physical_name`'s own doc comment).
    let field_index: HashMap<&str, usize, FxBuildHasher> = state
        .schema
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.is_partition)
        .map(|(i, f)| (f.physical_name.as_str(), i))
        .collect();
    let n_fields = state.schema.len();

    let mut total_rows = 0usize;
    let mut stopped = false;
    for (rel_path, entry) in &state.live_files {
        if stopped || nrows.is_some_and(|limit| total_rows >= limit) {
            break;
        }
        let file_path = table_dir.join(percent_decode(rel_path));
        if !file_path.is_file() {
            bail!(
                "{file_path:?} is listed as a live data file in the Delta transaction log, but doesn't exist on disk - the table may have been VACUUMed inconsistently with its own log, or this reader mis-resolved its path"
            );
        }
        // Every partition column's own value is fixed for every row
        // of this one file (that's the entire point of Hive-style
        // partitioning - the value lives in the log/path, never
        // repeated inside the Parquet content itself), so it's
        // resolved once per file, not once per row.
        let partition_values: Vec<(usize, JsonValue)> = state
            .schema
            .iter()
            .enumerate()
            .filter(|(_, f)| f.is_partition)
            .map(|(i, f)| {
                let v = entry
                    .partition_values
                    .get(&f.name)
                    .and_then(|v| v.clone())
                    .map_or(JsonValue::Null, JsonValue::String);
                (i, v)
            })
            .collect();
        // Rows this file's deletion vector marks deleted are skipped,
        // exactly as if they weren't in the table.
        let deleted_rows =
            match &entry.deletion_vector {
                Some(dv) => Some(deletion_vector_rows(dv, table_dir).with_context(|| {
                    format!("failed to read the deletion vector for {rel_path:?}")
                })?),
                None => None,
            };
        let mut row_pos: u64 = 0;
        let remaining = nrows.map(|limit| limit - total_rows);
        let mut file_rows = 0usize;
        let read_limit = if deleted_rows.is_some() {
            None
        } else {
            remaining
        };
        parquet_support::stream_parquet_rows(&file_path, read_limit, |row| {
            let this_pos = row_pos;
            row_pos += 1;
            if stopped
                || deleted_rows.as_ref().is_some_and(|d| d.contains(&this_pos))
                || remaining.is_some_and(|r| file_rows >= r)
            {
                return Ok(());
            }
            let JsonValue::Object(map) = row else {
                bail!("{file_path:?}: expected each Parquet row to decode to an object");
            };
            let mut values = vec![JsonValue::Null; n_fields];
            // `map` is a fully owned row, so each value is moved out.
            for (key, value) in map.into_iter() {
                if let Some(&idx) = field_index.get(key.as_str()) {
                    values[idx] = value;
                }
            }
            for (idx, v) in &partition_values {
                values[*idx] = v.clone();
            }
            file_rows += 1;
            if !on_row(values)? {
                stopped = true;
            }
            Ok(())
        })
        .with_context(|| format!("failed to read {file_path:?}"))?;
        total_rows += file_rows;
    }
    Ok(total_rows)
}

/// The real top-level entry point: resolves the table's current
/// schema and live file set, then folds every live row into one
/// `LakehouseColumn` per schema column (flat columns into the same
/// `ColumnAccumulatorState` every flat reader uses, nested ones into
/// `JsonPathAccumulator`).
pub(crate) fn resolve_delta_table_profiles(
    table_dir: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let state = resolve_delta_log(table_dir)?;
    let mut states: Vec<LakehouseColumn> = state
        .schema
        .iter()
        .map(|f| {
            let nested = matches!(f.spark_type.as_str(), "struct" | "array" | "map");
            LakehouseColumn::new(nested && !f.is_partition, n_samples)
        })
        .collect();
    let total_rows = stream_delta_rows(table_dir, &state, nrows, |values| {
        for (col, v) in states.iter_mut().zip(values) {
            if !v.is_null() {
                col.push(v, n_samples);
            }
        }
        Ok(true)
    })?;
    let mut out = Vec::with_capacity(state.schema.len());
    for (field, col_state) in state.schema.into_iter().zip(states) {
        out.extend(col_state.finish(field.name, total_rows, field.spark_type));
    }
    Ok(out)
}

/// The `--sql-mode inline` row-source: the same live rows profiling
/// reads, each as an object keyed by logical column name, emitted
/// through the shared JSON-bridge path (nested columns included).
pub(crate) fn stream_delta_rows_for_sql(
    table_dir: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let state = resolve_delta_log(table_dir)?;
    let names: Vec<String> = state.schema.iter().map(|f| f.name.clone()).collect();
    stream_delta_rows(table_dir, &state, None, |values| {
        let mut map = json_support::Map::with_capacity(names.len());
        for (name, v) in names.iter().zip(values) {
            map.push_unique(name.clone(), v);
        }
        json_emit_row_for_sql(&JsonValue::Object(map), columns, records_mode, sink)?;
        Ok(!sink.done)
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_handles_valid_and_leaves_invalid_escapes_alone() {
        assert_eq!(percent_decode("date%3D2024-01-01"), "date=2024-01-01");
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("no_escapes_here"), "no_escapes_here");
        // A trailing, incomplete escape (not enough bytes left) and a
        // non-hex escape are both left byte-for-byte as-is, never
        // guessed at - see this function's own doc comment.
        assert_eq!(percent_decode("truncated%3"), "truncated%3");
        assert_eq!(percent_decode("bad%zzescape"), "bad%zzescape");
    }

    #[test]
    fn is_delta_commit_filename_matches_only_the_real_20_digit_json_shape() {
        assert!(is_delta_commit_filename("00000000000000000000.json"));
        assert!(is_delta_commit_filename("00000000000000000042.json"));
        // A checkpoint file, a CRC sidecar, and anything else that
        // merely lives in `_delta_log/` must not be mistaken for a
        // real commit.
        assert!(!is_delta_commit_filename(
            "00000000000000000010.checkpoint.parquet"
        ));
        assert!(!is_delta_commit_filename("00000000000000000000.crc"));
        assert!(!is_delta_commit_filename("_last_checkpoint"));
        assert!(!is_delta_commit_filename("0.json")); // wrong width
    }

    #[test]
    fn z85_round_trips_the_spec_example() {
        // ZeroMQ RFC 32's own test vector.
        assert_eq!(
            z85_decode("HelloWorld").unwrap(),
            vec![0x86, 0x4F, 0xD2, 0x6F, 0xB5, 0x59, 0xF7, 0x5B]
        );
        assert!(z85_decode("abc").is_err());
    }

    #[test]
    fn roaring_parses_run_array_and_bitmap_containers() {
        // pyroaring: BitMap(range(100, 200)) | {70000, 70001}, run-optimized.
        let hex = "3b30010001000063000100010001006400630070117111";
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let mut got = Vec::new();
        let used = parse_roaring32(&bytes, |v| got.push(v)).unwrap();
        assert_eq!(used, bytes.len());
        let mut want: Vec<u32> = (100..200).collect();
        want.extend([70000, 70001]);
        assert_eq!(got, want);

        // A hand-built bitmap container (cardinality 5000 > 4096).
        let mut b = Vec::new();
        b.extend_from_slice(&12346u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&4999u16.to_le_bytes());
        b.extend_from_slice(&16u32.to_le_bytes());
        let mut bits = vec![0u8; 8192];
        for v in 0..5000usize {
            bits[v / 8] |= 1 << (v % 8);
        }
        b.extend_from_slice(&bits);
        let mut count = 0u32;
        let mut max = 0u32;
        parse_roaring32(&b, |v| {
            count += 1;
            max = max.max(v);
        })
        .unwrap();
        assert_eq!((count, max), (5000, 4999));
    }

    #[test]
    fn spark_type_label_distinguishes_primitive_and_nested_types() {
        assert_eq!(
            spark_type_label(&JsonValue::String("long".to_string())),
            "long"
        );
        let struct_type =
            json_support::from_str(r#"{"type":"struct","fields":[{"name":"x","type":"long"}]}"#)
                .unwrap();
        assert_eq!(spark_type_label(&struct_type), "struct");
        let array_type =
            json_support::from_str(r#"{"type":"array","elementType":"long"}"#).unwrap();
        assert_eq!(spark_type_label(&array_type), "array");
    }

    #[test]
    fn parse_delta_schema_marks_partition_columns_and_orders_fields() {
        let schema_string = r#"{"type":"struct","fields":[
                {"name":"id","type":"long","nullable":true,"metadata":{}},
                {"name":"region","type":"string","nullable":true,"metadata":{}},
                {"name":"amount","type":"double","nullable":true,"metadata":{}}
            ]}"#;
        let partition_columns: HashSet<String> = ["region".to_string()].into_iter().collect();
        let fields = parse_delta_schema(schema_string, &partition_columns).unwrap();
        let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["id", "region", "amount"]);
        assert!(!fields[0].is_partition);
        assert!(fields[1].is_partition);
        assert!(!fields[2].is_partition);
        assert_eq!(fields[2].spark_type, "double");
    }

    /// `resolve_delta_log` never touches the actual Parquet data
    /// files it names - only `_delta_log/*.json` - so this can (and
    /// does) verify multi-commit add/remove folding with zero real
    /// data files on disk at all, no `--features parquet`-backed
    /// fixture generation needed for this part of the feature.
    #[test]
    fn resolve_delta_log_folds_add_and_remove_across_multiple_commits() {
        let dir = std::env::temp_dir().join(format!(
            "sniff-rs-delta-log-unit-test-{}-{}",
            std::process::id(),
            line!()
        ));
        let log_dir = dir.join("_delta_log");
        fs::create_dir_all(&log_dir).unwrap();

        let schema = r#"{\"type\":\"struct\",\"fields\":[{\"name\":\"id\",\"type\":\"long\",\"nullable\":true,\"metadata\":{}},{\"name\":\"region\",\"type\":\"string\",\"nullable\":true,\"metadata\":{}}]}"#;
        fs::write(
                log_dir.join("00000000000000000000.json"),
                format!(
                    "{{\"metaData\":{{\"schemaString\":\"{schema}\",\"partitionColumns\":[\"region\"]}}}}\n\
                     {{\"add\":{{\"path\":\"region=us/part-0.parquet\",\"partitionValues\":{{\"region\":\"us\"}}}}}}\n\
                     {{\"add\":{{\"path\":\"region=eu/part-0.parquet\",\"partitionValues\":{{\"region\":\"eu\"}}}}}}\n"
                ),
            )
            .unwrap();
        // A second commit removes the `eu` file and adds a
        // replacement - the final live set must reflect only the
        // *current* state, not every file ever added.
        fs::write(
                log_dir.join("00000000000000000001.json"),
                "{\"remove\":{\"path\":\"region=eu/part-0.parquet\"}}\n\
                 {\"add\":{\"path\":\"region=eu/part-1.parquet\",\"partitionValues\":{\"region\":\"eu\"}}}\n",
            )
            .unwrap();

        let state = resolve_delta_log(&dir).unwrap();
        fs::remove_dir_all(&dir).ok();

        let names: Vec<&str> = state.schema.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["id", "region"]);
        let live: Vec<&str> = state.live_files.keys().map(String::as_str).collect();
        assert_eq!(
            live,
            vec!["region=eu/part-1.parquet", "region=us/part-0.parquet"]
        );
    }

    #[test]
    fn resolve_delta_log_errors_clearly_when_no_metadata_action_exists() {
        let dir = std::env::temp_dir().join(format!(
            "sniff-rs-delta-log-no-metadata-test-{}",
            std::process::id()
        ));
        let log_dir = dir.join("_delta_log");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(
            log_dir.join("00000000000000000000.json"),
            "{\"commitInfo\":{\"operation\":\"WRITE\"}}\n",
        )
        .unwrap();
        let result = resolve_delta_log(&dir);
        fs::remove_dir_all(&dir).ok();
        let err = result.err().expect("expected an error").to_string();
        assert!(err.contains("no metaData action found"));
    }
}
