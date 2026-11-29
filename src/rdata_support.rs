
use super::*;
use std::io::{BufRead, Read};

const NA_INT: i32 = i32::MIN;
/// How deeply objects may nest before the file is refused (a hostile
/// stream could otherwise recurse until the stack runs out).
const MAX_DEPTH: usize = 200;
/// Elements read per `read_exact`, and the most a vector pre-allocates
/// from a length the file merely claims.
const CHUNK: usize = 1 << 14;

// Pseudo-SEXP types (serialize.c).
const REFSXP: i32 = 255;
const NILVALUE_SXP: i32 = 254;
const GLOBALENV_SXP: i32 = 253;
const UNBOUNDVALUE_SXP: i32 = 252;
const MISSINGARG_SXP: i32 = 251;
const BASENAMESPACE_SXP: i32 = 250;
const NAMESPACESXP: i32 = 249;
const PACKAGESXP: i32 = 248;
const PERSISTSXP: i32 = 247;
const EMPTYENV_SXP: i32 = 242;
const BASEENV_SXP: i32 = 241;
const ATTRLANGSXP: i32 = 240;
const ATTRLISTSXP: i32 = 239;
const ALTREP_SXP: i32 = 238;
const BCREPDEF: i32 = 244;
const BCREPREF: i32 = 243;
// Real SEXP types.
const SYMSXP: i32 = 1;
const LISTSXP: i32 = 2;
const CLOSXP: i32 = 3;
const ENVSXP: i32 = 4;
const PROMSXP: i32 = 5;
const LANGSXP: i32 = 6;
const SPECIALSXP: i32 = 7;
const BUILTINSXP: i32 = 8;
const CHARSXP: i32 = 9;
const LGLSXP: i32 = 10;
const INTSXP: i32 = 13;
const REALSXP: i32 = 14;
const CPLXSXP: i32 = 15;
const STRSXP: i32 = 16;
const DOTSXP: i32 = 17;
const VECSXP: i32 = 19;
const EXPRSXP: i32 = 20;
const BCODESXP: i32 = 21;
const EXTPTRSXP: i32 = 22;
const WEAKREFSXP: i32 = 23;
const RAWSXP: i32 = 24;
const S4SXP: i32 = 25;

// CHARSXP encoding bits (the `levels` part of the flags).
const BYTES_MASK: i32 = 1 << 1;
const LATIN1_MASK: i32 = 1 << 2;
const UTF8_MASK: i32 = 1 << 3;
const ASCII_MASK: i32 = 1 << 6;

pub(super) type Attrs = Vec<(String, RObj)>;

/// An R object, reduced to what a table needs. A function, an
/// environment and the like are `Other`: they're read (the stream has no
/// way to skip one) and then dropped.
#[derive(Clone)]
pub(super) enum RObj {
    Null,
    Sym(String),
    Pairlist(Vec<(Option<String>, RObj)>),
    Lgl(Vec<i32>, Attrs),
    Int(Vec<i32>, Attrs),
    Real(Vec<f64>, Attrs),
    Cplx(Vec<(f64, f64)>, Attrs),
    Str(Vec<Option<String>>, Attrs),
    Raw(Vec<u8>, Attrs),
    List(Vec<RObj>, Attrs),
    Other(&'static str, Attrs),
}

impl RObj {
    fn attrs(&self) -> &[(String, RObj)] {
        match self {
            RObj::Lgl(_, a)
            | RObj::Int(_, a)
            | RObj::Real(_, a)
            | RObj::Cplx(_, a)
            | RObj::Str(_, a)
            | RObj::Raw(_, a)
            | RObj::List(_, a)
            | RObj::Other(_, a) => a,
            _ => &[],
        }
    }

    fn attrs_mut(&mut self) -> Option<&mut Attrs> {
        match self {
            RObj::Lgl(_, a)
            | RObj::Int(_, a)
            | RObj::Real(_, a)
            | RObj::Cplx(_, a)
            | RObj::Str(_, a)
            | RObj::Raw(_, a)
            | RObj::List(_, a)
            | RObj::Other(_, a) => Some(a),
            _ => None,
        }
    }

    fn attr(&self, name: &str) -> Option<&RObj> {
        self.attrs().iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    fn inherits(&self, class: &str) -> bool {
        matches!(self.attr("class"), Some(RObj::Str(v, _)) if v.iter().flatten().any(|c| c == class))
    }

    fn len(&self) -> usize {
        match self {
            RObj::Lgl(v, _) | RObj::Int(v, _) => v.len(),
            RObj::Real(v, _) => v.len(),
            RObj::Cplx(v, _) => v.len(),
            RObj::Str(v, _) => v.len(),
            RObj::Raw(v, _) => v.len(),
            RObj::List(v, _) => v.len(),
            RObj::Null | RObj::Sym(_) | RObj::Pairlist(_) | RObj::Other(..) => 0,
        }
    }

    fn is_atomic(&self) -> bool {
        matches!(
            self,
            RObj::Lgl(..)
                | RObj::Int(..)
                | RObj::Real(..)
                | RObj::Cplx(..)
                | RObj::Str(..)
                | RObj::Raw(..)
        )
    }

    fn type_name(&self) -> &'static str {
        match self {
            RObj::Null => "NULL",
            RObj::Sym(_) => "symbol",
            RObj::Pairlist(_) => "pairlist",
            RObj::Lgl(..) => "logical vector",
            RObj::Int(..) => "integer vector",
            RObj::Real(..) => "double vector",
            RObj::Cplx(..) => "complex vector",
            RObj::Str(..) => "character vector",
            RObj::Raw(..) => "raw vector",
            RObj::List(..) => "list",
            RObj::Other(label, _) => label,
        }
    }

    fn strings(&self) -> Option<&[Option<String>]> {
        match self {
            RObj::Str(v, _) => Some(v),
            _ => None,
        }
    }
}

enum Wire {
    /// Big-endian XDR, what `save`/`saveRDS` write by default.
    Xdr,
    /// Native binary (`'B'`); written in the host's byte order, read
    /// here as little-endian, which every current host is.
    Little,
    /// Decimal text (`ascii = TRUE`).
    Ascii,
}

struct Parser<R: BufRead> {
    r: R,
    wire: Wire,
    /// Symbols, environments and the like that later items refer back
    /// to by index.
    refs: Vec<RObj>,
    /// The code page of unmarked strings, from a version-3 header.
    native: Option<&'static [u16; 256]>,
}

fn short<T>(r: std::io::Result<T>) -> Result<T> {
    r.context("the R data ends early or is damaged")
}

fn is_na_real(x: f64) -> bool {
    x.is_nan() && (x.to_bits() & 0xFFFF_FFFF) == 1954
}

impl<R: BufRead> Parser<R> {
    // ---- primitives ----

    fn byte(&mut self) -> Result<Option<u8>> {
        let buf = short(self.r.fill_buf())?;
        let b = buf.first().copied();
        if b.is_some() {
            self.r.consume(1);
        }
        Ok(b)
    }

    /// The next whitespace-delimited word (decimal text format only).
    fn word(&mut self) -> Result<String> {
        let mut out = Vec::new();
        loop {
            match self.byte()? {
                None => break,
                Some(b) if b.is_ascii_whitespace() => {
                    if !out.is_empty() {
                        break;
                    }
                }
                Some(b) => out.push(b),
            }
        }
        if out.is_empty() {
            bail!("the R data ends early or is damaged");
        }
        String::from_utf8(out).context("a number in the R text data isn't ASCII")
    }

