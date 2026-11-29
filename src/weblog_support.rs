
use super::*;

/// Reads a `\S+` token (one or more non-whitespace characters) starting
/// at byte offset `pos`. `char::is_whitespace` matches the Unicode
/// `White_Space` property, the same class the `regex` crate's default
/// (Unicode-mode) `\s`/`\S` use - `str::find` with a `char` predicate
/// always returns a valid UTF-8 char boundary, so this stays safe on
/// multi-byte content (a non-ASCII referer/user-agent value) without
/// needing a byte-level safety precondition the way `is_iban`'s
/// ASCII-only slicing does.
fn read_token(line: &str, pos: usize) -> Option<(&str, usize)> {
    let rest = &line[pos..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    if end == 0 {
        None
    } else {
        Some((&rest[..end], pos + end))
    }
}

fn expect_char(line: &str, pos: usize, c: char) -> Option<usize> {
    if line[pos..].starts_with(c) {
        Some(pos + c.len_utf8())
    } else {
        None
    }
}

/// `\d{3}|-`: exactly three ASCII digits, or a literal dash. A status
/// code with a *fourth* trailing digit isn't silently truncated to
/// three - `\d{3}` only ever consumes exactly three characters here,
/// so a fourth digit is left for the caller's next `expect_char(' ')`
/// to reject, the same way the original regex's own greedy-but-capped
/// `{3}` repetition would fail there instead of backtracking (there's
/// nothing shorter than 3 to backtrack to).
fn read_status_or_dash(line: &str, pos: usize) -> Option<(&str, usize)> {
    if line[pos..].starts_with('-') {
        return Some((&line[pos..pos + 1], pos + 1));
    }
    let bytes = line.as_bytes();
    if pos + 3 <= bytes.len() && bytes[pos..pos + 3].iter().all(u8::is_ascii_digit) {
        Some((&line[pos..pos + 3], pos + 3))
    } else {
        None
    }
}

/// `\d+|-`: one or more ASCII digits (greedy - no cap), or a literal
/// dash.
fn read_digits_or_dash(line: &str, pos: usize) -> Option<(&str, usize)> {
    if line[pos..].starts_with('-') {
        return Some((&line[pos..pos + 1], pos + 1));
    }
    let bytes = line.as_bytes();
    let mut end = pos;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == pos {
        None
    } else {
        Some((&line[pos..end], end))
    }
}

/// Hand-rolled replacement for the fixed Common/Combined Log Format
/// grammar (see docs/history's Dependency footprint section) - a plain
/// left-to-right scan needs no backtracking here since every field is
/// unambiguously delimited (a literal space, bracket, or quote) with
/// no two alternatives that could both match the same input
/// differently. Returns the same numbered fields the old regex's
/// `caps[1]`..`caps[9]` captured, in order, so `columns_from_weblog`
/// stays structurally unchanged below. `None` means the line doesn't
/// match the grammar at all - the same outcome `Regex::captures`
/// returning `None` already produced.
fn parse_line(line: &str, combined: bool) -> Option<Vec<&str>> {
    let (host, pos) = read_token(line, 0)?;
    let pos = expect_char(line, pos, ' ')?;
    let (ident, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let (authuser, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let pos = expect_char(line, pos, '[')?;
    let bracket_len = line[pos..].find(']')?;
    let timestamp = &line[pos..pos + bracket_len];
    let pos = expect_char(line, pos + bracket_len, ']')?;
    let pos = expect_char(line, pos, ' ')?;
    let pos = expect_char(line, pos, '"')?;
    let quote_len = line[pos..].find('"')?;
    let request = &line[pos..pos + quote_len];
    let pos = expect_char(line, pos + quote_len, '"')?;
    let pos = expect_char(line, pos, ' ')?;
    let (status, pos) = read_status_or_dash(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let (bytes, mut pos) = read_digits_or_dash(line, pos)?;

    let mut groups = vec![host, ident, authuser, timestamp, request, status, bytes];

    if combined {
        pos = expect_char(line, pos, ' ')?;
        pos = expect_char(line, pos, '"')?;
        let quote_len = line[pos..].find('"')?;
        let referer = &line[pos..pos + quote_len];
        pos = expect_char(line, pos + quote_len, '"')?;
        pos = expect_char(line, pos, ' ')?;
        pos = expect_char(line, pos, '"')?;
        let quote_len = line[pos..].find('"')?;
        let user_agent = &line[pos..pos + quote_len];
        pos = expect_char(line, pos + quote_len, '"')?;
        groups.push(referer);
        groups.push(user_agent);
    }

    // The original regex ends with `$` - the whole line must be
    // consumed, not just a leading prefix of it.
    if pos == line.len() {
        Some(groups)
    } else {
        None
    }
}

/// Hand-rolled replacement for `^(\S+) (\S+) (\S+)$` - exactly three
/// whitespace-delimited tokens spanning the entire string.
fn parse_request_line(s: &str) -> Option<(&str, &str, &str)> {
    let (method, pos) = read_token(s, 0)?;
    let pos = expect_char(s, pos, ' ')?;
    let (path, pos) = read_token(s, pos)?;
    let pos = expect_char(s, pos, ' ')?;
    let (protocol, pos) = read_token(s, pos)?;
    if pos == s.len() {
        Some((method, path, protocol))
    } else {
        None
    }
}

fn dash_to_none(s: &str) -> Option<String> {
    if s == "-" { None } else { Some(s.to_string()) }
}

/// Parses one already-read line into its record's values, in the
/// exact column order `columns_from_weblog`/`render_sql_inline_flat`'s
/// own weblog row-source both rely on (host, ident, authuser,
/// timestamp, method, path, protocol, status, bytes[, referer,
/// user_agent]) - factored out so the profiling reader below and the
/// `--sql-mode inline` second pass share the identical parsing logic
/// rather than risking two independently-written copies drifting
/// apart.
fn parse_record_values(line: &str, combined: bool, line_no: usize) -> Result<Vec<Option<String>>> {
    let format_name = if combined {
        "Combined Log"
    } else {
        "Common Log"
    };
    let caps = parse_line(line, combined).ok_or_else(|| {
        anyhow!(
            "line {} doesn't match {format_name} Format: {line:?}",
            line_no + 1
        )
    })?;

    let (method, req_path, protocol) = match parse_request_line(caps[4]) {
        Some((m, p, pr)) => (
            Some(m.to_string()),
            Some(p.to_string()),
            Some(pr.to_string()),
        ),
        None => (None, None, None),
    };
    let mut values = vec![
        dash_to_none(caps[0]),
        dash_to_none(caps[1]),
        dash_to_none(caps[2]),
        Some(caps[3].to_string()),
        method,
        req_path,
        protocol,
        dash_to_none(caps[5]),
        dash_to_none(caps[6]),
    ];
    if combined {
        values.push(dash_to_none(caps[7]));
        values.push(dash_to_none(caps[8]));
    }
    Ok(values)
}

/// Streams `path` a line at a time via `BufReader::lines()` rather
/// than `fs::read_to_string`-ing the whole file - a Common/Combined
/// Log Format line, like fixed-width text, is a complete, independent
/// record with no possibility of spanning multiple lines, so this
/// needs none of `stream_utf8_chunks`'s own chunk-boundary-carrying
/// machinery (see that function's own doc comment) - just the same
/// `BufRead::lines()` approach `columns_from_fixed_width` already
/// uses, for the identical reason (its own byte-level `\n` scan is
/// UTF-8-safe, and `nrows`'s own `break` already stops pulling more
/// lines from the underlying reader with no extra plumbing needed).
pub(crate) fn columns_from_weblog(
    path: &Path,
    nrows: Option<usize>,
    combined: bool,
) -> Result<Vec<ColumnInput>> {
    use std::io::BufRead;
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let lines = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file).lines();

    let mut names: Vec<&str> = vec![
        "host",
        "ident",
        "authuser",
        "timestamp",
        "method",
        "path",
        "protocol",
        "status",
        "bytes",
    ];
    if combined {
        names.extend(["referer", "user_agent"]);
    }

    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); names.len()];
    let mut total = 0usize;
    for (line_no, line) in lines.enumerate() {
        let line = line.with_context(|| format!("failed to read {path:?}"))?;
        if line.trim().is_empty() {
            continue;
        }
        if nrows.is_some_and(|limit| total >= limit) {
            break;
        }
        let values = parse_record_values(&line, combined, line_no)?;
        for (col_idx, value) in values.into_iter().enumerate() {
            raw[col_idx].push(value);
        }
        total += 1;
    }

    let mut columns = Vec::new();
    for (col_idx, name) in names.into_iter().enumerate() {
        let non_null: Vec<String> = std::mem::take(&mut raw[col_idx])
            .into_iter()
            .flatten()
            .collect();
        let current_type = if non_null.is_empty() {
            "String".to_string()
        } else {
            let refs: Vec<&str> = non_null.iter().map(|s| s.as_str()).collect();
            naive_current_type(&refs).to_string()
        };
        columns.push(ColumnInput {
            name: name.to_string(),
            current_type,
            raw_values: non_null,
            total,
            skip_heuristics: false,
        });
    }
    Ok(columns)
}

/// The weblog row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass: identical line-reading/parsing to
/// `columns_from_weblog` above (via the shared `parse_record_values`),
/// but folds each record straight into `sink.accept` instead of a
/// per-column accumulator. Common/Combined Log has no header row at
/// all - every line is a data record, unlike CSV/fixed-width - so
/// `sink.has_header` must already be `false` for this row-source
/// (set by `render_sql_inline_flat`'s own construction site), or the
/// very first record would be silently misread as a header line.
pub(crate) fn stream_weblog_rows_for_sql(
    path: &Path,
    combined: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    use std::io::BufRead;
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let lines = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file).lines();

    for (line_no, line) in lines.enumerate() {
        if sink.done {
            break;
        }
        let line = line.with_context(|| format!("failed to read {path:?}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let values = parse_record_values(&line, combined, line_no)?;
        sink.accept(values)?;
    }
    Ok(())
}
