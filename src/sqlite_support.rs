use super::*;
use std::io::{Read, Seek, SeekFrom};

/// SQLite's own on-disk B-tree/record format, hand-decoded directly
/// from the file bytes. `rusqlite` couldn't play the same "read the
/// crate's own source" role every other hand-roll in this project
/// leaned on - it's a thin FFI binding over the real, linked SQLite C
/// library, not a Rust reimplementation of the file format, so the
/// authoritative source here is SQLite's own published file-format
/// specification (sqlite.org/fileformat2.html) rather than any
/// crate's source tree.
///
/// Scope is deliberately narrow, matching exactly what this project's
/// prior rusqlite-based reader ever actually asked SQLite to do: list
/// user tables from `sqlite_master`, then an unfiltered, unordered
/// full table scan (`SELECT * FROM t`) per table - no WHERE/JOIN/
/// aggregation/index lookups of any kind, so only the table b-tree
/// (never an index b-tree) ever needs walking, and rowid-ascending
/// depth-first traversal order (the b-tree's own natural cell order)
/// is exactly what a real, index-free `SELECT *` returns too.
const MAX_BTREE_DEPTH: u32 = 64;
const MAX_OVERFLOW_PAGES: u32 = 10_000_000;
const MAX_ROW_PAYLOAD: i64 = 1024 * 1024 * 1024;

struct DbHeader {
    page_size: u32,
    usable_size: u32,
    text_encoding: u32,
}

#[derive(Debug, Clone)]
enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    /// The length (all this reader ever renders is `<blob: N bytes>`) and
    /// what the bytes are, worked out while they were still in hand.
    Blob(usize, BlobKind),
}

/// What a BLOB's own bytes say it is, by a magic number or - for
/// geometry - by parsing the whole blob. Decided per value as it is
/// decoded, because the reader keeps only the length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlobKind {
    Other,
    GeoPackage,
    Wkb,
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl BlobKind {
    fn classify(b: &[u8]) -> BlobKind {
        if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            BlobKind::Png
        } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
            BlobKind::Jpeg
        } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
            BlobKind::Gif
        } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
            BlobKind::Webp
        } else if geometry_support::is_gpkg_blob(b) {
            BlobKind::GeoPackage
        } else if geometry_support::is_wkb_blob(b) {
            BlobKind::Wkb
        } else {
            BlobKind::Other
        }
    }

    /// The `ideal_type` for a column in which every value is this kind.
    fn ideal_type(self) -> Option<&'static str> {
        match self {
            BlobKind::Other => None,
            BlobKind::GeoPackage => Some("GeoPackage Geometry"),
            BlobKind::Wkb => Some("WKB Geometry"),
            BlobKind::Png => Some("PNG Image"),
            BlobKind::Jpeg => Some("JPEG Image"),
            BlobKind::Gif => Some("GIF Image"),
            BlobKind::Webp => Some("WebP Image"),
        }
    }
}

/// Tracks whether every non-null value of a column is the same
/// `BlobKind` - one different value (or one non-blob) and it isn't.
#[derive(Clone, Copy)]
struct BlobColumn {
    kind: Option<BlobKind>,
    uniform: bool,
    /// Whether every non-null value so far was a blob, and there was one.
    only_blobs: bool,
}

impl BlobColumn {
    const NEW: BlobColumn = BlobColumn {
        kind: None,
        uniform: true,
        only_blobs: true,
    };

    fn note(&mut self, value: &Value) {
        let this = match value {
            Value::Null => return,
            Value::Blob(_, kind) => Some(*kind),
            _ => {
                self.only_blobs = false;
                None
            }
        };
        match (self.kind, this) {
            (None, Some(k)) if self.uniform => self.kind = Some(k),
            (Some(a), Some(b)) if a == b => {}
            _ => self.uniform = false,
        }
    }

    fn kind(&self) -> Option<BlobKind> {
        self.kind.filter(|_| self.uniform)
    }
}

fn value_to_string(value: &Value, kind_counts: &mut SqlKindCounts) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Integer(n) => {
            kind_counts.increment(SqlKind::Integer);
            Some(n.to_string())
        }
        Value::Real(f) => {
            kind_counts.increment(SqlKind::Real);
            Some(f.to_string())
        }
        Value::Text(s) => {
            kind_counts.increment(SqlKind::Text);
            Some(s.clone())
        }
        Value::Blob(len, _) => {
            kind_counts.increment(SqlKind::Blob);
            Some(format!("<blob: {len} bytes>"))
        }
    }
}

/// A SQLite database as the C library sees it: the main file plus the
/// committed, not-yet-checkpointed pages of its write-ahead log
/// (`<db>-wal`), if it has one. A WAL-mode database that was copied
/// while a connection was open, or whose writer crashed, keeps its
/// newest data only in the log; reading the main file alone would
/// silently serve stale rows (or none at all - a brand-new database
/// can be an empty file plus a log), so every page read goes through
/// `read_page`, which prefers the log's newest committed copy.
pub(crate) struct DbFile {
    file: fs::File,
    wal: Option<WalOverlay>,
}

/// Where each page's newest committed copy lives in the log.
struct WalOverlay {
    file: fs::File,
    page_size: u32,
    /// page number -> byte offset of that frame's page data in the log.
    frames: HashMap<u32, u64>,
}

const WAL_MAGIC_LE: u32 = 0x377f_0682;
const WAL_MAGIC_BE: u32 = 0x377f_0683;
const WAL_HEADER_LEN: usize = 32;
const WAL_FRAME_HEADER_LEN: usize = 24;

