
use super::*;
use std::io::{Read, Seek, SeekFrom};

/// A hand-rolled SAS7BDAT reader. Unlike every pure-Rust crate this
/// project has hand-rolled away so far, there is no single
/// authoritative specification to verify against - SAS Institute
/// never published one, and the `sas7bdat` crate itself is the
/// product of the same reverse-engineering lineage (via `ReadStat`,
/// the open-source project most tools in this space are ultimately
/// cross-checked against) rather than an implementation of a public
/// spec. So the discipline here is the same "read the actual crate
/// before implementing" rule this project applies everywhere else,
/// just with that crate's own extensively-commented source standing
/// in for a spec document - many of its comments record a real,
/// previously-encountered corpus bug and the fixture that caught it,
/// which is exactly the kind of hard-won detail worth carrying
/// forward rather than re-deriving from scratch.
///
/// Scope is deliberately narrower than the reference crate's own:
/// that crate is built for high-throughput batch/SIMD scanning across
/// several execution-class fast paths (fused-contiguous, indexed-
/// pointer, indexed-compressed), tuned via its own extensive
/// benchmarking. This reader collapses all of that back into the one
/// underlying mechanism every SAS7BDAT file actually uses - walk a
/// page's subheader pointers (if any), decompress or borrow whatever
/// they reference, then fall back to whatever contiguous row bytes
/// remain on the page - since a single straightforward full-table
/// read has no need for the reference crate's performance-motivated
/// fast-path split. A column's label is read (it becomes the
/// `description`); value labels aren't, since SAS keeps them in a
/// separate catalog file.
const MAGIC: [u8; 32] = [
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC2, 0xEA, 0x81, 0x60,
    0xB3, 0x14, 0x11, 0xCF, 0xBD, 0x92, 0x08, 0x00, 0x09, 0xC7, 0x31, 0x8C, 0x18, 0x1F, 0x10, 0x11,
];
const ALIGN_OFFSET_4: u8 = 0x33;
const HEADER_START_SIZE: usize = 164;
const HEADER_END_SIZE: usize = 120;

const SIG_ROW_SIZE: u32 = 0xF7F7_F7F7;
const SIG_COLUMN_SIZE: u32 = 0xF6F6_F6F6;
const SIG_COLUMN_TEXT: u32 = 0xFFFF_FFFD;
const SIG_COLUMN_NAME: u32 = 0xFFFF_FFFF;
const SIG_COLUMN_ATTRS: u32 = 0xFFFF_FFFC;
const SIG_COLUMN_FORMAT: u32 = 0xFFFF_FBFE;
const SIG_COUNTS: u32 = 0xFFFF_FC00;
const SIG_COLUMN_LIST: u32 = 0xFFFF_FFFE;

const PAGE_TYPE_MASK: u16 = 0x0F00;
const PAGE_TYPE_META: u16 = 0x0000;
const PAGE_TYPE_DATA: u16 = 0x0100;
const PAGE_TYPE_MIX: u16 = 0x0200;
const PAGE_TYPE_AMD: u16 = 0x0400;
const PAGE_TYPE_META2: u16 = 0x4000;
const PAGE_TYPE_COMP: u16 = 0x9000;
const PAGE_TYPE_COMP_TABLE: u16 = 0x8000;

const MAX_ROW_LEN_PAGE_MULTIPLE: u64 = 16;
const MAX_COLUMNS: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endianness {
    Big,
    Little,
}

