
const MAX_DEPTH: usize = 8;

// ----- WKT -----

struct Wkt<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Wkt<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.skip_ws();
        if self.b.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn word(&mut self) -> &'a [u8] {
        self.skip_ws();
        let start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_alphabetic() {
            self.i += 1;
        }
        &self.b[start..self.i]
    }

    /// One number: `[+-]digits[.digits][e[+-]digits]` or `.digits`.
    fn number(&mut self) -> bool {
        self.skip_ws();
        let start = self.i;
        if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
            self.i += 1;
        }
        let digits = |w: &mut Self| {
            let s = w.i;
            while w.i < w.b.len() && w.b[w.i].is_ascii_digit() {
                w.i += 1;
            }
            w.i - s
        };
        let int = digits(self);
        let mut frac = 0;
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            frac = digits(self);
        }
        if int + frac == 0 {
            self.i = start;
            return false;
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            let save = self.i;
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                self.i = save;
                return false;
            }
        }
        // `1.5.2` and `-6.391-130.541` are not two numbers: a number
        // ends at whitespace, a comma or a parenthesis.
        self.i >= self.b.len()
            || self.b[self.i].is_ascii_whitespace()
            || matches!(self.b[self.i], b',' | b')' | b'(')
    }

    /// `x y [z [m]]`: returns the number of ordinates.
    fn coord(&mut self) -> Option<usize> {
        let mut n = 0;
        while n < 4 && self.number() {
            n += 1;
        }
        (n >= 2).then_some(n)
    }

    /// `coord, coord, ...` between parentheses. Every coordinate must
    /// have `dims` ordinates (set by the first when it is `None`).
    fn coords(&mut self, dims: &mut Option<usize>, min: usize) -> bool {
        if !self.eat(b'(') {
            return false;
        }
        let mut count = 0;
        loop {
            let Some(n) = self.coord() else {
                return false;
            };
            if *dims.get_or_insert(n) != n {
                return false;
            }
            count += 1;
            if self.eat(b',') {
                continue;
            }
            break;
        }
        count >= min && self.eat(b')')
    }

    /// `( ring, ring, ... )` - a polygon body.
    fn rings(&mut self, dims: &mut Option<usize>) -> bool {
        if !self.eat(b'(') {
            return false;
        }
        loop {
            if !self.coords(dims, 1) {
                return false;
            }
            if !self.eat(b',') {
                break;
            }
        }
        self.eat(b')')
    }

    /// `EMPTY`, or a body parsed by `body`.
    fn empty_or(&mut self, body: impl FnOnce(&mut Self) -> bool) -> bool {
        let save = self.i;
        if self.word().eq_ignore_ascii_case(b"EMPTY") {
            return true;
        }
        self.i = save;
        body(self)
    }

    fn tagged(&mut self, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let kw = self.word();
        if kw.is_empty() {
            return false;
        }
        let mut kw = kw.to_ascii_uppercase();
        // `POINTZ`, `POINTM`, `POINTZM` are written fused by PostGIS;
        // ISO WKT puts a space (`POINT Z`).
        let mut dims: Option<usize> = None;
        for (suffix, n) in [(&b"ZM"[..], 4), (&b"Z"[..], 3), (&b"M"[..], 3)] {
            if kw.ends_with(suffix) && kw.len() > suffix.len() {
                let stem = &kw[..kw.len() - suffix.len()];
                if is_keyword(stem) {
                    kw.truncate(stem.len());
                    dims = Some(n);
                    break;
                }
            }
        }
        if !is_keyword(&kw) {
            return false;
        }
        if dims.is_none() {
            let save = self.i;
            let marker = self.word();
            if marker.eq_ignore_ascii_case(b"Z") || marker.eq_ignore_ascii_case(b"M") {
                dims = Some(3);
            } else if marker.eq_ignore_ascii_case(b"ZM") {
                dims = Some(4);
            } else {
                self.i = save;
            }
        }
        match kw.as_slice() {
            b"POINT" => self.empty_or(|w| {
                w.eat(b'(')
                    && matches!(w.coord(), Some(n) if *dims.get_or_insert(n) == n)
                    && w.eat(b')')
            }),
            b"LINESTRING" => self.empty_or(|w| w.coords(&mut dims, 1)),
            b"POLYGON" => self.empty_or(|w| w.rings(&mut dims)),
            b"MULTIPOINT" => self.empty_or(|w| {
                if !w.eat(b'(') {
                    return false;
                }
                loop {
                    // `MULTIPOINT((1 2), (3 4))` and `MULTIPOINT(1 2, 3 4)`
                    // are both in use.
                    let save = w.i;
                    let ok = if w.eat(b'(') {
                        matches!(w.coord(), Some(n) if *dims.get_or_insert(n) == n) && w.eat(b')')
                    } else {
                        w.i = save;
                        matches!(w.coord(), Some(n) if *dims.get_or_insert(n) == n)
                    };
                    if !ok {
                        return false;
                    }
                    if !w.eat(b',') {
                        break;
                    }
                }
                w.eat(b')')
            }),
            b"MULTILINESTRING" => self.empty_or(|w| {
                if !w.eat(b'(') {
                    return false;
                }
                loop {
                    if !w.coords(&mut dims, 1) {
                        return false;
                    }
                    if !w.eat(b',') {
                        break;
                    }
                }
                w.eat(b')')
            }),
            b"MULTIPOLYGON" => self.empty_or(|w| {
                if !w.eat(b'(') {
                    return false;
                }
                loop {
                    if !w.rings(&mut dims) {
                        return false;
                    }
                    if !w.eat(b',') {
                        break;
                    }
                }
                w.eat(b')')
            }),
            _ => self.empty_or(|w| {
                // GEOMETRYCOLLECTION
                if !w.eat(b'(') {
                    return false;
                }
                loop {
                    if !w.tagged(depth + 1) {
                        return false;
                    }
                    if !w.eat(b',') {
                        break;
                    }
                }
                w.eat(b')')
            }),
        }
    }
}

