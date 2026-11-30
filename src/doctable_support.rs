use super::*;

/// How many columns or table cells one document may claim; a hostile
/// `colspan`/`rowspan` can otherwise ask for billions of cells.
#[cfg(feature = "html")]
const MAX_COLUMNS: usize = 4096;
#[cfg(feature = "html")]
const MAX_SPAN: usize = 1000;
/// Cells a document's `colspan`/`rowspan` may add beyond one per source
/// cell, and how deep tables may nest: bounds that stop a few kilobytes of
/// markup from claiming gigabytes.
#[cfg(feature = "html")]
const SPAN_BUDGET: usize = 4_000_000;
#[cfg(feature = "html")]
const MAX_TABLE_DEPTH: usize = 256;
/// Names longer than this are cut.
const MAX_NAME_CHARS: usize = 60;

/// One table as it appears in the document, before naming.
pub(super) struct RawTable {
    /// What names it: a caption, an id or a heading.
    title: Option<String>,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
}

pub(super) struct ParsedTable {
    pub(super) name: String,
    pub(super) header: Vec<String>,
    pub(super) rows: Vec<Vec<String>>,
}

/// Collapses runs of whitespace (a no-break space counts) to one space.
#[cfg(feature = "html")]
fn push_text(out: &mut String, text: &str) {
    for c in text.chars() {
        if c.is_whitespace() || c == '\u{a0}' {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
}

fn clean(s: &str) -> String {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{a0}')
        .to_string()
}

/// Names the tables of a document: one table takes `stem`; several take
/// their title (shortened) or `table_N`, made unique.
pub(super) fn name_tables(tables: Vec<RawTable>, stem: &str) -> Vec<ParsedTable> {
    let single = tables.len() == 1;
    let mut used: Vec<String> = Vec::new();
    tables
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let base = if single {
                stem.to_string()
            } else {
                let title: String = t
                    .title
                    .as_deref()
                    .map(|s| s.chars().take(MAX_NAME_CHARS).collect())
                    .unwrap_or_default();
                if title.trim().is_empty() {
                    format!("table_{}", i + 1)
                } else {
                    title.trim().to_string()
                }
            };
            let mut name = base.clone();
            let mut n = 2;
            while used.iter().any(|u| u.eq_ignore_ascii_case(&name)) {
                name = format!("{base}_{n}");
                n += 1;
            }
            used.push(name.clone());
            ParsedTable {
                name,
                header: t.header,
                rows: t.rows,
            }
        })
        .collect()
}

// ---- HTML ----