/// SQLite's WAL checksum: the words of `data` (two at a time, in the
/// byte order the log's magic number declares) folded into a running
/// pair, per sqlite.org/fileformat2.html "Checksum Algorithm".
fn wal_checksum(data: &[u8], big_endian: bool, mut s0: u32, mut s1: u32) -> (u32, u32) {
    let (pairs, _) = data.as_chunks::<8>();
    for pair in pairs {
        let a: [u8; 4] = [pair[0], pair[1], pair[2], pair[3]];
        let b: [u8; 4] = [pair[4], pair[5], pair[6], pair[7]];
        let (x0, x1) = if big_endian {
            (u32::from_be_bytes(a), u32::from_be_bytes(b))
        } else {
            (u32::from_le_bytes(a), u32::from_le_bytes(b))
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
    }
    (s0, s1)
}

impl WalOverlay {
    /// Scans the log once and indexes the newest committed copy of
    /// every page. A frame counts only if its salts match the log
    /// header's (a reset log leaves older frames behind with the old
    /// salts) and its checksum extends the chain from the previous
    /// frame; the scan stops at the first frame that fails either, and
    /// frames after the last commit frame (a nonzero "database size
    /// after commit") are an unfinished transaction and are ignored.
    fn open(wal_path: &Path) -> Result<Option<WalOverlay>> {
        let Ok(mut file) = fs::File::open(wal_path) else {
            return Ok(None);
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < WAL_HEADER_LEN as u64 {
            return Ok(None);
        }
        let mut head = [0u8; WAL_HEADER_LEN];
        file.read_exact(&mut head)
            .with_context(|| format!("failed reading the WAL header in {wal_path:?}"))?;
        let word =
            |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let magic = word(0);
        if magic != WAL_MAGIC_LE && magic != WAL_MAGIC_BE {
            // Not a log this reader understands - SQLite itself would
            // treat it as empty, so the main file is all there is.
            return Ok(None);
        }
        let big_endian = magic == WAL_MAGIC_BE;
        let page_size = word(8);
        if !(512..=65536).contains(&page_size) || (page_size & (page_size - 1)) != 0 {
            bail!("{wal_path:?} declares an invalid WAL page size ({page_size})");
        }
        let (salt1, salt2) = (word(16), word(20));
        let (c0, c1) = wal_checksum(&head[..24], big_endian, 0, 0);
        if (c0, c1) != (word(24), word(28)) {
            // A header whose checksum doesn't verify is an unusable log.
            return Ok(None);
        }
        let frame_len = WAL_FRAME_HEADER_LEN as u64 + page_size as u64;
        let mut frames: HashMap<u32, u64> = HashMap::new();
        let mut pending: Vec<(u32, u64)> = Vec::new();
        let (mut s0, mut s1) = (c0, c1);
        let mut buf = vec![0u8; page_size as usize];
        let mut offset = WAL_HEADER_LEN as u64;
        while offset + frame_len <= len {
            let mut fh = [0u8; WAL_FRAME_HEADER_LEN];
            file.seek(SeekFrom::Start(offset))
                .with_context(|| format!("failed seeking in {wal_path:?}"))?;
            file.read_exact(&mut fh)
                .with_context(|| format!("failed reading a WAL frame in {wal_path:?}"))?;
            file.read_exact(&mut buf)
                .with_context(|| format!("failed reading a WAL frame in {wal_path:?}"))?;
            let fw = |at: usize| u32::from_be_bytes([fh[at], fh[at + 1], fh[at + 2], fh[at + 3]]);
            if fw(8) != salt1 || fw(12) != salt2 {
                break;
            }
            let (n0, n1) = wal_checksum(&fh[..8], big_endian, s0, s1);
            let (n0, n1) = wal_checksum(&buf, big_endian, n0, n1);
            if (n0, n1) != (fw(16), fw(20)) {
                break;
            }
            (s0, s1) = (n0, n1);
            let page = fw(0);
            if page == 0 {
                break;
            }
            pending.push((page, offset + WAL_FRAME_HEADER_LEN as u64));
            if fw(4) != 0 {
                for (p, at) in pending.drain(..) {
                    frames.insert(p, at);
                }
            }
            offset += frame_len;
        }
        if frames.is_empty() {
            return Ok(None);
        }
        Ok(Some(WalOverlay {
            file,
            page_size,
            frames,
        }))
    }
}

impl DbFile {
    pub(crate) fn open(path: &Path) -> Result<DbFile> {
        let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
        let mut wal_name = path.as_os_str().to_os_string();
        wal_name.push("-wal");
        let wal_path = PathBuf::from(wal_name);
        crate::note_side_file(&wal_path);
        let wal = WalOverlay::open(&wal_path)?;
        Ok(DbFile { file, wal })
    }

    /// The database's first 100 bytes - from the log when it holds a
    /// newer page 1, else from the main file.
    fn header_bytes(&mut self, path: &Path) -> Result<[u8; 100]> {
        let mut buf = [0u8; 100];
        if let Some(wal) = self.wal.as_mut()
            && let Some(&at) = wal.frames.get(&1)
        {
            wal.file
                .seek(SeekFrom::Start(at))
                .with_context(|| format!("failed seeking in the WAL of {path:?}"))?;
            wal.file
                .read_exact(&mut buf)
                .with_context(|| format!("failed reading the WAL of {path:?}"))?;
            return Ok(buf);
        }
        self.file
            .seek(SeekFrom::Start(0))
            .with_context(|| format!("failed seeking in {path:?}"))?;
        self.file
            .read_exact(&mut buf)
            .with_context(|| format!("failed reading the SQLite header in {path:?}"))?;
        Ok(buf)
    }
}

fn read_header(data: &[u8], path: &Path) -> Result<DbHeader> {
    if data.len() < 100 || &data[0..16] != b"SQLite format 3\0" {
        bail!("{path:?} does not start with the SQLite file-format magic string");
    }
    let page_size_raw = u16::from_be_bytes([data[16], data[17]]);
    let page_size: u32 = if page_size_raw == 1 {
        65536
    } else {
        page_size_raw as u32
    };
    if page_size < 512 || (page_size & (page_size - 1)) != 0 {
        bail!("{path:?} declares an invalid SQLite page size ({page_size})");
    }
    let reserved = data[20] as u32;
    let usable_size = page_size.saturating_sub(reserved);
    if usable_size < 480 {
        bail!("{path:?} declares an invalid SQLite usable page size ({usable_size})");
    }
    let text_encoding = u32::from_be_bytes(data[56..60].try_into().unwrap());
    Ok(DbHeader {
        page_size,
        usable_size,
        text_encoding,
    })
}

/// SQLite's own variable-length integer: up to 9 big-endian bytes,
/// the first 8 contributing 7 bits each behind a high continuation
/// bit, the 9th (if reached) contributing a full 8 bits with no
/// continuation bit of its own - verified directly against
/// sqlite.org's own file-format documentation.
fn read_varint(data: &[u8], offset: usize) -> Result<(i64, usize)> {
    let mut result: i64 = 0;
    for i in 0..8 {
        let byte = *data.get(offset + i).context("truncated SQLite varint")?;
        result = (result << 7) | (byte & 0x7f) as i64;
        if byte & 0x80 == 0 {
            return Ok((result, i + 1));
        }
    }
    let byte = *data.get(offset + 8).context("truncated SQLite varint")?;
    result = (result << 8) | byte as i64;
    Ok((result, 9))
}

/// Reads exactly one page fresh off disk via `Seek`, instead of
/// slicing into a whole-file buffer - the change that lets this
/// reader's own peak memory scale with page size rather than with
/// database size. A b-tree walk only ever needs one page (or, during
/// an overflow chain, one page plus whatever's already been
/// assembled for that single row) resident at a time regardless of
/// how large the table or file is - unlike a plain sequential
/// format, SQLite's own page-graph structure already makes random
/// access to individual pages the *natural* access pattern, not an
/// added complication a streaming rewrite has to invent from
/// scratch.
fn read_page(db: &mut DbFile, page_num: u32, page_size: u32, path: &Path) -> Result<Vec<u8>> {
    if page_num == 0 {
        bail!("invalid SQLite page number 0 in {path:?}");
    }
    let mut buf = vec![0u8; page_size as usize];
    if let Some(wal) = db.wal.as_mut()
        && let Some(&at) = wal.frames.get(&page_num)
    {
        if wal.page_size != page_size {
            bail!(
                "the write-ahead log of {path:?} uses {}-byte pages but the database uses {page_size}",
                wal.page_size
            );
        }
        wal.file.seek(SeekFrom::Start(at)).with_context(|| {
            format!("failed seeking to SQLite page {page_num} in the WAL of {path:?}")
        })?;
        wal.file.read_exact(&mut buf).with_context(|| {
            format!("SQLite page {page_num} is truncated in the WAL of {path:?}")
        })?;
        return Ok(buf);
    }
    let offset = (page_num as u64 - 1) * page_size as u64;
    db.file
        .seek(SeekFrom::Start(offset))
        .with_context(|| format!("failed seeking to SQLite page {page_num} in {path:?}"))?;
    db.file.read_exact(&mut buf).with_context(|| {
        format!("SQLite page {page_num} is out of range in {path:?} (file truncated or corrupt)")
    })?;
    Ok(buf)
}

/// Walks a table b-tree (rowid table only - an index b-tree page type
/// here means the table uses WITHOUT ROWID storage, a disclosed,
/// unsupported shape) depth-first, invoking `on_row` for every leaf
/// row's `(rowid, payload)` in ascending-rowid order - exactly the
/// order an index-free `SELECT *` returns rows in. Calling back per
/// row instead of collecting into a `Vec` first is what lets a full
/// table scan build its column accumulators incrementally, the same
/// "fold each record straight into per-column storage" shape
/// `CsvColumnAccumulator` already uses for CSV - the b-tree walk
/// itself never needs to hold more than one row's own decoded
/// payload at a time.
#[allow(clippy::too_many_arguments)]
fn collect_table_rows(
    file: &mut DbFile,
    page_num: u32,
    page_size: u32,
    usable_size: u32,
    path: &Path,
    depth: u32,
    limit: Option<usize>,
    count: &mut usize,
    on_row: &mut dyn FnMut(i64, Vec<u8>) -> Result<()>,
) -> Result<()> {
    if limit.is_some_and(|n| *count >= n) {
        return Ok(());
    }
    if depth > MAX_BTREE_DEPTH {
        bail!(
            "SQLite b-tree in {path:?} is nested past {MAX_BTREE_DEPTH} levels (likely a corrupt page-number cycle)"
        );
    }
    let page = read_page(file, page_num, page_size, path)?;
    let hdr_off = if page_num == 1 { 100 } else { 0 };
    let page_type = *page.get(hdr_off).context("truncated SQLite page header")?;
    let num_cells = u16::from_be_bytes([
        *page
            .get(hdr_off + 3)
            .context("truncated SQLite page header")?,
        *page
            .get(hdr_off + 4)
            .context("truncated SQLite page header")?,
    ]) as usize;
    let (is_interior, header_len) = match page_type {
        0x0d => (false, 8),
        0x05 => (true, 12),
        0x0a | 0x02 => bail!(
            "page {page_num} in {path:?} is an index b-tree page - WITHOUT ROWID tables aren't supported"
        ),
        other => bail!(
            "unrecognized SQLite b-tree page type {other:#04x} at page {page_num} in {path:?}"
        ),
    };
    let cell_ptr_base = hdr_off + header_len;
    for i in 0..num_cells {
        if limit.is_some_and(|n| *count >= n) {
            return Ok(());
        }
        let ptr_off = cell_ptr_base + i * 2;
        let cell_off = u16::from_be_bytes([
            *page
                .get(ptr_off)
                .context("truncated SQLite cell pointer array")?,
            *page
                .get(ptr_off + 1)
                .context("truncated SQLite cell pointer array")?,
        ]) as usize;
        if is_interior {
            let child = u32::from_be_bytes(
                page.get(cell_off..cell_off + 4)
                    .context("truncated SQLite interior cell")?
                    .try_into()
                    .unwrap(),
            );
            collect_table_rows(
                file,
                child,
                page_size,
                usable_size,
                path,
                depth + 1,
                limit,
                count,
                on_row,
            )?;
        } else {
            let (rowid, payload) =
                parse_leaf_cell(file, &page, cell_off, page_size, usable_size, path)?;
            on_row(rowid, payload)?;
            *count += 1;
        }
    }
    if is_interior && limit.is_none_or(|n| *count < n) {
        let rightmost = u32::from_be_bytes(
            page.get(hdr_off + 8..hdr_off + 12)
                .context("truncated SQLite interior page header")?
                .try_into()
                .unwrap(),
        );
        collect_table_rows(
            file,
            rightmost,
            page_size,
            usable_size,
            path,
            depth + 1,
            limit,
            count,
            on_row,
        )?;
    }
    Ok(())
}

/// The payload of a b-tree cell whose body starts at `body_off`: the
/// `payload_size` bytes when they fit locally (`max_local`, the spec's
/// `X`), else the local part (`K` or `M`, per sqlite.org's own
/// formulas) followed by the linked list of overflow pages. The only
/// thing that differs between a table leaf cell and an index cell is
/// `X` - `U - 35` against `((U - 12) * 64 / 255) - 23`.
#[allow(clippy::too_many_arguments)]
fn assemble_payload(
    file: &mut DbFile,
    page: &[u8],
    body_off: usize,
    payload_size: i64,
    max_local: i64,
    page_size: u32,
    usable_size: u32,
    path: &Path,
) -> Result<Vec<u8>> {
    let usable = usable_size as i64;
    let x = max_local;
    Ok(if payload_size <= x {
        let end = body_off
            .checked_add(payload_size as usize)
            .context("SQLite cell payload length overflow")?;
        page.get(body_off..end)
            .context("truncated SQLite cell payload")?
            .to_vec()
    } else {
        let m = ((usable - 12) * 32 / 255) - 23;
        let k = m + ((payload_size - m) % (usable - 4));
        let local_size = (if k <= x { k } else { m }) as usize;
        let local_end = body_off
            .checked_add(local_size)
            .context("SQLite cell local payload length overflow")?;
        let mut buf = page
            .get(body_off..local_end)
            .context("truncated SQLite cell local payload")?
            .to_vec();
        let overflow_off = local_end;
        let mut next_page = u32::from_be_bytes(
            page.get(overflow_off..overflow_off + 4)
                .context("truncated SQLite overflow page pointer")?
                .try_into()
                .unwrap(),
        );
        let mut remaining = payload_size - local_size as i64;
        let mut guard = 0u32;
        while next_page != 0 && remaining > 0 {
            guard += 1;
            if guard > MAX_OVERFLOW_PAGES {
                bail!(
                    "SQLite overflow chain in {path:?} is unreasonably long (possibly corrupt or cyclic)"
                );
            }
            let opage = read_page(file, next_page, page_size, path)?;
            let follow = u32::from_be_bytes(opage[0..4].try_into().unwrap());
            let capacity = usable - 4;
            let take = remaining.min(capacity) as usize;
            buf.extend_from_slice(
                opage
                    .get(4..4 + take)
                    .context("truncated SQLite overflow page")?,
            );
            remaining -= take as i64;
            next_page = follow;
        }
        if remaining > 0 {
            bail!("SQLite overflow chain in {path:?} ended before the full payload was read");
        }
        buf
    })
}

/// Walks an index b-tree - which is how a `WITHOUT ROWID` table is
/// stored, every row being one index entry keyed by the primary key -
/// in key order, invoking `on_entry` with each entry's record payload.
/// Unlike a table b-tree, an index b-tree's interior cells hold real
/// entries too, so the walk is in-order: each cell's left subtree,
/// then the cell's own entry, then finally the rightmost subtree. An
/// index cell is `[4-byte left child, interior only] [payload size
/// varint] [payload] [4-byte overflow pointer, if the payload spills]`.
#[allow(clippy::too_many_arguments)]
fn collect_index_entries(
    file: &mut DbFile,
    page_num: u32,
    page_size: u32,
    usable_size: u32,
    path: &Path,
    depth: u32,
    limit: Option<usize>,
    count: &mut usize,
    on_entry: &mut dyn FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    if limit.is_some_and(|n| *count >= n) {
        return Ok(());
    }
    if depth > MAX_BTREE_DEPTH {
        bail!(
            "SQLite b-tree in {path:?} is nested past {MAX_BTREE_DEPTH} levels (likely a corrupt page-number cycle)"
        );
    }
    let page = read_page(file, page_num, page_size, path)?;
    let hdr_off = if page_num == 1 { 100 } else { 0 };
    let page_type = *page.get(hdr_off).context("truncated SQLite page header")?;
    let num_cells = u16::from_be_bytes([
        *page
            .get(hdr_off + 3)
            .context("truncated SQLite page header")?,
        *page
            .get(hdr_off + 4)
            .context("truncated SQLite page header")?,
    ]) as usize;
    let (is_interior, header_len) = match page_type {
        0x0a => (false, 8),
        0x02 => (true, 12),
        other => bail!(
            "unexpected SQLite page type {other:#04x} at page {page_num} in {path:?} (a WITHOUT ROWID table is stored as an index b-tree)"
        ),
    };
    let max_local = ((usable_size as i64 - 12) * 64 / 255) - 23;
    let cell_ptr_base = hdr_off + header_len;
    for i in 0..num_cells {
        if limit.is_some_and(|n| *count >= n) {
            return Ok(());
        }
        let ptr_off = cell_ptr_base + i * 2;
        let cell_off = u16::from_be_bytes([
            *page
                .get(ptr_off)
                .context("truncated SQLite cell pointer array")?,
            *page
                .get(ptr_off + 1)
                .context("truncated SQLite cell pointer array")?,
        ]) as usize;
        let mut body = cell_off;
        if is_interior {
            let child = u32::from_be_bytes(
                page.get(cell_off..cell_off + 4)
                    .context("truncated SQLite interior index cell")?
                    .try_into()
                    .unwrap(),
            );
            collect_index_entries(
                file,
                child,
                page_size,
                usable_size,
                path,
                depth + 1,
                limit,
                count,
                on_entry,
            )?;
            if limit.is_some_and(|n| *count >= n) {
                return Ok(());
            }
            body += 4;
        }
        let (payload_size, n) = read_varint(&page, body).context("truncated SQLite index cell")?;
        if !(0..=MAX_ROW_PAYLOAD).contains(&payload_size) {
            bail!("SQLite index payload size {payload_size} in {path:?} is out of a sane range");
        }
        let payload = assemble_payload(
            file,
            &page,
            body + n,
            payload_size,
            max_local,
            page_size,
            usable_size,
            path,
        )?;
        on_entry(payload)?;
        *count += 1;
    }
    if is_interior && limit.is_none_or(|n| *count < n) {
        let rightmost = u32::from_be_bytes(
            page.get(hdr_off + 8..hdr_off + 12)
                .context("truncated SQLite interior page header")?
                .try_into()
                .unwrap(),
        );
        collect_index_entries(
            file,
            rightmost,
            page_size,
            usable_size,
            path,
            depth + 1,
            limit,
            count,
            on_entry,
        )?;
    }
    Ok(())
}

/// Table b-tree leaf cell: varint payload size, varint rowid, the
/// initial payload bytes, and - only when the payload is too large to
/// fit locally - a trailing 4-byte pointer to a linked list of
/// overflow pages. The `X`/`M`/`K` formulas are sqlite.org's own,
/// verified directly against its file-format documentation rather
/// than recalled from memory.
fn parse_leaf_cell(
    file: &mut DbFile,
    page: &[u8],
    cell_off: usize,
    page_size: u32,
    usable_size: u32,
    path: &Path,
) -> Result<(i64, Vec<u8>)> {
    let (payload_size, n1) = read_varint(page, cell_off).context("truncated SQLite leaf cell")?;
    let (rowid, n2) = read_varint(page, cell_off + n1).context("truncated SQLite leaf cell")?;
    if !(0..=MAX_ROW_PAYLOAD).contains(&payload_size) {
        bail!("SQLite row payload size {payload_size} in {path:?} is out of a sane range");
    }
    let body_off = cell_off + n1 + n2;
    // A table leaf cell keeps up to `U - 35` bytes of payload locally.
    let x = usable_size as i64 - 35;
    let payload = assemble_payload(
        file,
        page,
        body_off,
        payload_size,
        x,
        page_size,
        usable_size,
        path,
    )?;
    Ok((rowid, payload))
}

/// SQLite's own record format: a varint-prefixed header of one
/// serial-type varint per column, followed by the values themselves
/// in the same order. Serial type codes verified directly against
/// sqlite.org's own file-format documentation.
fn decode_record(payload: &[u8]) -> Result<Vec<Value>> {
    let (header_len, n) = read_varint(payload, 0).context("truncated SQLite record header")?;
    if header_len < n as i64 {
        bail!("SQLite record header length is smaller than its own varint");
    }
    let header_end = header_len as usize;
    let mut off = n;
    let mut serial_types = Vec::new();
    while off < header_end {
        let (st, sn) = read_varint(payload, off).context("truncated SQLite record header")?;
        serial_types.push(st);
        off += sn;
    }
    let mut body_off = header_end;
    let mut values = Vec::with_capacity(serial_types.len());
    for st in serial_types {
        let (value, size) = decode_serial(payload, body_off, st)?;
        values.push(value);
        body_off += size;
    }
    Ok(values)
}

fn decode_serial(payload: &[u8], off: usize, serial_type: i64) -> Result<(Value, usize)> {
    Ok(match serial_type {
        0 => (Value::Null, 0),
        1 => (
            Value::Integer(
                *payload.get(off).context("truncated SQLite record value")? as i8 as i64,
            ),
            1,
        ),
        2 => {
            let b = payload
                .get(off..off + 2)
                .context("truncated SQLite record value")?;
            (
                Value::Integer(i16::from_be_bytes(b.try_into().unwrap()) as i64),
                2,
            )
        }
        3 => {
            let b = payload
                .get(off..off + 3)
                .context("truncated SQLite record value")?;
            let mut v = ((b[0] as i32) << 16) | ((b[1] as i32) << 8) | (b[2] as i32);
            if b[0] & 0x80 != 0 {
                v -= 1 << 24;
            }
            (Value::Integer(v as i64), 3)
        }
        4 => {
            let b = payload
                .get(off..off + 4)
                .context("truncated SQLite record value")?;
            (
                Value::Integer(i32::from_be_bytes(b.try_into().unwrap()) as i64),
                4,
            )
        }
        5 => {
            let b = payload
                .get(off..off + 6)
                .context("truncated SQLite record value")?;
            let mut buf = [0u8; 8];
            buf[2..8].copy_from_slice(b);
            let mut v = i64::from_be_bytes(buf);
            if b[0] & 0x80 != 0 {
                v -= 1 << 48;
            }
            (Value::Integer(v), 6)
        }
        6 => {
            let b = payload
                .get(off..off + 8)
                .context("truncated SQLite record value")?;
            (Value::Integer(i64::from_be_bytes(b.try_into().unwrap())), 8)
        }
        7 => {
            let b = payload
                .get(off..off + 8)
                .context("truncated SQLite record value")?;
            (Value::Real(f64::from_be_bytes(b.try_into().unwrap())), 8)
        }
        8 => (Value::Integer(0), 0),
        9 => (Value::Integer(1), 0),
        10 | 11 => bail!("SQLite record uses reserved serial type {serial_type}"),
        n if n >= 12 => {
            if n % 2 == 0 {
                let len = ((n - 12) / 2) as usize;
                let kind = off
                    .checked_add(len)
                    .and_then(|end| payload.get(off..end))
                    .map_or(BlobKind::Other, BlobKind::classify);
                (Value::Blob(len, kind), len)
            } else {
                let len = ((n - 13) / 2) as usize;
                let end = off
                    .checked_add(len)
                    .context("SQLite record text length overflow")?;
                let bytes = payload
                    .get(off..end)
                    .context("truncated SQLite record text value")?;
                let text = String::from_utf8(bytes.to_vec())
                    .map_err(|_| anyhow!("SQLite TEXT value is not valid UTF-8"))?;
                (Value::Text(text), len)
            }
        }
        other => bail!("negative or invalid SQLite serial type {other}"),
    })
}

struct SchemaEntry {
    name: String,
    rootpage: u32,
    sql: String,
}

/// `sqlite_master`'s root page is always page 1 by construction - one
/// more fixed fact of the file format, not something to look up.
fn read_schema(file: &mut DbFile, header: &DbHeader, path: &Path) -> Result<Vec<SchemaEntry>> {
    let mut entries = Vec::new();
    let mut count = 0usize;
    let mut on_row = |_rowid: i64, payload: Vec<u8>| -> Result<()> {
        let values = decode_record(&payload)
            .with_context(|| format!("failed decoding a sqlite_master row in {path:?}"))?;
        if values.len() < 5 {
            return Ok(());
        }
        let Value::Text(kind) = &values[0] else {
            return Ok(());
        };
        if kind != "table" {
            return Ok(());
        }
        let Value::Text(name) = &values[1] else {
            return Ok(());
        };
        // Mirrors `NOT LIKE 'sqlite_%'`, which SQLite's own LIKE
        // operator evaluates case-insensitively for ASCII.
        if name.to_ascii_lowercase().starts_with("sqlite_") {
            return Ok(());
        }
        let Value::Integer(rootpage) = &values[3] else {
            return Ok(());
        };
        if *rootpage <= 0 {
            return Ok(());
        }
        let sql = match &values[4] {
            Value::Text(s) => s.clone(),
            _ => String::new(),
        };
        entries.push(SchemaEntry {
            name: name.clone(),
            rootpage: *rootpage as u32,
            sql,
        });
        Ok(())
    };
    collect_table_rows(
        file,
        1,
        header.page_size,
        header.usable_size,
        path,
        0,
        None,
        &mut count,
        &mut on_row,
    )
    .with_context(|| format!("failed reading the SQLite schema (sqlite_master) in {path:?}"))?;

    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

struct ParsedTable {
    columns: Vec<String>,
    rowid_alias_index: Option<usize>,
    without_rowid: bool,
    /// For a `WITHOUT ROWID` table, where each declared column sits in
    /// the stored record: the table is an index b-tree, whose entries
    /// lead with the primary-key columns (in key order) and then carry
    /// the remaining columns in declared order. Empty otherwise.
    record_position: Vec<usize>,
    // Whether each column's declared type resolves to REAL affinity -
    // the one affinity that needs special handling on *read*, not
    // just at write time (see `apply_affinity`).
    real_affinity: Vec<bool>,
    /// Declared primary-key columns, in key order: an inline
    /// `PRIMARY KEY` column constraint or a table-level
    /// `PRIMARY KEY (...)` clause. A bare `REFERENCES t` (no column
    /// list) names exactly these.
    primary_key: Vec<String>,
    /// Declared foreign keys, one entry per referencing column:
    /// (local column, referenced table, referenced column). A composite
    /// `FOREIGN KEY (a, b) REFERENCES t (x, y)` becomes the two pairs
    /// `a -> x` and `b -> y`; the fourth element numbers the clause each
    /// pair came from, so the pairs of one composite key stay together.
    foreign_keys: Vec<(String, String, FkTarget, usize)>,
}

/// The referenced column of one declared foreign-key pair: named in the
/// clause, or - `REFERENCES t` with no column list - the `n`th column of
/// `t`'s primary key, resolved once every table's schema is parsed.
#[derive(Clone, Debug, PartialEq)]
enum FkTarget {
    Named(String),
    PrimaryKey(usize),
}

/// Reads a parenthesized, comma-separated identifier list whose `(` is
/// the first non-whitespace character at or after `start`, returning the
/// identifiers and the index right after the closing `)`.
fn parse_identifier_list(s: &[char], start: usize, end: usize) -> Option<(Vec<String>, usize)> {
    let mut i = start;
    while i < end && s[i].is_whitespace() {
        i += 1;
    }
    if i >= end || s[i] != '(' {
        return None;
    }
    let close = find_matching_paren(&s[..end], i)?;
    let mut names = Vec::new();
    for (a, b) in split_top_level_commas(s, i + 1, close) {
        // `col COLLATE nocase` / `col DESC` inside an index-style list:
        // only the leading identifier is the column.
        let (name, _) = extract_identifier(s, a, b)?;
        names.push(name);
    }
    Some((names, close + 1))
}

/// Like `first_keyword_boundary`, but never looks inside a quoted
/// string or identifier (`'...'`, `"..."`, `` `...` ``, `[...]`): a
/// `DEFAULT 'references x(y)'` or a column named `"primary"` must not
/// read as the keyword. Returns `end` when there is no match.
fn find_keyword_outside_quotes(s: &[char], start: usize, end: usize, kw: &str) -> usize {
    let mut i = start;
    while i < end {
        match s[i] {
            '\'' | '"' | '`' => {
                let quote = s[i];
                i += 1;
                while i < end {
                    if s[i] == quote {
                        if i + 1 < end && s[i + 1] == quote {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            '[' => {
                while i < end && s[i] != ']' {
                    i += 1;
                }
                i += 1;
            }
            c if c.is_alphanumeric() || c == '_' => {
                let word_start = i;
                while i < end && (s[i].is_alphanumeric() || s[i] == '_') {
                    i += 1;
                }
                if s[word_start..i]
                    .iter()
                    .collect::<String>()
                    .eq_ignore_ascii_case(kw)
                {
                    return word_start;
                }
            }
            _ => i += 1,
        }
    }
    end
}

/// Parses the `REFERENCES <table> [(<col>, ...)]` clause of a foreign
/// key whose `REFERENCES` keyword starts the search at `start`. A
/// schema-qualified target (`main.customers`) keeps only the table
/// name, since sniff-rs profiles one database file at a time.
fn parse_references_clause(s: &[char], start: usize, end: usize) -> Option<(String, Vec<String>)> {
    let kw = find_keyword_outside_quotes(s, start, end, "references");
    if kw >= end {
        return None;
    }
    let (mut table, mut after) = extract_identifier(s, kw + "references".len(), end)?;
    if after < end && s[after] == '.' {
        let (t, a) = extract_identifier(s, after + 1, end)?;
        table = t;
        after = a;
    }
    let cols = parse_identifier_list(s, after, end)
        .map(|(c, _)| c)
        .unwrap_or_default();
    Some((table, cols))
}

fn contains_word(haystack: &str, word: &str) -> bool {
    haystack
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|w| w == word)
}

/// SQLite's own "Determination Of Column Affinity" algorithm
/// (sqlite.org/datatype3.html), five substring rules checked in
/// order - verified directly against that page's exact wording
/// rather than recalled from memory, since a real oracle-comparison
/// mismatch on `sample.sqlite`'s `amount REAL` column (a whole-number
/// value silently stored on disk as an integer, then read back as a
/// float - see the sibling `apply_affinity` doc comment) is exactly
/// what surfaced the need for this in the first place.
fn column_affinity_is_real(type_name: &str) -> bool {
    let t = type_name.to_ascii_uppercase();
    let is_integer = t.contains("INT");
    let is_text = t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT");
    let is_blob = t.contains("BLOB") || t.trim().is_empty();
    !is_integer
        && !is_text
        && !is_blob
        && (t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB"))
}

/// A REAL-affinity column's whole-number values are, per sqlite.org's
/// own documented internal optimization, "written to disk as integers
/// in order to take up less space and are automatically converted
/// back into floating point as the value is read out. This
/// optimization is completely invisible at the SQL level and can
/// only be detected by examining the raw bits of the database file" -
/// exactly the raw bits this hand-rolled reader examines directly,
/// so it has to replicate the read-time conversion `rusqlite`/the
/// real SQLite C library apply, or it reports a storage-class detail
/// no query against the same file would ever actually see. No other
/// affinity gets an equivalent read-time rewrite (NUMERIC affinity
/// may use the same integer-storage optimization for a whole-number
/// float, but - unlike REAL affinity - is *not* documented to convert
/// it back on read, a well-known asymmetry).
fn apply_affinity(value: Value, is_real_affinity: bool) -> Value {
    match value {
        Value::Integer(n) if is_real_affinity => Value::Real(n as f64),
        other => other,
    }
}

const COLUMN_CONSTRAINT_KEYWORDS: &[&str] = &[
    "primary",
    "not",
    "null",
    "default",
    "unique",
    "check",
    "references",
    "collate",
    "generated",
    "as",
    "constraint",
];

/// Finds where a column's declared-type text ends and its own
/// constraints begin, by locating the first whole-word match (case-
/// insensitive) of a real column-constraint keyword - needed because
/// a declared type can be multiple words (`DOUBLE PRECISION`,
/// `UNSIGNED BIG INT`), so affinity has to be computed over the whole
/// span, not just the first token.
fn first_keyword_boundary(s: &[char], start: usize, end: usize, keywords: &[&str]) -> usize {
    let mut i = start;
    while i < end {
        if s[i].is_alphanumeric() || s[i] == '_' {
            let word_start = i;
            while i < end && (s[i].is_alphanumeric() || s[i] == '_') {
                i += 1;
            }
            let word: String = s[word_start..i]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase();
            if keywords.contains(&word.as_str()) {
                return word_start;
            }
        } else {
            i += 1;
        }
    }
    end
}

/// Replaces `-- line` and `/* block */` comments with a single space
/// each, leaving everything else - including quoted strings and
/// identifiers, verbatim - untouched. Quote-aware so a literal `--`
/// or `/*` inside a string default (`DEFAULT '--not a comment'`)
/// isn't mistaken for a real comment.
fn strip_comments(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\'' | '"' | '`' => {
                let quote = chars[i];
                out.push(quote);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    if chars[i] == quote {
                        if chars.get(i + 1) == Some(&quote) {
                            out.push(chars[i + 1]);
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            '[' => {
                out.push('[');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    let end = chars[i] == ']';
                    i += 1;
                    if end {
                        break;
                    }
                }
            }
            '-' if chars.get(i + 1) == Some(&'-') => {
                i += 2;
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                out.push(' ');
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i = (i + 2).min(chars.len());
                out.push(' ');
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn find_first_top_level_char(s: &[char], target: char) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            '\'' | '"' | '`' => {
                let quote = s[i];
                i += 1;
                while i < s.len() {
                    if s[i] == quote {
                        if s.get(i + 1) == Some(&quote) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            '[' => {
                i += 1;
                while i < s.len() && s[i] != ']' {
                    i += 1;
                }
                i += 1;
                continue;
            }
            c if c == target => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_matching_paren(s: &[char], open_idx: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = open_idx;
    while i < s.len() {
        match s[i] {
            '\'' | '"' | '`' => {
                let quote = s[i];
                i += 1;
                while i < s.len() {
                    if s[i] == quote {
                        if s.get(i + 1) == Some(&quote) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            '[' => {
                i += 1;
                while i < s.len() && s[i] != ']' {
                    i += 1;
                }
                i += 1;
                continue;
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(s: &[char], start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut item_start = start;
    let mut i = start;
    while i < end {
        match s[i] {
            '\'' | '"' | '`' => {
                let quote = s[i];
                i += 1;
                while i < end {
                    if s[i] == quote {
                        if s.get(i + 1) == Some(&quote) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            '[' => {
                i += 1;
                while i < end && s[i] != ']' {
                    i += 1;
                }
                i += 1;
                continue;
            }
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                items.push((item_start, i));
                item_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    items.push((item_start, end));
    items
}

/// Reads one identifier (quoted via `"..."`/`` `...` ``/`'...'`/`[...]`,
/// or a bare word) starting at the first non-whitespace character in
/// `[start, end)`. Returns the identifier text and the index right
/// after it.
fn extract_identifier(s: &[char], start: usize, end: usize) -> Option<(String, usize)> {
    let mut i = start;
    while i < end && s[i].is_whitespace() {
        i += 1;
    }
    if i >= end {
        return None;
    }
    match s[i] {
        '"' | '`' | '\'' => {
            let quote = s[i];
            i += 1;
            let mut name = String::new();
            while i < end {
                if s[i] == quote {
                    if s.get(i + 1) == Some(&quote) {
                        name.push(quote);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                name.push(s[i]);
                i += 1;
            }
            Some((name, i))
        }
        '[' => {
            i += 1;
            let mut name = String::new();
            while i < end && s[i] != ']' {
                name.push(s[i]);
                i += 1;
            }
            i += 1;
            Some((name, i))
        }
        c if c.is_alphabetic() || c == '_' => {
            let word_start = i;
            while i < end && (s[i].is_alphanumeric() || s[i] == '_' || s[i] == '$') {
                i += 1;
            }
            Some((s[word_start..i].iter().collect(), i))
        }
        _ => None,
    }
}

/// Extracts column names (in declared order) and detects the two
/// things `SELECT *` needs beyond raw record decoding: a rowid-alias
/// `INTEGER PRIMARY KEY` column (whose serial type is always 0/NULL
/// in the record itself - the true value lives in the cell's own
/// rowid varint instead) and `WITHOUT ROWID` storage (a disclosed,
/// unsupported table shape - see the module doc comment). This is
/// deliberately not a general SQL parser: just enough tokenizing
/// (quotes, comments, paren depth) to correctly segment column
/// definitions from table-level constraint clauses, the same "just
/// enough, not a general evaluator" scope every other small hand-
/// rolled parser in this project keeps.
fn parse_create_table(sql: &str) -> Result<ParsedTable> {
    let cleaned = strip_comments(sql);
    let chars: Vec<char> = cleaned.chars().collect();

    let open = find_first_top_level_char(&chars, '(')
        .context("no column-definition list found (expected `CREATE TABLE ... (...)`)")?;
    let close = find_matching_paren(&chars, open)
        .context("unbalanced parentheses in CREATE TABLE column list")?;

    let tail: String = chars[close + 1..].iter().collect();
    let tail_lower = tail.to_ascii_lowercase();
    let without_rowid =
        contains_word(&tail_lower, "without") && contains_word(&tail_lower, "rowid");

    let items = split_top_level_commas(&chars, open + 1, close);
    let mut columns = Vec::new();
    let mut col_types_are_integer = Vec::new();
    let mut real_affinity = Vec::new();
    let mut inline_rowid_alias = None;
    let mut pk_constraint_text: Option<String> = None;
    let mut primary_key: Vec<String> = Vec::new();
    let mut foreign_keys: Vec<(String, String, FkTarget, usize)> = Vec::new();
    let mut fk_clauses = 0usize;

    for (item_start, item_end) in items {
        let text: String = chars[item_start..item_end].iter().collect();
        if text.trim().is_empty() {
            continue;
        }
        let lower = text.trim_start().to_ascii_lowercase();
        let is_table_constraint = lower.starts_with("primary")
            || lower.starts_with("foreign")
            || lower.starts_with("unique")
            || lower.starts_with("check")
            || lower.starts_with("constraint");
        if is_table_constraint {
            let fk_kw = find_keyword_outside_quotes(&chars, item_start, item_end, "foreign");
            if fk_kw < item_end {
                let key_kw = find_keyword_outside_quotes(&chars, fk_kw, item_end, "key");
                if let Some((locals, after)) =
                    parse_identifier_list(&chars, key_kw + "key".len(), item_end)
                    && let Some((table, targets)) = parse_references_clause(&chars, after, item_end)
                {
                    for (i, local) in locals.into_iter().enumerate() {
                        // A target list shorter than the local list is
                        // malformed SQL - the unmatched pair is dropped.
                        let target = if targets.is_empty() {
                            FkTarget::PrimaryKey(i)
                        } else {
                            match targets.get(i) {
                                Some(t) => FkTarget::Named(t.clone()),
                                None => continue,
                            }
                        };
                        foreign_keys.push((local, table.clone(), target, fk_clauses));
                    }
                    fk_clauses += 1;
                }
            } else if contains_word(&lower, "primary") && contains_word(&lower, "key") {
                let pk_kw = find_keyword_outside_quotes(&chars, item_start, item_end, "key");
                if let Some((cols, _)) =
                    parse_identifier_list(&chars, pk_kw + "key".len(), item_end)
                {
                    primary_key = cols;
                }
                pk_constraint_text = Some(text);
            }
            continue;
        }

        let (name, after) = extract_identifier(&chars, item_start, item_end)
            .context("could not find a column name in a CREATE TABLE column definition")?;
        let rest: String = chars[after..item_end].iter().collect();
        let rest_lower = rest.to_ascii_lowercase();
        let trimmed_rest = rest_lower.trim_start();
        let type_end = first_keyword_boundary(&chars, after, item_end, COLUMN_CONSTRAINT_KEYWORDS);
        let type_name: String = chars[after..type_end].iter().collect();
        real_affinity.push(column_affinity_is_real(&type_name));
        // Only the literal type name "INTEGER" (case-insensitively)
        // triggers rowid-aliasing - other integer-affinity spellings
        // like "INT"/"BIGINT" deliberately do not, matching SQLite's
        // own documented, easy-to-miss exact-spelling rule.
        let type_is_integer = trimmed_rest.starts_with("integer")
            && trimmed_rest[7..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if type_is_integer
            && contains_word(&rest_lower, "primary")
            && contains_word(&rest_lower, "key")
            && inline_rowid_alias.is_none()
        {
            let after_primary = rest_lower
                .find("primary")
                .map(|p| p + "primary".len())
                .unwrap_or(0);
            if !contains_word(&rest_lower[after_primary..], "desc") {
                inline_rowid_alias = Some(columns.len());
            }
        }
        // Column constraints: `PRIMARY KEY` and `REFERENCES t(c)`
        // (optionally behind `CONSTRAINT <name>`). The constraint text
        // starts at the type/constraint boundary, so a column literally
        // named `references` is never mistaken for the keyword.
        if find_keyword_outside_quotes(&chars, type_end, item_end, "primary") < item_end {
            primary_key = vec![name.clone()];
        }
        if let Some((table, targets)) = parse_references_clause(&chars, type_end, item_end) {
            let target = match targets.into_iter().next() {
                Some(t) => FkTarget::Named(t),
                None => FkTarget::PrimaryKey(0),
            };
            foreign_keys.push((name.clone(), table, target, fk_clauses));
            fk_clauses += 1;
        }
        col_types_are_integer.push(type_is_integer);
        columns.push(name);
    }

    if columns.is_empty() {
        bail!("no column definitions found");
    }

    let mut rowid_alias_index = inline_rowid_alias;
    if rowid_alias_index.is_none()
        && !without_rowid
        && let Some(pk_text) = &pk_constraint_text
    {
        let pk_lower = pk_text.to_ascii_lowercase();
        if !contains_word(&pk_lower, "desc")
            && let (Some(op), Some(cl)) = (pk_text.find('('), pk_text.rfind(')'))
        {
            let inner = &pk_text[op + 1..cl];
            let names: Vec<&str> = inner
                .split(',')
                .map(|s| {
                    s.trim()
                        .trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']' || c == '\'')
                })
                .collect();
            if names.len() == 1
                && let Some(idx) = columns
                    .iter()
                    .position(|c| c.eq_ignore_ascii_case(names[0]))
                && col_types_are_integer.get(idx).copied().unwrap_or(false)
            {
                rowid_alias_index = Some(idx);
            }
        }
    }

    let record_position = if without_rowid && !primary_key.is_empty() {
        let mut order: Vec<usize> = Vec::with_capacity(columns.len());
        for name in &primary_key {
            if let Some(i) = columns.iter().position(|c| c.eq_ignore_ascii_case(name))
                && !order.contains(&i)
            {
                order.push(i);
            }
        }
        let rest: Vec<usize> = (0..columns.len()).filter(|i| !order.contains(i)).collect();
        order.extend(rest);
        let mut position = vec![0usize; columns.len()];
        for (record_pos, declared) in order.into_iter().enumerate() {
            position[declared] = record_pos;
        }
        position
    } else {
        Vec::new()
    };

    Ok(ParsedTable {
        columns,
        rowid_alias_index: if without_rowid {
            None
        } else {
            rowid_alias_index
        },
        without_rowid,
        record_position,
        real_affinity,
        primary_key,
        foreign_keys,
    })
}

/// One stored row as its column values in declared order, with the
/// rowid alias filled in and REAL affinity applied. A `WITHOUT ROWID`
/// entry is reordered from its key-first storage order.
fn table_row_values(parsed: &ParsedTable, rowid: i64, payload: &[u8]) -> Result<Vec<Value>> {
    let values = decode_record(payload)?;
    let mut out = Vec::with_capacity(parsed.columns.len());
    for i in 0..parsed.columns.len() {
        // A record can legitimately have fewer values than the
        // table's current column count (rows written before a later
        // `ALTER TABLE ADD COLUMN`) - treated as NULL for that
        // column, the same graceful-degradation choice every other
        // reader in this project makes for a short row.
        let at = parsed.record_position.get(i).copied().unwrap_or(i);
        let value = values.get(at).cloned().unwrap_or(Value::Null);
        let value = if Some(i) == parsed.rowid_alias_index && matches!(value, Value::Null) {
            Value::Integer(rowid)
        } else {
            value
        };
        out.push(apply_affinity(value, parsed.real_affinity[i]));
    }
    Ok(out)
}

/// Walks every row of one table in storage order - the table b-tree
/// for an ordinary table, the index b-tree for a `WITHOUT ROWID` one
/// (the rowid handed to `on_row` is 0 there; there is none).
fn walk_table_rows(
    file: &mut DbFile,
    header: &DbHeader,
    entry: &SchemaEntry,
    parsed: &ParsedTable,
    path: &Path,
    limit: Option<usize>,
    on_row: &mut dyn FnMut(i64, Vec<u8>) -> Result<()>,
) -> Result<()> {
    let mut count = 0usize;
    if parsed.without_rowid {
        collect_index_entries(
            file,
            entry.rootpage,
            header.page_size,
            header.usable_size,
            path,
            0,
            limit,
            &mut count,
            &mut |payload| on_row(0, payload),
        )
    } else {
        collect_table_rows(
            file,
            entry.rootpage,
            header.page_size,
            header.usable_size,
            path,
            0,
            limit,
            &mut count,
            on_row,
        )
    }
}

fn profile_table(
    file: &mut DbFile,
    header: &DbHeader,
    entry: &SchemaEntry,
    nrows: Option<usize>,
    n_samples: usize,
    path: &Path,
) -> Result<Vec<ColumnProfile>> {
    let parsed = parse_create_table(&entry.sql)?;

    let n_cols = parsed.columns.len();
    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); n_cols];
    let mut kind_counts: Vec<SqlKindCounts> = vec![SqlKindCounts::default(); n_cols];
    let mut blob_columns = vec![BlobColumn::NEW; n_cols];

    // Decodes and folds each row straight into the per-column
    // accumulators as the b-tree walk visits it, rather than
    // collecting every row's raw payload into a Vec first - the same
    // "fold into per-column storage as records arrive" shape
    // `CsvColumnAccumulator` already uses for CSV, applied here to a
    // b-tree walk instead of a byte stream.
    let mut on_row = |rowid: i64, payload: Vec<u8>| -> Result<()> {
        let values = table_row_values(&parsed, rowid, &payload)?;
        for (i, value) in values.into_iter().enumerate() {
            blob_columns[i].note(&value);
            raw[i].push(value_to_string(&value, &mut kind_counts[i]));
        }
        Ok(())
    };
    walk_table_rows(file, header, entry, &parsed, path, nrows, &mut on_row)
        .with_context(|| format!("failed reading rows for table '{}'", entry.name))?;

    let mut profiles = Vec::new();
    for (i, name) in parsed.columns.into_iter().enumerate() {
        let total = raw[i].len();
        let non_null: Vec<String> = std::mem::take(&mut raw[i]).into_iter().flatten().collect();
        let current_type = if kind_counts[i].is_empty() {
            "null".to_string()
        } else {
            describe_sql_kinds(&kind_counts[i])
        };
        let col = ColumnInput {
            name,
            current_type,
            raw_values: non_null,
            total,
            skip_heuristics: false,
        };
        let mut profile = profile_column(col, n_samples);
        // A blob column's values print as `<blob: N bytes>`, so what they
        // are can only come from the bytes - and the printed text is
        // useless to the heuristics (same-length blobs look like one
        // repeated value, a "constant column").
        let blobs = blob_columns[i];
        if blobs.only_blobs && blobs.kind.is_some() {
            let (ideal, note) = match blobs.kind().and_then(|k| Some((k, k.ideal_type()?))) {
                Some((kind, ideal)) => {
                    let how = match kind {
                        BlobKind::GeoPackage | BlobKind::Wkb => {
                            "parsing the whole blob as one geometry"
                        }
                        _ => "its magic number",
                    };
                    (
                        ideal,
                        format!(
                            "every value is a {ideal} (read from {how}); shown as <blob: N bytes>"
                        ),
                    )
                }
                None => (
                    "Binary",
                    "binary data (BLOB); shown as <blob: N bytes>".to_string(),
                ),
            };
            profile.ideal_type = ideal.to_string();
            profile.notes = if profile.missing_pct > 0.0 {
                format!("has missing values -> wrap in Option<T> / handle nulls; {note}")
            } else {
                note
            };
        }
        profiles.push(profile);
    }
    Ok(profiles)
}

/// The SQLite row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass, one table at a time - reuses `read_schema`/
/// `parse_create_table`/`collect_table_rows`/`apply_affinity`/
/// `value_to_string` directly, the same pieces `profile_table` itself
/// already builds on, just folding each decoded row into `sink.accept`
/// instead of a per-column accumulator. `value_to_string` still wants
/// a `&mut SqlKindCounts` to tally into - a throwaway scratch
/// accumulator that's never read back, since this row-source only
/// needs each value's own string form, not a `current_type` summary.
///
/// A `WITHOUT ROWID` table gets the identical disclosed error
/// `profile_table` already gives (checked the same way, before
/// `collect_table_rows` is ever called) rather than a guess - the
/// same "no honest literal to emit" boundary ORC's own compound-
/// column check already draws for a different reason. `collect_
/// table_rows` already bounds real page reads via its own `limit`
/// parameter (the same real-I/O-bounding shape Stata/SAS7BDAT/SPSS's
/// own row-sources already have), so `nrows` threads straight
/// through unchanged. SQLite has no header row and no `--skip-rows`
/// concept, so `sink.has_header` must already be `false`.
pub(crate) fn stream_sqlite_table_rows_for_sql(
    path: &Path,
    table_name: &str,
    nrows: Option<usize>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut file = DbFile::open(path)?;
    let header_buf = file.header_bytes(path)?;
    let header = read_header(&header_buf, path)?;

    let entries = read_schema(&mut file, &header, path)?;
    let entry = entries
        .iter()
        .find(|e| e.name == table_name)
        .with_context(|| format!("table '{table_name}' not found in {path:?}"))?;

    let parsed = parse_create_table(&entry.sql)?;

    let mut dummy_counts = SqlKindCounts::default();
    let mut on_row = |rowid: i64, payload: Vec<u8>| -> Result<()> {
        let values = table_row_values(&parsed, rowid, &payload)?;
        let row: Vec<Option<String>> = values
            .iter()
            .map(|value| value_to_string(value, &mut dummy_counts))
            .collect();
        sink.accept(row)
    };
    walk_table_rows(&mut file, &header, entry, &parsed, path, nrows, &mut on_row)
        .with_context(|| format!("failed reading rows for table '{table_name}'"))
}

/// Resolves one table's declared foreign keys to real (local column,
/// target) pairs, names spelled exactly as the schema defines them.
/// SQLite matches table and column names case-insensitively, so this
/// does too. A foreign key naming a table or column that doesn't exist
/// (legal in SQLite - enforcement is off by default and checked only at
/// write time) is dropped rather than reported as a real key, and so is
/// a bare `REFERENCES t` whose table declares no primary key (it would
/// point at the hidden rowid, which is no column here).
fn resolve_foreign_keys(
    parsed: &ParsedTable,
    entries: &[SchemaEntry],
    parsed_all: &[Option<ParsedTable>],
) -> Vec<(String, ColumnRef)> {
    let mut out: Vec<(String, ColumnRef, usize)> = Vec::new();
    for (local, table, target, clause) in &parsed.foreign_keys {
        let Some(local) = parsed
            .columns
            .iter()
            .find(|c| c.eq_ignore_ascii_case(local))
        else {
            continue;
        };
        let Some(t_idx) = entries
            .iter()
            .position(|e| e.name.eq_ignore_ascii_case(table))
        else {
            continue;
        };
        let Some(t_parsed) = &parsed_all[t_idx] else {
            continue;
        };
        let wanted = match target {
            FkTarget::Named(c) => c.as_str(),
            FkTarget::PrimaryKey(i) => match t_parsed.primary_key.get(*i) {
                Some(c) => c.as_str(),
                None => continue,
            },
        };
        let Some(column) = t_parsed
            .columns
            .iter()
            .find(|c| c.eq_ignore_ascii_case(wanted))
        else {
            continue;
        };
        out.push((
            local.clone(),
            ColumnRef {
                table: entries[t_idx].name.clone(),
                column: column.clone(),
                composite: Vec::new(),
            },
            *clause,
        ));
    }
    // A clause that resolved to two or more pairs is one composite key:
    // every pair carries the whole key, so no single column of it ever
    // reads as a complete join on its own.
    let key_of = |clause: usize| -> Vec<(String, String)> {
        out.iter()
            .filter(|(_, _, c)| *c == clause)
            .map(|(l, r, _)| (l.clone(), r.column.clone()))
            .collect()
    };
    let keys: Vec<Vec<(String, String)>> = out.iter().map(|(_, _, c)| key_of(*c)).collect();
    out.into_iter()
        .zip(keys)
        .map(|((local, mut r, _), key)| {
            if key.len() > 1 {
                r.composite = key;
            }
            (local, r)
        })
        .collect()
}

pub(crate) fn columns_from_sqlite(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let mut file = DbFile::open(path)?;
    // Only the fixed 100-byte file header is ever needed up front -
    // everything past it (the schema, every table's own rows) is
    // read one page at a time via `read_page` as the b-tree walk
    // actually needs it, rather than loading the whole database into
    // memory before a single row is decoded.
    let header_buf = file.header_bytes(path)?;
    let header = read_header(&header_buf, path)?;
    if header.text_encoding != 0 && header.text_encoding != 1 {
        bail!(
            "{path:?} uses SQLite text encoding {} (UTF-16), which isn't supported - only UTF-8 databases are",
            header.text_encoding
        );
    }

    let entries = read_schema(&mut file, &header, path)?;
    if entries.is_empty() {
        bail!("no user tables found in {path:?}");
    }

    // Every table's schema, parsed once up front: a declared foreign key
    // names another table, whose own column list (or primary key, for a
    // bare `REFERENCES t`) resolves the target.
    let parsed_all: Vec<Option<ParsedTable>> = entries
        .iter()
        .map(|e| parse_create_table(&e.sql).ok())
        .collect();
    let resolved_fks: Vec<Vec<(String, ColumnRef)>> = parsed_all
        .iter()
        .map(|parsed| match parsed {
            Some(p) => resolve_foreign_keys(p, &entries, &parsed_all),
            None => Vec::new(),
        })
        .collect();

    let mut out = Vec::new();
    for (entry, fks) in entries.into_iter().zip(resolved_fks) {
        let profiles = match profile_table(&mut file, &header, &entry, nrows, n_samples, path) {
            Ok(mut p) => {
                for (local, target) in fks {
                    if let Some(col) = p.iter_mut().find(|c| c.name == local)
                        && !col.references.contains(&target)
                    {
                        col.references.push(target);
                    }
                }
                p
            }
            Err(e) => vec![ColumnProfile {
                name: "value".to_string(),
                current_type: "unknown".to_string(),
                ideal_type: "String".to_string(),
                description: String::new(),
                missing_pct: 0.0,
                sample_values: Vec::new(),
                notes: format!("table '{}' could not be profiled: {e}", entry.name),
                row_count: 0, // unreadable - no real row count is knowable
                numeric_stats: None,
                content: None,
                references: Vec::new(),
                value_sketch: None,
                temporal_format: None,
            }],
        };
        out.push((entry.name, profiles));
    }
    Ok(out)
}

#[cfg(test)]
mod declared_key_tests {
    use super::*;

    #[test]
    fn parses_inline_table_level_and_named_foreign_keys() {
        let t = parse_create_table(
            "CREATE TABLE t (\n\
                   id INTEGER PRIMARY KEY,\n\
                   a INT REFERENCES users(uid) ON DELETE CASCADE,\n\
                   \"b col\" TEXT CONSTRAINT fk_b REFERENCES [Groups] ([gid]),\n\
                   c INT REFERENCES staff, -- bare: staff's primary key\n\
                   d INT, e INT,\n\
                   note TEXT DEFAULT 'references x(y)',\n\
                   CONSTRAINT fk_de FOREIGN KEY (d, e) REFERENCES pairs (p, q)\n\
                 )",
        )
        .unwrap();
        assert_eq!(t.primary_key, vec!["id".to_string()]);
        assert_eq!(
            t.foreign_keys,
            vec![
                ("a".into(), "users".into(), FkTarget::Named("uid".into()), 0),
                (
                    "b col".into(),
                    "Groups".into(),
                    FkTarget::Named("gid".into()),
                    1
                ),
                ("c".into(), "staff".into(), FkTarget::PrimaryKey(0), 2),
                ("d".into(), "pairs".into(), FkTarget::Named("p".into()), 3),
                ("e".into(), "pairs".into(), FkTarget::Named("q".into()), 3),
            ]
        );
    }

    #[test]
    fn composite_bare_reference_maps_positionally_onto_the_primary_key() {
        let t = parse_create_table(
            "CREATE TABLE s (o INT, l INT, FOREIGN KEY (o, l) REFERENCES lines)",
        )
        .unwrap();
        assert_eq!(
            t.foreign_keys,
            vec![
                ("o".into(), "lines".into(), FkTarget::PrimaryKey(0), 0),
                ("l".into(), "lines".into(), FkTarget::PrimaryKey(1), 0),
            ]
        );
        let lines = parse_create_table(
            "CREATE TABLE lines (order_id INT, line_no INT, PRIMARY KEY (order_id, line_no))",
        )
        .unwrap();
        assert_eq!(lines.primary_key, vec!["order_id", "line_no"]);
    }

    #[test]
    fn a_column_named_like_the_keyword_is_not_a_foreign_key() {
        let t = parse_create_table("CREATE TABLE t (\"references\" TEXT, x INT)").unwrap();
        assert!(t.foreign_keys.is_empty());
    }

    #[test]
    fn resolution_is_case_insensitive_and_drops_what_does_not_exist() {
        let sqls = [
            ("Staff", "CREATE TABLE Staff (Id INTEGER PRIMARY KEY)"),
            ("nokey", "CREATE TABLE nokey (v INT)"),
            (
                "t",
                "CREATE TABLE t (a INT REFERENCES staff(ID), b INT REFERENCES gone(x), \
                     c INT REFERENCES staff(missing), d INT REFERENCES nokey)",
            ),
        ];
        let entries: Vec<SchemaEntry> = sqls
            .iter()
            .map(|(n, q)| SchemaEntry {
                name: n.to_string(),
                rootpage: 2,
                sql: q.to_string(),
            })
            .collect();
        let parsed: Vec<Option<ParsedTable>> = entries
            .iter()
            .map(|e| parse_create_table(&e.sql).ok())
            .collect();
        let fks = resolve_foreign_keys(parsed[2].as_ref().unwrap(), &entries, &parsed);
        assert_eq!(
            fks,
            vec![(
                "a".to_string(),
                ColumnRef {
                    table: "Staff".into(),
                    column: "Id".into(),
                    composite: Vec::new(),
                }
            )]
        );
    }
}