    fn int(&mut self) -> Result<i32> {
        match self.wire {
            Wire::Ascii => {
                let w = self.word()?;
                if w == "NA" {
                    Ok(NA_INT)
                } else {
                    w.parse().with_context(|| format!("{w:?} isn't an integer"))
                }
            }
            Wire::Xdr | Wire::Little => {
                let mut b = [0u8; 4];
                short(self.r.read_exact(&mut b))?;
                Ok(if matches!(self.wire, Wire::Xdr) {
                    i32::from_be_bytes(b)
                } else {
                    i32::from_le_bytes(b)
                })
            }
        }
    }

    fn real(&mut self) -> Result<f64> {
        match self.wire {
            Wire::Ascii => {
                let w = self.word()?;
                Ok(match w.as_str() {
                    "NA" => f64::from_bits(0x7FF0_0000_0000_07A2),
                    "NaN" => f64::NAN,
                    "Inf" => f64::INFINITY,
                    "-Inf" => f64::NEG_INFINITY,
                    _ => w.parse().with_context(|| format!("{w:?} isn't a number"))?,
                })
            }
            Wire::Xdr | Wire::Little => {
                let mut b = [0u8; 8];
                short(self.r.read_exact(&mut b))?;
                Ok(if matches!(self.wire, Wire::Xdr) {
                    f64::from_be_bytes(b)
                } else {
                    f64::from_le_bytes(b)
                })
            }
        }
    }

    /// A vector length; `-1` announces a long vector (two more ints).
    fn length(&mut self) -> Result<usize> {
        let n = self.int()?;
        if n == -1 {
            let hi = u64::from(self.int()? as u32);
            let lo = u64::from(self.int()? as u32);
            usize::try_from((hi << 32) | lo).context("an R vector is too long for this machine")
        } else if n < 0 {
            bail!("an R vector claims a negative length");
        } else {
            Ok(n as usize)
        }
    }

    fn int_vec(&mut self, n: usize) -> Result<Vec<i32>> {
        let mut out = Vec::with_capacity(n.min(CHUNK));
        if matches!(self.wire, Wire::Ascii) {
            for _ in 0..n {
                out.push(self.int()?);
            }
            return Ok(out);
        }
        let big = matches!(self.wire, Wire::Xdr);
        let mut buf = vec![0u8; 4 * n.min(CHUNK)];
        let mut left = n;
        while left > 0 {
            let k = left.min(CHUNK);
            short(self.r.read_exact(&mut buf[..4 * k]))?;
            for j in 0..k {
                let b = [buf[4 * j], buf[4 * j + 1], buf[4 * j + 2], buf[4 * j + 3]];
                out.push(if big {
                    i32::from_be_bytes(b)
                } else {
                    i32::from_le_bytes(b)
                });
            }
            left -= k;
        }
        Ok(out)
    }

    fn real_vec(&mut self, n: usize) -> Result<Vec<f64>> {
        let mut out = Vec::with_capacity(n.min(CHUNK));
        if matches!(self.wire, Wire::Ascii) {
            for _ in 0..n {
                out.push(self.real()?);
            }
            return Ok(out);
        }
        let big = matches!(self.wire, Wire::Xdr);
        let mut buf = vec![0u8; 8 * n.min(CHUNK)];
        let mut left = n;
        while left > 0 {
            let k = left.min(CHUNK);
            short(self.r.read_exact(&mut buf[..8 * k]))?;
            for j in 0..k {
                let mut b = [0u8; 8];
                b.copy_from_slice(&buf[8 * j..8 * j + 8]);
                out.push(if big {
                    f64::from_be_bytes(b)
                } else {
                    f64::from_le_bytes(b)
                });
            }
            left -= k;
        }
        Ok(out)
    }