/// HTML 4.01's 252 named character references plus `apos`, sorted for binary search.
#[cfg(feature = "html")]
const ENTITIES: &[(&str, u32)] = &[
    ("AElig", 198),
    ("Aacute", 193),
    ("Acirc", 194),
    ("Agrave", 192),
    ("Alpha", 913),
    ("Aring", 197),
    ("Atilde", 195),
    ("Auml", 196),
    ("Beta", 914),
    ("Ccedil", 199),
    ("Chi", 935),
    ("Dagger", 8225),
    ("Delta", 916),
    ("ETH", 208),
    ("Eacute", 201),
    ("Ecirc", 202),
    ("Egrave", 200),
    ("Epsilon", 917),
    ("Eta", 919),
    ("Euml", 203),
    ("Gamma", 915),
    ("Iacute", 205),
    ("Icirc", 206),
    ("Igrave", 204),
    ("Iota", 921),
    ("Iuml", 207),
    ("Kappa", 922),
    ("Lambda", 923),
    ("Mu", 924),
    ("Ntilde", 209),
    ("Nu", 925),
    ("OElig", 338),
    ("Oacute", 211),
    ("Ocirc", 212),
    ("Ograve", 210),
    ("Omega", 937),
    ("Omicron", 927),
    ("Oslash", 216),
    ("Otilde", 213),
    ("Ouml", 214),
    ("Phi", 934),
    ("Pi", 928),
    ("Prime", 8243),
    ("Psi", 936),
    ("Rho", 929),
    ("Scaron", 352),
    ("Sigma", 931),
    ("THORN", 222),
    ("Tau", 932),
    ("Theta", 920),
    ("Uacute", 218),
    ("Ucirc", 219),
    ("Ugrave", 217),
    ("Upsilon", 933),
    ("Uuml", 220),
    ("Xi", 926),
    ("Yacute", 221),
    ("Yuml", 376),
    ("Zeta", 918),
    ("aacute", 225),
    ("acirc", 226),
    ("acute", 180),
    ("aelig", 230),
    ("agrave", 224),
    ("alefsym", 8501),
    ("alpha", 945),
    ("amp", 38),
    ("and", 8743),
    ("ang", 8736),
    ("apos", 39),
    ("aring", 229),
    ("asymp", 8776),
    ("atilde", 227),
    ("auml", 228),
    ("bdquo", 8222),
    ("beta", 946),
    ("brvbar", 166),
    ("bull", 8226),
    ("cap", 8745),
    ("ccedil", 231),
    ("cedil", 184),
    ("cent", 162),
    ("chi", 967),
    ("circ", 710),
    ("clubs", 9827),
    ("cong", 8773),
    ("copy", 169),
    ("crarr", 8629),
    ("cup", 8746),
    ("curren", 164),
    ("dArr", 8659),
    ("dagger", 8224),
    ("darr", 8595),
    ("deg", 176),
    ("delta", 948),
    ("diams", 9830),
    ("divide", 247),
    ("eacute", 233),
    ("ecirc", 234),
    ("egrave", 232),
    ("empty", 8709),
    ("emsp", 8195),
    ("ensp", 8194),
    ("epsilon", 949),
    ("equiv", 8801),
    ("eta", 951),
    ("eth", 240),
    ("euml", 235),
    ("euro", 8364),
    ("exist", 8707),
    ("fnof", 402),
    ("forall", 8704),
    ("frac12", 189),
    ("frac14", 188),
    ("frac34", 190),
    ("frasl", 8260),
    ("gamma", 947),
    ("ge", 8805),
    ("gt", 62),
    ("hArr", 8660),
    ("harr", 8596),
    ("hearts", 9829),
    ("hellip", 8230),
    ("iacute", 237),
    ("icirc", 238),
    ("iexcl", 161),
    ("igrave", 236),
    ("image", 8465),
    ("infin", 8734),
    ("int", 8747),
    ("iota", 953),
    ("iquest", 191),
    ("isin", 8712),
    ("iuml", 239),
    ("kappa", 954),
    ("lArr", 8656),
    ("lambda", 955),
    ("lang", 9001),
    ("laquo", 171),
    ("larr", 8592),
    ("lceil", 8968),
    ("ldquo", 8220),
    ("le", 8804),
    ("lfloor", 8970),
    ("lowast", 8727),
    ("loz", 9674),
    ("lrm", 8206),
    ("lsaquo", 8249),
    ("lsquo", 8216),
    ("lt", 60),
    ("macr", 175),
    ("mdash", 8212),
    ("micro", 181),
    ("middot", 183),
    ("minus", 8722),
    ("mu", 956),
    ("nabla", 8711),
    ("nbsp", 160),
    ("ndash", 8211),
    ("ne", 8800),
    ("ni", 8715),
    ("not", 172),
    ("notin", 8713),
    ("nsub", 8836),
    ("ntilde", 241),
    ("nu", 957),
    ("oacute", 243),
    ("ocirc", 244),
    ("oelig", 339),
    ("ograve", 242),
    ("oline", 8254),
    ("omega", 969),
    ("omicron", 959),
    ("oplus", 8853),
    ("or", 8744),
    ("ordf", 170),
    ("ordm", 186),
    ("oslash", 248),
    ("otilde", 245),
    ("otimes", 8855),
    ("ouml", 246),
    ("para", 182),
    ("part", 8706),
    ("permil", 8240),
    ("perp", 8869),
    ("phi", 966),
    ("pi", 960),
    ("piv", 982),
    ("plusmn", 177),
    ("pound", 163),
    ("prime", 8242),
    ("prod", 8719),
    ("prop", 8733),
    ("psi", 968),
    ("quot", 34),
    ("rArr", 8658),
    ("radic", 8730),
    ("rang", 9002),
    ("raquo", 187),
    ("rarr", 8594),
    ("rceil", 8969),
    ("rdquo", 8221),
    ("real", 8476),
    ("reg", 174),
    ("rfloor", 8971),
    ("rho", 961),
    ("rlm", 8207),
    ("rsaquo", 8250),
    ("rsquo", 8217),
    ("sbquo", 8218),
    ("scaron", 353),
    ("sdot", 8901),
    ("sect", 167),
    ("shy", 173),
    ("sigma", 963),
    ("sigmaf", 962),
    ("sim", 8764),
    ("spades", 9824),
    ("sub", 8834),
    ("sube", 8838),
    ("sum", 8721),
    ("sup", 8835),
    ("sup1", 185),
    ("sup2", 178),
    ("sup3", 179),
    ("supe", 8839),
    ("szlig", 223),
    ("tau", 964),
    ("there4", 8756),
    ("theta", 952),
    ("thetasym", 977),
    ("thinsp", 8201),
    ("thorn", 254),
    ("tilde", 732),
    ("times", 215),
    ("trade", 8482),
    ("uArr", 8657),
    ("uacute", 250),
    ("uarr", 8593),
    ("ucirc", 251),
    ("ugrave", 249),
    ("uml", 168),
    ("upsih", 978),
    ("upsilon", 965),
    ("uuml", 252),
    ("weierp", 8472),
    ("xi", 958),
    ("yacute", 253),
    ("yen", 165),
    ("yuml", 255),
    ("zeta", 950),
    ("zwj", 8205),
    ("zwnj", 8204),
];