impl Endianness {
    fn u16(self, b: &[u8]) -> u16 {
        let a: [u8; 2] = b[0..2].try_into().unwrap();
        match self {
            Endianness::Big => u16::from_be_bytes(a),
            Endianness::Little => u16::from_le_bytes(a),
        }
    }
    fn u32(self, b: &[u8]) -> u32 {
        let a: [u8; 4] = b[0..4].try_into().unwrap();
        match self {
            Endianness::Big => u32::from_be_bytes(a),
            Endianness::Little => u32::from_le_bytes(a),
        }
    }
    fn u64(self, b: &[u8]) -> u64 {
        let a: [u8; 8] = b[0..8].try_into().unwrap();
        match self {
            Endianness::Big => u64::from_be_bytes(a),
            Endianness::Little => u64::from_le_bytes(a),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageKind {
    Meta,
    Data,
    Mix,
    Amd,
    Meta2,
    Comp,
    CompTable,
    Unknown,
}

fn classify_page(page_type: u16) -> PageKind {
    if (page_type & PAGE_TYPE_COMP) == PAGE_TYPE_COMP {
        return PageKind::Comp;
    }
    if (page_type & PAGE_TYPE_COMP_TABLE) == PAGE_TYPE_COMP_TABLE {
        return PageKind::CompTable;
    }
    if (page_type & PAGE_TYPE_META2) == PAGE_TYPE_META2 {
        return PageKind::Meta2;
    }
    match page_type & PAGE_TYPE_MASK {
        PAGE_TYPE_META => PageKind::Meta,
        PAGE_TYPE_DATA => PageKind::Data,
        PAGE_TYPE_MIX => PageKind::Mix,
        PAGE_TYPE_AMD => PageKind::Amd,
        _ => PageKind::Unknown,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompressionKind {
    None,
    Row,
    Binary,
}

struct Header {
    endianness: Endianness,
    uses_u64_pointers: bool,
    page_size: u32,
    page_count: u64,
    page_header_size: u32,
    subheader_pointer_size: u32,
    subheader_signature_size: usize,
    data_offset: u64,
    encoding_code: u8,
}

/// Verified directly against sqlite.org-style authoritative source
/// unavailable here - instead against the `sas7bdat` crate's own
/// `probe.rs`, the closest thing this format has to one (see the
/// module doc comment above).
fn read_header(data: &[u8], path: &Path) -> Result<Header> {
    let start = data
        .get(0..HEADER_START_SIZE)
        .context("file too small for a SAS7BDAT header")?;
    if start[0..32] != MAGIC {
        bail!("{path:?} does not start with the SAS7BDAT magic number");
    }
    let a2 = start[32];
    let a1 = start[35];
    let endian_byte = start[37];
    let endianness = match endian_byte {
        0x00 => Endianness::Big,
        0x01 => Endianness::Little,
        other => bail!("{path:?} has an unrecognized SAS7BDAT endianness byte {other:#04x}"),
    };
    let uses_u64_pointers = a2 == ALIGN_OFFSET_4;
    let pad = if a1 == ALIGN_OFFSET_4 { 4usize } else { 0 };
    let encoding_code = start[70];

    let mut cursor = HEADER_START_SIZE + pad;
    cursor += 8 + 8 + 8 + 8; // created_at, modified_at, created_diff, modified_diff (f64 each)

    let sizes = data
        .get(cursor..cursor + 8)
        .context("SAS7BDAT header truncated before page/header sizes")?;
    let header_size = endianness.u32(&sizes[0..4]);
    let page_size = endianness.u32(&sizes[4..8]);
    cursor += 8;

    let page_count = if uses_u64_pointers {
        let b = data
            .get(cursor..cursor + 8)
            .context("SAS7BDAT header truncated before page count")?;
        cursor += 8;
        endianness.u64(b)
    } else {
        let b = data
            .get(cursor..cursor + 4)
            .context("SAS7BDAT header truncated before page count")?;
        cursor += 4;
        u64::from(endianness.u32(b))
    };
    cursor += 8; // reserved

    let end = data
        .get(cursor..cursor + HEADER_END_SIZE)
        .context("SAS7BDAT header truncated before its trailing section")?;
    let _release = &end[0..8];
    let _ = end;

    if !(1024..=(1u32 << 24)).contains(&header_size) {
        bail!("{path:?} declares an implausible SAS7BDAT header size ({header_size})");
    }
    if !(1024..=(1u32 << 24)).contains(&page_size) {
        bail!("{path:?} declares an implausible SAS7BDAT page size ({page_size})");
    }
    if page_count == 0 || page_count > (1u64 << 24) {
        bail!("{path:?} declares an implausible SAS7BDAT page count ({page_count})");
    }

    Ok(Header {
        endianness,
        uses_u64_pointers,
        page_size,
        page_count,
        page_header_size: if uses_u64_pointers { 40 } else { 24 },
        subheader_pointer_size: if uses_u64_pointers { 24 } else { 12 },
        subheader_signature_size: if uses_u64_pointers { 8 } else { 4 },
        data_offset: u64::from(header_size),
        encoding_code,
    })
}

/// A signature is nominally 4 bytes, but on a 64-bit big-endian file
/// it is stored as an 8-byte field with the real value in the
/// *second* 4 bytes, preceded by `0xFFFFFFFF` - a genuine, otherwise
/// undiscoverable quirk found only by reading the reference crate's
/// own `parse_subheader_signature`.
fn parse_subheader_signature(header: &Header, data: &[u8]) -> Option<u32> {
    if data.len() < header.subheader_signature_size {
        return None;
    }
    let mut signature = header.endianness.u32(&data[0..4]);
    if header.endianness == Endianness::Big
        && header.uses_u64_pointers
        && signature == u32::MAX
        && data.len() >= 8
    {
        signature = header.endianness.u32(&data[4..8]);
    }
    Some(signature)
}

fn is_recognized_signature(sig: u32) -> bool {
    matches!(
        sig,
        SIG_ROW_SIZE
            | SIG_COLUMN_SIZE
            | SIG_COLUMN_TEXT
            | SIG_COLUMN_NAME
            | SIG_COLUMN_ATTRS
            | SIG_COLUMN_FORMAT
            | SIG_COUNTS
            | SIG_COLUMN_LIST
    )
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct TextRef {
    index: u16,
    offset: u16,
    length: u16,
}

fn parse_text_ref(endianness: Endianness, b: &[u8]) -> TextRef {
    TextRef {
        index: endianness.u16(&b[0..2]),
        offset: endianness.u16(&b[2..4]),
        length: endianness.u16(&b[4..6]),
    }
}

#[derive(Default)]
struct TextStore {
    blobs: Vec<Vec<u8>>,
}

impl TextStore {
    fn push(&mut self, blob: &[u8]) {
        self.blobs.push(blob.to_vec());
    }
    fn resolve(&self, r: TextRef) -> Option<&[u8]> {
        if r.length == 0 {
            return None;
        }
        let blob = self.blobs.get(r.index as usize)?;
        let start = usize::from(r.offset);
        let end = start.checked_add(usize::from(r.length))?;
        blob.get(start..end)
    }
}

#[derive(Clone, Default)]
struct ColumnRaw {
    name_ref: TextRef,
    format_ref: TextRef,
    label_ref: TextRef,
    /// The column's own human-written description (SAS's `LABEL`),
    /// resolved from `label_ref` once the text store is complete;
    /// empty when the column has none.
    label: String,
    offset: u32,
    width: u32,
    type_code: u8,
}

#[derive(Default)]
struct RowInfo {
    row_length: u32,
    total_rows: u64,
    /// The cap for a `Mix` page's trailing contiguous row(s) - a
    /// *file-wide* value from this same subheader, genuinely
    /// distinct from a Data page's own per-page row-count header
    /// field. Conflating the two (using the per-page field for both
    /// page kinds) was a real bug this reader shipped with
    /// initially: with no `rows_per_page` cap, a Mix page's leftover
    /// unused space (padding past its one real trailing row, sized
    /// coincidentally as a multiple of the row length) got read as
    /// extra phantom rows - caught by the oracle comparison
    /// producing garbage values spliced into otherwise-correct
    /// columns on several real fixtures (`cars.sas7bdat`,
    /// `productsales.sas7bdat`).
    rows_per_page: u64,
    compression_ref: TextRef,
}

#[derive(Default)]
struct Metadata {
    text_store: TextStore,
    columns: Vec<ColumnRaw>,
    column_count: Option<u32>,
    row_info: Option<RowInfo>,
    names_seen: usize,
    attrs_seen: usize,
    formats_seen: usize,
}

impl Metadata {
    fn ensure_column(&mut self, index: usize) -> Result<&mut ColumnRaw> {
        if index >= MAX_COLUMNS {
            bail!("SAS7BDAT metadata describes more columns than this reader will allocate for");
        }
        if index >= self.columns.len() {
            self.columns.resize(index + 1, ColumnRaw::default());
        }
        Ok(&mut self.columns[index])
    }
}

/// Reads exactly one page fresh off disk via `Seek`, instead of
/// slicing into a whole-file buffer - both `parse_metadata` and
/// `collect_rows` walk every page in strictly increasing order with
/// no backward jumps at all (a subheader pointer is always local to
/// its own page, never a reference to another page number the way
/// SQLite's own b-tree child pointers are), so this needs nothing
/// more sophisticated than a plain forward `Seek` per page - the
/// genuine two-pass structure this format has (see this module's own
/// doc comment on why that's a materially different problem from
/// SQLite's/Parquet's/Arrow IPC's own single-pass-but-random-access
/// shape) means the file is read twice from disk, once per pass, but
/// neither pass ever needs more than one page resident at a time.
fn read_page(
    file: &mut fs::File,
    header: &Header,
    page_index: u64,
    path: &Path,
) -> Result<Vec<u8>> {
    let offset = header.data_offset + page_index * u64::from(header.page_size);
    file.seek(SeekFrom::Start(offset))
        .with_context(|| format!("failed seeking to SAS7BDAT page {page_index} in {path:?}"))?;
    let mut buf = vec![0u8; header.page_size as usize];
    file.read_exact(&mut buf)
        .with_context(|| format!("SAS7BDAT page {page_index} is out of range in {path:?}"))?;
    Ok(buf)
}

fn parse_metadata(file: &mut fs::File, header: &Header, path: &Path) -> Result<Metadata> {
    let mut meta = Metadata::default();
    for page_index in 0..header.page_count {
        let page = read_page(file, header, page_index, path)?;
        let hdr = header.page_header_size as usize;
        let page_type = header.endianness.u16(
            page.get(hdr - 8..hdr - 6)
                .context("truncated SAS7BDAT page header")?,
        );
        let kind = classify_page(page_type);
        if !matches!(
            kind,
            PageKind::Meta | PageKind::Mix | PageKind::Meta2 | PageKind::Amd
        ) {
            continue;
        }
        let subheader_count = header.endianness.u16(
            page.get(hdr - 4..hdr - 2)
                .context("truncated SAS7BDAT page header")?,
        ) as usize;
        let pointer_size = header.subheader_pointer_size as usize;
        let max_subheaders = page.len().saturating_sub(hdr) / pointer_size.max(1);
        let subheader_count = subheader_count.min(max_subheaders);

        let mut cursor = hdr;
        for _ in 0..subheader_count {
            let pointer = page
                .get(cursor..cursor + pointer_size)
                .context("truncated SAS7BDAT subheader pointer")?;
            cursor += pointer_size;
            let (offset, length, compression, _) = parse_pointer(header, pointer)?;
            if length == 0 || compression != 0 {
                continue;
            }
            let end = offset
                .checked_add(length)
                .context("subheader pointer overflow")?;
            let Some(sub) = page.get(offset..end) else {
                continue;
            };
            let Some(sig) = parse_subheader_signature(header, sub) else {
                continue;
            };
            match sig {
                SIG_COLUMN_TEXT => meta
                    .text_store
                    .push(&sub[header.subheader_signature_size..]),
                SIG_COLUMN_NAME => parse_column_name_subheader(&mut meta, sub, header)?,
                SIG_COLUMN_ATTRS => parse_column_attrs_subheader(&mut meta, sub, header)?,
                SIG_COLUMN_FORMAT => parse_column_format_subheader(&mut meta, sub, header)?,
                SIG_COLUMN_SIZE => parse_column_size_subheader(&mut meta, sub, header)?,
                SIG_ROW_SIZE => meta.row_info = Some(parse_row_size_subheader(sub, header)?),
                _ => {}
            }
        }
    }
    Ok(meta)
}

/// The pointer's 4th field (`is_compressed_data`, immediately after
/// the compression-mode byte) gates a real, easy-to-miss fallback:
/// a compression-mode-0 pointer whose signature isn't one of the
/// known metadata subheaders is only ever real row data when this
/// flag is set - otherwise it's some other, unrecognized subheader
/// kind this reader doesn't need to understand, and must be skipped
/// rather than blindly sliced into row-length chunks. Missing this
/// flag entirely (mistakenly reusing metadata parsing's simpler
/// 3-field pointer shape for row extraction too) was a real bug
/// this reader shipped with initially, caught by the oracle
/// comparison producing garbage numeric/text values on several real
/// fixtures (`productsales.sas7bdat`, `load_log.sas7bdat`) - the
/// giant-magnitude float strings were literally metadata bytes
/// misread as row bytes.
fn parse_pointer(header: &Header, pointer: &[u8]) -> Result<(usize, usize, u8, bool)> {
    if header.uses_u64_pointers {
        let offset = usize::try_from(
            header.endianness.u64(
                pointer
                    .get(0..8)
                    .context("truncated 64-bit subheader pointer")?,
            ),
        )
        .context("subheader pointer offset exceeds usize")?;
        let length = usize::try_from(
            header.endianness.u64(
                pointer
                    .get(8..16)
                    .context("truncated 64-bit subheader pointer")?,
            ),
        )
        .context("subheader pointer length exceeds usize")?;
        let compression = *pointer
            .get(16)
            .context("subheader pointer missing compression byte")?;
        let is_compressed_data = *pointer
            .get(17)
            .context("subheader pointer missing flag byte")?
            != 0;
        Ok((offset, length, compression, is_compressed_data))
    } else {
        let offset = usize::try_from(
            header.endianness.u32(
                pointer
                    .get(0..4)
                    .context("truncated 32-bit subheader pointer")?,
            ),
        )
        .context("subheader pointer offset exceeds usize")?;
        let length = usize::try_from(
            header.endianness.u32(
                pointer
                    .get(4..8)
                    .context("truncated 32-bit subheader pointer")?,
            ),
        )
        .context("subheader pointer length exceeds usize")?;
        let compression = *pointer
            .get(8)
            .context("subheader pointer missing compression byte")?;
        let is_compressed_data = *pointer
            .get(9)
            .context("subheader pointer missing flag byte")?
            != 0;
        Ok((offset, length, compression, is_compressed_data))
    }
}

fn subheader_entries(len: usize, uses_u64: bool, chunk_width: usize) -> usize {
    let base = if uses_u64 { 28 } else { 20 };
    len.saturating_sub(base) / chunk_width
}

fn parse_column_name_subheader(meta: &mut Metadata, bytes: &[u8], header: &Header) -> Result<()> {
    let entries = subheader_entries(bytes.len(), header.uses_u64_pointers, 8);
    let mut cursor = header.subheader_signature_size + 8;
    let start = meta.names_seen;
    for i in 0..entries {
        let text_ref = parse_text_ref(
            header.endianness,
            bytes
                .get(cursor..cursor + 6)
                .context("truncated column name entry")?,
        );
        meta.ensure_column(start + i)?.name_ref = text_ref;
        cursor += 8;
    }
    meta.names_seen += entries;
    Ok(())
}

fn parse_column_attrs_subheader(meta: &mut Metadata, bytes: &[u8], header: &Header) -> Result<()> {
    let row_size = if header.uses_u64_pointers { 16 } else { 12 };
    let entries = subheader_entries(bytes.len(), header.uses_u64_pointers, row_size);
    let mut cursor = header.subheader_signature_size + 8;
    let start = meta.attrs_seen;
    for i in 0..entries {
        let column = meta.ensure_column(start + i)?;
        if header.uses_u64_pointers {
            column.offset = u32::try_from(
                header.endianness.u64(
                    bytes
                        .get(cursor..cursor + 8)
                        .context("truncated column attrs")?,
                ),
            )
            .context("column offset exceeds u32")?;
            column.width = header.endianness.u32(
                bytes
                    .get(cursor + 8..cursor + 12)
                    .context("truncated column attrs")?,
            );
            column.type_code = *bytes
                .get(cursor + 14)
                .context("column attrs missing type code")?;
            cursor += 16;
        } else {
            column.offset = header.endianness.u32(
                bytes
                    .get(cursor..cursor + 4)
                    .context("truncated column attrs")?,
            );
            column.width = header.endianness.u32(
                bytes
                    .get(cursor + 4..cursor + 8)
                    .context("truncated column attrs")?,
            );
            column.type_code = *bytes
                .get(cursor + 10)
                .context("column attrs missing type code")?;
            cursor += 12;
        }
    }
    meta.attrs_seen += entries;
    Ok(())
}

fn parse_column_format_subheader(meta: &mut Metadata, bytes: &[u8], header: &Header) -> Result<()> {
    let index = meta.formats_seen;
    let column = meta.ensure_column(index)?;
    // The label's text reference sits right after the format's: the
    // format at 34 (46 in a 64-bit file), the label at 40 (52).
    let format_off = if header.uses_u64_pointers { 46 } else { 34 };
    column.format_ref = parse_text_ref(
        header.endianness,
        bytes
            .get(format_off..format_off + 6)
            .context("truncated column format ref")?,
    );
    column.label_ref = parse_text_ref(
        header.endianness,
        bytes
            .get(format_off + 6..format_off + 12)
            .context("truncated column label ref")?,
    );
    meta.formats_seen += 1;
    Ok(())
}

fn parse_column_size_subheader(meta: &mut Metadata, bytes: &[u8], header: &Header) -> Result<()> {
    let count = if header.uses_u64_pointers {
        header.endianness.u64(
            bytes
                .get(8..16)
                .context("truncated column size subheader")?,
        )
    } else {
        u64::from(
            header
                .endianness
                .u32(bytes.get(4..8).context("truncated column size subheader")?),
        )
    };
    let count = u32::try_from(count).context("SAS7BDAT column count exceeds u32")?;
    if count as usize > MAX_COLUMNS {
        bail!("SAS7BDAT metadata declares {count} columns, more than this reader supports");
    }
    meta.column_count = Some(count);
    Ok(())
}

fn parse_row_size_subheader(bytes: &[u8], header: &Header) -> Result<RowInfo> {
    let (row_length, total_rows, rows_per_page) = if header.uses_u64_pointers {
        (
            u32::try_from(
                header
                    .endianness
                    .u64(bytes.get(40..48).context("truncated row size subheader")?),
            )
            .context("row length exceeds u32")?,
            header
                .endianness
                .u64(bytes.get(48..56).context("truncated row size subheader")?),
            header.endianness.u64(
                bytes
                    .get(120..128)
                    .context("truncated row size subheader")?,
            ),
        )
    } else {
        (
            header
                .endianness
                .u32(bytes.get(20..24).context("truncated row size subheader")?),
            u64::from(
                header
                    .endianness
                    .u32(bytes.get(24..28).context("truncated row size subheader")?),
            ),
            u64::from(
                header
                    .endianness
                    .u32(bytes.get(60..64).context("truncated row size subheader")?),
            ),
        )
    };
    let compression_ref_offset = bytes
        .len()
        .checked_sub(118)
        .context("row size subheader missing compression ref")?;
    let compression_ref = parse_text_ref(
        header.endianness,
        bytes
            .get(compression_ref_offset..compression_ref_offset + 6)
            .context("truncated compression ref")?,
    );
    Ok(RowInfo {
        row_length,
        total_rows,
        rows_per_page,
        compression_ref,
    })
}

// --- RLE ("SASYZCRL") and RDC/binary ("SASYZCR2") row decompression ---
// Both algorithms and every magic constant below are ported directly
// from the reference crate's own `compression.rs`, which documents
// each one's provenance and includes its own worked byte-level test
// cases - reused here as this reader's own verification, not just
// trusted on the strength of the port. The reference crate's
// `wild_copy`/`wild_fill` SIMD-style overrun tricks are omitted
// (pure throughput optimizations, irrelevant to a single-pass full
// read), but every length/bounds check they exist alongside is kept.

const RLE_COMMAND_LENGTHS: [usize; 16] = [1, 1, 0, 0, 2, 1, 1, 1, 0, 0, 0, 0, 1, 0, 0, 0];

fn decompress_rle(input: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(expected_len);
    let mut cursor = 0usize;
    while cursor < input.len() && out.len() < expected_len {
        let control = input[cursor];
        cursor += 1;
        let command = usize::from(control >> 4);
        if command >= RLE_COMMAND_LENGTHS.len() {
            bail!("unknown RLE command in a compressed SAS7BDAT row");
        }
        let nibble = usize::from(control & 0x0F);
        if cursor + RLE_COMMAND_LENGTHS[command] > input.len() {
            bail!("RLE command exceeds input length");
        }
        let (mut copy_len, mut insert_len, mut insert_byte) = (0usize, 0usize, 0u8);
        match command {
            0 => {
                copy_len = usize::from(input[cursor]) + 64 + nibble * 256;
                cursor += 1;
            }
            1 => {
                copy_len = usize::from(input[cursor]) + 64 + nibble * 256 + 4096;
                cursor += 1;
            }
            2 => copy_len = nibble + 96,
            4 => {
                insert_len = usize::from(input[cursor]) + 18 + nibble * 256;
                insert_byte = input[cursor + 1];
                cursor += 2;
            }
            5 => {
                insert_len = usize::from(input[cursor]) + 17 + nibble * 256;
                insert_byte = b'@';
                cursor += 1;
            }
            6 => {
                insert_len = usize::from(input[cursor]) + 17 + nibble * 256;
                insert_byte = b' ';
                cursor += 1;
            }
            7 => {
                insert_len = usize::from(input[cursor]) + 17 + nibble * 256;
                cursor += 1;
            }
            8 => copy_len = nibble + 1,
            9 => copy_len = nibble + 17,
            10 => copy_len = nibble + 33,
            11 => copy_len = nibble + 49,
            12 => {
                insert_byte = input[cursor];
                insert_len = nibble + 3;
                cursor += 1;
            }
            13 => {
                insert_len = nibble + 2;
                insert_byte = b'@';
            }
            14 => {
                insert_len = nibble + 2;
                insert_byte = b' ';
            }
            15 => insert_len = nibble + 2,
            _ => {}
        }
        if copy_len > 0 {
            if cursor + copy_len > input.len() {
                bail!("RLE copy exceeds input length");
            }
            if out.len() + copy_len > expected_len {
                bail!("RLE copy exceeds output length");
            }
            out.extend_from_slice(&input[cursor..cursor + copy_len]);
            cursor += copy_len;
        }
        if insert_len > 0 {
            if out.len() + insert_len > expected_len {
                bail!("RLE insert exceeds output length");
            }
            out.resize(out.len() + insert_len, insert_byte);
        }
    }
    if out.len() != expected_len {
        bail!("RLE-decompressed row has the wrong length");
    }
    Ok(out)
}

fn copy_backref(out: &mut Vec<u8>, back: usize, len: usize) -> Result<()> {
    if back == 0 || out.len() < back {
        bail!("RDC copy-backref refers outside the row decoded so far");
    }
    let start = out.len() - back;
    if len <= back {
        out.extend_from_within(start..start + len);
    } else {
        for i in 0..len {
            let byte = out[start + i];
            out.push(byte);
        }
    }
    Ok(())
}

fn decompress_rdc(input: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(expected_len);
    let mut cursor = 0usize;
    let ensure_room = |out: &[u8], add: usize| -> Result<()> {
        if out.len() + add > expected_len {
            bail!("RDC-decompressed row would exceed its declared length");
        }
        Ok(())
    };
    'words: while cursor + 2 <= input.len() {
        let prefix = u16::from_be_bytes([input[cursor], input[cursor + 1]]);
        cursor += 2;
        for bit in 0..16u8 {
            if (prefix & (1 << (15 - bit))) == 0 {
                if cursor >= input.len() {
                    break 'words;
                }
                ensure_room(&out, 1)?;
                out.push(input[cursor]);
                cursor += 1;
                continue;
            }
            if cursor + 2 > input.len() {
                bail!("RDC marker exceeds input");
            }
            let marker = input[cursor];
            let next = input[cursor + 1];
            cursor += 2;
            if marker <= 0x0F {
                let fill_len = 3 + usize::from(marker);
                ensure_room(&out, fill_len)?;
                out.resize(out.len() + fill_len, next);
            } else if (marker >> 4) == 1 {
                if cursor >= input.len() {
                    bail!("RDC insert length exceeds input");
                }
                let fill_len = 19 + usize::from(marker & 0x0F) + usize::from(next) * 16;
                let fill_byte = input[cursor];
                cursor += 1;
                ensure_room(&out, fill_len)?;
                out.resize(out.len() + fill_len, fill_byte);
            } else if (marker >> 4) == 2 {
                if cursor >= input.len() {
                    bail!("RDC copy length exceeds input");
                }
                let copy_len = 16 + usize::from(input[cursor]);
                cursor += 1;
                let back = 3 + usize::from(marker & 0x0F) + usize::from(next) * 16;
                ensure_room(&out, copy_len)?;
                copy_backref(&mut out, back, copy_len)?;
            } else {
                let copy_len = usize::from(marker >> 4);
                let back = 3 + usize::from(marker & 0x0F) + usize::from(next) * 16;
                ensure_room(&out, copy_len)?;
                copy_backref(&mut out, back, copy_len)?;
            }
        }
    }
    if out.len() != expected_len {
        bail!("RDC-decompressed row has the wrong length");
    }
    Ok(out)
}

fn decompress_row(kind: CompressionKind, input: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    match kind {
        CompressionKind::None => Ok(input.to_vec()),
        CompressionKind::Row => decompress_rle(input, expected_len),
        CompressionKind::Binary => decompress_rdc(input, expected_len),
    }
}

fn is_data_bearing(kind: PageKind, compression: CompressionKind) -> bool {
    matches!(
        kind,
        PageKind::Data | PageKind::Mix | PageKind::Amd | PageKind::Comp | PageKind::CompTable
    ) || (compression != CompressionKind::None && matches!(kind, PageKind::Meta | PageKind::Meta2))
}

fn align8(offset: usize) -> usize {
    let rem = offset % 8;
    if rem == 0 { offset } else { offset + (8 - rem) }
}

#[allow(clippy::too_many_arguments)]
/// Walks the file's pages a second time (metadata is already fully
/// parsed by now) and hands each decoded row's raw bytes to `on_row`
/// as it's produced, rather than collecting every row into a
/// `Vec<Vec<u8>>` first - so peak memory stays at one page plus one
/// row, not the whole table. `on_row` returns the running count of
/// rows it has accepted so far, which this uses for its own `want`
/// (row-limit) cap checks in place of a `rows.len()` it no longer has.
fn collect_rows(
    file: &mut fs::File,
    header: &Header,
    row_len: u32,
    total_rows: u64,
    rows_per_page: u64,
    compression: CompressionKind,
    limit: Option<usize>,
    path: &Path,
    mut on_row: impl FnMut(&[u8]) -> Result<u64>,
) -> Result<()> {
    let row_len = row_len as usize;
    if row_len == 0 || total_rows == 0 {
        return Ok(());
    }
    let max_row_len = u64::from(header.page_size) * MAX_ROW_LEN_PAGE_MULTIPLE;
    if row_len as u64 > max_row_len {
        bail!("SAS7BDAT declares a {row_len} byte row, implausibly larger than its page size");
    }

    let want = limit.map_or(total_rows, |n| (n as u64).min(total_rows));
    let mut produced: u64 = 0;
    let hdr = header.page_header_size as usize;
    let pointer_size = header.subheader_pointer_size as usize;

    'pages: for page_index in 0..header.page_count {
        let page = read_page(file, header, page_index, path)?;
        let page_type = header.endianness.u16(
            page.get(hdr - 8..hdr - 6)
                .context("truncated SAS7BDAT page header")?,
        );
        let kind = classify_page(page_type);
        if !is_data_bearing(kind, compression) {
            continue;
        }
        let page_row_count = header.endianness.u16(
            page.get(hdr - 6..hdr - 4)
                .context("truncated SAS7BDAT page header")?,
        ) as u64;
        let subheader_count_raw = header.endianness.u16(
            page.get(hdr - 4..hdr - 2)
                .context("truncated SAS7BDAT page header")?,
        ) as usize;
        let max_subheaders = page.len().saturating_sub(hdr) / pointer_size.max(1);
        let subheader_count = subheader_count_raw.min(max_subheaders);

        let mut produced_here = 0u64;
        if subheader_count != 0 {
            let mut cursor = hdr;
            for _ in 0..subheader_count {
                if produced >= want {
                    break 'pages;
                }
                let pointer = page
                    .get(cursor..cursor + pointer_size)
                    .context("truncated SAS7BDAT subheader pointer")?;
                cursor += pointer_size;
                let (offset, length, comp, is_compressed_data) = parse_pointer(header, pointer)?;
                if length == 0 {
                    continue;
                }
                let end = offset
                    .checked_add(length)
                    .context("subheader pointer overflow")?;
                let Some(sub) = page.get(offset..end) else {
                    continue;
                };
                match comp {
                    0 => {
                        if !is_compressed_data {
                            continue;
                        }
                        let sig = parse_subheader_signature(header, sub).unwrap_or(0);
                        if is_recognized_signature(sig) {
                            continue;
                        }
                        let mut off = 0usize;
                        while off + row_len <= sub.len() {
                            if produced >= want {
                                break;
                            }
                            produced = on_row(&sub[off..off + row_len])?;
                            produced_here += 1;
                            off += row_len;
                        }
                    }
                    1 => {}
                    4 => {
                        let decoded = decompress_row(compression, sub, row_len)?;
                        produced = on_row(&decoded)?;
                        produced_here += 1;
                    }
                    other => bail!("unsupported SAS7BDAT subheader compression mode {other}"),
                }
            }
        }

        // Only Data and Mix pages ever contribute rows via this
        // fallback (matching the reference crate's own
        // `calculate_rows_to_take`, whose `match` has no arm for any
        // other page kind) - and, critically, each caps its row
        // count from a *different* source: a Data page's own
        // per-page header field, versus a Mix page's file-wide
        // `rows_per_page` (from the ROW_SIZE subheader). Conflating
        // the two - using the per-page field for a Mix page too -
        // let leftover unused page space past a Mix page's one real
        // trailing row read as extra phantom rows whenever that
        // space happened to be a whole multiple of the row length.
        if produced_here == 0 && matches!(kind, PageKind::Data | PageKind::Mix) {
            let data_start = if kind == PageKind::Data {
                hdr
            } else {
                align8(hdr + subheader_count * pointer_size)
            };
            if data_start >= page.len() {
                continue;
            }
            let available = page.len() - data_start;
            let possible_rows = (available / row_len) as u64;
            let cap = match kind {
                PageKind::Data => {
                    if page_row_count == 0 {
                        possible_rows
                    } else {
                        page_row_count
                    }
                }
                _ => {
                    if rows_per_page == 0 {
                        possible_rows
                    } else {
                        rows_per_page
                    }
                }
            };
            let rows_here = possible_rows.min(cap).min(want.saturating_sub(produced));
            let mut off = data_start;
            for _ in 0..rows_here {
                produced = on_row(&page[off..off + row_len])?;
                off += row_len;
            }
        }

        if produced >= want {
            break;
        }
    }
    Ok(())
}

// --- Text decoding ---
// SAS declares its own text encoding as a numeric code; this table
// maps every code the reference crate recognizes to its name, so an
// unsupported encoding is still identified by name in the error
// rather than left as a bare number. Actually *decoding* is
// deliberately limited to UTF-8/US-ASCII and Windows-1252 (reusing
// the exact table already verified for Stata's own hand-roll) - the
// same disclosed-boundary choice this project's dBase reader already
// makes for the ~20 legacy codepages neither of its own optional
// dependencies ever covered, made here for the same reason: the
// remaining ~70 codepages include several genuinely complex
// multi-byte/stateful schemes (Shift-JIS, EUC-JP/KR, Big5, GB18030,
// ISO-2022-*), and adding a real charset-conversion library is
// exactly the kind of dependency-weight tradeoff this project
// already declines elsewhere (see "No SPSS"/"No DuckDB").
/// The full code -> name table, ported from the reference crate's own
/// `probe.rs` - kept complete (not trimmed to the handful this reader
/// actually decodes) so an unsupported encoding is reported by its
/// real name rather than a bare, unhelpful numeric code.
fn lookup_encoding_name(code: u8) -> Option<&'static str> {
    const MAP: &[(u8, &str)] = &[
        (0, "WINDOWS-1252"),
        (20, "UTF-8"),
        (28, "US-ASCII"),
        (29, "ISO-8859-1"),
        (30, "ISO-8859-2"),
        (31, "ISO-8859-3"),
        (32, "ISO-8859-4"),
        (33, "ISO-8859-5"),
        (34, "ISO-8859-6"),
        (35, "ISO-8859-7"),
        (36, "ISO-8859-8"),
        (37, "ISO-8859-9"),
        (39, "ISO-8859-11"),
        (40, "ISO-8859-15"),
        (41, "CP437"),
        (42, "CP850"),
        (43, "CP852"),
        (44, "CP857"),
        (45, "CP858"),
        (46, "CP862"),
        (47, "CP864"),
        (48, "CP865"),
        (49, "CP866"),
        (50, "CP869"),
        (51, "CP874"),
        (52, "CP921"),
        (53, "CP922"),
        (54, "CP1129"),
        (55, "CP720"),
        (56, "CP737"),
        (57, "CP775"),
        (58, "CP860"),
        (59, "CP863"),
        (60, "WINDOWS-1250"),
        (61, "WINDOWS-1251"),
        (62, "WINDOWS-1252"),
        (63, "WINDOWS-1253"),
        (64, "WINDOWS-1254"),
        (65, "WINDOWS-1255"),
        (66, "WINDOWS-1256"),
        (67, "WINDOWS-1257"),
        (68, "WINDOWS-1258"),
        (69, "MACROMAN"),
        (70, "MACARABIC"),
        (71, "MACHEBREW"),
        (72, "MACGREEK"),
        (73, "MACTHAI"),
        (75, "MACTURKISH"),
        (76, "MACUKRAINE"),
        (118, "CP950"),
        (119, "EUC-TW"),
        (123, "BIG-5"),
        (125, "GB18030"),
        (126, "WINDOWS-936"),
        (128, "CP1381"),
        (134, "EUC-JP"),
        (136, "CP949"),
        (137, "CP942"),
        (138, "CP932"),
        (140, "EUC-KR"),
        (141, "CP949"),
        (142, "CP949"),
        (163, "MACICELAND"),
        (167, "ISO-2022-JP"),
        (168, "ISO-2022-KR"),
        (169, "ISO-2022-CN"),
        (172, "ISO-2022-CN-EXT"),
        (204, "WINDOWS-1252"),
        (205, "GB18030"),
        (227, "ISO-8859-14"),
        (242, "ISO-8859-13"),
        (245, "MACCROATIAN"),
        (246, "MACCYRILLIC"),
        (247, "MACROMANIA"),
        (248, "SHIFT_JISX0213"),
    ];
    MAP.iter().find(|&&(c, _)| c == code).map(|&(_, n)| n)
}

#[cfg(all(test, feature = "cjk"))]
mod cjk_tests {
    use super::*;

    /// SAS names its East Asian encodings (134 is EUC-JP, 123 BIG-5);
    /// a column of padded values decodes as that encoding.
    #[test]
    fn east_asian_encoding_codes_resolve_to_decoders() {
        let path = Path::new("x.sas7bdat");
        let euc = resolve_text_decoder(134, path).unwrap();
        assert_eq!(
            decode_text(b"\xc6\xfc\xcb\xdc\xb8\xec  \0", euc).as_deref(),
            Some("日本語")
        );
        let big5 = resolve_text_decoder(123, path).unwrap();
        assert_eq!(
            decode_text(b"\xa4\xa4\xa4\xe5 ", big5).as_deref(),
            Some("中文")
        );
        // The stateful ISO-2022 pages SAS lists for Korean/Chinese have no
        // WHATWG decoder and stay a disclosed refusal.
        assert!(resolve_text_decoder(168, path).is_err());
    }
}

const WINDOWS_1252_HIGH: [u16; 128] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178, 0x00A0, 0x00A1, 0x00A2, 0x00A3,
    0x00A4, 0x00A5, 0x00A6, 0x00A7, 0x00A8, 0x00A9, 0x00AA, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x00AF,
    0x00B0, 0x00B1, 0x00B2, 0x00B3, 0x00B4, 0x00B5, 0x00B6, 0x00B7, 0x00B8, 0x00B9, 0x00BA, 0x00BB,
    0x00BC, 0x00BD, 0x00BE, 0x00BF, 0x00C0, 0x00C1, 0x00C2, 0x00C3, 0x00C4, 0x00C5, 0x00C6, 0x00C7,
    0x00C8, 0x00C9, 0x00CA, 0x00CB, 0x00CC, 0x00CD, 0x00CE, 0x00CF, 0x00D0, 0x00D1, 0x00D2, 0x00D3,
    0x00D4, 0x00D5, 0x00D6, 0x00D7, 0x00D8, 0x00D9, 0x00DA, 0x00DB, 0x00DC, 0x00DD, 0x00DE, 0x00DF,
    0x00E0, 0x00E1, 0x00E2, 0x00E3, 0x00E4, 0x00E5, 0x00E6, 0x00E7, 0x00E8, 0x00E9, 0x00EA, 0x00EB,
    0x00EC, 0x00ED, 0x00EE, 0x00EF, 0x00F0, 0x00F1, 0x00F2, 0x00F3, 0x00F4, 0x00F5, 0x00F6, 0x00F7,
    0x00F8, 0x00F9, 0x00FA, 0x00FB, 0x00FC, 0x00FD, 0x00FE, 0x00FF,
];

fn decode_windows_1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if b < 0x80 {
                char::from(b)
            } else {
                char::from_u32(u32::from(WINDOWS_1252_HIGH[usize::from(b) - 0x80]))
                    .unwrap_or('\u{FFFD}')
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
enum TextDecoder {
    Utf8,
    Windows1252,
    CodePage(&'static [u16; 256]),
    #[cfg(feature = "cjk")]
    Cjk(CjkEncoding),
}

/// `resolve_encoding` in the reference crate delegates label
/// resolution to `encoding_rs`, which implements the WHATWG Encoding
/// Standard - and that standard, for real-world web-compatibility
/// reasons (virtually all content actually labeled "ISO-8859-1" in
/// practice is Windows-1252, not genuine Latin-1), defines
/// `"iso-8859-1"` as a plain *alias* for the `windows-1252` decoder,
/// not true Latin-1. Confirmed directly against `encoding_rs` itself
/// (`Encoding::for_label(b"iso-8859-1").name()` returns
/// `"windows-1252"`) rather than assumed - an earlier version of
/// this function decoded "ISO-8859-1" as genuine Latin-1 instead,
/// caught by an oracle mismatch on a real fixture
/// (`test16.sas7bdat`) whose non-ASCII text only diverged from the
/// crate's own output in the high-byte range this quirk affects.
fn resolve_text_decoder(encoding_code: u8, path: &Path) -> Result<TextDecoder> {
    match lookup_encoding_name(encoding_code) {
        Some("UTF-8" | "US-ASCII") => Ok(TextDecoder::Utf8),
        Some("WINDOWS-1252" | "ISO-8859-1") => Ok(TextDecoder::Windows1252),
        // Every other single-byte encoding, through `codepage_support`.
        // Labels encoding_rs knows resolve the way it resolves them
        // (the WHATWG aliases: ISO-8859-9 is windows-1254, ISO-8859-11
        // and CP874 are windows-874, MACUKRAINE is x-mac-cyrillic).
        // For the DOS and remaining Mac code pages encoding_rs has no
        // decoder and the reference crate falls back to UTF-8; these
        // use the real code page instead.
        Some(name) if sas_single_byte_table(name).is_some() => {
            Ok(TextDecoder::CodePage(sas_single_byte_table(name).unwrap()))
        }
        // The East Asian encodings SAS names that have a WHATWG
        // decoder: Shift-JIS (CP932), EUC-JP, EUC-KR, CP949, CP950,
        // BIG-5, GB18030, WINDOWS-936.
        Some(name)
            if cjk_encoding_from_label(&name.to_ascii_lowercase().replace('_', "-")).is_some() =>
        {
            let enc =
                cjk_encoding_from_label(&name.to_ascii_lowercase().replace('_', "-")).unwrap();
            #[cfg(feature = "cjk")]
            return Ok(TextDecoder::Cjk(enc));
            #[cfg(not(feature = "cjk"))]
            return Err(cjk_not_compiled_in(enc));
        }
        Some(other) => bail!(
            "{path:?} uses SAS7BDAT text encoding {other:?}, which isn't supported by this reader (the stateful ISO-2022 encodings, EUC-TW, CP942/CP1381/Shift_JISX0213, and a few rare single-byte ones aren't)"
        ),
        None => {
            bail!("{path:?} uses an unrecognized SAS7BDAT text encoding code {encoding_code}")
        }
    }
}

fn sas_single_byte_table(name: &str) -> Option<&'static [u16; 256]> {
    let key = match name {
        "ISO-8859-9" => "WINDOWS-1254",
        "ISO-8859-11" | "CP874" => "WINDOWS-874",
        "MACROMAN" => "MACINTOSH",
        "MACUKRAINE" => "MACCYRILLIC",
        other => other,
    };
    codepage_support::table(key)
}

/// Trailing space *and* NUL are both padding (matching the reference
/// crate's own `trim_trailing_space_or_nul`), and the result is
/// `.trim()`-ed again to match this project's own prior wrapper
/// behavior (which additionally stripped leading whitespace and
/// treated an all-padding value as missing).
fn decode_text(bytes: &[u8], decoder: TextDecoder) -> Option<String> {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == 0) {
        end -= 1;
    }
    let trimmed = &bytes[..end];
    let decoded = match decoder {
        TextDecoder::Utf8 => String::from_utf8_lossy(trimmed).into_owned(),
        TextDecoder::Windows1252 => decode_windows_1252(trimmed),
        TextDecoder::CodePage(table) => codepage_support::decode(table, trimmed),
        #[cfg(feature = "cjk")]
        TextDecoder::Cjk(enc) => cjk_support::decode(enc, trimmed),
    };
    let decoded = decoded.trim();
    if decoded.is_empty() {
        None
    } else {
        Some(decoded.to_string())
    }
}

// --- Numeric decoding ---
// SAS truncates an IEEE-754 double to 1..=8 bytes by dropping its
// least-significant bytes; `numeric_bits` reassembles the full 64-bit
// pattern by placing the stored bytes at the *high* end and zero-
// padding the rest, then `f64::from_bits`. A SAS missing value (`.`,
// `.A`-`.Z`, `._`) is any of those doubles landing on a NaN bit
// pattern (exponent all-ones, non-zero fraction) - this reader, like
// the reference crate's own default path, doesn't distinguish *which*
// missing code was used, matching this project's own "a Missing
// value is simply omitted" treatment already established for Stata.
const NUMERIC_EXP_MASK: u64 = 0x7FF0_0000_0000_0000;
const NUMERIC_FRACTION_MASK: u64 = 0x000F_FFFF_FFFF_FFFF;

fn numeric_bits(slice: &[u8], endianness: Endianness) -> u64 {
    let len = slice.len();
    if len == 0 {
        return 0;
    }
    let mut word = 0u64;
    match endianness {
        Endianness::Big => {
            for &b in slice {
                word = (word << 8) | u64::from(b);
            }
        }
        Endianness::Little => {
            for &b in slice.iter().rev() {
                word = (word << 8) | u64::from(b);
            }
        }
    }
    word << ((8 - len) * 8)
}

fn decode_numeric(slice: &[u8], endianness: Endianness) -> Option<f64> {
    if slice.is_empty() {
        return None;
    }
    let bits = numeric_bits(slice, endianness);
    if (bits & NUMERIC_EXP_MASK) == NUMERIC_EXP_MASK && (bits & NUMERIC_FRACTION_MASK) != 0 {
        None
    } else {
        Some(f64::from_bits(bits))
    }
}

// Date/datetime/time classification and rendering live in
// `sas_value_support`, shared with the XPORT reader.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LogicalType {
    Float,
    String,
    Bytes,
    Date,
    DateTime,
    Time,
}

fn infer_logical_type(type_code: u8, format_name: Option<&str>) -> LogicalType {
    use super::sas_value_support::{NumericKind, classify_format_name};
    match type_code {
        0x02 => LogicalType::String,
        0x01 => match format_name.map(classify_format_name) {
            None | Some(NumericKind::Float) => LogicalType::Float,
            Some(NumericKind::Date) => LogicalType::Date,
            Some(NumericKind::DateTime) => LogicalType::DateTime,
            Some(NumericKind::Time) => LogicalType::Time,
        },
        _ => LogicalType::Bytes,
    }
}

fn logical_type_label(t: LogicalType) -> &'static str {
    match t {
        LogicalType::Float => "f64",
        LogicalType::String | LogicalType::Bytes => "String",
        LogicalType::Date => "Date",
        LogicalType::DateTime => "Timestamp",
        LogicalType::Time => "Time",
    }
}

