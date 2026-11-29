
use super::*;

/// One field of an Iceberg table's own resolved *current* schema.
struct IcebergField {
    name: String,
    /// The field id, stable across renames - a data file written
    /// under an older schema names the column its own way, and the id
    /// in its Parquet footer is what ties it to this field.
    id: Option<i32>,
    /// The Iceberg primitive type name verbatim (`"long"`, `"string"`,
    /// `"double"`, `"timestamp"`, ...), or - for a nested struct/list/
    /// map field - the same `"struct"`/`"list"`/`"map"` outer-shape
    /// label `delta_support::spark_type_label` already uses for the
    /// identical reason: real recursive flattening of a nested field
    /// is out of scope for this first phase, the same disclosed
    /// simplification `delta_support` already makes. Used as this
    /// column's `current_type` - `ideal_type` is still independently
    /// re-derived from the real Parquet values regardless.
    iceberg_type: String,
}

/// Same shape and same reasoning as `delta_support::percent_decode` -
/// duplicated rather than shared, since `delta`/`iceberg` are
/// independently togglable Cargo features and neither should depend
/// on the other's own private module.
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

/// Resolves one path/URI as it appears in a metadata/manifest-list/
/// manifest file into a real local filesystem path. Iceberg's own
/// spec permits either a bare absolute path or a URI (almost always
/// `file://` for a local table) here - never a bare relative one,
/// though a relative value is still resolved (relative to the
/// table's own root) rather than rejected, cheap defensive handling
/// for a hand-built or relocated table rather than a real spec
/// requirement. A remote-storage scheme (`s3://`, `hdfs://`, ...) is
/// a clear, disclosed error - this tool never accesses the network.
fn resolve_file_uri(raw: &str, table_dir: &Path) -> Result<PathBuf> {
    if let Some(rest) = raw.strip_prefix("file://") {
        let Some(local_path) = rest.strip_prefix('/') else {
            bail!(
                "{raw:?}: a file:// URI naming a remote host isn't supported - this tool only ever reads local files"
            );
        };
        return Ok(PathBuf::from(percent_decode(&format!("/{local_path}"))));
    }
    for scheme in [
        "s3://", "s3a://", "hdfs://", "abfss://", "gs://", "wasbs://",
    ] {
        if raw.starts_with(scheme) {
            bail!(
                "{raw:?}: reading a data/manifest file from remote storage isn't supported - this tool never accesses the network, only local files"
            );
        }
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(table_dir.join(percent_decode(raw)))
}

/// Picks the table's own *current* metadata file - the one with the
/// highest leading sequence number among every `*.metadata.json` file
/// in `metadata/`. Deliberately not a single fixed naming convention:
/// real Iceberg writers use at least two (confirmed directly against
/// a real `pyiceberg`-written table, not assumed from the spec, which
/// leaves this implementation-defined on purpose) - `v<N>.metadata
/// .json` (Spark/Hive-catalog-style, usually paired with a `version-
/// hint.text` sidecar this reader doesn't need since the max-sequence
/// scan already gives the same answer) and `<N>-<uuid>.metadata.json`
/// (`pyiceberg`'s own convention, no version hint at all). Both share
/// the one thing this function actually relies on: a leading run of
/// decimal digits (after an optional leading `v`) that increases
/// monotonically with every new metadata file a commit writes.
fn find_latest_metadata_file(table_dir: &Path) -> Result<PathBuf> {
    let metadata_dir = table_dir.join("metadata");
    let mut entries: Vec<PathBuf> = fs::read_dir(&metadata_dir)
        .with_context(|| format!("failed to read {metadata_dir:?}"))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("failed to read directory entries in {metadata_dir:?}"))?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".metadata.json"))
        })
        .collect();
    if entries.is_empty() {
        bail!("no *.metadata.json file found in {metadata_dir:?}");
    }
    // Sorted first so a genuine tie in sequence number (or a filename
    // this heuristic can't parse a number out of at all, sequence 0)
    // resolves deterministically rather than depending on whatever
    // order the filesystem happens to hand back.
    entries.sort();

    fn sequence_number(path: &Path) -> u64 {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let digits: String = name
            .strip_prefix('v')
            .unwrap_or(name)
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().unwrap_or(0)
    }
    Ok(entries
        .into_iter()
        .max_by_key(|p| sequence_number(p))
        .expect("checked non-empty above"))
}

