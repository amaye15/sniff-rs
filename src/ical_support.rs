
use super::vobject_support::{UnfoldingLines, insert_pooling, parse_property_line, unescape_value};
use super::*;

enum Frame {
    Record(json_support::Map),
    Other(String),
}

/// The organizers and attendees of the events and to-dos of a
/// calendar, each counted once per component and role, with the
/// `CN` name when the property gives one.
pub(crate) fn people(path: &Path) -> Result<Vec<super::people_facts::PersonRef>> {
    use super::people_facts::{PeopleAcc, property_param};
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut acc = PeopleAcc::default();
    let mut stack: Vec<String> = Vec::new();
    let mut seen: std::collections::BTreeSet<(String, &'static str)> =
        std::collections::BTreeSet::new();
    for line in UnfoldingLines::new(reader) {
        let line = line?;
        let upper = line.to_ascii_uppercase();
        if let Some(name) = upper.strip_prefix("BEGIN:") {
            stack.push(name.trim().to_string());
            seen.clear();
            continue;
        }
        if upper.starts_with("END:") {
            stack.pop();
            continue;
        }
        if !matches!(stack.last().map(String::as_str), Some("VEVENT" | "VTODO")) {
            continue;
        }
        let prop = parse_property_line(&line)?;
        let role = match prop.name.as_str() {
            "ORGANIZER" => "organizer",
            "ATTENDEE" => "attendee",
            _ => continue,
        };
        let v = prop.value.trim();
        let email = v
            .get(..7)
            .filter(|p| p.eq_ignore_ascii_case("mailto:"))
            .map_or(v, |_| &v[7..])
            .to_lowercase();
        if !email.contains('@') || email.contains(char::is_whitespace) {
            continue;
        }
        if !seen.insert((email.clone(), role)) {
            continue;
        }
        let name = property_param(&line, "CN")
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());
        acc.add(0, Some(&email), name.as_deref(), role, None);
    }
    Ok(acc.finish())
}

/// Streams the file a line at a time via `UnfoldingLines`, folding
/// each completed `VEVENT`/`VTODO` straight into the incremental
/// profiler the instant its own `END:` is found - peak memory is the
/// current component-nesting stack (bounded by real nesting depth,
/// never by file size) plus one in-progress record, never the whole
/// calendar (a real shared calendar export can hold many thousands
/// of events). `--nrows` stops reading the file entirely once enough
/// records have been kept, the same real-I/O-bounding early stop
/// this project's other streaming readers already give it - the
/// enclosing `VCALENDAR`/any other still-open component is
/// necessarily left on the stack at that point (a real file has
/// its own `END:VCALENDAR` still to come), so the usual "is
/// anything left unterminated" check below is skipped specifically
/// when the stop was `--nrows`-driven, the same "a malformed line
/// past the cutoff is never even read" tradeoff CSV/weblog's own
/// early-stop readers already accept.
pub(crate) fn columns_from_ical(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let lines = UnfoldingLines::new(reader);
    let mut stack: Vec<Frame> = Vec::new();
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    let mut seen = 0usize;
    let mut stopped_early = false;

    'lines: for line in lines {
        let line = line?;
        if let Some(name) = line
            .strip_prefix("BEGIN:")
            .or_else(|| line.strip_prefix("begin:"))
        {
            let name = name.to_ascii_uppercase();
            if name == "VEVENT" || name == "VTODO" {
                stack.push(Frame::Record(json_support::Map::new()));
            } else {
                stack.push(Frame::Other(name));
            }
            continue;
        }
        if let Some(name) = line
            .strip_prefix("END:")
            .or_else(|| line.strip_prefix("end:"))
        {
            let name = name.to_ascii_uppercase();
            let frame = stack
                .pop()
                .with_context(|| format!("{path:?}: END:{name} with no matching BEGIN:{name}"))?;
            match frame {
                Frame::Record(map) => {
                    if name != "VEVENT" && name != "VTODO" {
                        bail!("{path:?}: END:{name} doesn't match its own BEGIN (a VEVENT/VTODO)");
                    }
                    if nrows.is_none_or(|n| seen < n) {
                        profiler.push(&JsonValue::from(map));
                    }
                    seen += 1;
                    if nrows.is_some_and(|n| seen >= n) {
                        stopped_early = true;
                        break 'lines;
                    }
                }
                Frame::Other(open_name) => {
                    if open_name != name {
                        bail!(
                            "{path:?}: END:{name} doesn't match the currently open BEGIN:{open_name}"
                        );
                    }
                }
            }
            continue;
        }
        match stack.last_mut() {
            Some(Frame::Record(map)) => {
                let prop = parse_property_line(&line)
                    .with_context(|| format!("{path:?}: malformed iCalendar property line"))?;
                insert_pooling(map, prop.name, JsonValue::from(unescape_value(&prop.value)));
            }
            // A property belonging to VCALENDAR itself, or to a
            // component this reader doesn't turn into its own
            // records (VALARM, VTIMEZONE, ...) - not surfaced, per
            // this module's own documented scope.
            Some(Frame::Other(_)) | None => {}
        }
    }
    if !stopped_early && !stack.is_empty() {
        bail!("{path:?}: unterminated component (missing an END: line)");
    }
    Ok(profiler.finish())
}

