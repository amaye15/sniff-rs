
use super::*;

const PAGE: usize = 4096;
/// The most a table leaf cell keeps in its own page before spilling to
/// overflow pages (`U - 35`, with usable size `U` = the page size).
const MAX_LOCAL: usize = PAGE - 35;
/// The least it keeps when it does spill: `((U - 12) * 32 / 255) - 23`.
const MIN_LOCAL: usize = (PAGE - 12) * 32 / 255 - 23;
/// Most children per interior page: a cell is at most 4 + 9 bytes, and
/// 200 of them with their 2-byte pointers fit well inside a page.
const MAX_CHILDREN: usize = 200;

#[derive(Clone, Debug)]
pub(crate) enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

pub(crate) struct Table {
    pub(crate) name: String,
    /// The `CREATE TABLE` statement stored in `sqlite_master`.
    pub(crate) sql: String,
    /// `(rowid, values)`; a rowid alias column holds `Null`.
    pub(crate) rows: Vec<(i64, Vec<Val>)>,
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    if v > 0x00FF_FFFF_FFFF_FFFF {
        // Nine bytes: eight 7-bit groups, then a full byte.
        let mut buf = [0u8; 9];
        buf[8] = (v & 0xFF) as u8;
        v >>= 8;
        for i in (0..8).rev() {
            buf[i] = ((v & 0x7F) as u8) | 0x80;
            v >>= 7;
        }
        out.extend_from_slice(&buf);
        return;
    }
    let mut tmp = [0u8; 9];
    let mut n = 0;
    loop {
        tmp[n] = (v & 0x7F) as u8;
        v >>= 7;
        n += 1;
        if v == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(tmp[i] | if i > 0 { 0x80 } else { 0 });
    }
}

fn varint_len(v: u64) -> usize {
    let mut out = Vec::with_capacity(9);
    varint(v, &mut out);
    out.len()
}

/// One row in SQLite's record format: a header of serial types, then
/// the values.
fn record(values: &[Val]) -> Vec<u8> {
    let mut types: Vec<u64> = Vec::with_capacity(values.len());
    let mut body: Vec<u8> = Vec::new();
    for v in values {
        match v {
            Val::Null => types.push(0),
            Val::Int(0) => types.push(8),
            Val::Int(1) => types.push(9),
            Val::Int(i) => {
                let i = *i;
                if (-128..=127).contains(&i) {
                    types.push(1);
                    body.push(i as u8);
                } else if (-32768..=32767).contains(&i) {
                    types.push(2);
                    body.extend_from_slice(&(i as i16).to_be_bytes());
                } else if (-8_388_608..=8_388_607).contains(&i) {
                    types.push(3);
                    body.extend_from_slice(&(i as i32).to_be_bytes()[1..]);
                } else if (-2_147_483_648..=2_147_483_647).contains(&i) {
                    types.push(4);
                    body.extend_from_slice(&(i as i32).to_be_bytes());
                } else if (-140_737_488_355_328..=140_737_488_355_327).contains(&i) {
                    types.push(5);
                    body.extend_from_slice(&i.to_be_bytes()[2..]);
                } else {
                    types.push(6);
                    body.extend_from_slice(&i.to_be_bytes());
                }
            }
            Val::Real(f) => {
                types.push(7);
                body.extend_from_slice(&f.to_be_bytes());
            }
            Val::Text(s) => {
                types.push(13 + 2 * s.len() as u64);
                body.extend_from_slice(s.as_bytes());
            }
        }
    }
    let types_len: usize = types.iter().map(|t| varint_len(*t)).sum();
    // The header length counts its own varint.
    let mut header_len = types_len + 1;
    if varint_len(header_len as u64) != 1 {
        header_len = types_len + varint_len((types_len + 2) as u64);
    }
    let mut out = Vec::with_capacity(header_len + body.len());
    varint(header_len as u64, &mut out);
    for t in &types {
        varint(*t, &mut out);
    }
    out.extend_from_slice(&body);
    out
}