/// Replaces character references with the characters they name; one that
/// isn't recognized stays as written.
#[cfg(feature = "html")]
fn decode_entities(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('&') {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // `&` + at most 32 reference characters + `;`
        let end = rest
            .char_indices()
            .take(34)
            .find(|&(_, c)| c == ';')
            .map(|(i, _)| i);
        let decoded = end.and_then(|end| {
            let body = &rest[1..end];
            if let Some(num) = body.strip_prefix('#') {
                let code = match num.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => num.parse().ok(),
                }?;
                // Numeric references to the C1 block mean Windows-1252.
                let code = match code {
                    0x80..=0x9F => codepage_support::table("windows-1252")
                        .map(|t| u32::from(t[code as usize]))
                        .unwrap_or(code),
                    0 => 0xFFFD,
                    c => c,
                };
                char::from_u32(code).map(|c| (c, end))
            } else {
                ENTITIES
                    .binary_search_by(|(name, _)| (*name).cmp(body))
                    .ok()
                    .and_then(|i| char::from_u32(ENTITIES[i].1))
                    .map(|c| (c, end))
            }
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// The first case-insensitive occurrence of `needle` at or after `from`.
#[cfg(feature = "html")]
fn find_ci(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
        .map(|p| from + p)
}

#[cfg(feature = "html")]
struct Cell {
    text: String,
    header: bool,
    colspan: usize,
    rowspan: usize,
}

#[cfg(feature = "html")]
struct RowBuf {
    cells: Vec<Cell>,
    in_head: bool,
}

/// A table being read; tables nest, so these stack.
#[cfg(feature = "html")]
struct Ctx {
    order: usize,
    id: Option<String>,
    caption: String,
    rows: Vec<RowBuf>,
    row: Option<RowBuf>,
    cell: Option<Cell>,
    in_caption: bool,
    in_head: bool,
    has_nested: bool,
}

#[cfg(feature = "html")]
impl Ctx {
    fn close_cell(&mut self) {
        if let Some(mut cell) = self.cell.take() {
            cell.text = clean(&cell.text);
            self.row
                .get_or_insert_with(|| RowBuf {
                    cells: Vec::new(),
                    in_head: self.in_head,
                })
                .cells
                .push(cell);
        }
    }

    fn close_row(&mut self) {
        self.close_cell();
        if let Some(row) = self.row.take()
            && !row.cells.is_empty()
        {
            self.rows.push(row);
        }
    }
}

/// Tags that end a line of text: a space goes between what they separate.
#[cfg(feature = "html")]
fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "br" | "p"
            | "div"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "hr"
            | "pre"
            | "blockquote"
            | "section"
            | "article"
    )
}

#[cfg(feature = "html")]
fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

#[cfg(feature = "html")]
fn span_attr(attrs: &[(String, String)], name: &str) -> usize {
    attr(attrs, name)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, MAX_SPAN)
}

