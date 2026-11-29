
use super::*;

fn expect_char(line: &str, pos: usize, c: char) -> Option<usize> {
    if line[pos..].starts_with(c) {
        Some(pos + c.len_utf8())
    } else {
        None
    }
}

fn read_token(line: &str, pos: usize) -> Option<(&str, usize)> {
    let rest = &line[pos..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    if end == 0 {
        None
    } else {
        Some((&rest[..end], pos + end))
    }
}

/// One or more ASCII digits (`\d+`), no cap.
fn read_digits(line: &str, pos: usize) -> Option<(&str, usize)> {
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

/// `\d{1,max}`: one to `max` ASCII digits, greedy. Mirrors the regex's
/// own repetition cap directly rather than reading an unbounded run
/// and hoping the caller's next literal happens to reject any excess -
/// `<(\d{1,3})>` genuinely cannot consume a 4th digit as part of the
/// group at all (unlike `\d{3}` immediately followed by a literal,
/// where "read exactly 3, let the next check reject a 4th" already
/// works - see the weblog module's `read_status_or_dash`), it isn't
/// merely a defensive redundancy.
fn read_digits_capped(line: &str, pos: usize, max: usize) -> Option<(&str, usize)> {
    let bytes = line.as_bytes();
    let mut end = pos;
    while end < bytes.len() && end - pos < max && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == pos {
        None
    } else {
        Some((&line[pos..end], end))
    }
}

fn dash_to_none(s: &str) -> Option<String> {
    if s == "-" { None } else { Some(s.to_string()) }
}

/// Hand-rolled replacement for RFC 5424's fixed grammar:
/// `^<(\d{1,3})>(\d+) (\S+) (\S+) (\S+) (\S+) (\S+) (-|\[[^\]]*\]) ?(.*)$`
/// No ambiguity to resolve here (every field is either a fixed literal,
/// a whitespace-delimited token, or an unambiguous dash-vs-bracket
/// choice), so - like the Common/Combined Log parser above - a single
/// forward scan replicates the regex exactly with no backtracking
/// needed. Returns the same numbered fields `caps[1]`..`caps[9]`
/// captured, in order.
fn parse_rfc5424_line(line: &str) -> Option<Vec<&str>> {
    let pos = expect_char(line, 0, '<')?;
    let (pri, pos) = read_digits_capped(line, pos, 3)?;
    let pos = expect_char(line, pos, '>')?;
    let (version, pos) = read_digits(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let (timestamp, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let (hostname, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let (app_name, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let (procid, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;
    let (msgid, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;

    let (structured_data, pos) = if line[pos..].starts_with('-') {
        (&line[pos..pos + 1], pos + 1)
    } else if line[pos..].starts_with('[') {
        let bracket_len = line[pos..].find(']')?;
        (&line[pos..pos + bracket_len + 1], pos + bracket_len + 1)
    } else {
        return None;
    };

    // ` ?`: an optional single space before the message.
    let pos = if line[pos..].starts_with(' ') {
        pos + 1
    } else {
        pos
    };
    let message = &line[pos..];

    Some(vec![
        pri,
        version,
        timestamp,
        hostname,
        app_name,
        procid,
        msgid,
        structured_data,
        message,
    ])
}

/// `(pri, timestamp, hostname, tag, pid, message)` - named here purely
/// to keep `parse_rfc3164_line`'s signature readable (`clippy::type_complexity`).
type Rfc3164Fields<'a> = (
    Option<&'a str>,
    &'a str,
    &'a str,
    &'a str,
    Option<&'a str>,
    &'a str,
);

/// Hand-rolled replacement for RFC 3164's fixed grammar:
/// `^(?:<(\d{1,3})>)?([A-Za-z]{3}\s+\d{1,2}\s\d{2}:\d{2}:\d{2}) (\S+) ([^:\[]+?)(?:\[(\d+)\])?: ?(.*)$`
///
/// The one genuinely non-trivial piece: `([^:\[]+?)(?:\[(\d+)\])?:`
/// looks like it needs real backtracking (a non-greedy quantifier plus
/// an optional group), but doesn't - TAG's own character class already
/// excludes `:` and `[` outright, so it can never *consume* either one
/// regardless of greediness. That means TAG's true end is a hard
/// structural boundary (the first `:` or `[` encountered), not
/// something a backtracking search has to discover by trial and
/// error: scan forward once, stop at the first `:` or `[`, and dispatch
/// on which one it was. Landing on `[` *requires* the bracket+digits
/// pattern to fully match right there (TAG cannot extend past `[` to
/// try a different split point if it doesn't) - confirmed by reasoning
/// through the regex's own backtracking semantics before trusting this
/// shortcut, not assumed, and cross-checked empirically against the
/// real `regex` crate's output on real and adversarial syslog lines
/// (see docs/history).
fn parse_rfc3164_line(line: &str) -> Option<Rfc3164Fields<'_>> {
    // `(?:<(\d{1,3})>)?` - if present but malformed, the group matches
    // zero characters (not a partial one), leaving that `<` for the
    // timestamp check right after to reject - so on any failure here,
    // simply don't advance past the attempted position.
    let (pri, pos) = (|| {
        let p1 = expect_char(line, 0, '<')?;
        let (digits, p2) = read_digits_capped(line, p1, 3)?;
        let p3 = expect_char(line, p2, '>')?;
        Some((digits, p3))
    })()
    .map_or((None, 0), |(d, p)| (Some(d), p));

    // `[A-Za-z]{3}\s+\d{1,2}\s\d{2}:\d{2}:\d{2}` as one matched span.
    let ts_start = pos;
    let bytes = line.as_bytes();
    if pos + 3 > bytes.len() || !bytes[pos..pos + 3].iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut p = pos + 3;
    let ws_start = p;
    while p < line.len() && line[p..].chars().next()?.is_whitespace() {
        p += line[p..].chars().next()?.len_utf8();
    }
    if p == ws_start {
        return None;
    }
    // `\d{1,2}` greedy: try 2 digits first (only if immediately
    // followed by the mandatory single whitespace), else fall back to
    // 1 - the same explicit two-alternative check the weblog module's
    // status-code parsing avoids needing, because here a wrong greedy
    // choice *would* leave a valid but different match un-tried.
    let day_bytes = line.as_bytes();
    p = if p + 2 <= day_bytes.len()
        && day_bytes[p].is_ascii_digit()
        && day_bytes[p + 1].is_ascii_digit()
        && line[p + 2..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
    {
        p + 2
    } else if p < day_bytes.len()
        && day_bytes[p].is_ascii_digit()
        && line[p + 1..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
    {
        p + 1
    } else {
        return None;
    };
    p = expect_char(line, p, ' ').or_else(|| {
        // `\s` (not `\s+`) - any single whitespace char, not just a
        // literal space; `expect_char` only checks one exact char, so
        // fall back to a manual single-whitespace-char check.
        let c = line[p..].chars().next()?;
        c.is_whitespace().then(|| p + c.len_utf8())
    })?;
    let hms = line.as_bytes();
    let hms_ok = p + 8 <= hms.len()
        && hms[p].is_ascii_digit()
        && hms[p + 1].is_ascii_digit()
        && hms[p + 2] == b':'
        && hms[p + 3].is_ascii_digit()
        && hms[p + 4].is_ascii_digit()
        && hms[p + 5] == b':'
        && hms[p + 6].is_ascii_digit()
        && hms[p + 7].is_ascii_digit();
    if !hms_ok {
        return None;
    }
    p += 8;
    let timestamp = &line[ts_start..p];

    let pos = expect_char(line, p, ' ')?;
    let (hostname, pos) = read_token(line, pos)?;
    let pos = expect_char(line, pos, ' ')?;

    // TAG: scan for the first `:` or `[` - see this function's own doc
    // comment for why this replaces the regex's non-greedy `+?` plus
    // optional-group backtracking exactly, not just approximately.
    let tag_start = pos;
    let mut idx = pos;
    let boundary = loop {
        match line[idx..].chars().next() {
            None => return None,
            Some(':') | Some('[') => break idx,
            Some(c) => idx += c.len_utf8(),
        }
    };
    if boundary == tag_start {
        return None; // TAG requires at least one character (`+?`, not `*?`)
    }
    let tag = &line[tag_start..boundary];

    let (pid, after_tag) = if line[boundary..].starts_with('[') {
        let bp = boundary + 1;
        let (digits, bp2) = read_digits(line, bp)?;
        let bp3 = expect_char(line, bp2, ']')?;
        (Some(digits), bp3)
    } else {
        (None, boundary)
    };
    let pos = expect_char(line, after_tag, ':')?;
    let pos = if line[pos..].starts_with(' ') {
        pos + 1
    } else {
        pos
    };
    let message = &line[pos..];

    Some((pri, timestamp, hostname, tag, pid, message))
}

/// Parses one already-read line into its record's values, in the
/// exact column order `columns_from_syslog`/`render_sql_inline_flat`'s
/// own syslog row-source both rely on - factored out so the profiling
/// reader below and the `--sql-mode inline` second pass share the
/// identical parsing logic rather than risking two independently-
/// written copies drifting apart.
fn parse_record_values(line: &str, rfc5424: bool, line_no: usize) -> Result<Vec<Option<String>>> {
    let format_name = if rfc5424 { "RFC 5424" } else { "RFC 3164" };

    if rfc5424 {
        let caps = parse_rfc5424_line(line).ok_or_else(|| {
            anyhow!(
                "line {} doesn't match syslog {format_name}: {line:?}",
                line_no + 1
            )
        })?;
        let pri: u32 = caps[0]
            .parse()
            .with_context(|| format!("line {}: PRI isn't a number", line_no + 1))?;
        Ok(vec![
            Some(syslog_facility_name(pri)),
            Some(syslog_severity_name(pri)),
            Some(caps[1].to_string()),
            Some(caps[2].to_string()),
            dash_to_none(caps[3]),
            dash_to_none(caps[4]),
            dash_to_none(caps[5]),
            dash_to_none(caps[6]),
            dash_to_none(caps[7]),
            Some(caps[8].to_string()),
        ])
    } else {
        let (pri, timestamp, hostname, tag, pid, message) =
            parse_rfc3164_line(line).ok_or_else(|| {
                anyhow!(
                    "line {} doesn't match syslog {format_name}: {line:?}",
                    line_no + 1
                )
            })?;
        let pri: Option<u32> = pri
            .map(str::parse)
            .transpose()
            .with_context(|| format!("line {}: PRI isn't a number", line_no + 1))?;
        Ok(vec![
            pri.map(syslog_facility_name),
            pri.map(syslog_severity_name),
            Some(timestamp.to_string()),
            Some(hostname.to_string()),
            Some(tag.to_string()),
            pid.map(str::to_string),
            Some(message.to_string()),
        ])
    }
}

/// Streams `path` a line at a time - see `columns_from_weblog`'s own
/// doc comment for why a syslog line, like a web access log line, is
/// safely streamable with nothing more than `BufRead::lines()`.
pub(crate) fn columns_from_syslog(
    path: &Path,
    nrows: Option<usize>,
    rfc5424: bool,
) -> Result<Vec<ColumnInput>> {
    use std::io::BufRead;
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let lines = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file).lines();

    let names: Vec<&str> = if rfc5424 {
        vec![
            "facility",
            "severity",
            "version",
            "timestamp",
            "hostname",
            "app_name",
            "procid",
            "msgid",
            "structured_data",
            "message",
        ]
    } else {
        vec![
            "facility",
            "severity",
            "timestamp",
            "hostname",
            "tag",
            "pid",
            "message",
        ]
    };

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
        let values = parse_record_values(&line, rfc5424, line_no)?;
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

/// The syslog row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass - see `stream_weblog_rows_for_sql`'s own doc
/// comment for why `sink.has_header` must already be `false` here
/// too: neither RFC 3164 nor RFC 5424 has a header line, every line
/// is a data record.
pub(crate) fn stream_syslog_rows_for_sql(
    path: &Path,
    rfc5424: bool,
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
        let values = parse_record_values(&line, rfc5424, line_no)?;
        sink.accept(values)?;
    }
    Ok(())
}
