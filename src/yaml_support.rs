
use super::*;

#[derive(Clone, Copy)]
struct YLine<'a> {
    indent: usize,
    raw: &'a str,
    num: usize,
}

#[cfg(test)] // only the `parse_yaml_documents_each` test wrapper needs the whole-buffer split
fn split_lines(text: &str) -> Result<Vec<YLine<'_>>> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim_start_matches(' ');
        if line.starts_with('\t') && !line.trim().is_empty() {
            bail!("YAML doesn't allow tabs for indentation (line {})", i + 1);
        }
        let indent = line.len() - trimmed.len();
        out.push(YLine {
            indent,
            raw: trimmed,
            num: i + 1,
        });
    }
    Ok(out)
}

fn is_blank_or_comment(raw: &str) -> bool {
    raw.is_empty() || raw.starts_with('#')
}

/// Strips a trailing `# comment` from a single structural line,
/// honoring quote state (a `#` inside a quoted scalar is never a
/// comment) - never applied to a block scalar's own verbatim body,
/// where `#` is always literal content.
fn strip_comment(s: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_is_space = true;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if in_double {
            if c == '\\' {
                chars.next();
            } else if c == '"' {
                in_double = false;
            }
            prev_is_space = false;
            continue;
        }
        if in_single {
            if c == '\'' {
                if chars.peek().map(|&(_, c2)| c2) == Some('\'') {
                    chars.next();
                    prev_is_space = false;
                    continue;
                }
                in_single = false;
            }
            prev_is_space = false;
            continue;
        }
        match c {
            '"' => {
                in_double = true;
                prev_is_space = false;
            }
            '\'' => {
                in_single = true;
                prev_is_space = false;
            }
            '#' if prev_is_space => return s[..i].trim_end(),
            ' ' | '\t' => prev_is_space = true,
            _ => prev_is_space = false,
        }
    }
    s.trim_end()
}

fn is_sequence_item_line(s: &str) -> bool {
    s == "-" || s.starts_with("- ")
}

/// Is `l` the start of a nested block value for a key/dash whose own
/// indentation is `parent_indent`? Ordinarily this just means
/// "more indented than the parent" - but YAML block sequences are a
/// real, explicit exception: `key:\n- item` (the sequence at the
/// *same* indentation as its own key, not more) is legal and, in
/// practice, a common real-world style (found via a real Kubernetes
/// manifest during validation - `containers:` followed by `- name:
/// ...` at identical indentation). A same-indent *mapping* key is
/// not given this exception (that would be genuinely ambiguous), so
/// this only fires for a same-indent line that's itself a sequence
/// item.
fn is_nested_value_line(l: &YLine, parent_indent: usize) -> bool {
    if l.indent > parent_indent {
        return true;
    }
    l.indent == parent_indent && is_sequence_item_line(strip_comment(l.raw).trim_end())
}