/// Turns a finished table's rows into a grid, expanding `colspan` and
/// `rowspan`, and splits off the header.
#[cfg(feature = "html")]
fn build_table(ctx: Ctx, budget: &mut usize) -> Option<RawTable> {
    let Ctx {
        id, caption, rows, ..
    } = ctx;
    if rows.is_empty() {
        return None;
    }
    let mut grid: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    // For each column, how many more rows a cell above still covers.
    let mut carried: Vec<(usize, String)> = Vec::new();
    for row in &rows {
        let mut out: Vec<String> = Vec::new();
        let mut col = 0usize;
        let fill = |out: &mut Vec<String>, col: &mut usize, carried: &mut Vec<(usize, String)>| {
            while let Some((left, text)) = carried.get_mut(*col) {
                if *left == 0 {
                    break;
                }
                *left -= 1;
                out.push(text.clone());
                *col += 1;
            }
        };
        for cell in &row.cells {
            fill(&mut out, &mut col, &mut carried);
            // A span costs the cells it adds; past the budget it's one.
            let extra = cell.colspan * cell.rowspan - 1;
            let (colspan, rowspan) = if extra <= *budget {
                *budget -= extra;
                (cell.colspan, cell.rowspan)
            } else {
                (1, 1)
            };
            for _ in 0..colspan {
                if col >= MAX_COLUMNS {
                    break;
                }
                if carried.len() <= col {
                    carried.resize(col + 1, (0, String::new()));
                }
                carried[col] = (rowspan - 1, cell.text.clone());
                out.push(cell.text.clone());
                col += 1;
            }
        }
        fill(&mut out, &mut col, &mut carried);
        grid.push(out);
    }
    let width = grid.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return None;
    }
    for row in &mut grid {
        row.resize(width, String::new());
    }
    // The header: the `<thead>` rows, else the leading all-`<th>` rows.
    let in_thead = rows.iter().take_while(|r| r.in_head).count();
    let mut n_head = if in_thead > 0 {
        in_thead
    } else {
        rows.iter()
            .take_while(|r| r.cells.iter().all(|c| c.header))
            .count()
    };
    if in_thead == 0 && n_head >= rows.len() {
        // Every row is made of `<th>`: the first is the header.
        n_head = 1;
    }
    if n_head >= rows.len() {
        return None; // no data rows
    }
    let mut header = Vec::with_capacity(width);
    for j in 0..width {
        let mut parts: Vec<&str> = Vec::new();
        for row in grid.iter().take(n_head) {
            let part = row[j].as_str();
            if !part.is_empty() && parts.last() != Some(&part) {
                parts.push(part);
            }
        }
        header.push(if parts.is_empty() {
            format!("column_{}", j + 1)
        } else {
            parts.join(" / ")
        });
    }
    let data = grid.split_off(n_head);
    let title = {
        let c = clean(&caption);
        if !c.is_empty() {
            Some(c)
        } else {
            id.filter(|i| !i.is_empty())
        }
    };
    Some(RawTable {
        title,
        header,
        rows: data,
    })
}