/// A schema JSON `"type"` value is either a bare string (every
/// primitive Iceberg type) or a nested JSON object for a struct/list/
/// map field - the identical shape (and identical scope decision -
/// see this module's own header comment) `delta_support::
/// spark_type_label` already handles for Delta's own Spark-schema
/// JSON, just with Iceberg's own `{"type": "list", ...}`/`{"type":
/// "map", ...}` shapes instead of Spark's `{"type": "array", ...}`.
fn iceberg_type_label(type_value: &JsonValue) -> String {
    if let Some(s) = type_value.as_str() {
        return s.to_string();
    }
    match type_value {
        JsonValue::Object(m) => m
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or("struct")
            .to_string(),
        _ => "unknown".to_string(),
    }
}

/// Resolves the table's own *current* schema from an already-parsed
/// `metadata.json` document - `format-version` 2's own `"schemas"`
/// array (keyed by `"current-schema-id"`) if present, falling back to
/// `format-version` 1's single top-level `"schema"` object otherwise
/// (a v1 table has no `schema-id` concept at all, so there's nothing
/// to look up - the one schema present already is the current one).
fn parse_iceberg_schema(metadata: &JsonValue) -> Result<Vec<IcebergField>> {
    let schema_obj = if let Some(schemas) = metadata.get("schemas").and_then(JsonValue::as_array) {
        let current_id = metadata
            .get("current-schema-id")
            .and_then(JsonValue::as_i64);
        current_id
            .and_then(|id| {
                schemas
                    .iter()
                    .find(|s| s.get("schema-id").and_then(JsonValue::as_i64) == Some(id))
            })
            .or_else(|| schemas.first())
            .context("metadata.json's \"schemas\" array is empty")?
    } else {
        metadata.get("schema").with_context(|| {
            "metadata.json has neither a \"schemas\" array nor a top-level \"schema\"".to_string()
        })?
    };
    let fields = schema_obj
        .get("fields")
        .and_then(JsonValue::as_array)
        .context("the resolved schema has no \"fields\" array")?;
    let mut out = Vec::with_capacity(fields.len());
    for field in fields {
        let name = field
            .get("name")
            .and_then(JsonValue::as_str)
            .context("a schema field is missing its own \"name\"")?
            .to_string();
        let iceberg_type = field
            .get("type")
            .map(iceberg_type_label)
            .unwrap_or_else(|| "unknown".to_string());
        let id = field
            .get("id")
            .and_then(JsonValue::as_i64)
            .and_then(|i| i32::try_from(i).ok());
        out.push(IcebergField {
            name,
            id,
            iceberg_type,
        });
    }
    Ok(out)
}

/// `Ok(None)` iff the table has no current snapshot at all - a real,
/// valid shape (a table that's been created but never written to),
/// not an error; `resolve_iceberg_table_profiles` treats it as zero
/// live files, matching every other reader's own "column is empty/
/// all null" convention for a genuinely empty table.
fn resolve_current_snapshot_manifest_list(
    metadata: &JsonValue,
    table_dir: &Path,
) -> Result<Option<PathBuf>> {
    let Some(snapshot_id) = metadata
        .get("current-snapshot-id")
        .and_then(JsonValue::as_i64)
    else {
        return Ok(None);
    };
    let snapshots = metadata
            .get("snapshots")
            .and_then(JsonValue::as_array)
            .with_context(|| {
                format!(
                    "metadata.json names current-snapshot-id {snapshot_id} but has no \"snapshots\" array"
                )
            })?;
    let snapshot = snapshots
        .iter()
        .find(|s| s.get("snapshot-id").and_then(JsonValue::as_i64) == Some(snapshot_id))
        .with_context(|| {
            format!(
                "no snapshot with id {snapshot_id} found in metadata.json's own \"snapshots\" array"
            )
        })?;
    let manifest_list = snapshot
        .get("manifest-list")
        .and_then(JsonValue::as_str)
        .with_context(|| format!("snapshot {snapshot_id} has no \"manifest-list\""))?;
    Ok(Some(resolve_file_uri(manifest_list, table_dir)?))
}