    /// `n` raw bytes of a string or raw vector (text format: with its
    /// backslash escapes, or two hex digits per byte for a raw vector).
    fn bytes(&mut self, n: usize, hex: bool) -> Result<Vec<u8>> {
        if matches!(self.wire, Wire::Ascii) {
            let mut out = Vec::with_capacity(n.min(CHUNK));
            if hex {
                for _ in 0..n {
                    let w = self.word()?;
                    out.push(
                        u8::from_str_radix(&w, 16)
                            .with_context(|| format!("{w:?} isn't a hex byte"))?,
                    );
                }
                return Ok(out);
            }
            if n == 0 {
                return Ok(out);
            }
            // The text format skips whitespace before a string, then
            // reads exactly `n` (escaped) characters.
            let mut next = loop {
                match self.byte()? {
                    Some(b) if b.is_ascii_whitespace() => {}
                    Some(b) => break b,
                    None => bail!("the R data ends early or is damaged"),
                }
            };
            while out.len() < n {
                if next == b'\\' {
                    let c = self
                        .byte()?
                        .context("the R data ends early or is damaged")?;
                    match c {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'v' => out.push(0x0B),
                        b'b' => out.push(0x08),
                        b'r' => out.push(b'\r'),
                        b'f' => out.push(0x0C),
                        b'a' => out.push(0x07),
                        b'0'..=b'7' => {
                            let mut d = u32::from(c - b'0');
                            let mut digits = 1;
                            while digits < 3 {
                                let buf = short(self.r.fill_buf())?;
                                match buf.first() {
                                    Some(&o) if (b'0'..=b'7').contains(&o) => {
                                        d = d * 8 + u32::from(o - b'0');
                                        self.r.consume(1);
                                        digits += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push(d as u8);
                        }
                        other => out.push(other),
                    }
                } else {
                    out.push(next);
                }
                if out.len() < n {
                    next = self
                        .byte()?
                        .context("the R data ends early or is damaged")?;
                }
            }
            return Ok(out);
        }
        let mut out = Vec::with_capacity(n.min(CHUNK));
        let got = short((&mut self.r).take(n as u64).read_to_end(&mut out))?;
        if got != n {
            bail!("the R data ends early or is damaged");
        }
        Ok(out)
    }

    /// A CHARSXP's text: `None` is `NA_character_`.
    fn charsxp(&mut self, flags: i32) -> Result<Option<String>> {
        let n = self.int()?;
        if n == -1 {
            return Ok(None);
        }
        if n < 0 {
            bail!("an R string claims a negative length");
        }
        let bytes = self.bytes(n as usize, false)?;
        let levels = flags >> 12;
        let from_table = |bytes: &[u8], table: &[u16; 256]| -> String {
            bytes
                .iter()
                .map(|&b| char::from_u32(u32::from(table[b as usize])).unwrap_or('\u{FFFD}'))
                .collect()
        };
        Ok(Some(if levels & (UTF8_MASK | ASCII_MASK) != 0 {
            String::from_utf8_lossy(&bytes).into_owned()
        } else if levels & LATIN1_MASK != 0 {
            match codepage_support::table("windows-1252") {
                Some(t) => from_table(&bytes, t),
                None => String::from_utf8_lossy(&bytes).into_owned(),
            }
        } else if levels & BYTES_MASK != 0 {
            String::from_utf8_lossy(&bytes).into_owned()
        } else {
            // Unmarked: the writer's native encoding, which is UTF-8
            // almost everywhere; fall back to what the header named.
            match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(e) => {
                    let bytes = e.into_bytes();
                    match self.native {
                        Some(t) => from_table(&bytes, t),
                        None => String::from_utf8_lossy(&bytes).into_owned(),
                    }
                }
            }
        }))
    }

    /// One STRSXP element or symbol name: an item that must be a CHARSXP.
    fn string_elt(&mut self) -> Result<Option<String>> {
        let flags = self.int()?;
        if flags & 0xFF != CHARSXP {
            bail!("an R character vector holds something that isn't a string");
        }
        self.charsxp(flags)
    }

    // ---- items ----

    fn item(&mut self, depth: usize) -> Result<RObj> {
        let flags = self.int()?;
        self.item_with(flags, depth)
    }

    fn attrs(&mut self, has_attr: bool, depth: usize) -> Result<Attrs> {
        if !has_attr {
            return Ok(Vec::new());
        }
        Ok(match self.item(depth + 1)? {
            RObj::Pairlist(cells) => cells
                .into_iter()
                .filter_map(|(tag, value)| tag.map(|t| (t, value)))
                .collect(),
            _ => Vec::new(),
        })
    }

    fn item_with(&mut self, flags: i32, depth: usize) -> Result<RObj> {
        if depth > MAX_DEPTH {
            bail!("the R data nests objects more than {MAX_DEPTH} levels deep");
        }
        let ty = flags & 0xFF;
        let has_attr = flags & (1 << 9) != 0;
        let has_tag = flags & (1 << 10) != 0;
        match ty {
            NILVALUE_SXP => Ok(RObj::Null),
            EMPTYENV_SXP | BASEENV_SXP | GLOBALENV_SXP | BASENAMESPACE_SXP => {
                Ok(RObj::Other("environment", Vec::new()))
            }
            UNBOUNDVALUE_SXP | MISSINGARG_SXP => Ok(RObj::Other("marker", Vec::new())),
            REFSXP => {
                let mut index = (flags >> 8) as usize;
                if index == 0 {
                    index = self.int()? as usize;
                }
                self.refs
                    .get(index.wrapping_sub(1))
                    .cloned()
                    .context("an R reference points at an object that was never read")
            }
            NAMESPACESXP | PACKAGESXP | PERSISTSXP => {
                if self.int()? != 0 {
                    bail!("an R namespace reference is malformed");
                }
                let n = self.int()?;
                for _ in 0..n.max(0) {
                    self.string_elt()?;
                }
                let obj = RObj::Other("environment", Vec::new());
                self.refs.push(obj.clone());
                Ok(obj)
            }
            SYMSXP => {
                let name = self.string_elt()?.unwrap_or_default();
                let obj = RObj::Sym(name);
                self.refs.push(obj.clone());
                Ok(obj)
            }
            ENVSXP => {
                let _locked = self.int()?;
                self.refs.push(RObj::Other("environment", Vec::new()));
                // enclosure, frame, hash table, attributes
                for _ in 0..4 {
                    self.item(depth + 1)?;
                }
                Ok(RObj::Other("environment", Vec::new()))
            }
            LISTSXP | LANGSXP => {
                let mut cells: Vec<(Option<String>, RObj)> = Vec::new();
                let mut current = flags;
                loop {
                    if current & (1 << 9) != 0 {
                        self.item(depth + 1)?; // the cell's own attributes
                    }
                    let tag = if current & (1 << 10) != 0 {
                        match self.item(depth + 1)? {
                            RObj::Sym(s) => Some(s),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let car = self.item(depth + 1)?;
                    cells.push((tag, car));
                    let next = self.int()?;
                    match next & 0xFF {
                        NILVALUE_SXP => break,
                        LISTSXP => current = next,
                        _ => {
                            // A dotted tail: read it, keep nothing.
                            self.item_with(next, depth + 1)?;
                            break;
                        }
                    }
                }
                Ok(if ty == LISTSXP {
                    RObj::Pairlist(cells)
                } else {
                    RObj::Other("language object", Vec::new())
                })
            }
            CLOSXP | PROMSXP | DOTSXP => {
                if has_attr {
                    self.item(depth + 1)?;
                }
                if has_tag {
                    self.item(depth + 1)?;
                }
                self.item(depth + 1)?; // formals / value / car
                self.item(depth + 1)?; // body / expression / cdr
                Ok(RObj::Other(
                    if ty == CLOSXP { "function" } else { "promise" },
                    Vec::new(),
                ))
            }
            SPECIALSXP | BUILTINSXP => {
                let n = self.int()?;
                self.bytes(n.max(0) as usize, false)?;
                Ok(RObj::Other("function", Vec::new()))
            }
            CHARSXP => Ok(RObj::Str(vec![self.charsxp(flags)?], Vec::new())),
            LGLSXP | INTSXP => {
                let n = self.length()?;
                let v = self.int_vec(n)?;
                let attrs = self.attrs(has_attr, depth)?;
                Ok(if ty == LGLSXP {
                    RObj::Lgl(v, attrs)
                } else {
                    RObj::Int(v, attrs)
                })
            }
            REALSXP => {
                let n = self.length()?;
                let v = self.real_vec(n)?;
                Ok(RObj::Real(v, self.attrs(has_attr, depth)?))
            }
            CPLXSXP => {
                let n = self.length()?;
                let flat =
                    self.real_vec(n.checked_mul(2).context("a complex vector is too long")?)?;
                let v = flat.chunks(2).map(|c| (c[0], c[1])).collect();
                Ok(RObj::Cplx(v, self.attrs(has_attr, depth)?))
            }
            STRSXP => {
                let n = self.length()?;
                let mut v = Vec::with_capacity(n.min(CHUNK));
                for _ in 0..n {
                    v.push(self.string_elt()?);
                }
                Ok(RObj::Str(v, self.attrs(has_attr, depth)?))
            }
            VECSXP | EXPRSXP => {
                let n = self.length()?;
                let mut v = Vec::with_capacity(n.min(CHUNK));
                for _ in 0..n {
                    v.push(self.item(depth + 1)?);
                }
                let attrs = self.attrs(has_attr, depth)?;
                Ok(if ty == VECSXP {
                    RObj::List(v, attrs)
                } else {
                    RObj::Other("expression", attrs)
                })
            }
            RAWSXP => {
                let n = self.length()?;
                let v = self.bytes(n, true)?;
                Ok(RObj::Raw(v, self.attrs(has_attr, depth)?))
            }
            BCODESXP => {
                let _reps = self.int()?;
                self.bytecode(depth)?;
                self.attrs(has_attr, depth)?;
                Ok(RObj::Other("function", Vec::new()))
            }
            EXTPTRSXP => {
                self.refs.push(RObj::Other("external pointer", Vec::new()));
                self.item(depth + 1)?; // protected value
                self.item(depth + 1)?; // tag
                self.attrs(has_attr, depth)?;
                Ok(RObj::Other("external pointer", Vec::new()))
            }
            WEAKREFSXP => {
                self.refs.push(RObj::Other("weak reference", Vec::new()));
                self.attrs(has_attr, depth)?;
                Ok(RObj::Other("weak reference", Vec::new()))
            }
            S4SXP => {
                let attrs = self.attrs(has_attr, depth)?;
                Ok(RObj::Other("S4 object", attrs))
            }
            ALTREP_SXP => {
                let info = self.item(depth + 1)?;
                let state = self.item(depth + 1)?;
                let attr = self.item(depth + 1)?;
                altrep(info, state, attr)
            }
            other => bail!("the R data holds an object of type {other}, which isn't supported"),
        }
    }

    // ---- byte code (read only to get past it) ----

    fn bytecode(&mut self, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            bail!("the R data nests objects more than {MAX_DEPTH} levels deep");
        }
        self.item(depth + 1)?; // the code vector
        let n = self.int()?;
        for _ in 0..n.max(0) {
            let t = self.int()?;
            match t {
                BCODESXP => self.bytecode(depth + 1)?,
                LANGSXP | LISTSXP | BCREPDEF | BCREPREF | ATTRLANGSXP | ATTRLISTSXP => {
                    self.bc_lang(t, depth + 1)?
                }
                _ => {
                    self.item(depth + 1)?;
                }
            }
        }
        Ok(())
    }

    fn bc_lang(&mut self, t: i32, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH * 8 {
            bail!("the R data nests byte code more deeply than this reader follows");
        }
        match t {
            BCREPREF => {
                self.int()?;
            }
            BCREPDEF | LANGSXP | LISTSXP | ATTRLANGSXP | ATTRLISTSXP => {
                let mut ty = t;
                if ty == BCREPDEF {
                    self.int()?; // its slot in the repeat table
                    ty = self.int()?;
                }
                if ty == ATTRLANGSXP || ty == ATTRLISTSXP {
                    self.item(depth + 1)?;
                }
                self.item(depth + 1)?; // tag
                let car = self.int()?;
                self.bc_lang(car, depth + 1)?;
                let cdr = self.int()?;
                self.bc_lang(cdr, depth + 1)?;
            }
            _ => {
                self.item(depth + 1)?;
            }
        }
        Ok(())
    }
}

/// `as.character()` of a double the way R spells it: up to 15
/// significant digits with trailing zeros dropped, in fixed notation
/// unless scientific is narrower (`100000` is `1e+05`, `123456` is not).
/// `None` is NA.
fn r_double_string(x: f64) -> Option<String> {
    if is_na_real(x) {
        return None;
    }
    if x.is_nan() {
        return Some("NaN".to_string());
    }
    if x.is_infinite() {
        return Some(if x > 0.0 { "Inf" } else { "-Inf" }.to_string());
    }
    if x == 0.0 {
        return Some("0".to_string());
    }
    let sci = format!("{:.14e}", x.abs());
    let (mantissa, exp) = sci.split_once('e')?;
    let exp: i32 = exp.parse().ok()?;
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let nsig = digits.len() as i32;
    let fixed_width = if exp >= 0 {
        (exp + 1) + if nsig > exp + 1 { nsig - exp } else { 0 }
    } else {
        2 + (nsig - exp - 1)
    };
    let sci_width = nsig + i32::from(nsig > 1) + if exp.abs() >= 100 { 5 } else { 4 };
    let sign = if x < 0.0 { "-" } else { "" };
    let body = if fixed_width <= sci_width {
        if exp >= 0 {
            let int_len = (exp + 1) as usize;
            let padded = format!("{digits:0<int_len$}");
            let (int_part, frac) = padded.split_at(int_len);
            if frac.is_empty() {
                int_part.to_string()
            } else {
                format!("{int_part}.{frac}")
            }
        } else {
            format!("0.{}{digits}", "0".repeat((-exp - 1) as usize))
        }
    } else {
        let (first, rest) = digits.split_at(1);
        let m = if rest.is_empty() {
            first.to_string()
        } else {
            format!("{first}.{rest}")
        };
        format!("{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    };
    Some(format!("{sign}{body}"))
}

/// An ALTREP object (R 3.5+): a compact integer sequence, a deferred
/// `as.character`, or a wrapper that only adds metadata. Anything else
/// (a memory-mapped vector) can't be rebuilt from its state.
fn altrep(info: RObj, state: RObj, attr: RObj) -> Result<RObj> {
    let class = match &info {
        RObj::Pairlist(cells) => match cells.first() {
            Some((_, RObj::Sym(s))) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    let mut obj = match class.as_str() {
        "compact_intseq" | "compact_realseq" => {
            let RObj::Real(p, _) = &state else {
                bail!("a compact R sequence has no (length, start, step) state");
            };
            if p.len() != 3 || !p.iter().all(|x| x.is_finite()) || p[0] < 0.0 {
                bail!("a compact R sequence has a malformed state");
            }
            let n = p[0] as usize;
            if class == "compact_intseq" {
                RObj::Int(
                    (0..n).map(|i| (p[1] + p[2] * i as f64) as i32).collect(),
                    Vec::new(),
                )
            } else {
                RObj::Real((0..n).map(|i| p[1] + p[2] * i as f64).collect(), Vec::new())
            }
        }
        "deferred_string" => {
            let arg = match &state {
                RObj::Pairlist(cells) => cells.first().map(|(_, v)| v),
                other => Some(other),
            };
            match arg {
                Some(RObj::Int(v, _)) => RObj::Str(
                    v.iter()
                        .map(|&x| (x != NA_INT).then(|| x.to_string()))
                        .collect(),
                    Vec::new(),
                ),
                Some(RObj::Real(v, _)) => {
                    RObj::Str(v.iter().map(|&x| r_double_string(x)).collect(), Vec::new())
                }
                _ => bail!("an R deferred string of something other than numbers can't be rebuilt"),
            }
        }
        c if c.starts_with("wrap_") => match state {
            // R serializes a wrapper's state as the pair (vector, metadata).
            RObj::Pairlist(mut cells) if !cells.is_empty() => cells.swap_remove(0).1,
            RObj::List(mut parts, _) if !parts.is_empty() => parts.swap_remove(0),
            _ => bail!("an R wrapper object has no wrapped vector"),
        },
        other => {
            bail!("the R data holds an ALTREP object of class {other:?}, which can't be read")
        }
    };
    if let (RObj::Pairlist(cells), Some(target)) = (attr, obj.attrs_mut()) {
        for (tag, value) in cells {
            if let Some(tag) = tag {
                target.retain(|(k, _)| *k != tag);
                target.push((tag, value));
            }
        }
    }
    Ok(obj)
}

/// Everything a file holds: `(name, object)` pairs, and whether it was a
/// `save()` file (several named objects) rather than one `saveRDS()` one.
pub(super) struct Loaded {
    pub(super) is_rdata: bool,
    pub(super) objects: Vec<(String, RObj)>,
}

pub(super) fn load(path: &Path) -> Result<Loaded> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut r = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut is_rdata = false;
    {
        let head = short(r.fill_buf())?;
        for magic in [
            b"RDX2\n", b"RDX3\n", b"RDA2\n", b"RDA3\n", b"RDB2\n", b"RDB3\n",
        ] {
            if head.starts_with(magic) {
                is_rdata = true;
                break;
            }
        }
    }
    if is_rdata {
        r.consume(5);
    }
    let mut tag = [0u8; 2];
    short(r.read_exact(&mut tag))?;
    let wire = match &tag {
        b"X\n" => Wire::Xdr,
        b"B\n" => Wire::Little,
        b"A\n" => Wire::Ascii,
        _ => bail!("{path:?} isn't R serialized data (no RDS or RData header)"),
    };
    let mut p = Parser {
        r,
        wire,
        refs: Vec::new(),
        native: None,
    };
    let version = p.int()?;
    let _writer = p.int()?;
    let _min_reader = p.int()?;
    match version {
        2 => {}
        3 => {
            let n = p.int()?;
            let name = p.bytes(n.max(0) as usize, false)?;
            let name = String::from_utf8_lossy(&name).to_ascii_uppercase();
            if !name.contains("UTF") {
                p.native = codepage_support::table(&name)
                    .or_else(|| codepage_support::table(&name.replace("ISO8859", "ISO-8859")))
                    .or_else(|| codepage_support::table(&name.replace("LATIN", "ISO-8859-")));
            }
        }
        other => bail!(
            "{path:?} is R serialization version {other}; only versions 2 and 3 are supported"
        ),
    }
    let root = p
        .item(0)
        .with_context(|| format!("failed reading R data from {path:?}"))?;
    let objects = if is_rdata {
        match root {
            RObj::Pairlist(cells) => cells
                .into_iter()
                .map(|(tag, value)| (tag.unwrap_or_default(), value))
                .collect(),
            RObj::Null => Vec::new(),
            _ => bail!("{path:?} is an RData file whose contents aren't a list of objects"),
        }
    } else {
        vec![(String::new(), root)]
    };
    Ok(Loaded { is_rdata, objects })
}

// ---- objects as tables ----

enum Data<'a> {
    Obj(&'a RObj),
    /// Row names, built here rather than found in the file.
    Names(Vec<Option<String>>),
}

#[derive(Clone)]
enum Mode<'a> {
    Plain,
    Factor(&'a [Option<String>]),
    Date,
    DateTime(u32),
    Int64,
    /// A list column: each element as JSON text.
    Json,
    /// The whole object as one JSON cell (a list that isn't a table).
    Whole,
}

pub(super) struct Col<'a> {
    name: String,
    data: Data<'a>,
    /// Where the column starts in `data` (a matrix column is a slice).
    offset: usize,
    mode: Mode<'a>,
    current_type: &'static str,
    description: String,
    value_labels: Vec<(String, String)>,
    notes: Vec<String>,
}

pub(super) struct Table<'a> {
    nrows: usize,
    cols: Vec<Col<'a>>,
}

pub(super) enum Tab<'a> {
    Table(Table<'a>),
    /// An object that isn't data, and why.
    Skipped(String),
}

/// Fraction digits a POSIXct column needs: none when every value is a
/// whole second, else milliseconds or microseconds. One format for the
/// whole column keeps its date-format detection from splitting.
fn datetime_digits(o: &RObj) -> u32 {
    let mut digits = 0;
    if let RObj::Real(v, _) = o {
        for &x in v {
            if !x.is_finite() {
                continue;
            }
            let micros = ((x - x.floor()) * 1e6).round() as i64 % 1_000_000;
            if micros != 0 {
                digits = digits.max(if micros % 1000 == 0 { 3 } else { 6 });
            }
        }
    }
    digits
}

fn real_text(x: f64, out: &mut String) -> bool {
    use std::fmt::Write;
    if is_na_real(x) {
        return false;
    }
    if x.is_nan() {
        out.push_str("NaN");
    } else if x.is_infinite() {
        out.push_str(if x > 0.0 { "Inf" } else { "-Inf" });
    } else if x == 0.0 || (1e-5..1e15).contains(&x.abs()) {
        let _ = write!(out, "{x}");
    } else {
        let _ = write!(out, "{x:e}");
    }
    true
}

fn date_text(days: f64, out: &mut String) -> bool {
    use std::fmt::Write;
    if !days.is_finite() {
        return false;
    }
    match EpochDate::from_days(days.floor() as i64) {
        Some(d) => out.push_str(&d.format_ymd()),
        None => {
            let _ = write!(out, "{days}");
        }
    }
    true
}

fn datetime_text(secs: f64, digits: u32, out: &mut String) -> bool {
    use std::fmt::Write;
    if !secs.is_finite() {
        return false;
    }
    let mut whole = secs.floor();
    let mut micros = ((secs - whole) * 1e6).round() as i64;
    if micros >= 1_000_000 {
        whole += 1.0;
        micros -= 1_000_000;
    }
    match EpochDateTime::from_unix_seconds(whole as i64, (micros * 1000) as u32) {
        Some(dt) => {
            if digits == 0 {
                out.push_str(&dt.format_space());
            } else {
                let _ = write!(
                    out,
                    "{} {}",
                    dt.date.format_ymd(),
                    dt.time.format_hms_frac(digits)
                );
            }
        }
        None => {
            let _ = write!(out, "{secs}");
        }
    }
    true
}

impl Col<'_> {
    /// Writes row `i` into `out`; `false` means the value is missing.
    fn write(&self, i: usize, out: &mut String) -> bool {
        use std::fmt::Write;
        let o = match &self.data {
            Data::Names(v) => {
                return match v.get(i) {
                    Some(Some(s)) => {
                        out.push_str(s);
                        true
                    }
                    _ => false,
                };
            }
            Data::Obj(o) => *o,
        };
        let k = self.offset + i;
        match (o, &self.mode) {
            (RObj::List(elems, _), Mode::Json) => match elems.get(k) {
                None | Some(RObj::Null) => false,
                Some(e) => {
                    json_value(e, out, 0);
                    true
                }
            },
            (_, Mode::Whole) => {
                json_value(o, out, 0);
                true
            }
            (RObj::Lgl(v, _), _) => match v.get(k) {
                None | Some(&NA_INT) => false,
                Some(0) => {
                    out.push_str("FALSE");
                    true
                }
                Some(_) => {
                    out.push_str("TRUE");
                    true
                }
            },
            (RObj::Int(v, _), mode) => {
                let Some(&x) = v.get(k) else {
                    return false;
                };
                if x == NA_INT {
                    return false;
                }
                match mode {
                    Mode::Factor(levels) => match levels.get((x as usize).wrapping_sub(1)) {
                        Some(Some(s)) => {
                            out.push_str(s);
                            true
                        }
                        _ => false,
                    },
                    Mode::Date => date_text(f64::from(x), out),
                    Mode::DateTime(d) => datetime_text(f64::from(x), *d, out),
                    _ => {
                        let _ = write!(out, "{x}");
                        true
                    }
                }
            }
            (RObj::Real(v, _), mode) => {
                let Some(&x) = v.get(k) else {
                    return false;
                };
                match mode {
                    Mode::Int64 => {
                        let b = x.to_bits() as i64;
                        if b == i64::MIN {
                            return false;
                        }
                        let _ = write!(out, "{b}");
                        true
                    }
                    Mode::Date => date_text(x, out),
                    Mode::DateTime(d) => datetime_text(x, *d, out),
                    _ => real_text(x, out),
                }
            }
            (RObj::Cplx(v, _), _) => {
                let Some(&(re, im)) = v.get(k) else {
                    return false;
                };
                if is_na_real(re) || is_na_real(im) {
                    return false;
                }
                real_text(re, out);
                if im.is_sign_negative() && !im.is_nan() {
                    out.push('-');
                    real_text(-im, out);
                } else {
                    out.push('+');
                    real_text(im, out);
                }
                out.push('i');
                true
            }
            (RObj::Str(v, _), _) => match v.get(k) {
                Some(Some(s)) => {
                    out.push_str(s);
                    true
                }
                _ => false,
            },
            (RObj::Raw(v, _), _) => match v.get(k) {
                Some(b) => {
                    let _ = write!(out, "{b:02x}");
                    true
                }
                None => false,
            },
            _ => false,
        }
    }
}

fn is_number_cell(o: &RObj, mode: &Mode) -> bool {
    matches!(
        (o, mode),
        (RObj::Int(..), Mode::Plain)
            | (RObj::Real(..), Mode::Plain)
            | (RObj::Real(..), Mode::Int64)
    )
}

fn json_str(s: &str, out: &mut String) {
    use std::fmt::Write;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// An R value as JSON: a list or vector is an object when it has names,
/// an array otherwise - even a vector of one, so a list column's cells
/// all have the same shape.
fn json_value(o: &RObj, out: &mut String, depth: usize) {
    if depth > 64 {
        out.push_str("null");
        return;
    }
    match o {
        RObj::Null => out.push_str("null"),
        RObj::Sym(s) => json_str(s, out),
        RObj::Pairlist(cells) => {
            out.push('{');
            for (i, (tag, v)) in cells.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_str(tag.as_deref().unwrap_or(""), out);
                out.push(':');
                json_value(v, out, depth + 1);
            }
            out.push('}');
        }
        RObj::Other(label, _) => json_str(&format!("<{label}>"), out),
        RObj::List(elems, _) => {
            let names = o.attr("names").and_then(RObj::strings);
            out.push(if names.is_some() { '{' } else { '[' });
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Some(names) = names {
                    json_str(names.get(i).and_then(|n| n.as_deref()).unwrap_or(""), out);
                    out.push(':');
                }
                json_value(e, out, depth + 1);
            }
            out.push(if names.is_some() { '}' } else { ']' });
        }
        _ => {
            // An atomic vector, read through the same rules as a column.
            let col = vector_col(String::new(), o, 0);
            let names = o.attr("names").and_then(RObj::strings);
            let n = o.len();
            out.push(if names.is_some() { '{' } else { '[' });
            let number = is_number_cell(o, &col.mode);
            let mut cell = String::new();
            for i in 0..n {
                if i > 0 {
                    out.push(',');
                }
                if let Some(names) = names {
                    json_str(names.get(i).and_then(|n| n.as_deref()).unwrap_or(""), out);
                    out.push(':');
                }
                cell.clear();
                if !col.write(i, &mut cell) {
                    out.push_str("null");
                } else if let RObj::Lgl(..) = o {
                    out.push_str(if cell == "TRUE" { "true" } else { "false" });
                } else if number && !cell.contains(['N', 'I', 'n', 'i']) {
                    out.push_str(&cell);
                } else {
                    json_str(&cell, out);
                }
            }
            out.push(if names.is_some() { '}' } else { ']' });
        }
    }
}

fn label_text(o: &RObj, i: usize) -> String {
    let mut s = String::new();
    match o {
        RObj::Int(v, _) | RObj::Lgl(v, _) => s = v[i].to_string(),
        RObj::Real(v, _) => {
            real_text(v[i], &mut s);
        }
        RObj::Str(v, _) => s = v[i].clone().unwrap_or_default(),
        _ => {}
    }
    s
}

/// A column over `o` (a vector), starting at `offset`.
fn vector_col<'a>(name: String, o: &'a RObj, offset: usize) -> Col<'a> {
    let mut notes = Vec::new();
    let (mode, current_type) = match o {
        RObj::Int(..) | RObj::Real(..) if o.inherits("Date") => (Mode::Date, "Date"),
        RObj::Int(..) | RObj::Real(..) if o.inherits("POSIXct") => {
            match o
                .attr("tzone")
                .and_then(RObj::strings)
                .and_then(|t| t.first())
            {
                Some(Some(tz)) if !tz.is_empty() => notes.push(format!(
                    "POSIXct instants are shown in UTC; the column's time zone is {tz}"
                )),
                _ => {}
            }
            (Mode::DateTime(datetime_digits(o)), "POSIXct")
        }
        RObj::Real(..) if o.inherits("integer64") => (Mode::Int64, "integer64"),
        RObj::Real(..) if o.inherits("difftime") => {
            if let Some(Some(u)) = o
                .attr("units")
                .and_then(RObj::strings)
                .and_then(|u| u.first())
            {
                notes.push(format!("difftime units: {u}"));
            }
            (Mode::Plain, "difftime")
        }
        RObj::Int(..) if o.inherits("factor") => match o.attr("levels") {
            Some(RObj::Str(levels, _)) => {
                if o.inherits("ordered") {
                    notes.push("ordered factor".to_string());
                }
                (Mode::Factor(levels), "factor")
            }
            _ => (Mode::Plain, "integer"),
        },
        RObj::Lgl(..) => (Mode::Plain, "logical"),
        RObj::Int(..) => (Mode::Plain, "integer"),
        RObj::Real(..) => (Mode::Plain, "double"),
        RObj::Cplx(..) => (Mode::Plain, "complex"),
        RObj::Str(..) => (Mode::Plain, "character"),
        RObj::Raw(..) => (Mode::Plain, "raw"),
        RObj::List(..) => (Mode::Json, "list"),
        _ => (Mode::Whole, "object"),
    };
    // The author's own words, as in haven and Hmisc: a `label` is the
    // variable's description and `labels` its value labels.
    let description = match o.attr("label") {
        Some(RObj::Str(v, _)) => v.first().cloned().flatten().unwrap_or_default(),
        _ => String::new(),
    };
    let mut value_labels = Vec::new();
    if let Some(labels) = o.attr("labels")
        && let Some(names) = labels.attr("names").and_then(RObj::strings)
        && labels.is_atomic()
    {
        for (i, name) in names.iter().enumerate().take(labels.len()) {
            value_labels.push((label_text(labels, i), name.clone().unwrap_or_default()));
        }
    }
    Col {
        name,
        data: Data::Obj(o),
        offset,
        mode,
        current_type,
        description,
        value_labels,
        notes,
    }
}

fn names_col(name: &str, names: Vec<Option<String>>) -> Col<'static> {
    Col {
        name: name.to_string(),
        data: Data::Names(names),
        offset: 0,
        mode: Mode::Plain,
        current_type: "character",
        description: String::new(),
        value_labels: Vec::new(),
        notes: Vec::new(),
    }
}