/// Every table in an HTML document, in document order.
#[cfg(feature = "html")]
pub(super) fn parse_html(text: &str) -> Vec<RawTable> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<Ctx> = Vec::new();
    let mut done: Vec<(usize, RawTable)> = Vec::new();
    let mut next_order = 0usize;
    let mut span_budget = SPAN_BUDGET;
    // `<table>`s past the nesting limit are ignored, with their ends.
    let mut ignored_tables = 0usize;
    // Text accumulates between tags, then goes to the cell (or caption).
    let mut pending = String::new();

    macro_rules! flush_text {
        () => {
            if !pending.is_empty() {
                if let Some(top) = stack.last_mut() {
                    let text = decode_entities(&pending);
                    if top.in_caption {
                        push_text(&mut top.caption, &text);
                    } else if let Some(cell) = top.cell.as_mut() {
                        push_text(&mut cell.text, &text);
                    }
                }
                pending.clear();
            }
        };
    }

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let end = text[i..].find('<').map_or(bytes.len(), |p| i + p);
            // Only text inside a table matters; skip the rest quickly.
            if !stack.is_empty() {
                pending.push_str(&text[i..end]);
            }
            i = end;
            continue;
        }
        let rest = &text[i..];
        if rest.starts_with("<!--") {
            i = rest.find("-->").map_or(bytes.len(), |p| i + p + 3);
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>").map_or(bytes.len(), |p| i + p + 3);
            if !stack.is_empty() {
                pending.push_str(&text[i + 9..end.saturating_sub(3).max(i + 9)]);
            }
            i = end;
            continue;
        }
        let next = bytes.get(i + 1).copied().unwrap_or(0);
        if next == b'!' || next == b'?' {
            i = rest.find('>').map_or(bytes.len(), |p| i + p + 1);
            continue;
        }
        let closing = next == b'/';
        let name_start = i + 1 + usize::from(closing);
        if !bytes.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
            // A lone `<` is text.
            if !stack.is_empty() {
                pending.push('<');
            }
            i += 1;
            continue;
        }
        let mut j = name_start;
        while j < bytes.len() && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'/' | b'>')
        {
            j += 1;
        }
        let name = text[name_start..j].to_ascii_lowercase();
        // Attributes, up to the tag's closing `>`.
        let mut attrs: Vec<(String, String)> = Vec::new();
        loop {
            while j < bytes.len() && (bytes[j].is_ascii_whitespace() || bytes[j] == b'/') {
                j += 1;
            }
            if j >= bytes.len() {
                break;
            }
            if bytes[j] == b'>' {
                j += 1;
                break;
            }
            let key_start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'=' | b'>' | b'/')
            {
                j += 1;
            }
            let key = text[key_start..j].to_ascii_lowercase();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut value = String::new();
            if bytes.get(j) == Some(&b'=') {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                match bytes.get(j) {
                    Some(&q @ (b'"' | b'\'')) => {
                        let from = j + 1;
                        let to = text[from..]
                            .find(q as char)
                            .map_or(bytes.len(), |p| from + p);
                        value = decode_entities(&text[from..to]).into_owned();
                        j = (to + 1).min(bytes.len());
                    }
                    _ => {
                        let from = j;
                        while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>'
                        {
                            j += 1;
                        }
                        value = decode_entities(&text[from..j]).into_owned();
                    }
                }
            }
            if !key.is_empty() {
                attrs.push((key, value));
            }
        }
        i = j;
        if !closing && matches!(name.as_str(), "script" | "style" | "textarea" | "title") {
            // Raw text: nothing inside is markup.
            let close = format!("</{name}");
            let end = find_ci(bytes, close.as_bytes(), i).unwrap_or(bytes.len());
            i = text[end..].find('>').map_or(bytes.len(), |p| end + p + 1);
            continue;
        }

        flush_text!();
        if !closing {
            match name.as_str() {
                "table" if stack.len() >= MAX_TABLE_DEPTH => ignored_tables += 1,
                "table" => {
                    if let Some(top) = stack.last_mut() {
                        top.has_nested = true;
                    }
                    stack.push(Ctx {
                        order: next_order,
                        id: attr(&attrs, "id").map(str::to_string),
                        caption: String::new(),
                        rows: Vec::new(),
                        row: None,
                        cell: None,
                        in_caption: false,
                        in_head: false,
                        has_nested: false,
                    });
                    next_order += 1;
                }
                _ => {
                    let Some(top) = stack.last_mut() else {
                        continue;
                    };
                    match name.as_str() {
                        "caption" => top.in_caption = true,
                        "thead" => {
                            top.close_row();
                            top.in_head = true;
                        }
                        "tbody" | "tfoot" => {
                            top.close_row();
                            top.in_head = false;
                        }
                        "tr" => {
                            top.close_row();
                            top.row = Some(RowBuf {
                                cells: Vec::new(),
                                in_head: top.in_head,
                            });
                        }
                        "td" | "th" => {
                            top.close_cell();
                            top.cell = Some(Cell {
                                text: String::new(),
                                header: name == "th",
                                colspan: span_attr(&attrs, "colspan"),
                                rowspan: span_attr(&attrs, "rowspan"),
                            });
                        }
                        n if is_block_tag(n) => {
                            if let Some(cell) = top.cell.as_mut() {
                                push_text(&mut cell.text, " ");
                            }
                        }
                        _ => {}
                    }
                }
            }
        } else {
            match name.as_str() {
                "table" if ignored_tables > 0 => ignored_tables -= 1,
                "table" => {
                    if let Some(mut ctx) = stack.pop() {
                        ctx.close_row();
                        let order = ctx.order;
                        let nested = ctx.has_nested;
                        if !nested && let Some(t) = build_table(ctx, &mut span_budget) {
                            done.push((order, t));
                        }
                    }
                }
                _ => {
                    let Some(top) = stack.last_mut() else {
                        continue;
                    };
                    match name.as_str() {
                        "caption" => top.in_caption = false,
                        "td" | "th" => top.close_cell(),
                        "tr" => top.close_row(),
                        "thead" | "tbody" | "tfoot" => {
                            top.close_row();
                            top.in_head = false;
                        }
                        n if is_block_tag(n) => {
                            if let Some(cell) = top.cell.as_mut() {
                                push_text(&mut cell.text, " ");
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    flush_text!();
    // A table left open at the end of the document still counts.
    while let Some(mut ctx) = stack.pop() {
        ctx.close_row();
        let order = ctx.order;
        if !ctx.has_nested
            && let Some(t) = build_table(ctx, &mut span_budget)
        {
            done.push((order, t));
        }
    }
    done.sort_by_key(|(order, _)| *order);
    done.into_iter().map(|(_, t)| t).collect()
}

// ---- Markdown ----

/// A pipe-table row split into cells: the optional outer pipes dropped,
/// `\|` kept as a literal pipe, each cell trimmed.
#[cfg(feature = "markdown")]
fn split_row(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '|' => {
                cells.push(clean(&cur));
                cur.clear();
            }
            c => cur.push(c),
        }
    }
    // Text after the last pipe is a cell; nothing after it is the
    // optional closing pipe.
    if !cur.trim().is_empty() || !line.ends_with('|') {
        cells.push(clean(&cur));
    }
    cells
}

/// A delimiter cell: dashes with an optional colon at either end.
#[cfg(feature = "markdown")]
fn is_delimiter_cell(cell: &str) -> bool {
    let c = cell.strip_prefix(':').unwrap_or(cell);
    let c = c.strip_suffix(':').unwrap_or(c);
    !c.is_empty() && c.bytes().all(|b| b == b'-')
}

#[cfg(feature = "markdown")]
fn starts_block(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') || t.starts_with('>') || t.starts_with("```") || t.starts_with("~~~")
}

/// An ATX heading's text (`## Title ##`).
#[cfg(feature = "markdown")]
fn atx_heading(line: &str) -> Option<String> {
    let t = line.trim_start();
    let hashes = t.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &t[hashes..];
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    Some(text.to_string())
}

/// Every pipe table in a Markdown document, in order.
#[cfg(feature = "markdown")]
pub(super) fn parse_markdown(text: &str) -> Vec<RawTable> {
    let lines: Vec<&str> = text.lines().collect();
    let mut tables = Vec::new();
    let mut heading: Option<String> = None;
    let mut fence: Option<(char, usize)> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        // Fenced code is not Markdown.
        if let Some((ch, len)) = fence {
            let run = trimmed.chars().take_while(|&c| c == ch).count();
            if run >= len && trimmed[run..].trim().is_empty() {
                fence = None;
            }
            i += 1;
            continue;
        }
        if let Some(ch) = ['`', '~']
            .into_iter()
            .find(|&c| trimmed.chars().take_while(|&x| x == c).count() >= 3)
        {
            fence = Some((ch, trimmed.chars().take_while(|&x| x == ch).count()));
            i += 1;
            continue;
        }
        if let Some(h) = atx_heading(line) {
            heading = (!h.is_empty()).then_some(h);
            i += 1;
            continue;
        }
        // A table starts at a header row that a delimiter row follows.
        if i + 1 < lines.len() && (line.contains('|') || lines[i + 1].contains('|')) {
            let header = split_row(line);
            let delim = split_row(lines[i + 1]);
            if !header.is_empty()
                && header.len() == delim.len()
                && delim.iter().all(|c| is_delimiter_cell(c))
                && !line.trim().is_empty()
            {
                let width = header.len();
                let mut rows: Vec<Vec<String>> = Vec::new();
                let mut j = i + 2;
                while j < lines.len() && !lines[j].trim().is_empty() && !starts_block(lines[j]) {
                    let mut cells = split_row(lines[j]);
                    cells.resize(width, String::new());
                    rows.push(cells);
                    j += 1;
                }
                let header: Vec<String> = header
                    .into_iter()
                    .enumerate()
                    .map(|(k, h)| {
                        if h.is_empty() {
                            format!("column_{}", k + 1)
                        } else {
                            h
                        }
                    })
                    .collect();
                tables.push(RawTable {
                    title: heading.clone(),
                    header,
                    rows,
                });
                i = j;
                continue;
            }
        }
        // A setext heading: a text line over `===` or `---`.
        if i + 1 < lines.len() && !line.trim().is_empty() && !line.contains('|') {
            let under = lines[i + 1].trim();
            if !under.is_empty()
                && (under.bytes().all(|b| b == b'=') || under.bytes().all(|b| b == b'-'))
            {
                heading = Some(clean(line));
            }
        }
        i += 1;
    }
    tables
}

// ---- reading a file ----

fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))
}