fn cell_to_string(
    logical_type: LogicalType,
    column: &ColumnRaw,
    row: &[u8],
    endianness: Endianness,
    decoder: TextDecoder,
) -> Result<Option<String>> {
    let offset = column.offset as usize;
    let width = column.width as usize;
    let end = offset
        .checked_add(width)
        .context("SAS7BDAT column offset/width overflow")?;
    let slice = row
        .get(offset..end)
        .context("SAS7BDAT column offset/width exceeds row length")?;

    Ok(match logical_type {
        LogicalType::String => decode_text(slice, decoder),
        LogicalType::Bytes => Some(slice.iter().map(|b| format!("{b:02x}")).collect()),
        LogicalType::Float => decode_numeric(slice, endianness)
            .map(|v| sas_value_support::render_numeric(sas_value_support::NumericKind::Float, v)),
        LogicalType::Date => decode_numeric(slice, endianness)
            .map(|v| sas_value_support::render_numeric(sas_value_support::NumericKind::Date, v)),
        LogicalType::DateTime => decode_numeric(slice, endianness).map(|v| {
            sas_value_support::render_numeric(sas_value_support::NumericKind::DateTime, v)
        }),
        LogicalType::Time => decode_numeric(slice, endianness)
            .map(|v| sas_value_support::render_numeric(sas_value_support::NumericKind::Time, v)),
    })
}

