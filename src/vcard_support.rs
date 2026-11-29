
use super::vobject_support::{UnfoldingLines, insert_pooling, parse_property_line, unescape_value};
use super::*;

/// Streams the file a line at a time via `UnfoldingLines`, folding
/// each completed card straight into the incremental profiler the
/// instant its own `END:VCARD` is found - peak memory is one
/// in-progress card's own accumulated properties plus the
/// accumulator tree, never the whole address book (a real exported
/// contacts database can hold many thousands of cards). `--nrows`
/// stops reading the file entirely once enough cards have been kept,
/// the same real-I/O-bounding early stop this project's other
/// streaming readers already give it.
pub(crate) fn columns_from_vcard(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let lines = UnfoldingLines::new(reader);
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    let mut seen = 0usize;
    let mut current: Option<json_support::Map> = None;

    for line in lines {
        let line = line?;
        if line.eq_ignore_ascii_case("BEGIN:VCARD") {
            if current.is_some() {
                bail!("{path:?}: a new BEGIN:VCARD started before the previous one's END:VCARD");
            }
            current = Some(json_support::Map::new());
            continue;
        }
        if line.eq_ignore_ascii_case("END:VCARD") {
            let map = current
                .take()
                .with_context(|| format!("{path:?}: END:VCARD with no matching BEGIN:VCARD"))?;
            if nrows.is_none_or(|n| seen < n) {
                profiler.push(&JsonValue::from(map));
            }
            seen += 1;
            if nrows.is_some_and(|n| seen >= n) {
                break;
            }
            continue;
        }
        let Some(map) = current.as_mut() else {
            continue; // content outside any BEGIN/END block is ignored
        };
        let prop = parse_property_line(&line)
            .with_context(|| format!("{path:?}: malformed vCard property line"))?;
        // BEGIN/VERSION/END are structural, not real contact data -
        // VERSION in particular is the same "1" constant on every
        // card in a file, never worth surfacing as a column.
        if prop.name == "VERSION" {
            continue;
        }
        insert_pooling(map, prop.name, JsonValue::from(unescape_value(&prop.value)));
    }
    if current.is_some() {
        bail!("{path:?}: unterminated VCARD block (missing END:VCARD)");
    }
    Ok(profiler.finish())
}

/// The vCard row-source for `render_sql_inline_flat` (Phase 24, the
/// thirteenth format in the recursively-nested, JSON-bridge tier,
/// and the first of this tier's own three formats needing a genuine
/// new decode - not a mechanical port of an existing profiling
/// scanner - since vCard's repeated-property pooling has no prior
/// analogue in this tier). A mechanical mirror of `columns_from_
/// vcard`'s own per-card accumulation loop just above: each `BEGIN:
/// VCARD`...`END:VCARD` block folds its properties into a plain
/// `json_support::Map` via the *exact* same `vobject_support::
/// insert_pooling` a repeated property already pools through for
/// profiling, so the resulting `JsonValue::Object` is byte-for-byte
/// the same shape `json_emit_row_for_sql`/`json_inline_blocking_
/// column` already know how to handle - a card is always in records
/// mode (there's no top-level-scalar/top-level-array shape for vCard
/// at all), so zero changes were needed to any of the three shared
/// JSON-bridge functions to support this format, the same "reuse
/// unchanged" pattern every prior format in this tier already
/// established, just reached here via a genuinely different pooling
/// mechanism instead of a JSON array literal. `sink.done` reproduces
/// `columns_from_vcard`'s own real-I/O-bounding early stop.
/// The people of an address book: one person per card, named by `FN`
/// (else `N`), with every `EMAIL` the card has and its `ORG`.
pub(crate) fn people(path: &Path) -> Result<Vec<super::people_facts::PersonRef>> {
    use super::people_facts::{PeopleAcc, name_from_n};
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut acc = PeopleAcc::default();
    let mut card: Option<Vec<(String, String)>> = None;
    let mut group = 0u32;
    for line in UnfoldingLines::new(reader) {
        let line = line?;
        if line.eq_ignore_ascii_case("BEGIN:VCARD") {
            card = Some(Vec::new());
        } else if line.eq_ignore_ascii_case("END:VCARD") {
            let Some(props) = card.take() else { continue };
            group += 1;
            let get = |n: &str| props.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
            let name = get("FN")
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .or_else(|| get("N").and_then(name_from_n));
            let org = get("ORG")
                .and_then(|o| o.split(';').next())
                .map(str::trim)
                .filter(|o| !o.is_empty());
            let emails: Vec<String> = props
                .iter()
                .filter(|(k, _)| k == "EMAIL")
                .map(|(_, v)| {
                    let v = v.trim();
                    let v = v
                        .get(..7)
                        .filter(|p| p.eq_ignore_ascii_case("mailto:"))
                        .map_or(v, |_| &v[7..]);
                    v.to_lowercase()
                })
                .filter(|e| e.contains('@') && !e.contains(char::is_whitespace))
                .collect::<std::collections::BTreeSet<String>>()
                .into_iter()
                .collect();
            if emails.is_empty() {
                acc.add(group, None, name.as_deref(), "card", org);
            }
            for e in &emails {
                acc.add(group, Some(e), name.as_deref(), "card", org);
            }
        } else if let Some(props) = card.as_mut() {
            let prop = parse_property_line(&line)?;
            // Grouped properties (`item1.EMAIL`) are the property.
            let name = prop
                .name
                .rsplit('.')
                .next()
                .unwrap_or(&prop.name)
                .to_string();
            if matches!(name.as_str(), "FN" | "N" | "EMAIL" | "ORG") {
                props.push((name, unescape_value(&prop.value)));
            }
        }
    }
    Ok(acc.finish())
}

pub(crate) fn stream_vcard_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let lines = UnfoldingLines::new(reader);
    let mut current: Option<json_support::Map> = None;

    for line in lines {
        if sink.done {
            break;
        }
        let line = line?;
        if line.eq_ignore_ascii_case("BEGIN:VCARD") {
            if current.is_some() {
                bail!("{path:?}: a new BEGIN:VCARD started before the previous one's END:VCARD");
            }
            current = Some(json_support::Map::new());
            continue;
        }
        if line.eq_ignore_ascii_case("END:VCARD") {
            let map = current
                .take()
                .with_context(|| format!("{path:?}: END:VCARD with no matching BEGIN:VCARD"))?;
            json_emit_row_for_sql(&JsonValue::from(map), columns, records_mode, sink)?;
            continue;
        }
        let Some(map) = current.as_mut() else {
            continue;
        };
        let prop = parse_property_line(&line)
            .with_context(|| format!("{path:?}: malformed vCard property line"))?;
        if prop.name == "VERSION" {
            continue;
        }
        insert_pooling(map, prop.name, JsonValue::from(unescape_value(&prop.value)));
    }
    if current.is_some() && !sink.done {
        bail!("{path:?}: unterminated VCARD block (missing END:VCARD)");
    }
    Ok(())
}