pub(super) fn parse_file(path: &Path, html: bool, stem: &str) -> Result<Vec<ParsedTable>> {
    let text = read_text(path)?;
    let raw = if html {
        #[cfg(feature = "html")]
        {
            parse_html(&text)
        }
        #[cfg(not(feature = "html"))]
        {
            bail!("HTML table support isn't compiled in - rebuild with --features html")
        }
    } else {
        #[cfg(feature = "markdown")]
        {
            parse_markdown(&text)
        }
        #[cfg(not(feature = "markdown"))]
        {
            bail!("Markdown table support isn't compiled in - rebuild with --features markdown")
        }
    };
    if raw.is_empty() {
        bail!(
            "{path:?} has no {} tables with data rows",
            if html { "HTML" } else { "Markdown pipe" }
        );
    }
    Ok(name_tables(raw, stem))
}

/// A cell's value, or `None` when it's empty or a missing-value token.
fn cell_value(cell: &str) -> Option<&str> {
    let t = cell.trim();
    (!t.is_empty() && !is_missing_sentinel(t)).then_some(t)
}

pub(crate) fn columns_from_tables(
    path: &Path,
    html: bool,
    stem: &str,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let tables = parse_file(path, html, stem)?;
    Ok(tables
        .into_iter()
        .map(|t| {
            let total = nrows.map_or(t.rows.len(), |n| n.min(t.rows.len()));
            let profiles = t
                .header
                .into_iter()
                .enumerate()
                .map(|(j, name)| {
                    let mut state = ColumnAccumulatorState::new();
                    for row in t.rows.iter().take(total) {
                        if let Some(v) = row.get(j).and_then(|c| cell_value(c)) {
                            state.push(v.to_string(), n_samples);
                        }
                    }
                    state.into_profile(name, total)
                })
                .collect();
            (t.name, profiles)
        })
        .collect())
}