fn new_page(pages: &mut Vec<Vec<u8>>) -> u32 {
    pages.push(vec![0u8; PAGE]);
    pages.len() as u32
}

/// A table b-tree over `rows`; returns its root page number. Pages are
/// appended to `pages` (page `n` is `pages[n - 1]`).
fn build_tree(pages: &mut Vec<Vec<u8>>, rows: &[(i64, Vec<u8>)]) -> Result<u32> {
    // (page number, largest rowid in it) of each leaf.
    let mut level: Vec<(u32, i64)> = Vec::new();
    let mut cells: Vec<(i64, Vec<u8>)> = Vec::new();
    let mut used = 0usize;
    let flush =
        |pages: &mut Vec<Vec<u8>>, cells: &mut Vec<(i64, Vec<u8>)>, level: &mut Vec<(u32, i64)>| {
            let no = new_page(pages);
            let page = &mut pages[no as usize - 1];
            page[0] = 0x0D;
            page[3..5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
            let mut top = PAGE;
            for (i, (_, cell)) in cells.iter().enumerate() {
                top -= cell.len();
                page[top..top + cell.len()].copy_from_slice(cell);
                page[8 + 2 * i..10 + 2 * i].copy_from_slice(&(top as u16).to_be_bytes());
            }
            page[5..7].copy_from_slice(&(top as u16).to_be_bytes());
            level.push((no, cells.last().map_or(0, |c| c.0)));
            cells.clear();
        };
    for (rowid, payload) in rows {
        let p = payload.len();
        let local = if p <= MAX_LOCAL {
            p
        } else {
            let k = MIN_LOCAL + (p - MIN_LOCAL) % (PAGE - 4);
            if k <= MAX_LOCAL { k } else { MIN_LOCAL }
        };
        let mut cell = Vec::with_capacity(local + 24);
        varint(p as u64, &mut cell);
        varint(*rowid as u64, &mut cell);
        cell.extend_from_slice(&payload[..local]);
        if local < p {
            // Overflow pages hold the rest, chained.
            let chunks: Vec<&[u8]> = payload[local..].chunks(PAGE - 4).collect();
            let first = pages.len() as u32 + 1;
            for (i, chunk) in chunks.iter().enumerate() {
                let no = new_page(pages);
                let next = if i + 1 < chunks.len() { no + 1 } else { 0 };
                let page = &mut pages[no as usize - 1];
                page[0..4].copy_from_slice(&next.to_be_bytes());
                page[4..4 + chunk.len()].copy_from_slice(chunk);
            }
            cell.extend_from_slice(&first.to_be_bytes());
        }
        if used + cell.len() + 2 > PAGE - 8 && !cells.is_empty() {
            flush(pages, &mut cells, &mut level);
            used = 0;
        }
        used += cell.len() + 2;
        cells.push((*rowid, cell));
    }
    // The last (possibly only, possibly empty) leaf.
    flush(pages, &mut cells, &mut level);
    // Interior levels until one page is left.
    while level.len() > 1 {
        let groups = level.len().div_ceil(MAX_CHILDREN);
        let base = level.len() / groups;
        let extra = level.len() % groups;
        let mut next: Vec<(u32, i64)> = Vec::new();
        let mut at = 0;
        for g in 0..groups {
            let n = base + usize::from(g < extra);
            let children = &level[at..at + n];
            at += n;
            let no = new_page(pages);
            let page = &mut pages[no as usize - 1];
            page[0] = 0x05;
            page[3..5].copy_from_slice(&((n - 1) as u16).to_be_bytes());
            let mut top = PAGE;
            for (i, (child, max)) in children[..n - 1].iter().enumerate() {
                let mut cell = child.to_be_bytes().to_vec();
                varint(*max as u64, &mut cell);
                top -= cell.len();
                page[top..top + cell.len()].copy_from_slice(&cell);
                page[12 + 2 * i..14 + 2 * i].copy_from_slice(&(top as u16).to_be_bytes());
            }
            page[5..7].copy_from_slice(&(top as u16).to_be_bytes());
            page[8..12].copy_from_slice(&children[n - 1].0.to_be_bytes());
            next.push((no, children[n - 1].1));
        }
        level = next;
    }
    Ok(level[0].0)
}

/// The whole database: tables first (each with its rows), then views.
pub(crate) fn write_database(tables: &[Table], views: &[(String, String)]) -> Result<Vec<u8>> {
    let mut pages: Vec<Vec<u8>> = Vec::new();
    new_page(&mut pages); // page 1: sqlite_master, filled last
    let mut master: Vec<(i64, Vec<u8>)> = Vec::new();
    for t in tables {
        let rows: Vec<(i64, Vec<u8>)> = t.rows.iter().map(|(id, v)| (*id, record(v))).collect();
        let root = build_tree(&mut pages, &rows)?;
        master.push((
            master.len() as i64 + 1,
            record(&[
                Val::Text("table".into()),
                Val::Text(t.name.clone()),
                Val::Text(t.name.clone()),
                Val::Int(i64::from(root)),
                Val::Text(t.sql.clone()),
            ]),
        ));
    }
    for (name, sql) in views {
        master.push((
            master.len() as i64 + 1,
            record(&[
                Val::Text("view".into()),
                Val::Text(name.clone()),
                Val::Text(name.clone()),
                Val::Int(0),
                Val::Text(sql.clone()),
            ]),
        ));
    }
    // Page 1 holds the header and the schema table's single leaf.
    let mut cells: Vec<Vec<u8>> = Vec::new();
    let mut used = 0;
    for (rowid, payload) in &master {
        let mut cell = Vec::new();
        varint(payload.len() as u64, &mut cell);
        varint(*rowid as u64, &mut cell);
        cell.extend_from_slice(payload);
        used += cell.len() + 2;
        cells.push(cell);
    }
    if used > PAGE - 100 - 8 || master.iter().any(|(_, p)| p.len() > MAX_LOCAL) {
        bail!("the schema of the export does not fit on one page");
    }
    {
        let page = &mut pages[0];
        page[100] = 0x0D;
        page[103..105].copy_from_slice(&(cells.len() as u16).to_be_bytes());
        let mut top = PAGE;
        for (i, cell) in cells.iter().enumerate() {
            top -= cell.len();
            page[top..top + cell.len()].copy_from_slice(cell);
            page[108 + 2 * i..110 + 2 * i].copy_from_slice(&(top as u16).to_be_bytes());
        }
        page[105..107].copy_from_slice(&(top as u16).to_be_bytes());
        page[..16].copy_from_slice(b"SQLite format 3\0");
        page[16..18].copy_from_slice(&(PAGE as u16).to_be_bytes());
        page[18] = 1; // file format write version
        page[19] = 1; // read version
        page[20] = 0; // reserved bytes per page
        page[21] = 64; // maximum embedded payload fraction
        page[22] = 32; // minimum embedded payload fraction
        page[23] = 32; // leaf payload fraction
        page[24..28].copy_from_slice(&1u32.to_be_bytes()); // file change counter
    }
    let total = pages.len() as u32;
    {
        let page = &mut pages[0];
        page[28..32].copy_from_slice(&total.to_be_bytes()); // size in pages
        page[40..44].copy_from_slice(&1u32.to_be_bytes()); // schema cookie
        page[44..48].copy_from_slice(&4u32.to_be_bytes()); // schema format
        page[56..60].copy_from_slice(&1u32.to_be_bytes()); // UTF-8
        page[92..96].copy_from_slice(&1u32.to_be_bytes()); // version-valid-for
        page[96..100].copy_from_slice(&3_045_000u32.to_be_bytes()); // writer version
    }
    Ok(pages.concat())
}
