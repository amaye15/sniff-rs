
use super::scidata_support::*;
use super::*;
use std::cell::RefCell;
use std::io::{Read, Seek, SeekFrom};
use std::rc::Rc;

const NC_DIMENSION: u32 = 0x0A;
const NC_VARIABLE: u32 = 0x0B;
const NC_ATTRIBUTE: u32 = 0x0C;
/// Counts and names are read from the file; none may claim more than this.
const MAX_ITEMS: u64 = 1 << 20;
const MAX_NAME: u64 = 1 << 20;

pub(crate) fn is_netcdf_classic(head: &[u8]) -> bool {
    head.len() >= 4 && &head[..3] == b"CDF" && matches!(head[3], 1 | 2 | 5)
}

struct Head<R: Read> {
    r: R,
    wide: bool, // CDF-5: 64-bit counts and ids
}

impl<R: Read> Head<R> {
    fn u32(&mut self) -> Result<u32> {
        let mut b = [0u8; 4];
        self.r
            .read_exact(&mut b)
            .context("the NetCDF header ends early")?;
        Ok(u32::from_be_bytes(b))
    }
    fn u64(&mut self) -> Result<u64> {
        let mut b = [0u8; 8];
        self.r
            .read_exact(&mut b)
            .context("the NetCDF header ends early")?;
        Ok(u64::from_be_bytes(b))
    }
    /// A count or size: 32-bit, or 64-bit in CDF-5.
    fn non_neg(&mut self) -> Result<u64> {
        if self.wide {
            self.u64()
        } else {
            self.u32().map(u64::from)
        }
    }
    fn count(&mut self) -> Result<u64> {
        let n = self.non_neg()?;
        if n > MAX_ITEMS {
            bail!("the NetCDF header claims {n} items, which is implausible");
        }
        Ok(n)
    }
    fn bytes(&mut self, n: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let got = (&mut self.r)
            .take(n)
            .read_to_end(&mut out)
            .context("the NetCDF header ends early")?;
        if got as u64 != n {
            bail!("the NetCDF header ends early");
        }
        let pad = (4 - n % 4) % 4;
        let mut skip = [0u8; 3];
        self.r
            .read_exact(&mut skip[..pad as usize])
            .context("the NetCDF header ends early")?;
        Ok(out)
    }
    fn name(&mut self) -> Result<String> {
        let n = self.non_neg()?;
        if n > MAX_NAME {
            bail!("a NetCDF name claims {n} bytes");
        }
        Ok(String::from_utf8_lossy(&self.bytes(n)?).into_owned())
    }
    /// The tag of a list and its element count (`ABSENT` is two zeros).
    fn list(&mut self, tag: u32) -> Result<u64> {
        let t = self.u32()?;
        let n = self.count()?;
        if t == 0 && n == 0 {
            return Ok(0);
        }
        if t != tag {
            bail!("a NetCDF list has tag {t:#x}, expected {tag:#x}");
        }
        Ok(n)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Ty {
    Byte,
    Char,
    Short,
    Int,
    Float,
    Double,
    UByte,
    UShort,
    UInt,
    Int64,
    UInt64,
}

impl Ty {
    fn from_code(c: u32) -> Result<Ty> {
        Ok(match c {
            1 => Ty::Byte,
            2 => Ty::Char,
            3 => Ty::Short,
            4 => Ty::Int,
            5 => Ty::Float,
            6 => Ty::Double,
            7 => Ty::UByte,
            8 => Ty::UShort,
            9 => Ty::UInt,
            10 => Ty::Int64,
            11 => Ty::UInt64,
            other => bail!("unknown NetCDF type code {other}"),
        })
    }
    fn size(self) -> u64 {
        match self {
            Ty::Byte | Ty::Char | Ty::UByte => 1,
            Ty::Short | Ty::UShort => 2,
            Ty::Int | Ty::UInt | Ty::Float => 4,
            Ty::Double | Ty::Int64 | Ty::UInt64 => 8,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Ty::Byte => "byte",
            Ty::Char => "char",
            Ty::Short => "short",
            Ty::Int => "int",
            Ty::Float => "float",
            Ty::Double => "double",
            Ty::UByte => "ubyte",
            Ty::UShort => "ushort",
            Ty::UInt => "uint",
            Ty::Int64 => "int64",
            Ty::UInt64 => "uint64",
        }
    }
}

fn read_attrs<R: Read>(h: &mut Head<R>) -> Result<Vec<(String, Attr)>> {
    let n = h.list(NC_ATTRIBUTE)?;
    let mut out = Vec::new();
    for _ in 0..n {
        let name = h.name()?;
        let ty = Ty::from_code(h.u32()?)?;
        let count = h.non_neg()?;
        let nbytes = count
            .checked_mul(ty.size())
            .filter(|&b| b <= 1 << 28)
            .context("a NetCDF attribute is implausibly large")?;
        let raw = h.bytes(nbytes)?;
        out.push((name, attr_value(ty, &raw)));
    }
    Ok(out)
}

fn attr_value(ty: Ty, raw: &[u8]) -> Attr {
    if ty == Ty::Char {
        let text = String::from_utf8_lossy(raw);
        return Attr::Text(text.trim_end_matches('\0').to_string());
    }
    let n = raw.len() / ty.size() as usize;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let b = &raw[i * ty.size() as usize..];
        v.push(match ty {
            Ty::Byte => f64::from(b[0] as i8),
            Ty::UByte => f64::from(b[0]),
            Ty::Short => f64::from(i16::from_be_bytes([b[0], b[1]])),
            Ty::UShort => f64::from(u16::from_be_bytes([b[0], b[1]])),
            Ty::Int => f64::from(i32::from_be_bytes([b[0], b[1], b[2], b[3]])),
            Ty::UInt => f64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
            Ty::Float => f64::from(f32::from_be_bytes([b[0], b[1], b[2], b[3]])),
            Ty::Double => f64::from_be_bytes(b[..8].try_into().expect("8 bytes")),
            Ty::Int64 => i64::from_be_bytes(b[..8].try_into().expect("8 bytes")) as f64,
            Ty::UInt64 => u64::from_be_bytes(b[..8].try_into().expect("8 bytes")) as f64,
            Ty::Char => 0.0,
        });
    }
    Attr::Num(v)
}

struct RawVar {
    name: String,
    dimids: Vec<usize>,
    attrs: Vec<(String, Attr)>,
    ty: Ty,
    vsize: u64,
    begin: u64,
}

/// Reads a classic NetCDF file's variables; `Var`s read their own data
/// through a shared file handle.
pub(crate) fn open(path: &Path) -> Result<Vec<Var>> {
    let mut file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .with_context(|| format!("{path:?} is too short to be NetCDF"))?;
    if !is_netcdf_classic(&magic) {
        bail!("{path:?} isn't a classic NetCDF file (no CDF magic)");
    }
    let version = magic[3];
    let mut h = Head {
        r: std::io::BufReader::new(&mut file),
        wide: version == 5,
    };
    let mut numrecs = h.non_neg()?;
    // dimensions
    let ndims = h.list(NC_DIMENSION)?;
    let mut dims: Vec<(String, u64)> = Vec::new();
    let mut record_dim: Option<usize> = None;
    for i in 0..ndims {
        let name = h.name()?;
        let len = h.non_neg()?;
        if len == 0 {
            record_dim = Some(i as usize);
        }
        dims.push((name, len));
    }
    let _global = read_attrs(&mut h)?;
    let nvars = h.list(NC_VARIABLE)?;
    let mut raws: Vec<RawVar> = Vec::new();
    for _ in 0..nvars {
        let name = h.name()?;
        let nd = h.count()?;
        let mut dimids = Vec::new();
        for _ in 0..nd {
            let id = h.non_neg()? as usize;
            if id >= dims.len() {
                bail!(
                    "variable {name:?} names dimension {id}, but only {} exist",
                    dims.len()
                );
            }
            dimids.push(id);
        }
        let attrs = read_attrs(&mut h)?;
        let ty = Ty::from_code(h.u32()?)?;
        let vsize = h.non_neg()?;
        let begin = if version == 1 {
            u64::from(h.u32()?)
        } else {
            h.u64()?
        };
        raws.push(RawVar {
            name,
            dimids,
            attrs,
            ty,
            vsize,
            begin,
        });
    }
    drop(h);
    let is_record = |r: &RawVar| r.dimids.first().is_some_and(|&d| Some(d) == record_dim);
    // The record size: each record variable's slab per record, padded -
    // except that a file with one record variable packs them unpadded.
    let record_vars: Vec<&RawVar> = raws.iter().filter(|r| is_record(r)).collect();
    let per_record_elems = |r: &RawVar| -> u64 {
        r.dimids[1..]
            .iter()
            .map(|&d| dims[d].1)
            .try_fold(1u64, |a, l| a.checked_mul(l))
            .unwrap_or(0)
    };
    let recsize: u64 = if record_vars.len() == 1 {
        per_record_elems(record_vars[0]) * record_vars[0].ty.size()
    } else {
        record_vars.iter().map(|r| r.vsize).sum()
    };
    // A streaming file (numrecs = -1) stores no count: work it out from
    // where the records end.
    if numrecs == u64::from(u32::MAX) || numrecs == u64::MAX {
        let first = record_vars.iter().map(|r| r.begin).min();
        numrecs = match (first, recsize) {
            (Some(first), rs) if rs > 0 => file_len.saturating_sub(first) / rs,
            _ => 0,
        };
    }
    if let Some(rd) = record_dim {
        dims[rd].1 = numrecs;
    }
    let shared = Rc::new(RefCell::new(file));
    let mut out = Vec::new();
    for raw in raws {
        let record = is_record(&raw);
        let mut vdims: Vec<(String, u64)> = raw.dimids.iter().map(|&d| dims[d].clone()).collect();
        let ty = raw.ty;
        // A char array's last dimension is the string length.
        let strlen = if ty == Ty::Char && !vdims.is_empty() {
            vdims.pop().map(|d| d.1)
        } else {
            None
        };
        let elem_bytes = strlen.unwrap_or(1) * ty.size();
        let inner: u64 = {
            let skip = usize::from(record);
            vdims[skip.min(vdims.len())..]
                .iter()
                .try_fold(1u64, |a, d| a.checked_mul(d.1))
                .unwrap_or(0)
        };
        let begin = raw.begin;
        let file = Rc::clone(&shared);
        let encoding_utf8 = raw
                .attrs
                .iter()
                .any(|(k, v)| matches!((k.as_str(), v), ("_Encoding", Attr::Text(t)) if t.eq_ignore_ascii_case("utf-8")));
        let reader: Reader = Box::new(move |start: u64, count: usize| -> Result<Cells> {
            // Gather the bytes of elements [start, start + count).
            let total = (count as u64)
                .checked_mul(elem_bytes)
                .filter(|&b| b <= 1 << 31)
                .context("a NetCDF block is implausibly large")?;
            let mut bytes = vec![0u8; total as usize];
            let mut f = file.borrow_mut();
            let mut done = 0u64;
            let mut e = start;
            while done < count as u64 {
                let (offset, run) = if record {
                    let r = e / inner.max(1);
                    let in_rec = e % inner.max(1);
                    (
                        begin + r * recsize + in_rec * elem_bytes,
                        (inner - in_rec).min(count as u64 - done),
                    )
                } else {
                    (begin + e * elem_bytes, count as u64 - done)
                };
                let want = run * elem_bytes;
                f.seek(SeekFrom::Start(offset))
                    .context("a NetCDF variable's data lies past the end of the file")?;
                f.read_exact(
                    &mut bytes[(done * elem_bytes) as usize..(done * elem_bytes + want) as usize],
                )
                .context("a NetCDF variable's data is cut short")?;
                done += run;
                e += run;
            }
            Ok(decode_cells(ty, strlen, &bytes, count, encoding_utf8))
        });
        out.push(Var {
            name: raw.name,
            dims: vdims,
            attrs: raw.attrs,
            type_name: if strlen.is_some() { "char" } else { ty.name() },
            read: reader,
            table: None,
            anon: false,
        });
    }
    Ok(out)
}

fn decode_cells(ty: Ty, strlen: Option<u64>, b: &[u8], count: usize, utf8: bool) -> Cells {
    if let Some(len) = strlen {
        let len = len as usize;
        let mut v = Vec::with_capacity(count);
        for i in 0..count {
            let chunk = &b[i * len..(i + 1) * len];
            let end = chunk.iter().position(|&c| c == 0).unwrap_or(len);
            let text = if utf8 {
                String::from_utf8_lossy(&chunk[..end]).into_owned()
            } else {
                chunk[..end].iter().map(|&c| c as char).collect()
            };
            let text = text.trim_end().to_string();
            v.push((!text.is_empty()).then_some(text));
        }
        return Cells::Text(v);
    }
    match ty {
        Ty::Char => Cells::Text(
            b.iter()
                .map(|&c| (c != 0).then(|| (c as char).to_string()))
                .collect(),
        ),
        Ty::Byte => Cells::I64(b.iter().map(|&x| i64::from(x as i8)).collect()),
        Ty::UByte => Cells::I64(b.iter().map(|&x| i64::from(x)).collect()),
        Ty::Short => Cells::I64(
            (0..count)
                .map(|i| i64::from(i16::from_be_bytes([b[2 * i], b[2 * i + 1]])))
                .collect(),
        ),
        Ty::UShort => Cells::I64(
            (0..count)
                .map(|i| i64::from(u16::from_be_bytes([b[2 * i], b[2 * i + 1]])))
                .collect(),
        ),
        Ty::Int => Cells::I64(
            (0..count)
                .map(|i| {
                    i64::from(i32::from_be_bytes([
                        b[4 * i],
                        b[4 * i + 1],
                        b[4 * i + 2],
                        b[4 * i + 3],
                    ]))
                })
                .collect(),
        ),
        Ty::UInt => Cells::I64(
            (0..count)
                .map(|i| {
                    i64::from(u32::from_be_bytes([
                        b[4 * i],
                        b[4 * i + 1],
                        b[4 * i + 2],
                        b[4 * i + 3],
                    ]))
                })
                .collect(),
        ),
        Ty::Float => Cells::F32(
            (0..count)
                .map(|i| f32::from_be_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]))
                .collect(),
        ),
        Ty::Double => Cells::F64(
            (0..count)
                .map(|i| f64::from_be_bytes(b[8 * i..8 * i + 8].try_into().expect("8 bytes")))
                .collect(),
        ),
        Ty::Int64 => Cells::I64(
            (0..count)
                .map(|i| i64::from_be_bytes(b[8 * i..8 * i + 8].try_into().expect("8 bytes")))
                .collect(),
        ),
        Ty::UInt64 => Cells::U64(
            (0..count)
                .map(|i| u64::from_be_bytes(b[8 * i..8 * i + 8].try_into().expect("8 bytes")))
                .collect(),
        ),
    }
}

pub(crate) fn columns_from_netcdf(
    path: &Path,
    stem: &str,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let mut vars = open(path)?;
    let tables = plan(&mut vars, stem)?;
    if tables.is_empty() {
        bail!("{path:?} is a NetCDF file with no variables");
    }
    let mut out = Vec::new();
    for t in &tables {
        let profiles = t.profile(&mut vars, nrows, n_samples)?;
        out.push((t.name.clone(), profiles));
    }
    Ok(out)
}

pub(crate) fn stream_netcdf_rows_for_sql(
    path: &Path,
    table_name: &str,
    nrows: Option<usize>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut vars = open(path)?;
    // A lone table takes the file's name, so the name asked for (the
    // stem) is that table.
    let tables = plan(&mut vars, table_name)?;
    let single = tables.len() == 1;
    for t in &tables {
        if single || t.name == table_name {
            return t.emit(&mut vars, nrows, sink);
        }
    }
    bail!("{path:?} has no table named {table_name:?}")
}