/// Strips a leading `&anchor` token, if present, from the start of a
/// value. Anchors (`&name`) and aliases (`*name`) are, as a pair, out
/// of this parser's declared scope (see the module's own doc
/// comment) - but *defining* an anchor and *dereferencing* it later
/// are different-sized problems: the anchor token itself carries no
/// information this project's own type-detection heuristics need
/// (it's metadata *about* the value, not part of the value), so
/// simply discarding it and reading the value it's attached to
/// normally is correct and free - no anchor-table bookkeeping
/// required. An `*alias` reference is the genuinely unsupported
/// half (see `resolve_plain_scalar`'s own check) - a real, checked
/// finding: an early version of this parser stripped nothing, so
/// `key: &anchor` silently became the literal string `"&anchor"`
/// (and, worse, orphaned every line of the block it should have
/// introduced) rather than reading the anchored value at all -
/// confirmed against a real anchors-and-merge-keys fixture before
/// this fix, not assumed. Returns the remaining text and how many
/// characters were consumed (name plus trailing whitespace), so a
/// caller computing a column offset can adjust for it.
fn anchor_name(s: &str) -> Option<&str> {
    let rest = s.strip_prefix('&')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// Cap on how many JSON nodes alias expansion may copy in one
/// document - the "billion laughs" guard: nested aliases to aliases
/// grow exponentially, so a few lines could otherwise demand
/// gigabytes.
const MAX_ALIAS_EXPANSION_NODES: usize = 1_000_000;

struct Anchors {
    values: HashMap<String, JsonValue>,
    expanded_nodes: usize,
}

thread_local! {
    /// The current document's anchors (YAML scopes an anchor to its
    /// document; `parse_document` resets this). Thread-local rather
    /// than threaded through every parse function, since only three
    /// places record anchors and one resolves them.
    static ANCHORS: std::cell::RefCell<Anchors> = std::cell::RefCell::new(Anchors {
        values: HashMap::new(),
        expanded_nodes: 0,
    });
}

fn reset_anchors() {
    ANCHORS.with(|a| {
        let mut a = a.borrow_mut();
        a.values.clear();
        a.expanded_nodes = 0;
    });
}

fn record_anchor(name: Option<&str>, value: &JsonValue) {
    if let Some(name) = name {
        ANCHORS.with(|a| {
            a.borrow_mut()
                .values
                .insert(name.to_string(), value.clone());
        });
    }
}

fn node_count(v: &JsonValue) -> usize {
    match v {
        JsonValue::Array(items) => 1 + items.iter().map(node_count).sum::<usize>(),
        JsonValue::Object(map) => 1 + map.iter().map(|(_, v)| node_count(v)).sum::<usize>(),
        _ => 1,
    }
}

fn resolve_alias(name: &str) -> Result<JsonValue> {
    ANCHORS.with(|a| {
        let mut a = a.borrow_mut();
        let value = a.values.get(name).cloned().ok_or_else(|| {
            anyhow!("YAML alias '*{name}' refers to an anchor that isn't defined before it")
        })?;
        a.expanded_nodes += node_count(&value);
        if a.expanded_nodes > MAX_ALIAS_EXPANSION_NODES {
            bail!(
                "YAML aliases expand to more than {MAX_ALIAS_EXPANSION_NODES} values in one \
                     document - refusing (an alias-bomb guard)"
            );
        }
        Ok(value)
    })
}

fn strip_anchor_prefix(s: &str) -> (&str, usize) {
    let Some(rest) = s.strip_prefix('&') else {
        return (s, 0);
    };
    let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let after_name = &rest[name_end..];
    let trimmed = after_name.trim_start();
    (trimmed, s.len() - trimmed.len())
}

/// Finds the byte offset of the `:` that separates a block mapping
/// key from its value: the first colon, outside any quote and outside
/// any flow (`{}`/`[]`) nesting, immediately followed by whitespace or
/// end-of-string - the same rule that keeps `http://example.com` or
/// `time: 12:30`'s embedded colons from being misread as key
/// separators.
fn find_mapping_colon(s: &str) -> Option<usize> {
    let mut in_single = false;
    let mut in_double = false;
    let mut flow_depth = 0i32;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if in_double {
            if c == '\\' {
                chars.next();
            } else if c == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if c == '\'' {
                if chars.peek().map(|&(_, c2)| c2) == Some('\'') {
                    chars.next();
                    continue;
                }
                in_single = false;
            }
            continue;
        }
        match c {
            '"' => in_double = true,
            '\'' => in_single = true,
            '{' | '[' => flow_depth += 1,
            '}' | ']' => flow_depth -= 1,
            ':' if flow_depth == 0 => {
                let next = chars.peek().map(|&(_, c2)| c2);
                if next.is_none() || next == Some(' ') || next == Some('\t') {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn skip_blank_and_comment_lines(lines: &[YLine], pos: &mut usize) {
    while let Some(l) = lines.get(*pos) {
        if is_blank_or_comment(strip_comment(l.raw)) {
            *pos += 1;
        } else {
            break;
        }
    }
}

/// Splits raw YAML text into top-level documents (`---`-separated,
/// with an optional `...` end marker and optional leading
/// `%`-directives), then parses each into a `JsonValue`.
/// Whole-list form, kept only for `#[cfg(test)]` unit tests - the
/// production reader (`columns_from_yaml`) uses the streaming
/// `parse_yaml_documents_each` directly.
#[cfg(test)]
pub(crate) fn parse_yaml_documents(text: &str) -> Result<Vec<JsonValue>> {
    let mut docs = Vec::new();
    parse_yaml_documents_each(text, |doc| {
        docs.push(doc);
        Ok(())
    })?;
    Ok(docs)
}

/// Parses one already-accumulated document's lines (owned `String`s,
/// each still carrying its original leading spaces) and hands the
/// result to `on_doc`, then leaves `doc_raw`/`doc_nums` cleared for
/// the next. Line lexing here mirrors `split_lines` exactly (measure
/// the leading-space indent, keep the rest as `raw`).
fn flush_yaml_doc(
    doc_raw: &mut Vec<String>,
    doc_nums: &mut Vec<usize>,
    on_doc: &mut impl FnMut(JsonValue) -> Result<()>,
) -> Result<()> {
    let mut view: Vec<YLine> = doc_raw
        .iter()
        .zip(doc_nums.iter())
        .map(|(raw, &num)| {
            let trimmed = raw.trim_start_matches(' ');
            YLine {
                indent: raw.len() - trimmed.len(),
                raw: trimmed,
                num,
            }
        })
        .collect();
    let mut pos = 0usize;
    let value = parse_document(&mut view, &mut pos)?;
    drop(view);
    doc_raw.clear();
    doc_nums.clear();
    on_doc(value)
}

/// Streams a YAML `---`-multi-document file document-at-a-time
/// straight off a `Read` - the whole file's lines are never resident,
/// only the current document's own lines and tree. Line lexing (strip
/// a trailing `\r`, reject tab indentation) and document boundaries
/// (a column-0 `---` / `--- ...` / `...`) match
/// `parse_yaml_documents_each` exactly; the only difference is that
/// this one reads line by line instead of over one resident
/// `Vec<YLine>`. Every document is still parsed, so a malformed one
/// anywhere in the stream still surfaces its error.
pub(crate) fn parse_yaml_documents_stream<R: std::io::Read>(
    reader: R,
    mut on_doc: impl FnMut(JsonValue) -> Result<()>,
) -> Result<()> {
    use std::io::BufRead;
    let br = std::io::BufReader::with_capacity(crate::STREAM_CHUNK_SIZE, reader);

    let mut doc_raw: Vec<String> = Vec::new();
    let mut doc_nums: Vec<usize> = Vec::new();
    let mut past_directives = false;
    let mut doc_started = false;
    let mut line_no = 0usize;

    for line in br.lines() {
        let line = line.context("I/O error while reading YAML")?;
        let line = line.strip_suffix('\r').unwrap_or(&line);
        line_no += 1;
        if line.starts_with('\t') && !line.trim().is_empty() {
            bail!("YAML doesn't allow tabs for indentation (line {line_no})");
        }
        let trimmed = line.trim_start_matches(' ');

        if !past_directives {
            if trimmed.starts_with('%') {
                continue;
            }
            past_directives = true;
        }

        let is_marker = trimmed == "---" || trimmed.starts_with("--- ") || trimmed == "...";

        if !doc_started {
            if is_blank_or_comment(strip_comment(trimmed)) {
                continue;
            }
            if trimmed == "..." {
                continue; // a stray terminator between documents
            }
            doc_started = true;
            if trimmed == "---" || trimmed.starts_with("--- ") {
                // `parse_yaml_documents_each` re-anchors inline `--- x`
                // content at indent 0, so it's pushed trimmed.
                let inline = trimmed.strip_prefix("---").unwrap().trim_start();
                if !inline.is_empty() {
                    doc_raw.push(inline.to_string());
                    doc_nums.push(line_no);
                }
            } else {
                // A marker-less document's first line keeps its real
                // indentation (it establishes the root node's indent).
                doc_raw.push(line.to_string());
                doc_nums.push(line_no);
            }
            continue;
        }

        if is_marker && line.len() == trimmed.len() {
            // A column-0 marker ends the document being accumulated.
            flush_yaml_doc(&mut doc_raw, &mut doc_nums, &mut on_doc)?;
            doc_started = false;
            if trimmed == "..." {
                continue;
            }
            doc_started = true;
            let inline = trimmed.strip_prefix("---").unwrap().trim_start();
            if !inline.is_empty() {
                doc_raw.push(inline.to_string());
                doc_nums.push(line_no);
            }
            continue;
        }

        doc_raw.push(line.to_string());
        doc_nums.push(line_no);
    }

    if doc_started {
        flush_yaml_doc(&mut doc_raw, &mut doc_nums, &mut on_doc)?;
    }
    Ok(())
}

/// Same parse as `parse_yaml_documents`, but hands each document to
/// `on_doc` as it's parsed and frees it before the next - so a
/// `---`-multi-document stream never holds every document's tree
/// resident at once (the source `text` still is - this is a
/// line-based `&str` parser with no pull mode). Every document is
/// parsed regardless of what `on_doc` does with it, so a malformed
/// document anywhere in the stream still surfaces its error.
#[cfg(test)]
pub(crate) fn parse_yaml_documents_each(
    text: &str,
    mut on_doc: impl FnMut(JsonValue) -> Result<()>,
) -> Result<()> {
    let lines = split_lines(text)?;
    let mut i = 0usize;
    while i < lines.len() && lines[i].raw.starts_with('%') {
        i += 1;
    }
    loop {
        while i < lines.len() && is_blank_or_comment(strip_comment(lines[i].raw)) {
            i += 1;
        }
        if i >= lines.len() {
            break;
        }
        let mut doc_lines: Vec<YLine> = Vec::new();
        if lines[i].raw == "---" || lines[i].raw.starts_with("--- ") {
            let inline = lines[i].raw.strip_prefix("---").unwrap().trim_start();
            if !inline.is_empty() {
                doc_lines.push(YLine {
                    indent: 0,
                    raw: inline,
                    num: lines[i].num,
                });
            }
            i += 1;
        }
        while i < lines.len() {
            let l = lines[i];
            if l.indent == 0 && (l.raw == "---" || l.raw.starts_with("--- ") || l.raw == "...") {
                break;
            }
            doc_lines.push(l);
            i += 1;
        }
        if lines.get(i).map(|l| l.raw == "...").unwrap_or(false) {
            i += 1;
        }
        let mut pos = 0usize;
        let value = parse_document(&mut doc_lines, &mut pos)?;
        on_doc(value)?;
    }
    Ok(())
}

fn parse_document(lines: &mut [YLine], pos: &mut usize) -> Result<JsonValue> {
    skip_blank_and_comment_lines(lines, pos);
    if *pos >= lines.len() {
        return Ok(JsonValue::Null);
    }
    reset_anchors();
    let indent = lines[*pos].indent;
    parse_block_node(lines, pos, indent, indent)
}

/// `indent` is the structural gate - what a sibling key/item at this
/// level must match. `parent_indent` is what a *scalar*'s own
/// continuation lines (a folded plain scalar, or a block scalar's
/// body) are measured against instead - these normally coincide, but
/// diverge for a value inline right after `- `/`key: `, where
/// `indent` becomes that inline value's own re-anchored column (so a
/// nested mapping/sequence's *later* keys/items align to it) while
/// `parent_indent` stays the enclosing key/dash's real indentation
/// (what YAML's own multi-line-scalar rules actually measure against
/// - see `parse_inline_value`, where the two are first split apart).
fn parse_block_node(
    lines: &mut [YLine],
    pos: &mut usize,
    indent: usize,
    parent_indent: usize,
) -> Result<JsonValue> {
    skip_blank_and_comment_lines(lines, pos);
    let Some(line) = lines.get(*pos).copied() else {
        return Ok(JsonValue::Null);
    };
    if line.indent < indent {
        return Ok(JsonValue::Null);
    }
    if line.indent > indent {
        bail!(
            "unexpected indentation at line {} (expected {} leading spaces, found {})",
            line.num,
            indent,
            line.indent
        );
    }
    let content = strip_comment(line.raw).trim_end();
    if content.is_empty() {
        *pos += 1;
        return Ok(JsonValue::Null);
    }
    // An anchor alone on its line names the block node on the lines
    // below it (`&root` then a mapping) - at this level or deeper.
    if let Some(name) = anchor_name(content)
        && strip_anchor_prefix(content).0.is_empty()
    {
        *pos += 1;
        skip_blank_and_comment_lines(lines, pos);
        let value = match lines.get(*pos).map(|l| l.indent) {
            Some(next) if next >= indent => parse_block_node(lines, pos, next, parent_indent)?,
            _ => JsonValue::Null,
        };
        record_anchor(Some(name), &value);
        return Ok(value);
    }
    if is_sequence_item_line(content) {
        parse_block_sequence(lines, pos, indent)
    } else if find_mapping_colon(content).is_some() {
        parse_block_mapping(lines, pos, indent)
    } else {
        parse_scalar_or_flow(lines, pos, parent_indent)
    }
}

/// Re-anchors an inline value (the text right after `- ` or `key: `)
/// as a synthetic line at the column it actually starts on, then
/// delegates to `parse_block_node` - this uniformly handles a plain/
/// quoted scalar, a flow collection, or an inline nested mapping/
/// sequence whose later keys/items are indented to match that same
/// column, without duplicating any of `parse_block_node`'s own logic.
/// `parent_indent` is the enclosing key/dash's *own* real
/// indentation (passed straight through to `parse_block_node`,
/// unlike the synthetic `value_col` used as the structural `indent` -
/// see `parse_block_node`'s own doc comment for why the two must
/// stay separate). Returns the parsed value and how many *real*
/// lines (starting at `at`) were consumed.
///
/// A real, severe O(n^2) bug used to live here: this is called once
/// per inline sequence item/mapping value (`- key: value`/`key:
/// value`), i.e. once per record for the single most common real-
/// world "array of objects" YAML shape - and the old implementation
/// built a *fresh* `Vec` holding the synthetic line plus a full copy
/// of every remaining line in the document (`sub_lines.extend_from_
/// slice(&lines[at + 1..])`) on every single call. For a flat,
/// N-record top-level sequence, that's a copy whose size shrinks
/// linearly across N calls - O(N^2) total, invisible on this
/// project's own small fixtures (a few dozen lines) but severe on a
/// real-sized file: a synthetic 60,000-record file (3.4MB) took over
/// 50 seconds before this fix, most of it in page-fault-heavy
/// allocator syscalls from repeatedly growing large `Vec<YLine>`
/// buffers, not CPU-bound parsing work. `YLine` being `Copy` (and
/// its own `raw: &'a str` already borrowing the *original source
/// text*, not `lines` itself) makes the zero-copy fix straightforward:
/// overwrite `lines[at]` in place with the synthetic line, then
/// recurse on `&mut lines[at..]` - a plain re-slice, not a copy.
/// Position 0 of that re-slice is `lines[at]` (now holding the
/// synthetic content), and every later position is a genuine,
/// unmoved original line - identical semantics to the old `sub_lines`
/// Vec, just without ever materializing it.
fn parse_inline_value<'a>(
    lines: &mut [YLine<'a>],
    at: usize,
    inline: &'a str,
    value_col: usize,
    parent_indent: usize,
) -> Result<(JsonValue, usize)> {
    lines[at] = YLine {
        indent: value_col,
        raw: inline,
        num: lines[at].num,
    };
    let mut sub_pos = 0usize;
    let value = parse_block_node(&mut lines[at..], &mut sub_pos, value_col, parent_indent)?;
    Ok((value, sub_pos.max(1)))
}

fn parse_block_sequence(lines: &mut [YLine], pos: &mut usize, indent: usize) -> Result<JsonValue> {
    let mut items = Vec::new();
    loop {
        skip_blank_and_comment_lines(lines, pos);
        let Some(line) = lines.get(*pos).copied() else {
            break;
        };
        if line.indent != indent {
            break;
        }
        let content = strip_comment(line.raw).trim_end();
        if !is_sequence_item_line(content) {
            break;
        }
        let after_dash_raw = &content[1..];
        let trimmed_len = after_dash_raw.len() - after_dash_raw.trim_start().len();
        let anchor = anchor_name(after_dash_raw.trim_start());
        let (after_dash, anchor_consumed) = strip_anchor_prefix(after_dash_raw.trim_start());
        let value_col = line.indent + 1 + trimmed_len + anchor_consumed;
        let value = if after_dash.is_empty() {
            *pos += 1;
            skip_blank_and_comment_lines(lines, pos);
            match lines.get(*pos).copied() {
                Some(l) if is_nested_value_line(&l, indent) => {
                    let child_indent = l.indent;
                    parse_block_node(lines, pos, child_indent, child_indent)?
                }
                _ => JsonValue::Null,
            }
        } else {
            let (value, consumed) =
                parse_inline_value(lines, *pos, after_dash, value_col, line.indent)?;
            *pos += consumed;
            value
        };
        record_anchor(anchor, &value);
        items.push(value);
    }
    Ok(JsonValue::Array(items))
}

fn parse_block_mapping(lines: &mut [YLine], pos: &mut usize, indent: usize) -> Result<JsonValue> {
    let mut map = json_support::Map::new();
    let mut merges: Vec<JsonValue> = Vec::new();
    loop {
        skip_blank_and_comment_lines(lines, pos);
        let Some(line) = lines.get(*pos).copied() else {
            break;
        };
        if line.indent != indent {
            break;
        }
        let content = strip_comment(line.raw).trim_end();
        let Some(colon) = find_mapping_colon(content) else {
            break;
        };
        let key = resolve_scalar_key(content[..colon].trim())?;
        let after_colon_raw = &content[colon + 1..];
        let trimmed_len = after_colon_raw.len() - after_colon_raw.trim_start().len();
        let anchor = anchor_name(after_colon_raw.trim_start());
        let (after_colon, anchor_consumed) = strip_anchor_prefix(after_colon_raw.trim_start());
        let value_col = line.indent + colon + 1 + trimmed_len + anchor_consumed;
        let value = if after_colon.is_empty() {
            *pos += 1;
            skip_blank_and_comment_lines(lines, pos);
            match lines.get(*pos).copied() {
                Some(l) if is_nested_value_line(&l, indent) => {
                    let child_indent = l.indent;
                    parse_block_node(lines, pos, child_indent, child_indent)?
                }
                _ => JsonValue::Null,
            }
        } else {
            let (value, consumed) =
                parse_inline_value(lines, *pos, after_colon, value_col, line.indent)?;
            *pos += consumed;
            value
        };
        record_anchor(anchor, &value);
        // `<<` is YAML's merge key (yaml.org/type/merge.html): its
        // value - a mapping, or a sequence of mappings - contributes
        // every key this mapping doesn't set itself. A quoted "<<"
        // is an ordinary key and never reaches here unquoted-looking
        // only by accident: `resolve_scalar_key` has already
        // unquoted it, so the raw text is checked instead.
        if content[..colon].trim() == "<<" {
            merges.push(value);
        } else {
            map.insert(key, value);
        }
    }
    // Earlier merge sources win over later ones, and explicit keys
    // win over all of them - both per the merge-key spec.
    for source in merges {
        let sources = match source {
            JsonValue::Array(items) => items,
            other => vec![other],
        };
        for src in sources {
            let JsonValue::Object(src) = src else {
                bail!("a YAML merge key (<<) must refer to a mapping or a sequence of mappings");
            };
            for (k, v) in src {
                if map.get(&k).is_none() {
                    map.insert(k, v);
                }
            }
        }
    }
    Ok(JsonValue::Object(map))
}

fn parse_scalar_or_flow(
    lines: &[YLine],
    pos: &mut usize,
    parent_indent: usize,
) -> Result<JsonValue> {
    let line = lines[*pos];
    let content = strip_comment(line.raw).trim_end();
    if let Some(rest) = content
        .strip_prefix('|')
        .or_else(|| content.strip_prefix('>'))
    {
        let style = content.chars().next().unwrap();
        return parse_block_scalar(lines, pos, parent_indent, style, rest);
    }
    if content.starts_with('{') || content.starts_with('[') {
        return parse_flow_from_lines(lines, pos);
    }
    if content.starts_with('"') || content.starts_with('\'') {
        *pos += 1;
        return resolve_scalar_value(content);
    }
    // A plain (unquoted) scalar can fold across subsequent
    // more-indented lines (YAML's multi-line plain scalar rule).
    // Once folded, the combined text is always a String - a real,
    // multi-word plain scalar can never validly resolve to
    // null/bool/int/float anyway.
    let mut parts = vec![content.to_string()];
    *pos += 1;
    while let Some(l) = lines.get(*pos) {
        if l.raw.is_empty() {
            *pos += 1;
            continue;
        }
        if l.indent <= parent_indent {
            break;
        }
        let c = strip_comment(l.raw).trim_end();
        if c.is_empty() {
            *pos += 1;
            continue;
        }
        if is_sequence_item_line(c) || find_mapping_colon(c).is_some() {
            break;
        }
        parts.push(c.to_string());
        *pos += 1;
    }
    if parts.len() == 1 {
        resolve_scalar_value(&parts[0])
    } else {
        Ok(JsonValue::String(parts.join(" ")))
    }
}

/// A literal (`|`) or folded (`>`) block scalar. `header_rest` is
/// whatever followed the style character on the header line - a
/// chomping indicator (`-` strip, `+` keep, default clip: exactly one
/// trailing newline) and/or an explicit indentation-level digit, in
/// either order, per [YAML 1.2 §8.1.1]. "Keep" chomping is
/// approximated as clip (a disclosed simplification - preserving
/// every last trailing blank line exactly is the rarest of the three
/// modes in real-world use).
fn parse_block_scalar(
    lines: &[YLine],
    pos: &mut usize,
    parent_indent: usize,
    style: char,
    header_rest: &str,
) -> Result<JsonValue> {
    let mut chomp = '=';
    let mut explicit_indent: Option<usize> = None;
    for c in header_rest.trim().chars() {
        match c {
            '-' => chomp = '-',
            '+' => chomp = '+',
            '0'..='9' => explicit_indent = Some(c as usize - '0' as usize),
            _ => {}
        }
    }
    *pos += 1;
    let mut body: Vec<(usize, &str)> = Vec::new();
    while let Some(l) = lines.get(*pos) {
        if l.raw.is_empty() {
            body.push((usize::MAX, ""));
            *pos += 1;
            continue;
        }
        if l.indent <= parent_indent {
            break;
        }
        body.push((l.indent, l.raw));
        *pos += 1;
    }
    while matches!(body.last(), Some(&(usize::MAX, _))) {
        body.pop();
    }
    let base_indent = explicit_indent
        .map(|n| parent_indent + n)
        .or_else(|| {
            body.iter()
                .find(|&&(i, _)| i != usize::MAX)
                .map(|&(i, _)| i)
        })
        .unwrap_or(parent_indent + 1);
    let mut out_lines: Vec<String> = Vec::with_capacity(body.len());
    for (indent, raw) in &body {
        if *indent == usize::MAX {
            out_lines.push(String::new());
        } else {
            let pad = indent.saturating_sub(base_indent);
            out_lines.push(format!("{}{}", " ".repeat(pad), raw));
        }
    }
    let mut text = if style == '|' {
        out_lines.join("\n")
    } else {
        fold_block_scalar(&out_lines)
    };
    if !body.is_empty() && chomp != '-' {
        text.push('\n');
    }
    Ok(JsonValue::String(text))
}

/// YAML folding: consecutive non-blank lines join with a single
/// space; a blank line becomes a literal newline. Doesn't special-
/// case a more-indented line staying literal (a real but rarer
/// folding nuance) - a disclosed simplification.
fn fold_block_scalar(lines: &[String]) -> String {
    let mut out = String::new();
    let mut prev_blank = true;
    for l in lines {
        if l.is_empty() {
            out.push('\n');
            prev_blank = true;
        } else {
            if !prev_blank {
                out.push(' ');
            }
            out.push_str(l);
            prev_blank = false;
        }
    }
    out
}

/// Joins as many lines starting at `*pos` as are actually needed to
/// close one balanced flow value (raw, unstripped - the flow parser
/// below understands `#` comments itself), then figures out how many
/// whole lines were consumed by counting newlines in the consumed
/// prefix - flow collections aren't indentation-sensitive, so they're
/// free to span physical lines.
///
/// A real, severe O(n^2) bug used to live here too (a second,
/// independent instance of the same class of bug `parse_inline_value`
/// had - see that function's own doc comment): the old code eagerly
/// joined *every remaining line in the document* into one string
/// before ever attempting to parse anything, regardless of how small
/// the actual flow value was - a `tags: [a, b, c]` field closing on
/// its own line still paid for concatenating the entire rest of the
/// file, once per occurrence. Since this is called once per inline
/// flow value (a real, common shape - any inline `[...]`/`{...}`
/// anywhere in a document, at any nesting depth), a file with one
/// such field per record was quadratic in record count even after
/// `parse_inline_value`'s own fix. Fixed by growing `joined` one line
/// at a time and attempting `parse_flow_value` after each line -
/// every leaf of the flow grammar already reports "unterminated"/
/// "unexpected end of input" rather than silently succeeding on
/// truncated input (confirmed directly in `parse_flow_sequence`/
/// `parse_flow_mapping`'s own `None => bail!(...)` arms and the
/// quoted-string parsers), so retrying with one more line on any
/// parse failure is exactly equivalent to the old eager-join
/// behavior for a well-formed value - it just stops as soon as the
/// real closing bracket is found instead of continuing to scan the
/// rest of the file. A genuinely malformed/unterminated flow value
/// still falls all the way through to end-of-input and surfaces the
/// same real error message as before, at the same (much rarer,
/// error-path-only) cost.
fn parse_flow_from_lines(lines: &[YLine], pos: &mut usize) -> Result<JsonValue> {
    let start = *pos;
    let mut joined = String::new();
    let mut end = start;
    loop {
        let Some(l) = lines.get(end) else {
            // Out of lines - one final attempt, so a genuinely
            // malformed/unterminated value still surfaces its real
            // error instead of looping forever.
            let mut cursor = 0usize;
            let value = parse_flow_value(&joined, &mut cursor)?;
            let consumed_lines = joined[..cursor].matches('\n').count();
            *pos = start + consumed_lines + 1;
            return Ok(value);
        };
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined.push_str(l.raw);
        end += 1;
        let mut cursor = 0usize;
        if let Ok(value) = parse_flow_value(&joined, &mut cursor) {
            let consumed_lines = joined[..cursor].matches('\n').count();
            *pos = start + consumed_lines + 1;
            return Ok(value);
        }
    }
}

fn skip_flow_ws(s: &str, cursor: &mut usize) {
    loop {
        let rest = &s[*cursor..];
        match rest.chars().next() {
            Some(c) if c.is_whitespace() => *cursor += c.len_utf8(),
            Some('#') => {
                *cursor += rest.find('\n').unwrap_or(rest.len());
            }
            _ => break,
        }
    }
}

fn parse_flow_value(s: &str, cursor: &mut usize) -> Result<JsonValue> {
    skip_flow_ws(s, cursor);
    match s[*cursor..].chars().next() {
        Some('{') => parse_flow_mapping(s, cursor),
        Some('[') => parse_flow_sequence(s, cursor),
        Some('"') => Ok(JsonValue::String(parse_double_quoted(s, cursor)?)),
        Some('\'') => Ok(JsonValue::String(parse_single_quoted(s, cursor)?)),
        Some(_) => {
            let raw = read_flow_plain_scalar(s, cursor);
            resolve_scalar_value(raw.trim())
        }
        None => bail!("unexpected end of input while parsing a YAML flow value"),
    }
}

fn read_flow_plain_scalar<'a>(s: &'a str, cursor: &mut usize) -> &'a str {
    let start = *cursor;
    let mut prev_space = false;
    loop {
        let rest = &s[*cursor..];
        let Some(c) = rest.chars().next() else { break };
        match c {
            ',' | '}' | ']' => break,
            ':' => {
                let after = &rest[c.len_utf8()..];
                let next = after.chars().next();
                if matches!(next, None | Some(' ' | '\t' | ',' | '}' | ']' | '\n')) {
                    break;
                }
                *cursor += c.len_utf8();
                prev_space = false;
            }
            '#' if prev_space => break,
            _ => {
                prev_space = c == ' ' || c == '\t';
                *cursor += c.len_utf8();
            }
        }
    }
    s[start..*cursor].trim_end()
}

fn parse_flow_sequence(s: &str, cursor: &mut usize) -> Result<JsonValue> {
    *cursor += 1;
    let mut items = Vec::new();
    loop {
        skip_flow_ws(s, cursor);
        match s[*cursor..].chars().next() {
            Some(']') => {
                *cursor += 1;
                break;
            }
            None => bail!("unterminated YAML flow sequence"),
            _ => {}
        }
        items.push(parse_flow_value(s, cursor)?);
        skip_flow_ws(s, cursor);
        match s[*cursor..].chars().next() {
            Some(',') => *cursor += 1,
            Some(']') => {
                *cursor += 1;
                break;
            }
            _ => bail!("expected ',' or ']' in YAML flow sequence"),
        }
    }
    Ok(JsonValue::Array(items))
}

fn parse_flow_mapping(s: &str, cursor: &mut usize) -> Result<JsonValue> {
    *cursor += 1;
    let mut map = json_support::Map::new();
    loop {
        skip_flow_ws(s, cursor);
        match s[*cursor..].chars().next() {
            Some('}') => {
                *cursor += 1;
                break;
            }
            None => bail!("unterminated YAML flow mapping"),
            _ => {}
        }
        let key_val = parse_flow_value(s, cursor)?;
        let key = match key_val {
            JsonValue::String(s2) => s2,
            other => other.to_string(),
        };
        skip_flow_ws(s, cursor);
        let mut value = JsonValue::Null;
        if s[*cursor..].starts_with(':') {
            *cursor += 1;
            value = parse_flow_value(s, cursor)?;
        }
        map.insert(key, value);
        skip_flow_ws(s, cursor);
        match s[*cursor..].chars().next() {
            Some(',') => *cursor += 1,
            Some('}') => {
                *cursor += 1;
                break;
            }
            _ => bail!("expected ',' or '}}' in YAML flow mapping"),
        }
    }
    Ok(JsonValue::Object(map))
}

fn parse_double_quoted(s: &str, cursor: &mut usize) -> Result<String> {
    *cursor += 1;
    let mut out = String::new();
    loop {
        let rest = &s[*cursor..];
        let Some(c) = rest.chars().next() else {
            bail!("unterminated double-quoted YAML string");
        };
        *cursor += c.len_utf8();
        match c {
            '"' => return Ok(out),
            '\\' => {
                let rest2 = &s[*cursor..];
                let Some(esc) = rest2.chars().next() else {
                    bail!("unterminated escape sequence in double-quoted YAML string");
                };
                *cursor += esc.len_utf8();
                match esc {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    '0' => out.push('\0'),
                    'a' => out.push('\u{7}'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{C}'),
                    'v' => out.push('\u{B}'),
                    'e' => out.push('\u{1B}'),
                    ' ' => out.push(' '),
                    'N' => out.push('\u{85}'),
                    '_' => out.push('\u{A0}'),
                    'L' => out.push('\u{2028}'),
                    'P' => out.push('\u{2029}'),
                    '\n' => {}
                    'x' => out.push(read_hex_escape(s, cursor, 2)?),
                    'u' => out.push(read_hex_escape(s, cursor, 4)?),
                    'U' => out.push(read_hex_escape(s, cursor, 8)?),
                    other => {
                        bail!(
                            "unrecognized escape sequence '\\{other}' in YAML double-quoted string"
                        )
                    }
                }
            }
            _ => out.push(c),
        }
    }
}

fn read_hex_escape(s: &str, cursor: &mut usize, digits: usize) -> Result<char> {
    let rest = &s[*cursor..];
    let hex: String = rest.chars().take(digits).collect();
    if hex.chars().count() != digits {
        bail!("truncated hex escape in YAML double-quoted string");
    }
    let code =
        u32::from_str_radix(&hex, 16).context("invalid hex escape in YAML double-quoted string")?;
    *cursor += hex.len();
    char::from_u32(code)
        .ok_or_else(|| anyhow!("invalid unicode escape in YAML double-quoted string"))
}

fn parse_single_quoted(s: &str, cursor: &mut usize) -> Result<String> {
    *cursor += 1;
    let mut out = String::new();
    loop {
        let rest = &s[*cursor..];
        let Some(c) = rest.chars().next() else {
            bail!("unterminated single-quoted YAML string");
        };
        *cursor += c.len_utf8();
        if c == '\'' {
            if rest[1..].starts_with('\'') {
                out.push('\'');
                *cursor += 1;
                continue;
            }
            return Ok(out);
        }
        out.push(c);
    }
}

fn resolve_scalar_key(raw: &str) -> Result<String> {
    Ok(match resolve_scalar_value(raw)? {
        JsonValue::String(s) => s,
        other => other.to_string(),
    })
}

/// Strips and unescapes quotes if `s` is quoted, else returns it
/// unchanged - used by the `!!str`/`!!int`/`!!float`/`!!bool` tag
/// branches below, since a forced-type tag can legally apply to an
/// explicitly-quoted scalar too (e.g. `!!int "45"`), not just a
/// plain one.
fn unquote_if_quoted(s: &str) -> Result<String> {
    if s.starts_with('"') {
        let mut cursor = 0usize;
        return parse_double_quoted(s, &mut cursor);
    }
    if s.starts_with('\'') {
        let mut cursor = 0usize;
        return parse_single_quoted(s, &mut cursor);
    }
    Ok(s.to_string())
}

/// Resolves a single-line scalar (quoted or plain) to its
/// `JsonValue`. A quoted scalar is always a `String`, regardless of
/// what it looks like - the same "declared/explicit type wins"
/// principle this project already applies everywhere else, here
/// expressed by YAML's own quoting syntax rather than a schema.
fn resolve_scalar_value(raw: &str) -> Result<JsonValue> {
    let trimmed = raw.trim();
    // A no-op for block context (already stripped before this is
    // reached, for column-tracking reasons - see
    // `strip_anchor_prefix`'s own doc comment); needed here for flow
    // context (`{a: &x 1}`), which has no equivalent earlier step.
    if let Some(name) = anchor_name(trimmed) {
        let (rest, _) = strip_anchor_prefix(trimmed);
        let value = resolve_scalar_value(rest)?;
        record_anchor(Some(name), &value);
        return Ok(value);
    }
    if trimmed.starts_with('"') {
        let mut cursor = 0usize;
        return Ok(JsonValue::String(parse_double_quoted(
            trimmed,
            &mut cursor,
        )?));
    }
    if trimmed.starts_with('\'') {
        let mut cursor = 0usize;
        return Ok(JsonValue::String(parse_single_quoted(
            trimmed,
            &mut cursor,
        )?));
    }
    if let Some(rest) = trimmed.strip_prefix("!!str ") {
        return Ok(JsonValue::String(unquote_if_quoted(rest.trim())?));
    }
    if let Some(rest) = trimmed.strip_prefix("!!int ") {
        let text = unquote_if_quoted(rest.trim())?;
        return parse_plain_int(&text)
            .ok_or_else(|| anyhow!("invalid !!int YAML scalar: {rest:?}"));
    }
    if let Some(rest) = trimmed.strip_prefix("!!float ") {
        let text = unquote_if_quoted(rest.trim())?;
        return text
            .parse::<f64>()
            .ok()
            .and_then(json_support::Number::from_f64)
            .map(JsonValue::Number)
            .ok_or_else(|| anyhow!("invalid !!float YAML scalar: {rest:?}"));
    }
    if let Some(rest) = trimmed.strip_prefix("!!bool ") {
        let text = unquote_if_quoted(rest.trim())?;
        return parse_plain_bool(&text)
            .map(JsonValue::Bool)
            .ok_or_else(|| anyhow!("invalid !!bool YAML scalar: {rest:?}"));
    }
    if let Some(rest) = trimmed.strip_prefix('!') {
        // Any other tag (custom, or a core tag like !!null already
        // implied by a bare/empty value) - strip the tag token and
        // resolve whatever follows normally, rather than guessing at
        // tag semantics this project doesn't otherwise need.
        return match rest.find(' ') {
            Some(sp) => resolve_plain_scalar(rest[sp + 1..].trim()),
            None => Ok(JsonValue::Null),
        };
    }
    resolve_plain_scalar(trimmed)
}

fn resolve_plain_scalar(s: &str) -> Result<JsonValue> {
    if s.is_empty() || s == "~" || s.eq_ignore_ascii_case("null") {
        return Ok(JsonValue::Null);
    }
    // An anchor's own *value* is read normally (see
    // `strip_anchor_prefix`), but dereferencing it elsewhere via an
    // alias is genuinely out of scope - a clear, disclosed error
    // here rather than silently misreading the reference as a
    // literal `"*name"` string, this project's usual "no silent
    // misreading" rule applied to a real YAML feature gap instead of
    // a heuristic.
    if let Some(name) = s.strip_prefix('*')
        && !name.is_empty()
        && !name.contains(char::is_whitespace)
    {
        return resolve_alias(name);
    }
    if let Some(b) = parse_plain_bool(s) {
        return Ok(JsonValue::Bool(b));
    }
    // `Number` can't represent infinity or NaN at all (`from_f64`
    // rejects any non-finite value) - both fall back to the literal
    // source string, the same "can't losslessly represent this"
    // treatment this project already gives a handful of other edge
    // values (compare Avro's Duration logical type). A prior version
    // of this code called `.unwrap()` on `from_f64(f64::INFINITY)`
    // for the `.inf`/`-.inf` cases specifically, which - since
    // `from_f64` returns `None` for exactly this input - panicked on
    // any real YAML file containing a bare `.inf`/`-.inf` scalar, a
    // real, live, previously-untested bug found while auditing every
    // `Number`-producing call site during this project's own
    // `serde`/`serde_json` hand-roll (see docs/history's Dependency
    // footprint section).
    if matches!(
        s,
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" | "-.inf" | "-.Inf" | "-.INF"
    ) {
        return Ok(JsonValue::String(s.to_string()));
    }
    if matches!(s, ".nan" | ".NaN" | ".NAN") {
        return Ok(JsonValue::String(s.to_string()));
    }
    if let Some(n) = parse_plain_int(s) {
        return Ok(n);
    }
    if let Ok(f) = s.parse::<f64>()
        && let Some(num) = json_support::Number::from_f64(f)
    {
        return Ok(JsonValue::Number(num));
    }
    Ok(JsonValue::String(s.to_string()))
}

fn parse_plain_bool(s: &str) -> Option<bool> {
    match s {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

fn parse_plain_int(s: &str) -> Option<JsonValue> {
    let (sign, digits) = match s.strip_prefix('-') {
        Some(d) => (-1i64, d),
        None => (1i64, s.strip_prefix('+').unwrap_or(s)),
    };
    if digits.is_empty() {
        return None;
    }
    if let Some(hex) = digits.strip_prefix("0x") {
        return i64::from_str_radix(hex, 16)
            .ok()
            .map(|v| JsonValue::from(sign * v));
    }
    if let Some(oct) = digits.strip_prefix("0o") {
        return i64::from_str_radix(oct, 8)
            .ok()
            .map(|v| JsonValue::from(sign * v));
    }
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse::<i64>()
        .ok()
        .map(|v| JsonValue::from(sign * v))
        .or_else(|| digits.parse::<u64>().ok().map(JsonValue::from))
}