/// `(file, header, row_info, compression, decoder, names, logical_types,
/// columns_raw)` - named here purely to keep `open_sas7bdat_for_records`'s
/// signature readable (`clippy::type_complexity`).
type Sas7bdatRecordSource = (
    fs::File,
    Header,
    RowInfo,
    CompressionKind,
    TextDecoder,
    Vec<String>,
    Vec<LogicalType>,
    Vec<ColumnRaw>,
);

/// Opens `path`, reads its header and metadata, and resolves
/// everything needed to start decoding rows - shared by
/// `columns_from_sas7bdat` and the `--sql-mode inline` second pass
/// (`stream_sas7bdat_rows_for_sql`) so neither can drift from the
/// other. Returns `Ok(None)` for a genuinely zero-variable dataset
/// (a legitimate, if rare, real shape - see `columns_from_sas7bdat`'s
/// own comment) - there's nothing for either caller to do with a file
/// like that beyond producing an empty column/row list.
fn open_sas7bdat_for_records(path: &Path) -> Result<Option<Sas7bdatRecordSource>> {
    let mut file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    // Only a small, fixed-size prefix is ever needed for the header
    // itself - `Read::take` rather than a fixed-size `read_exact` so
    // a genuinely too-small file still reaches `read_header`'s own
    // "file too small for a SAS7BDAT header" check with whatever
    // (possibly short) prefix it actually has, instead of failing
    // with a generic I/O error first. Metadata and row data are each
    // read in their own separate, later pass, one page at a time via
    // `read_page` - see that function's own doc comment for why this
    // format's genuine two-pass structure still doesn't need more
    // than one page resident in memory at once.
    let mut header_buf = Vec::new();
    file.by_ref()
        .take(512)
        .read_to_end(&mut header_buf)
        .with_context(|| format!("failed reading {path:?}"))?;
    let header = read_header(&header_buf, path)?;
    let meta = parse_metadata(&mut file, &header, path)?;

    let row_info = meta
        .row_info
        .context("SAS7BDAT row-size metadata missing")?;
    let column_count = meta
        .column_count
        .unwrap_or_else(|| u32::try_from(meta.columns.len()).unwrap_or(u32::MAX))
        as usize;
    if meta.columns.len() < column_count {
        bail!(
            "SAS7BDAT metadata declares {column_count} columns but describes only {}",
            meta.columns.len()
        );
    }
    let mut columns_raw = meta.columns;
    columns_raw.truncate(column_count);
    if columns_raw.is_empty() {
        return Ok(None);
    }

    let compression = match meta.text_store.resolve(row_info.compression_ref) {
        Some(b) if b == b"SASYZCR2" => CompressionKind::Binary,
        Some(b) if b == b"SASYZCRL" => CompressionKind::Row,
        _ => CompressionKind::None,
    };

    let decoder = resolve_text_decoder(header.encoding_code, path)?;

    let names: Vec<String> = columns_raw
        .iter()
        .enumerate()
        .map(|(i, c)| {
            meta.text_store
                .resolve(c.name_ref)
                .and_then(|b| decode_text(b, decoder))
                .unwrap_or_else(|| format!("COL{}", i + 1))
        })
        .collect();
    // A label is written at its declared width, so only trailing
    // padding is trimmed - a leading space was typed (the reference
    // crate's own finding, and ReadStat keeps it).
    for c in &mut columns_raw {
        c.label = meta
            .text_store
            .resolve(c.label_ref)
            .and_then(|b| decode_text(b, decoder))
            .map(|l| l.trim_end_matches([' ', '\0']).to_string())
            .unwrap_or_default();
    }
    let logical_types: Vec<LogicalType> = columns_raw
        .iter()
        .map(|c| {
            let format = meta
                .text_store
                .resolve(c.format_ref)
                .and_then(|b| decode_text(b, decoder));
            infer_logical_type(c.type_code, format.as_deref())
        })
        .collect();

    Ok(Some((
        file,
        header,
        row_info,
        compression,
        decoder,
        names,
        logical_types,
        columns_raw,
    )))
}