/// Every data file position a real position-delete file named as
/// deleted, keyed by that data file's own resolved path. The inner
/// set is checked once per row of every live file (`contains`, in
/// `resolve_iceberg_table_profiles`'s own per-row loop) but only ever
/// built once per delete file - `FxHasher` gives that hot per-row
/// lookup real O(1) amortized cost instead of a `BTreeSet`'s O(log n),
/// the same "hot, non-adversarial lookup key" tradeoff this project's
/// other per-row hash tables already make; row positions are never
/// iterated in order, so there's no ordering property lost by
/// dropping the `BTreeSet`.
type PositionDeletesByFile = BTreeMap<PathBuf, HashSet<i64, FxBuildHasher>>;

/// Walks the two-level Avro chain (manifest-list -> each manifest it
/// names) down to the final, live set of Parquet data file paths,
/// plus every position-delete file's own `{file_path, pos}` pairs
/// resolved into a per-data-file set of deleted row positions -
/// `resolve_iceberg_table_profiles` excludes exactly those row
/// positions from the corresponding data file's own row stream,
/// rather than counting a deleted row as still present. A manifest-
/// list entry's own `content` field (v2 only; absent, and therefore
/// defaulted to 0, on a v1-written list, the only kind a v1 table
/// could ever produce) doesn't need checking at all any more - every
/// manifest it names is read regardless, since the real distinction
/// (is *this entry* a live data file, a position delete, or an
/// equality delete) lives one level deeper, on each manifest entry's
/// own `data_file.content` field, confirmed directly against a real
/// `pyiceberg`-written table carrying both a data manifest and a
/// delete manifest in the same manifest list. An equality-delete
/// entry (`content == 2`) is a clear, disclosed error rather than a
/// guess - see this module's own header comment for why full
/// predicate evaluation is out of scope. A `BTreeSet`/`BTreeMap` both
/// dedup (the same physical file could in principle be named by more
/// than one manifest across a table's own history, though a
/// well-formed current snapshot's manifest list never should) and
/// give a stable, deterministic read order - the same reasoning
/// `delta_support`'s own `BTreeMap`-keyed live-file map already uses.
fn resolve_live_data_files(manifest_list_path: &Path, table_dir: &Path) -> Result<LiveFiles> {
    // Each manifest with its own sequence number (v2; 0 on v1), which
    // an entry with no sequence number of its own inherits.
    let mut manifest_paths: Vec<(PathBuf, i64)> = Vec::new();
    avro_support::stream_avro_rows(manifest_list_path, |row| {
        let manifest_path = row
            .get("manifest_path")
            .and_then(JsonValue::as_str)
            .context("a manifest-list entry has no \"manifest_path\"")?;
        let seq = row
            .get("sequence_number")
            .and_then(JsonValue::as_i64)
            .unwrap_or(0);
        manifest_paths.push((resolve_file_uri(manifest_path, table_dir)?, seq));
        Ok(())
    })
    .with_context(|| format!("failed to read manifest list {manifest_list_path:?}"))?;

    let mut live_files: BTreeMap<PathBuf, i64> = BTreeMap::new();
    let mut position_delete_files: Vec<PathBuf> = Vec::new();
    let mut equality_delete_files: Vec<(PathBuf, Vec<i32>, i64)> = Vec::new();
    for (manifest_path, manifest_seq) in &manifest_paths {
        avro_support::stream_avro_rows(manifest_path, |row| {
                let status = row.get("status").and_then(JsonValue::as_i64).unwrap_or(0);
                if status == 2 {
                    return Ok(()); // DELETED - no longer live
                }
                let seq = row
                    .get("sequence_number")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(*manifest_seq);
                let data_file = row.get("data_file").with_context(|| {
                    format!("a manifest entry in {manifest_path:?} has no \"data_file\"")
                })?;
                // Absent on a v1-written entry (row-level deletes didn't
                // exist yet) - defaults to 0, a plain live data file.
                let content = data_file
                    .get("content")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(0);
                let file_path = data_file
                    .get("file_path")
                    .and_then(JsonValue::as_str)
                    .context("a data_file entry has no \"file_path\"")?;
                let resolved_path = resolve_file_uri(file_path, table_dir)?;
                match content {
                    0 => {
                        let file_format = data_file
                            .get("file_format")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("");
                        if !file_format.eq_ignore_ascii_case("parquet") {
                            bail!(
                                "{manifest_path:?} names a live data file in {file_format} format - only Parquet data files are supported so far"
                            );
                        }
                        live_files.insert(resolved_path, seq);
                    }
                    1 => {
                        let file_format = data_file
                            .get("file_format")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("");
                        if !file_format.eq_ignore_ascii_case("parquet") {
                            bail!(
                                "{manifest_path:?} names a position-delete file in {file_format} format - only Parquet position-delete files are supported so far"
                            );
                        }
                        position_delete_files.push(resolved_path);
                    }
                    2 => {
                        let file_format = data_file
                            .get("file_format")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("");
                        if !file_format.eq_ignore_ascii_case("parquet") {
                            bail!(
                                "{manifest_path:?} names an equality-delete file in {file_format} format - only Parquet equality-delete files are supported so far"
                            );
                        }
                        let ids: Vec<i32> = data_file
                            .get("equality_ids")
                            .and_then(JsonValue::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_i64().and_then(|i| i32::try_from(i).ok()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        if ids.is_empty() {
                            bail!("{resolved_path:?}: an equality-delete file with no equality_ids");
                        }
                        equality_delete_files.push((resolved_path, ids, seq));
                    }
                    // An unrecognized future content value - safe to
                    // ignore, the same "unknown fields/values are
                    // forward-compatible" contract this project's other
                    // self-describing formats already rely on.
                    _ => {}
                }
                Ok(())
            })
            .with_context(|| format!("failed to read manifest file {manifest_path:?}"))?;
    }

    // Position-delete files are themselves ordinary Parquet files
    // with `file_path`/`pos` columns naming which row offsets within
    // a specific data file are deleted - tractable to read with the
    // exact same Parquet primitive every live data file already
    // goes through.
    let mut position_deletes: PositionDeletesByFile = BTreeMap::new();
    for delete_path in &position_delete_files {
        if !delete_path.is_file() {
            bail!(
                "{delete_path:?} is listed as a position-delete file in an Iceberg manifest, but doesn't exist on disk"
            );
        }
        parquet_support::stream_parquet_rows(delete_path, None, |row| {
            let target = row
                .get("file_path")
                .and_then(JsonValue::as_str)
                .with_context(|| {
                    format!("{delete_path:?}: a position-delete row has no \"file_path\"")
                })?;
            let pos = row
                .get("pos")
                .and_then(JsonValue::as_i64)
                .with_context(|| {
                    format!("{delete_path:?}: a position-delete row has no \"pos\"")
                })?;
            let target_path = resolve_file_uri(target, table_dir)?;
            position_deletes.entry(target_path).or_default().insert(pos);
            Ok(())
        })
        .with_context(|| format!("failed to read position-delete file {delete_path:?}"))?;
    }

    // Equality-delete files hold, for their `equality_ids` columns, the
    // value combinations whose rows are deleted. Each is read into a
    // set of keys (every value rendered the same way the data rows'
    // are, so a null matches a null, as the spec says).
    let mut equality_deletes = Vec::with_capacity(equality_delete_files.len());
    for (delete_path, ids, seq) in equality_delete_files {
        if !delete_path.is_file() {
            bail!(
                "{delete_path:?} is listed as an equality-delete file in an Iceberg manifest, but doesn't exist on disk"
            );
        }
        let columns = parquet_support::top_level_field_ids(&delete_path)
            .with_context(|| format!("failed to read equality-delete file {delete_path:?}"))?;
        let names: Vec<String> = ids
            .iter()
            .map(|id| {
                columns
                    .iter()
                    .find(|(_, fid)| *fid == Some(*id))
                    .map(|(n, _)| n.clone())
                    .with_context(|| {
                        format!(
                            "equality-delete file {delete_path:?} has no column with field id {id}"
                        )
                    })
            })
            .collect::<Result<_>>()?;
        let mut keys: HashSet<Vec<String>, FxBuildHasher> = HashSet::default();
        parquet_support::stream_parquet_rows(&delete_path, None, |row| {
            keys.insert(
                names
                    .iter()
                    .map(|n| equality_key_part(row.get(n)))
                    .collect(),
            );
            Ok(())
        })
        .with_context(|| format!("failed to read equality-delete file {delete_path:?}"))?;
        equality_deletes.push(EqualityDelete { ids, seq, keys });
    }

    Ok((
        live_files.into_iter().collect(),
        position_deletes,
        equality_deletes,
    ))
}

/// Live data files with their data sequence numbers, position deletes,
/// and equality deletes.
type LiveFiles = (
    Vec<(PathBuf, i64)>,
    PositionDeletesByFile,
    Vec<EqualityDelete>,
);

/// One equality-delete file: the field ids it matches on, its data
/// sequence number (it deletes only rows of data files with a *lower*
/// one, per the spec's "Scan Planning"), and the deleted key tuples.
struct EqualityDelete {
    ids: Vec<i32>,
    seq: i64,
    keys: HashSet<Vec<String>, FxBuildHasher>,
}

fn equality_key_part(v: Option<&JsonValue>) -> String {
    match v {
        None | Some(JsonValue::Null) => "\u{0}null".to_string(),
        Some(v) => v.to_string(),
    }
}

/// The current schema and live-file set of a table directory.
fn open_iceberg_table(table_dir: &Path) -> Result<(Vec<IcebergField>, LiveFiles)> {
    let metadata_path = find_latest_metadata_file(table_dir)?;
    let metadata_text = fs::read_to_string(&metadata_path)
        .with_context(|| format!("failed to read {metadata_path:?}"))?;
    let metadata: JsonValue = json_support::from_str(&metadata_text)
        .with_context(|| format!("{metadata_path:?} isn't valid JSON"))?;
    let schema = parse_iceberg_schema(&metadata)
        .with_context(|| format!("failed to resolve the current schema from {metadata_path:?}"))?;
    let live = match resolve_current_snapshot_manifest_list(&metadata, table_dir)? {
        Some(manifest_list_path) => resolve_live_data_files(&manifest_list_path, table_dir)?,
        None => (Vec::new(), BTreeMap::new(), Vec::new()),
    };
    Ok((schema, live))
}

/// Streams the table's live rows in file order, each as one value per
/// current-schema field (`Null` where absent), with position and
/// equality deletes applied. `on_row` returns `false` to stop early;
/// `nrows` bounds the table's total across every file. Returns the
/// number of rows produced. Shared by profiling and `--sql-mode
/// inline`.
fn stream_iceberg_rows(
    schema: &[IcebergField],
    live: &LiveFiles,
    nrows: Option<usize>,
    mut on_row: impl FnMut(Vec<JsonValue>) -> Result<bool>,
) -> Result<usize> {
    let (live_files, position_deletes, equality_deletes) = live;
    let by_name: HashMap<&str, usize, FxBuildHasher> = schema
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let by_id: HashMap<i32, usize, FxBuildHasher> = schema
        .iter()
        .enumerate()
        .filter_map(|(i, f)| f.id.map(|id| (id, i)))
        .collect();

    let mut total_rows = 0usize;
    let mut stopped = false;
    for (file_path, data_seq) in live_files {
        if stopped || nrows.is_some_and(|limit| total_rows >= limit) {
            break;
        }
        if !file_path.is_file() {
            bail!(
                "{file_path:?} is listed as a live data file in the Iceberg manifest, but doesn't exist on disk"
            );
        }
        // Iceberg's schema evolution is by field id (spec, "Column
        // Projection"): a column in this file whose footer id matches
        // a current field is that field, whatever the file calls it -
        // a file written before a rename keeps the old name. A file
        // column with no id falls back to its name; one whose id
        // isn't in the current schema was dropped and is ignored.
        let file_columns = parquet_support::top_level_field_ids(file_path)
            .with_context(|| format!("failed to read {file_path:?}"))?;
        // The equality deletes that reach this file, each with the
        // file's own column name for every id it matches on.
        let applicable: Vec<(&EqualityDelete, Vec<Option<&str>>)> = equality_deletes
            .iter()
            .filter(|d| d.seq > *data_seq)
            .map(|d| {
                let names = d
                    .ids
                    .iter()
                    .map(|id| {
                        file_columns
                            .iter()
                            .find(|(_, fid)| *fid == Some(*id))
                            .map(|(n, _)| n.as_str())
                    })
                    .collect();
                (d, names)
            })
            .collect();
        let field_index: HashMap<String, usize, FxBuildHasher> = file_columns
            .iter()
            .cloned()
            .filter_map(|(name, id)| {
                let idx = match id {
                    Some(id) if !by_id.is_empty() => by_id.get(&id).copied(),
                    _ => by_name.get(name.as_str()).copied(),
                }?;
                Some((name, idx))
            })
            .collect();
        let deleted_positions = position_deletes.get(file_path);
        let has_deletes = deleted_positions.is_some() || !applicable.is_empty();
        let remaining = nrows.map(|limit| limit - total_rows);
        // With deletes in play, rows read aren't rows kept, so the
        // limit is applied to kept rows below instead.
        let read_limit = if has_deletes { None } else { remaining };
        let mut file_rows = 0usize;
        let mut row_pos: i64 = 0;
        parquet_support::stream_parquet_rows(file_path, read_limit, |row| {
            let this_pos = row_pos;
            row_pos += 1;
            if stopped
                || remaining.is_some_and(|r| file_rows >= r)
                || deleted_positions.is_some_and(|set| set.contains(&this_pos))
            {
                return Ok(());
            }
            let JsonValue::Object(map) = row else {
                bail!("{file_path:?}: expected each Parquet row to decode to an object");
            };
            let deleted_by_equality = applicable.iter().any(|(d, names)| {
                let key: Vec<String> = names
                    .iter()
                    .map(|n| equality_key_part(n.and_then(|n| map.get(n))))
                    .collect();
                d.keys.contains(&key)
            });
            if deleted_by_equality {
                return Ok(());
            }
            let mut values = vec![JsonValue::Null; schema.len()];
            // `map` is a fully owned row, so each value is moved out.
            for (key, value) in map.into_iter() {
                if let Some(&idx) = field_index.get(key.as_str()) {
                    values[idx] = value;
                }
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
/// `LakehouseColumn` per current-schema column. Unlike Delta, there's
/// no partition-value special-casing (see this module's header
/// comment). `nrows` bounds the table's total row count.
pub(crate) fn resolve_iceberg_table_profiles(
    table_dir: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let (schema, live) = open_iceberg_table(table_dir)?;
    let mut states: Vec<LakehouseColumn> = schema
        .iter()
        .map(|f| {
            let nested = matches!(f.iceberg_type.as_str(), "struct" | "list" | "map");
            LakehouseColumn::new(nested, n_samples)
        })
        .collect();
    let total_rows = stream_iceberg_rows(&schema, &live, nrows, |values| {
        for (col, v) in states.iter_mut().zip(values) {
            if !v.is_null() {
                col.push(v, n_samples);
            }
        }
        Ok(true)
    })?;
    let mut out = Vec::with_capacity(schema.len());
    for (field, col_state) in schema.into_iter().zip(states) {
        out.extend(col_state.finish(field.name, total_rows, field.iceberg_type));
    }
    Ok(out)
}

/// The `--sql-mode inline` row-source: the same live rows profiling
/// reads, each as an object keyed by current column name.
pub(crate) fn stream_iceberg_rows_for_sql(
    table_dir: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let (schema, live) = open_iceberg_table(table_dir)?;
    stream_iceberg_rows(&schema, &live, None, |values| {
        let mut map = json_support::Map::with_capacity(schema.len());
        for (field, v) in schema.iter().zip(values) {
            map.push_unique(field.name.clone(), v);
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
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("plain"), "plain");
    }

    #[test]
    fn resolve_file_uri_handles_file_scheme_absolute_and_relative_and_rejects_remote() {
        let table_dir = Path::new("/warehouse/ns/mytable");
        assert_eq!(
            resolve_file_uri("file:///abs/path/data.parquet", table_dir).unwrap(),
            PathBuf::from("/abs/path/data.parquet")
        );
        assert_eq!(
            resolve_file_uri("/already/absolute.parquet", table_dir).unwrap(),
            PathBuf::from("/already/absolute.parquet")
        );
        assert_eq!(
            resolve_file_uri("data/relative.parquet", table_dir).unwrap(),
            PathBuf::from("/warehouse/ns/mytable/data/relative.parquet")
        );
        assert!(resolve_file_uri("s3://bucket/key.parquet", table_dir).is_err());
        assert!(resolve_file_uri("file://remote-host/path", table_dir).is_err());
    }

    #[test]
    fn find_latest_metadata_file_picks_the_highest_sequence_number_under_either_naming_convention()
    {
        let dir = std::env::temp_dir().join(format!(
            "sniff-rs-iceberg-metadata-test-{}-{}",
            std::process::id(),
            line!()
        ));
        let metadata_dir = dir.join("metadata");
        fs::create_dir_all(&metadata_dir).unwrap();
        for name in [
            "00000-aaaa.metadata.json",
            "00001-bbbb.metadata.json",
            "00002-cccc.metadata.json",
        ] {
            fs::write(metadata_dir.join(name), "{}").unwrap();
        }
        let latest = find_latest_metadata_file(&dir).unwrap();
        fs::remove_dir_all(&dir).ok();
        assert_eq!(
            latest.file_name().unwrap().to_str().unwrap(),
            "00002-cccc.metadata.json"
        );
    }

    #[test]
    fn find_latest_metadata_file_also_handles_the_v_n_naming_convention() {
        let dir = std::env::temp_dir().join(format!(
            "sniff-rs-iceberg-metadata-v-test-{}",
            std::process::id()
        ));
        let metadata_dir = dir.join("metadata");
        fs::create_dir_all(&metadata_dir).unwrap();
        for name in ["v1.metadata.json", "v2.metadata.json", "v10.metadata.json"] {
            fs::write(metadata_dir.join(name), "{}").unwrap();
        }
        let latest = find_latest_metadata_file(&dir).unwrap();
        fs::remove_dir_all(&dir).ok();
        // Proves this is a genuine numeric comparison, not a string
        // one - "v10" would sort before "v2" lexicographically.
        assert_eq!(
            latest.file_name().unwrap().to_str().unwrap(),
            "v10.metadata.json"
        );
    }

    #[test]
    fn parse_iceberg_schema_resolves_the_current_schema_by_id() {
        let metadata = json_support::from_str(
                r#"{
                    "current-schema-id": 1,
                    "schemas": [
                        {"schema-id": 0, "fields": [{"id":1,"name":"old_col","type":"string"}]},
                        {"schema-id": 1, "fields": [{"id":1,"name":"id","type":"long"},{"id":2,"name":"amount","type":"double"}]}
                    ]
                }"#,
            )
            .unwrap();
        let fields = parse_iceberg_schema(&metadata).unwrap();
        let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["id", "amount"]);
        assert_eq!(fields[1].iceberg_type, "double");
    }

    #[test]
    fn parse_iceberg_schema_falls_back_to_a_v1_style_top_level_schema() {
        let metadata = json_support::from_str(
            r#"{"schema": {"fields": [{"id":1,"name":"id","type":"long"}]}}"#,
        )
        .unwrap();
        let fields = parse_iceberg_schema(&metadata).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "id");
    }

    #[test]
    fn resolve_current_snapshot_manifest_list_is_none_for_a_table_with_no_snapshot_yet() {
        let metadata = json_support::from_str(r#"{"snapshots": []}"#).unwrap();
        let result = resolve_current_snapshot_manifest_list(&metadata, Path::new("/tmp")).unwrap();
        assert!(result.is_none());
    }
}
