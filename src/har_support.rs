
use super::*;

/// Streams `log.entries` straight off a `BufReader` via `json_
/// support::stream_nested_array` - peak memory is the bounded read
/// window plus one entry's own span/tree/accumulator, never the
/// whole capture (a real HAR file from a long browser session can
/// easily hold thousands of entries, each carrying full request/
/// response headers and bodies).
pub(crate) fn columns_from_har(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    let mut seen = 0usize;
    let found = json_support::stream_nested_array(reader, &["log", "entries"], |v| match v {
        JsonValue::Object(_) => {
            if nrows.is_none_or(|n| seen < n) {
                profiler.push(&v);
            }
            seen += 1;
            Ok(())
        }
        other => Err(json_support::ParseError::custom(format!(
            "log.entries[{seen}] is a {other:?}, not an object - not a well-formed HAR entry"
        ))),
    })
    .map_err(|e| anyhow!("{e}"))
    .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    if !found {
        bail!(
            "{path:?} doesn't look like a HAR file - expected a top-level \
                 `log.entries` array (HAR 1.2 §2.1)"
        );
    }
    Ok(profiler.finish())
}

/// The HAR row-source for `render_sql_inline_flat` (Phase 22, the
/// eleventh format in the recursively-nested, JSON-bridge tier) - a
/// mechanical mirror of `columns_from_har`'s own decode loop just
/// above, folding each entry into `json_emit_row_for_sql` instead of
/// the profiling accumulator. HAR has only the one legal top-level
/// shape (`log.entries`, always an array of objects), so this always
/// runs in records mode - no dual-mode dispatch to consider, unlike
/// most of this tier's other formats. A fallible extraction can't use
/// `?` directly inside a closure whose own return type is a different
/// error type (`json_support::ParseError`, not this crate's `Error`),
/// so the first real error is captured here and re-raised once the
/// scan finishes, the same pattern JSON's own `stream_json_rows_
/// for_sql` already established for `stream_top_level`.
pub(crate) fn stream_har_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut seen = 0usize;
    let mut first_err: Option<Error> = None;
    let found = json_support::stream_nested_array(reader, &["log", "entries"], |v| match v {
        JsonValue::Object(_) => {
            if first_err.is_none()
                && let Err(e) = json_emit_row_for_sql(&v, columns, records_mode, sink)
            {
                first_err = Some(e);
            }
            seen += 1;
            Ok(())
        }
        other => Err(json_support::ParseError::custom(format!(
            "log.entries[{seen}] is a {other:?}, not an object - not a well-formed HAR entry"
        ))),
    })
    .map_err(|e| anyhow!("{e}"))
    .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    if let Some(e) = first_err {
        return Err(e);
    }
    if !found {
        bail!(
            "{path:?} doesn't look like a HAR file - expected a top-level \
                 `log.entries` array (HAR 1.2 §2.1)"
        );
    }
    Ok(())
}