pub(crate) fn columns_from_sas7bdat(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let Some((mut file, header, row_info, compression, decoder, names, logical_types, columns_raw)) =
        open_sas7bdat_for_records(path)?
    else {
        // A genuinely zero-variable dataset - a legitimate, if rare,
        // shape (confirmed against the oracle on a real fixture)
        // rather than a corrupted file, so it profiles to an empty
        // column list rather than erroring.
        return Ok(Vec::new());
    };

    let n_cols = columns_raw.len();
    let mut states: Vec<ColumnAccumulatorState> =
        (0..n_cols).map(|_| ColumnAccumulatorState::new()).collect();
    let mut rows_seen: u64 = 0;
    collect_rows(
        &mut file,
        &header,
        row_info.row_length,
        row_info.total_rows,
        row_info.rows_per_page,
        compression,
        nrows,
        path,
        |row: &[u8]| -> Result<u64> {
            for i in 0..n_cols {
                if let Some(s) = cell_to_string(
                    logical_types[i],
                    &columns_raw[i],
                    row,
                    header.endianness,
                    decoder,
                )? {
                    states[i].push(s, n_samples);
                }
            }
            rows_seen += 1;
            Ok(rows_seen)
        },
    )?;

    let total = rows_seen as usize;
    let profiles = names
        .into_iter()
        .zip(states)
        .enumerate()
        .map(|(i, (name, state))| {
            let mut profile = state.into_profile_with_declared_type(
                name,
                total,
                logical_type_label(logical_types[i]).to_string(),
            );
            // SAS keeps value labels (formats) in a separate catalog
            // file, so the data file itself only ever has the
            // variable's own label.
            apply_variable_labels(&mut profile, &columns_raw[i].label, &[]);
            profile
        })
        .collect();
    Ok(profiles)
}