pub(crate) fn stream_table_rows_for_sql(
    path: &Path,
    html: bool,
    table_name: &str,
    nrows: Option<usize>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    // A lone table takes the file's name, so asking for the same name as
    // the stem finds it; with several tables the names come from titles.
    let tables = parse_file(path, html, table_name)?;
    let single = tables.len() == 1;
    for t in tables {
        if !(single || t.name == table_name) {
            continue;
        }
        for row in t.rows.iter().take(nrows.unwrap_or(usize::MAX)) {
            if sink.done {
                break;
            }
            let values = (0..t.header.len())
                .map(|j| row.get(j).and_then(|c| cell_value(c)).map(str::to_string))
                .collect();
            sink.accept(values)?;
        }
        return Ok(());
    }
    bail!("{path:?} has no table named {table_name:?}")
}

/// Whether a file has at least one table worth reading - the gate that
/// keeps an ordinary README or web page from being claimed as data.
pub(crate) fn contains_table(path: &Path, html: bool) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if html {
        return bytes.windows(7).any(|w| {
            w[..6].eq_ignore_ascii_case(b"<table") && (w[6] == b'>' || w[6].is_ascii_whitespace())
        });
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut previous_has_pipe = false;
    for line in text.lines() {
        let t = line.trim();
        let is_delim_row = t.contains('|')
            && t.contains('-')
            && t.bytes()
                .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'));
        if is_delim_row && previous_has_pipe {
            return true;
        }
        previous_has_pipe = t.contains('|');
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "html")]
    fn html(text: &str) -> Vec<ParsedTable> {
        name_tables(parse_html(text), "doc")
    }

    #[cfg(feature = "html")]
    #[test]
    fn header_rows_spans_and_entities() {
        let t = html(
            "<table><caption>Sales &amp; costs</caption>\
                 <thead><tr><th rowspan=2>Region<th colspan=2>2024</tr>\
                 <tr><th>Q1<th>Q2</tr></thead>\
                 <tbody><tr><td>North<td>1,200<td>&lt;5\
                 <tr><td>South<td colspan=2>n/a</table>",
        );
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].name, "doc");
        assert_eq!(t[0].header, ["Region", "2024 / Q1", "2024 / Q2"]);
        assert_eq!(t[0].rows[0], ["North", "1,200", "<5"]);
        // A cell spanning two columns appears in both.
        assert_eq!(t[0].rows[1], ["South", "n/a", "n/a"]);
    }

    #[cfg(feature = "html")]
    #[test]
    fn rowspan_carries_a_cell_down_and_a_headerless_table_is_numbered() {
        let t = html("<table><tr><td rowspan=2>a<td>b<tr><td>c</table>");
        assert_eq!(t[0].header, ["column_1", "column_2"]);
        assert_eq!(t[0].rows, [["a", "b"], ["a", "c"]]);
    }

    #[cfg(feature = "html")]
    #[test]
    fn nested_tables_make_the_outer_one_layout() {
        let t = html(
            "<table id=layout><tr><td><table id=data><tr><th>x<th>y<tr><td>1<td>2</table></table>\
                 <table><tr><th>p<tr><td>9</table>",
        );
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].name, "data");
        assert_eq!(t[1].name, "table_2");
    }

    #[cfg(feature = "html")]
    #[test]
    fn script_style_comments_and_odd_markup_are_ignored() {
        let t = html(
            "<!-- <table> --><script>var t = '<table><tr><td>x</td></tr></table>';</script>\
                 <table><tr><th>a<th>b</tr><tr><td><b>1</b> <i>one</i><br>x<td><a href='?q=1&amp;r=2'>2</a></tr>",
        );
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].rows[0], ["1 one x", "2"]);
    }

    #[cfg(feature = "html")]
    #[test]
    fn entities_decode_by_name_number_and_hex() {
        assert_eq!(
            decode_entities("a&nbsp;b &eacute;&#233;&#xE9; &bogus; &amp;amp"),
            "a\u{a0}b ééé &bogus; &amp"
        );
        // Numeric references in the C1 block mean Windows-1252.
        assert_eq!(decode_entities("&#150;&#128;"), "\u{2013}\u{20ac}");
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn pipe_tables_with_alignment_escapes_and_padding() {
        let t = name_tables(
            parse_markdown(
                "# Results\n\n| name | score |\n|:-----|------:|\n| a \\| b | 1 |\n| c |\n| d | 2 | extra |\n\ntext\n",
            ),
            "doc",
        );
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].header, ["name", "score"]);
        assert_eq!(t[0].rows, [["a | b", "1"], ["c", ""], ["d", "2"]]);
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn markdown_tables_are_named_for_their_heading_and_code_is_skipped() {
        let t = name_tables(
            parse_markdown(
                "## First\n\na|b\n-|-\n1|2\n\n```\n| x | y |\n|---|---|\n| 1 | 2 |\n```\n\nSecond\n------\n\n| c |\n|---|\n| 3 |\n",
            ),
            "doc",
        );
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].name, "First");
        assert_eq!(t[1].name, "Second");
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn a_delimiter_row_of_the_wrong_width_is_not_a_table() {
        assert!(parse_markdown("| a | b |\n|---|\n| 1 | 2 |\n").is_empty());
        assert!(parse_markdown("just text\n---\nmore\n").is_empty());
    }
}