/// The iCalendar row-source for `render_sql_inline_flat` (Phase 25,
/// the fourteenth format in the recursively-nested, JSON-bridge
/// tier). A mechanical mirror of `columns_from_ical`'s own component-
/// stack scanning loop just above, with the identical structural
/// guarantee that scanner already provides: a property only ever
/// folds into the innermost `Frame::Record` if a `VEVENT`/`VTODO` is
/// genuinely what's open right now (`stack.last_mut()`) - a nested
/// `VALARM`/`VTIMEZONE`/any other component this reader doesn't turn
/// into its own records pushes a `Frame::Other` instead, so its own
/// properties are silently skipped rather than ever leaking into an
/// enclosing event/todo's row, exactly the same isolation the
/// profiling reader already relies on. Each completed `VEVENT`/
/// `VTODO`'s pooled `json_support::Map` (built via the identical
/// `vobject_support::insert_pooling` vCard's own row-source already
/// uses) is byte-for-byte the same `JsonValue::Object` shape
/// `json_emit_row_for_sql`/`json_inline_blocking_column` already
/// handle - always records mode, the same "zero shared-function
/// changes" result vCard's own Phase 24 already established, since
/// iCalendar shares the identical `vobject_support` pooling
/// mechanism. `sink.done` reproduces `columns_from_ical`'s own
/// real-I/O-bounding early stop, including its own "an enclosing
/// component is still legitimately open at that point" exception to
/// the unterminated-component check.
pub(crate) fn stream_ical_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let lines = UnfoldingLines::new(reader);
    let mut stack: Vec<Frame> = Vec::new();

    'lines: for line in lines {
        if sink.done {
            break;
        }
        let line = line?;
        if let Some(name) = line
            .strip_prefix("BEGIN:")
            .or_else(|| line.strip_prefix("begin:"))
        {
            let name = name.to_ascii_uppercase();
            if name == "VEVENT" || name == "VTODO" {
                stack.push(Frame::Record(json_support::Map::new()));
            } else {
                stack.push(Frame::Other(name));
            }
            continue;
        }
        if let Some(name) = line
            .strip_prefix("END:")
            .or_else(|| line.strip_prefix("end:"))
        {
            let name = name.to_ascii_uppercase();
            let frame = stack
                .pop()
                .with_context(|| format!("{path:?}: END:{name} with no matching BEGIN:{name}"))?;
            match frame {
                Frame::Record(map) => {
                    if name != "VEVENT" && name != "VTODO" {
                        bail!("{path:?}: END:{name} doesn't match its own BEGIN (a VEVENT/VTODO)");
                    }
                    json_emit_row_for_sql(&JsonValue::from(map), columns, records_mode, sink)?;
                    if sink.done {
                        break 'lines;
                    }
                }
                Frame::Other(open_name) => {
                    if open_name != name {
                        bail!(
                            "{path:?}: END:{name} doesn't match the currently open BEGIN:{open_name}"
                        );
                    }
                }
            }
            continue;
        }
        match stack.last_mut() {
            Some(Frame::Record(map)) => {
                let prop = parse_property_line(&line)
                    .with_context(|| format!("{path:?}: malformed iCalendar property line"))?;
                insert_pooling(map, prop.name, JsonValue::from(unescape_value(&prop.value)));
            }
            Some(Frame::Other(_)) | None => {}
        }
    }
    if !sink.done && !stack.is_empty() {
        bail!("{path:?}: unterminated component (missing an END: line)");
    }
    Ok(())
}