/// An array's `dim`, when it's consistent with the data: a vector that
/// holds fewer values than its dimensions claim is damaged, and reading
/// it would run past the end.
fn dims(o: &RObj) -> Option<Vec<usize>> {
    match o.attr("dim") {
        Some(RObj::Int(v, _)) if v.iter().all(|&d| d >= 0) => {
            let d: Vec<usize> = v.iter().map(|&d| d as usize).collect();
            let cells = d.iter().try_fold(1usize, |a, &x| a.checked_mul(x))?;
            (cells == o.len()).then_some(d)
        }
        _ => None,
    }
}

/// The `i`-th dimnames vector, when the array has one.
fn dimnames(o: &RObj, i: usize) -> Option<&[Option<String>]> {
    match o.attr("dimnames") {
        Some(RObj::List(v, _)) => v.get(i).and_then(RObj::strings),
        _ => None,
    }
}

fn column_name(names: Option<&[Option<String>]>, i: usize) -> String {
    match names.and_then(|n| n.get(i)) {
        Some(Some(n)) if !n.is_empty() => n.clone(),
        _ => format!("V{}", i + 1),
    }
}

/// A data frame's row names, unless they're the automatic 1..n.
fn frame_row_names(o: &RObj) -> (Option<usize>, Option<Vec<Option<String>>>) {
    match o.attr("row.names") {
        Some(RObj::Int(v, _)) if v.len() == 2 && v[0] == NA_INT => {
            (Some(v[1].unsigned_abs() as usize), None)
        }
        Some(RObj::Int(v, _)) => {
            let automatic = v.iter().enumerate().all(|(i, &x)| x == i as i32 + 1);
            (
                Some(v.len()),
                (!automatic).then(|| v.iter().map(|x| Some(x.to_string())).collect()),
            )
        }
        Some(RObj::Str(v, _)) => (Some(v.len()), Some(v.clone())),
        Some(RObj::Real(v, _)) => (
            Some(v.len()),
            Some(
                v.iter()
                    .map(|&x| {
                        let mut s = String::new();
                        real_text(x, &mut s).then_some(s)
                    })
                    .collect(),
            ),
        ),
        _ => (None, None),
    }
}