fn is_keyword(k: &[u8]) -> bool {
    matches!(
        k,
        b"POINT"
            | b"LINESTRING"
            | b"POLYGON"
            | b"MULTIPOINT"
            | b"MULTILINESTRING"
            | b"MULTIPOLYGON"
            | b"GEOMETRYCOLLECTION"
    )
}

/// WKT or PostGIS EWKT (`SRID=4326;POINT(30 10)`).
pub fn is_wkt(s: &str) -> bool {
    let t = s.trim();
    let body = match t.get(..5) {
        Some(p) if p.eq_ignore_ascii_case("SRID=") => {
            let rest = &t[5..];
            let Some((srid, geometry)) = rest.split_once(';') else {
                return false;
            };
            if srid.is_empty() || !srid.bytes().all(|c| c.is_ascii_digit()) {
                return false;
            }
            geometry
        }
        _ => t,
    };
    let mut w = Wkt {
        b: body.as_bytes(),
        i: 0,
    };
    if !w.tagged(0) {
        return false;
    }
    w.skip_ws();
    w.i == w.b.len()
}

// ----- WKB -----

struct Wkb<'a> {
    b: &'a [u8],
    i: usize,
}

impl Wkb<'_> {
    fn left(&self) -> usize {
        self.b.len() - self.i
    }

    fn u32(&mut self, little: bool) -> Option<u32> {
        let raw: [u8; 4] = self.b.get(self.i..self.i + 4)?.try_into().ok()?;
        self.i += 4;
        Some(if little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        })
    }

    /// One geometry, starting at its byte-order byte.
    fn geometry(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let little = match *self.b.get(self.i)? {
            1 => true,
            0 => false,
            _ => return None,
        };
        self.i += 1;
        let raw = self.u32(little)?;
        // EWKB keeps its flags in the high bits; ISO adds 1000/2000/3000.
        let flags = raw & 0xE000_0000;
        let mut code = raw & 0x1FFF_FFFF;
        let mut dims =
            2 + usize::from(flags & 0x8000_0000 != 0) + usize::from(flags & 0x4000_0000 != 0);
        if code >= 1000 {
            if flags & 0xC000_0000 != 0 {
                return None;
            }
            dims = match code / 1000 {
                1 | 2 => 3,
                3 => 4,
                _ => return None,
            };
            code %= 1000;
        }
        // A member's flags are its own: GEOS writes an empty member of a
        // 3D collection without the Z flag, so they are not compared
        // with the parent's.
        if flags & 0x2000_0000 != 0 {
            self.u32(little)?; // SRID
        }
        let point = dims * 8;
        match code {
            1 => {
                self.take(point)?;
            }
            2 => {
                let n = self.count(little, point)?;
                self.take(n * point)?;
            }
            3 => {
                let rings = self.count(little, 4)?;
                for _ in 0..rings {
                    let n = self.count(little, point)?;
                    self.take(n * point)?;
                }
            }
            4..=7 => {
                let n = self.count(little, 9)?;
                for _ in 0..n {
                    self.geometry(depth + 1)?;
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn take(&mut self, n: usize) -> Option<()> {
        if self.left() < n {
            return None;
        }
        self.i += n;
        Some(())
    }

    /// An element count that the remaining bytes could possibly hold
    /// (each element is at least `min` bytes).
    fn count(&mut self, little: bool, min: usize) -> Option<usize> {
        let n = self.u32(little)? as usize;
        (n.checked_mul(min)? <= self.left()).then_some(n)
    }
}

fn is_wkb_bytes(b: &[u8]) -> bool {
    let mut w = Wkb { b, i: 0 };
    w.geometry(0).is_some() && w.i == b.len()
}

/// Hex digits of `s` as bytes, after an optional `\x` or `0x` prefix
/// (PostgreSQL's `bytea` output, a SQL hex literal).
fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s
        .strip_prefix("\\x")
        .or_else(|| s.strip_prefix("0x"))
        .unwrap_or(s);
    let b = s.as_bytes();
    if b.len() < 18 || !b.len().is_multiple_of(2) {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    b.chunks(2)
        .map(|p| Some(nibble(p[0])? << 4 | nibble(p[1])?))
        .collect()
}

/// Hex-encoded WKB or EWKB, one whole geometry.
pub fn is_wkb_hex(s: &str) -> bool {
    // Cheap reject before decoding: the first byte is the byte order.
    let t = s
        .strip_prefix("\\x")
        .or_else(|| s.strip_prefix("0x"))
        .unwrap_or(s);
    if !(t.starts_with("00") || t.starts_with("01")) {
        return false;
    }
    unhex(s).is_some_and(|b| is_wkb_bytes(&b))
}

/// One whole geometry of raw WKB/EWKB bytes (a SQLite or GeoPackage
/// blob, before anything turns it into text).
#[cfg(feature = "sqlite")]
pub fn is_wkb_blob(b: &[u8]) -> bool {
    matches!(b.first(), Some(0 | 1)) && b.len() >= 9 && is_wkb_bytes(b)
}

/// Hex-encoded GeoPackage geometry; see `is_gpkg_blob`.
pub fn is_gpkg_hex(s: &str) -> bool {
    let t = s
        .strip_prefix("\\x")
        .or_else(|| s.strip_prefix("0x"))
        .unwrap_or(s);
    if !t.starts_with("4750") {
        return false;
    }
    unhex(s).is_some_and(|b| is_gpkg_blob(&b))
}

/// A GeoPackage geometry blob (`GP`, version, flags, SRS id, an
/// envelope sized by the flags, then WKB), per OGC 12-128r18 section
/// 2.1.3.
pub fn is_gpkg_blob(b: &[u8]) -> bool {
    if b.len() < 8 || !b.starts_with(b"GP") || b[2] != 0 {
        return false;
    }
    let flags = b[3];
    // Bits 6-7 are reserved and must be zero; bit 5 marks an extended
    // (non-standard) geometry type.
    if flags & 0xC0 != 0 || flags & 0x20 != 0 {
        return false;
    }
    let envelope = match (flags >> 1) & 7 {
        0 => 0,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        _ => return false,
    };
    let start = 8 + envelope;
    b.len() > start && is_wkb_bytes(&b[start..])
}
