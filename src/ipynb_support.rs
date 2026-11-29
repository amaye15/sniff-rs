
use super::*;

/// Streams top-level `cells` straight off a `BufReader` via
/// `json_support::stream_nested_array` - peak memory is the bounded
/// read window plus one cell's own span/tree/accumulator, never the
/// whole notebook (a real Colab notebook with thousands of outputs
/// can be tens of megabytes of mostly base64-encoded images). Each
/// object element folds into a shared `JsonRecordStreamProfiler`;
/// anything else (a stray string/number/null element) is a hard,
/// disclosed error naming the index, not a silent skip - a `cells`
/// array holding non-objects is malformed nbformat, not a shape with
/// a meaningful fallback the way top-level scalar JSON arrays have
/// their own `value`-column convention elsewhere in this project.
pub(crate) fn columns_from_ipynb(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    let mut seen = 0usize;
    // A malformed element can't use `?` directly inside the callback
    // (its return type is `ParseError`, not this crate's `Error`), so
    // the precise shape error is captured here and re-raised once the
    // scan finishes - surfacing `cells[0] is a ...` rather than
    // mislabeling valid JSON as unparseable. Same sidecar pattern the
    // SQL row-sources already use for the identical reason.
    let mut first_err: Option<Error> = None;
    let stream_result = json_support::stream_nested_array(reader, &["cells"], |v| match v {
        JsonValue::Object(_) => {
            if nrows.is_none_or(|n| seen < n) {
                profiler.push(&v);
            }
            seen += 1;
            Ok(())
        }
        other => {
            if first_err.is_none() {
                first_err = Some(anyhow!(
                    "cells[{seen}] is a {other:?}, not an object - not a well-formed notebook cell"
                ));
            }
            Err(json_support::ParseError::custom("not an object"))
        }
    });
    // The shape error takes precedence over the scan's own abort: the
    // file *is* valid JSON, it just isn't a notebook.
    if let Some(e) = first_err {
        return Err(e);
    }
    let found = stream_result
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    if !found {
        bail!(
            "{path:?} doesn't look like a Jupyter notebook - expected a top-level \
                 `cells` array (nbformat v4)"
        );
    }
    Ok(profiler.finish())
}

/// The notebook row-source for `--sql-mode inline`: one record per
/// `cells` element, streamed the same way `columns_from_ipynb` reads
/// them.
pub(crate) fn stream_ipynb_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut first_err: Option<Error> = None;
    json_support::stream_nested_array(reader, &["cells"], |v| {
        if first_err.is_none()
            && let Err(e) = json_emit_row_for_sql(&v, columns, records_mode, sink)
        {
            first_err = Some(e);
        }
        Ok(())
    })
    .map_err(|e| anyhow!("{e}"))
    .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    if let Some(e) = first_err {
        return Err(e);
    }
    Ok(())
}