fn push_frame_column<'a>(
    cols: &mut Vec<Col<'a>>,
    name: String,
    e: &'a RObj,
    nrows: usize,
) -> Result<()> {
    if let RObj::List(sub, _) = e
        && e.inherits("data.frame")
    {
        let names = e.attr("names").and_then(RObj::strings);
        for (j, s) in sub.iter().enumerate() {
            let inner = column_name(names, j);
            push_frame_column(cols, format!("{name}.{inner}"), s, nrows)?;
        }
        return Ok(());
    }
    if e.is_atomic()
        && let Some(d) = dims(e)
        && d.len() == 2
    {
        if d[0] != nrows {
            bail!(
                "matrix column {name:?} has {} rows but the data frame has {nrows}",
                d[0]
            );
        }
        let names = dimnames(e, 1);
        for j in 0..d[1] {
            let inner = match names.and_then(|n| n.get(j)) {
                Some(Some(n)) if !n.is_empty() => n.clone(),
                _ => (j + 1).to_string(),
            };
            cols.push(vector_col(format!("{name}.{inner}"), e, j * nrows));
        }
        return Ok(());
    }
    if !(e.is_atomic() || matches!(e, RObj::List(..))) {
        bail!("column {name:?} is an R {}, not data", e.type_name());
    }
    if e.len() != nrows {
        bail!(
            "column {name:?} has {} values but the data frame has {nrows} rows",
            e.len()
        );
    }
    cols.push(vector_col(name, e, 0));
    Ok(())
}