/// The SAS7BDAT row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass, sharing `open_sas7bdat_for_records` and
/// `collect_rows` with `columns_from_sas7bdat` above - `collect_rows`
/// already bounds real page/subheader reads via its own `limit`
/// parameter (it breaks out of the page loop entirely once enough
/// rows have been produced), the same real-I/O-bounding convention
/// Stata's own profiling reader already has, so this passes `nrows`
/// straight through unchanged rather than needing a `sink.done`-based
/// early exit of its own. SAS7BDAT has no header row and no
/// `--skip-rows` concept, so `sink.has_header` must already be
/// `false`. A genuinely zero-variable dataset produces zero rows
/// (nothing to emit into an already-empty `CREATE TABLE`).
pub(crate) fn stream_sas7bdat_rows_for_sql(
    path: &Path,
    nrows: Option<usize>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let Some((
        mut file,
        header,
        row_info,
        compression,
        decoder,
        _names,
        logical_types,
        columns_raw,
    )) = open_sas7bdat_for_records(path)?
    else {
        return Ok(());
    };

    let n_cols = columns_raw.len();
    let mut rows_seen: u64 = 0;
    collect_rows(
        &mut file,
        &header,
        row_info.row_length,
        row_info.total_rows,
        row_info.rows_per_page,
        compression,
        nrows,
        path,
        |row: &[u8]| -> Result<u64> {
            let mut values: Vec<Option<String>> = Vec::with_capacity(n_cols);
            for i in 0..n_cols {
                values.push(cell_to_string(
                    logical_types[i],
                    &columns_raw[i],
                    row,
                    header.endianness,
                    decoder,
                )?);
            }
            sink.accept(values)?;
            rows_seen += 1;
            Ok(rows_seen)
        },
    )?;
    Ok(())
}
