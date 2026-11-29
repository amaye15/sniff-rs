
use super::*;

/// One parsed INI document: an ordered list of sections (`None` for
/// the general section before any `[header]`), each an ordered list
/// of `(key, value)` pairs - order and duplicates both preserved, so
/// the caller can decide how to pool a repeated key.
pub(crate) type IniSections = Vec<(Option<String>, Vec<(String, String)>)>;

fn unescape_ini_run(s: &str, terminator: Option<char>) -> Result<(String, usize)> {
    let mut out = String::new();
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if Some(c) == terminator {
            return Ok((out, i + c.len_utf8()));
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            None => out.push('\\'),
            Some((_, '0')) => out.push('\0'),
            Some((_, 'a')) => out.push('\u{7}'),
            Some((_, 'b')) => out.push('\u{8}'),
            Some((_, 't')) => out.push('\t'),
            Some((_, 'r')) => out.push('\r'),
            Some((_, 'n')) => out.push('\n'),
            Some((_, '\n')) => {} // escaped newline: line continuation, nothing emitted
            Some((_, 'x')) => {
                let hex: String = (0..4)
                    .filter_map(|_| chars.next().map(|(_, c)| c))
                    .collect();
                if hex.chars().count() != 4 {
                    bail!("truncated \\x escape in INI value");
                }
                let code =
                    u32::from_str_radix(&hex, 16).context("invalid \\x escape in INI value")?;
                match char::from_u32(code) {
                    Some(ch) => out.push(ch),
                    None => bail!("invalid unicode escape in INI value: \\x{hex}"),
                }
            }
            Some((_, other)) => out.push(other),
        }
    }
    if terminator.is_some() {
        bail!("unterminated quoted INI value (missing closing quote)");
    }
    Ok((out, s.len()))
}

fn parse_ini_value(raw: &str) -> Result<String> {
    let mut val = String::new();
    let mut rest = raw.trim_start();
    let mut first_part = true;
    loop {
        if let Some(after) = rest.strip_prefix('"') {
            let (content, consumed) = unescape_ini_run(after, Some('"'))?;
            val.push_str(&content);
            rest = &after[consumed..];
            first_part = false;
            continue;
        }
        if let Some(after) = rest.strip_prefix('\'') {
            let (content, consumed) = unescape_ini_run(after, Some('\''))?;
            val.push_str(&content);
            rest = &after[consumed..];
            first_part = false;
            continue;
        }
        let (content, _) = unescape_ini_run(rest, None)?;
        let trimmed = if first_part {
            content.trim()
        } else {
            content.trim_end()
        };
        val.push_str(trimmed);
        break;
    }
    Ok(val)
}

fn ini_section_index(
    sections: &mut IniSections,
    index: &mut HashMap<Option<String>, usize>,
    key: Option<String>,
) -> usize {
    if let Some(&i) = index.get(&key) {
        return i;
    }
    sections.push((key.clone(), Vec::new()));
    let i = sections.len() - 1;
    index.insert(key, i);
    i
}

pub(crate) fn parse_ini(text: &str) -> Result<IniSections> {
    let mut sections: IniSections = Vec::new();
    let mut index: HashMap<Option<String>, usize> = HashMap::new();
    let mut current: Option<String> = None;

    for (line_no, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            let Some(end) = rest.find(']') else {
                bail!(
                    "line {}: section header missing closing ']': {trimmed:?}",
                    line_no + 1
                );
            };
            current = Some(rest[..end].trim().to_string());
            continue;
        }
        let Some(sep) = trimmed.find(['=', ':']) else {
            bail!(
                "line {}: expected 'key=value' or 'key:value', found {trimmed:?}",
                line_no + 1
            );
        };
        let key = trimmed[..sep].trim();
        if key.is_empty() {
            bail!("line {}: missing key before '{}'", line_no + 1, trimmed);
        }
        let value = parse_ini_value(&trimmed[sep + 1..])?;
        let idx = ini_section_index(&mut sections, &mut index, current.clone());
        sections[idx].1.push((key.to_string(), value));
    }

    Ok(sections)
}

/// The INI row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass - re-parses `path` and re-derives one
/// section's own single record, the same "whole document/section as
/// one row" shape `columns_from_ini` already established (an INI
/// section has no repeating-row concept at all, so its "table" is
/// always exactly one profiled record).
///
/// A repeated key (which `columns_from_ini` pools into a `Vec<T>`
/// column for profiling) becomes one JSON-array text cell
/// (`["a","b"]`), the convention every other format that pools a
/// repeated property or header already uses (vCard, iCalendar, MBOX,
/// a JSON array). Columns come out in first-seen key order, the order
/// `columns_from_ini` profiles them in.
pub(crate) fn stream_ini_section_row_for_sql(
    path: &Path,
    section_name: &str,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let content = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    let sections =
        parse_ini(&content).with_context(|| format!("failed to parse {path:?} as INI"))?;

    let props = sections
        .into_iter()
        .find_map(|(name, props)| {
            let resolved = name.unwrap_or_else(|| "(default)".to_string());
            (!props.is_empty() && resolved == section_name).then_some(props)
        })
        .with_context(|| format!("section '{section_name}' not found in {path:?}"))?;

    let mut fields: Vec<(&str, Vec<&str>)> = Vec::with_capacity(props.len());
    let mut index: HashMap<&str, usize, FxBuildHasher> = HashMap::default();
    for (k, v) in &props {
        match index.get(k.as_str()) {
            Some(&i) => fields[i].1.push(v.as_str()),
            None => {
                index.insert(k.as_str(), fields.len());
                fields.push((k.as_str(), vec![v.as_str()]));
            }
        }
    }
    let values: Vec<Option<String>> = fields
        .into_iter()
        .map(|(_, vals)| match vals.as_slice() {
            [only] => Some((*only).to_string()),
            many => Some(
                JsonValue::Array(
                    many.iter()
                        .map(|v| JsonValue::String((*v).to_string()))
                        .collect(),
                )
                .to_string(),
            ),
        })
        .collect();
    sink.accept(values)
}