fn frame_table<'a>(o: &'a RObj, elems: &'a [RObj]) -> Result<Table<'a>> {
    let names = o.attr("names").and_then(RObj::strings);
    let (rows, row_names) = frame_row_names(o);
    let nrows = rows.or_else(|| elems.first().map(RObj::len)).unwrap_or(0);
    let mut cols = Vec::new();
    if let Some(rn) = row_names
        && rn.len() == nrows
    {
        cols.push(names_col("row_names", rn));
    }
    for (i, e) in elems.iter().enumerate() {
        push_frame_column(&mut cols, column_name(names, i), e, nrows)?;
    }
    Ok(Table { nrows, cols })
}

fn list_table<'a>(o: &'a RObj, elems: &'a [RObj]) -> Result<Table<'a>> {
    if elems.is_empty() {
        bail!("an empty list");
    }
    let names = o.attr("names").and_then(RObj::strings);
    let plain = |e: &RObj| e.is_atomic() && dims(e).is_none();
    let n = elems[0].len();
    if elems.iter().all(|e| plain(e) && e.len() == n) && n > 1 {
        let cols = elems
            .iter()
            .enumerate()
            .map(|(i, e)| vector_col(column_name(names, i), e, 0))
            .collect();
        return Ok(Table { nrows: n, cols });
    }
    // Otherwise a list is one row: a value of one stays a value, anything
    // longer or nested becomes JSON text.
    let cols = elems
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let name = column_name(names, i);
            if plain(e) && e.len() == 1 {
                vector_col(name, e, 0)
            } else {
                let mut c = vector_col(name, e, 0);
                c.mode = Mode::Whole;
                c.current_type = "list";
                c
            }
        })
        .collect();
    Ok(Table { nrows: 1, cols })
}

fn atomic_table(o: &RObj) -> Result<Table<'_>> {
    match dims(o) {
        None => {
            let mut cols = Vec::new();
            if let Some(n) = o.attr("names").and_then(RObj::strings) {
                cols.push(names_col("name", n.to_vec()));
            }
            cols.push(vector_col("value".to_string(), o, 0));
            Ok(Table {
                nrows: o.len(),
                cols,
            })
        }
        Some(d) if d.len() == 1 => {
            let mut cols = Vec::new();
            if let Some(n) = dimnames(o, 0) {
                cols.push(names_col("row_names", n.to_vec()));
            }
            cols.push(vector_col("value".to_string(), o, 0));
            Ok(Table { nrows: d[0], cols })
        }
        Some(d) if d.len() == 2 => {
            let mut cols = Vec::new();
            if let Some(n) = dimnames(o, 0) {
                cols.push(names_col("row_names", n.to_vec()));
            }
            let names = dimnames(o, 1);
            for j in 0..d[1] {
                cols.push(vector_col(column_name(names, j), o, j * d[0]));
            }
            Ok(Table { nrows: d[0], cols })
        }
        Some(d) => bail!("an array with {} dimensions", d.len()),
    }
}

pub(super) fn tab_for(o: &RObj) -> Tab<'_> {
    let built = match o {
        RObj::List(elems, _) if o.inherits("data.frame") => frame_table(o, elems),
        RObj::List(elems, _) => list_table(o, elems),
        _ if o.is_atomic() => atomic_table(o),
        RObj::Null => Err(anyhow!("NULL")),
        other => Err(anyhow!("an R {} isn't data", other.type_name())),
    };
    match built {
        Ok(t) => Tab::Table(t),
        Err(e) => Tab::Skipped(e.message),
    }
}

/// The tables a file holds, named: a `saveRDS` file's one object takes
/// `stem`; a `save` file's objects keep their variable names.
pub(super) fn tables<'a>(loaded: &'a Loaded, stem: &str) -> Vec<(String, Tab<'a>)> {
    loaded
        .objects
        .iter()
        .map(|(name, o)| {
            let name = if loaded.is_rdata {
                name.clone()
            } else {
                stem.to_string()
            };
            (name, tab_for(o))
        })
        .collect()
}

pub(crate) fn columns_from_rdata(
    path: &Path,
    stem: &str,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let loaded = load(path)?;
    if loaded.objects.is_empty() {
        bail!("{path:?} is an RData file with no objects in it");
    }
    let mut out = Vec::new();
    for (name, tab) in tables(&loaded, stem) {
        let profiles = match tab {
            Tab::Table(t) => {
                let total = nrows.map_or(t.nrows, |n| n.min(t.nrows));
                let mut cell = String::new();
                t.cols
                    .iter()
                    .map(|col| {
                        let mut state = ColumnAccumulatorState::new();
                        for i in 0..total {
                            cell.clear();
                            if col.write(i, &mut cell) {
                                state.push(cell.clone(), n_samples);
                            }
                        }
                        let mut profile = state.into_profile_with_declared_type(
                            col.name.clone(),
                            total,
                            col.current_type.to_string(),
                        );
                        apply_variable_labels(&mut profile, &col.description, &col.value_labels);
                        if !col.notes.is_empty() {
                            let extra = col.notes.join("; ");
                            profile.notes = if profile.notes.is_empty() {
                                extra
                            } else {
                                format!("{}; {extra}", profile.notes)
                            };
                        }
                        profile
                    })
                    .collect()
            }
            Tab::Skipped(why) => vec![ColumnProfile {
                name: "value".to_string(),
                current_type: "unknown".to_string(),
                ideal_type: "String".to_string(),
                description: String::new(),
                missing_pct: 0.0,
                sample_values: Vec::new(),
                notes: format!("R object '{name}' isn't tabular: {why}"),
                row_count: 0,
                numeric_stats: None,
                content: None,
                references: Vec::new(),
                value_sketch: None,
                temporal_format: None,
            }],
        };
        out.push((name, profiles));
    }
    Ok(out)
}

/// The `--sql-mode inline` second pass for one table.
pub(crate) fn stream_rdata_rows_for_sql(
    path: &Path,
    table_name: &str,
    nrows: Option<usize>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let loaded = load(path)?;
    for (name, tab) in tables(&loaded, table_name) {
        if name != table_name {
            continue;
        }
        let t = match tab {
            Tab::Table(t) => t,
            Tab::Skipped(why) => bail!("can't emit data for R object '{name}': {why}"),
        };
        let total = nrows.map_or(t.nrows, |n| n.min(t.nrows));
        let mut cell = String::new();
        for i in 0..total {
            if sink.done {
                break;
            }
            let row = t
                .cols
                .iter()
                .map(|col| {
                    cell.clear();
                    col.write(i, &mut cell).then(|| cell.clone())
                })
                .collect();
            sink.accept(row)?;
        }
        return Ok(());
    }
    bail!("{path:?} has no R object named {table_name:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny XDR stream builder.
    struct W(Vec<u8>);
    impl W {
        fn int(&mut self, v: i32) -> &mut Self {
            self.0.extend_from_slice(&v.to_be_bytes());
            self
        }
        fn real(&mut self, v: f64) -> &mut Self {
            self.0.extend_from_slice(&v.to_be_bytes());
            self
        }
        fn charsxp(&mut self, s: &str) -> &mut Self {
            self.int(CHARSXP | (UTF8_MASK << 12)).int(s.len() as i32);
            self.0.extend_from_slice(s.as_bytes());
            self
        }
        fn sym(&mut self, s: &str) -> &mut Self {
            self.int(SYMSXP);
            self.charsxp(s)
        }
    }

    fn parse(bytes: Vec<u8>, wire: Wire) -> Result<RObj> {
        let mut p = Parser {
            r: std::io::Cursor::new(bytes),
            wire,
            refs: Vec::new(),
            native: None,
        };
        p.item(0)
    }

    #[test]
    fn reads_a_factor_with_its_attributes() {
        // factor(c("b", "a", NA), levels = c("a", "b"))
        let mut w = W(Vec::new());
        w.int(INTSXP | (1 << 9) | (1 << 8))
            .int(3)
            .int(2)
            .int(1)
            .int(NA_INT);
        // attributes: levels = c("a","b"), class = "factor"
        w.int(LISTSXP | (1 << 10));
        w.sym("levels");
        w.int(STRSXP).int(2);
        w.charsxp("a").charsxp("b");
        w.int(LISTSXP | (1 << 10));
        w.int(SYMSXP).charsxp("class");
        w.int(STRSXP).int(1);
        w.charsxp("factor");
        w.int(NILVALUE_SXP);
        let obj = parse(w.0, Wire::Xdr).unwrap();
        let col = vector_col("f".to_string(), &obj, 0);
        let mut s = String::new();
        assert!(col.write(0, &mut s));
        assert_eq!(s, "b");
        s.clear();
        assert!(col.write(1, &mut s));
        assert_eq!(s, "a");
        assert!(!col.write(2, &mut String::new()));
        assert_eq!(col.current_type, "factor");
    }

    #[test]
    fn a_symbol_is_remembered_for_later_references() {
        // A list of two pairlists tagged with the same symbol, the
        // second by reference (REFSXP index 1).
        let mut w = W(Vec::new());
        w.int(LISTSXP | (1 << 10));
        w.sym("x");
        w.int(INTSXP).int(1).int(7);
        w.int(LISTSXP | (1 << 10));
        w.int((1 << 8) | REFSXP); // the symbol "x" again
        w.int(INTSXP).int(1).int(8);
        w.int(NILVALUE_SXP);
        match parse(w.0, Wire::Xdr).unwrap() {
            RObj::Pairlist(cells) => {
                assert_eq!(cells.len(), 2);
                assert_eq!(cells[0].0.as_deref(), Some("x"));
                assert_eq!(cells[1].0.as_deref(), Some("x"));
            }
            _ => panic!("not a pairlist"),
        }
    }

    #[test]
    fn text_format_reads_numbers_strings_and_escapes() {
        let text = b"14\n3\n1.5\nNA\nInf\n".to_vec();
        match parse(text, Wire::Ascii).unwrap() {
            RObj::Real(v, _) => {
                assert_eq!(v[0], 1.5);
                assert!(is_na_real(v[1]));
                assert!(v[2].is_infinite());
            }
            _ => panic!("not a double vector"),
        }
        // A STRSXP of one CHARSXP whose text has an escaped newline.
        let text = b"16\n1\n9\n3\na\\nb\n".to_vec();
        match parse(text, Wire::Ascii).unwrap() {
            RObj::Str(v, _) => assert_eq!(v[0].as_deref(), Some("a\nb")),
            _ => panic!("not a character vector"),
        }
    }

    #[test]
    fn doubles_spell_like_as_character() {
        let cases = [
            (14901.0, "14901"),
            (100000.0, "1e+05"),
            (123456.0, "123456"),
            (0.1, "0.1"),
            (0.0001, "1e-04"),
            (0.001, "0.001"),
            (1.5, "1.5"),
            (-2.25, "-2.25"),
            (1e15, "1e+15"),
            (1234567.125, "1234567.125"),
            (1.0 / 3.0, "0.333333333333333"),
            (1e-20, "1e-20"),
            (1.5e300, "1.5e+300"),
            (3e5, "3e+05"),
            (250000.0, "250000"),
        ];
        for (x, want) in cases {
            assert_eq!(r_double_string(x).as_deref(), Some(want), "{x}");
        }
        assert_eq!(r_double_string(f64::from_bits(0x7FF0_0000_0000_07A2)), None);
    }

    #[test]
    fn a_hostile_length_fails_cleanly_instead_of_allocating() {
        let mut w = W(Vec::new());
        w.int(REALSXP).int(i32::MAX);
        w.real(1.0);
        assert!(parse(w.0, Wire::Xdr).is_err());
    }

    #[test]
    fn nesting_deeper_than_the_limit_is_refused() {
        // The binary reads on an 8 MiB stack; a debug build's frames are
        // too big for a test thread's default 2 MiB.
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let mut w = W(Vec::new());
                for _ in 0..(MAX_DEPTH + 5) {
                    w.int(VECSXP).int(1);
                }
                assert!(parse(w.0, Wire::Xdr).is_err());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn json_cells_for_lists_and_vectors() {
        let obj = RObj::List(
            vec![
                RObj::Int(vec![1, NA_INT], Vec::new()),
                RObj::Str(vec![Some("q\"".into())], Vec::new()),
            ],
            vec![(
                "names".to_string(),
                RObj::Str(vec![Some("a".into()), Some("b".into())], Vec::new()),
            )],
        );
        let mut s = String::new();
        json_value(&obj, &mut s, 0);
        assert_eq!(s, r#"{"a":[1,null],"b":["q\""]}"#);
    }
}
