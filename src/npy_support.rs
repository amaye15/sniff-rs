
use super::*;

// ---------------------------------------------------------------
// A minimal Python-literal parser - just enough for an NPY header
// dict (`{'descr': ..., 'fortran_order': ..., 'shape': ..., }`),
// not a general Python expression evaluator. Verified directly
// against real `numpy.save` output (a plain array, a structured
// array, a Fortran-order array, and a record field with its own
// fixed-size sub-array shape) rather than assumed from the NPY
// format spec's prose alone - see the four worked examples this was
// checked against in the commit that introduced this module.
// ---------------------------------------------------------------

#[derive(Debug, Clone)]
enum PyValue {
    Str(String),
    Bool(bool),
    Int(i64),
    // A Python list or tuple - NPY headers never depend on which one
    // it actually is, so both parse to the same variant.
    Seq(Vec<PyValue>),
}

struct PyParser<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> PyParser<'a> {
    fn new(s: &'a str) -> Self {
        PyParser { s, pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.bump();
        }
    }

    fn expect(&mut self, c: char) -> Result<()> {
        self.skip_ws();
        if self.bump() == Some(c) {
            Ok(())
        } else {
            bail!(
                "malformed NPY header: expected '{c}' at byte offset {}",
                self.pos
            )
        }
    }

    fn parse_string(&mut self) -> Result<String> {
        let quote = match self.peek() {
            Some(c @ ('\'' | '"')) => c,
            _ => bail!(
                "malformed NPY header: expected a quoted string at byte offset {}",
                self.pos
            ),
        };
        self.bump();
        let mut out = String::new();
        loop {
            match self.bump() {
                None => bail!("malformed NPY header: unterminated string"),
                Some(c) if c == quote => break,
                Some('\\') => match self.bump() {
                    Some('\\') => out.push('\\'),
                    Some('\'') => out.push('\''),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => bail!("malformed NPY header: unterminated escape sequence"),
                },
                Some(c) => out.push(c),
            }
        }
        Ok(out)
    }

    fn parse_int(&mut self) -> Result<i64> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        let mut any_digit = false;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
            any_digit = true;
        }
        if !any_digit {
            bail!(
                "malformed NPY header: expected an integer at byte offset {}",
                start
            );
        }
        self.s[start..self.pos].parse::<i64>().with_context(|| {
            format!("malformed NPY header: invalid integer at byte offset {start}")
        })
    }

    fn parse_seq(&mut self, open: char, close: char) -> Result<PyValue> {
        self.expect(open)?;
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(close) {
                self.bump();
                break;
            }
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(c) if c == close => {
                    self.bump();
                    break;
                }
                _ => bail!(
                    "malformed NPY header: expected ',' or '{close}' at byte offset {}",
                    self.pos
                ),
            }
        }
        Ok(PyValue::Seq(items))
    }

    fn parse_value(&mut self) -> Result<PyValue> {
        self.skip_ws();
        match self.peek() {
            Some('\'' | '"') => self.parse_string().map(PyValue::Str),
            Some('(') => self.parse_seq('(', ')'),
            Some('[') => self.parse_seq('[', ']'),
            Some(c) if c.is_ascii_digit() || c == '-' => self.parse_int().map(PyValue::Int),
            _ if self.s[self.pos..].starts_with("True") => {
                self.pos += 4;
                Ok(PyValue::Bool(true))
            }
            _ if self.s[self.pos..].starts_with("False") => {
                self.pos += 5;
                Ok(PyValue::Bool(false))
            }
            _ if self.s[self.pos..].starts_with("None") => {
                self.pos += 4;
                Ok(PyValue::Seq(Vec::new())) // never a real NPY header value; a harmless placeholder
            }
            _ => bail!(
                "malformed NPY header: unexpected character at byte offset {}",
                self.pos
            ),
        }
    }

    /// Parses the header's own top-level `{...}` dict into an ordered
    /// list of (key, value) pairs - a plain `Vec` rather than a map,
    /// since there are only ever 3 keys and preserving source order
    /// costs nothing.
    fn parse_dict(&mut self) -> Result<Vec<(String, PyValue)>> {
        self.expect('{')?;
        let mut pairs = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some('}') {
                self.bump();
                break;
            }
            let key = self.parse_string()?;
            self.expect(':')?;
            let value = self.parse_value()?;
            pairs.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    break;
                }
                _ => bail!(
                    "malformed NPY header: expected ',' or '}}' at byte offset {}",
                    self.pos
                ),
            }
        }
        Ok(pairs)
    }
}

// ---------------------------------------------------------------
// TypeStr / DType - a hand-rolled stand-in for npyz's own types of
// the same name, covering exactly what real `numpy.save` emits.
// Verified field-by-field against npyz's own `type_str.rs` (the
// endianness/type-character grammar, and which TypeChar values need
// an explicit width vs. which allow an empty one) before being
// trusted, the same "verify against source" discipline as every
// other hand-roll in this project.
// ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endianness {
    Little,
    Big,
    Irrelevant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeChar {
    Bool,
    Int,
    Uint,
    Float,
    Complex,
    TimeDelta,
    DateTime,
    ByteStr,
    UnicodeStr,
    Object,
    RawData,
}

#[derive(Debug, Clone)]
struct TypeStr {
    endianness: Endianness,
    type_char: TypeChar,
    size: u64,
}

impl TypeStr {
    /// Get the number of bytes a single value occupies, or `None` if
    /// the size isn't fixed (the pickled `object` dtype) - mirrors
    /// `npyz::TypeStr::num_bytes` exactly, including `U`'s own
    /// 4-bytes-per-code-point rule (numpy's fixed Unicode strings are
    /// stored as UCS-4/UTF-32, so `size` there counts code points,
    /// not bytes).
    fn num_bytes(&self) -> Option<usize> {
        let size = usize::try_from(self.size).ok()?;
        match self.type_char {
            TypeChar::Object => None,
            TypeChar::UnicodeStr => size.checked_mul(4),
            _ => Some(size),
        }
    }
}

fn parse_type_str(s: &str) -> Result<TypeStr> {
    let mut chars = s.chars();
    let e = chars
        .next()
        .with_context(|| format!("invalid numpy type string '{s}': empty"))?;
    let endianness = match e {
        '<' => Endianness::Little,
        '>' => Endianness::Big,
        '|' => Endianness::Irrelevant,
        _ => bail!("invalid numpy type string '{s}': unknown endianness character '{e}'"),
    };
    let t = chars
        .next()
        .with_context(|| format!("invalid numpy type string '{s}': missing type character"))?;
    let type_char = match t {
        'b' => TypeChar::Bool,
        'i' => TypeChar::Int,
        'u' => TypeChar::Uint,
        'f' => TypeChar::Float,
        'c' => TypeChar::Complex,
        'm' => TypeChar::TimeDelta,
        'M' => TypeChar::DateTime,
        'S' | 'a' => TypeChar::ByteStr,
        'U' => TypeChar::UnicodeStr,
        'O' => TypeChar::Object,
        'V' => TypeChar::RawData,
        _ => bail!("invalid numpy type string '{s}': unknown type character '{t}'"),
    };
    // Anything after the digits (a `[us]`-style time-unit suffix on
    // `m`/`M` types) is deliberately not interpreted - this project
    // never resolves timedelta64/datetime64 to a real date, only
    // labels them "Timestamp" and renders the raw stored integer
    // (see npy_type_label below), so the unit itself carries no
    // information this tool acts on.
    let rest = chars.as_str();
    let digits = rest.split('[').next().unwrap_or(rest);
    let size: u64 = if digits.is_empty() {
        if type_char == TypeChar::Object {
            0
        } else {
            bail!("invalid numpy type string '{s}': missing size");
        }
    } else {
        digits
            .parse()
            .with_context(|| format!("invalid numpy type string '{s}': bad size '{digits}'"))?
    };
    Ok(TypeStr {
        endianness,
        type_char,
        size,
    })
}

#[derive(Debug, Clone)]
struct Field {
    name: String,
    dtype: DType,
}

#[derive(Debug, Clone)]
enum DType {
    Plain(TypeStr),
    Array(u64, Box<DType>),
    Record(Vec<Field>),
}

impl DType {
    fn num_bytes(&self) -> Option<usize> {
        match self {
            DType::Plain(ty) => ty.num_bytes(),
            DType::Array(n, inner) => inner.num_bytes()?.checked_mul(usize::try_from(*n).ok()?),
            DType::Record(fields) => fields
                .iter()
                .try_fold(0usize, |acc, f| acc.checked_add(f.dtype.num_bytes()?)),
        }
    }

    fn uses_pickled_array(&self) -> bool {
        match self {
            DType::Plain(ty) => ty.type_char == TypeChar::Object,
            DType::Array(_, inner) => inner.uses_pickled_array(),
            DType::Record(fields) => fields.iter().any(|f| f.dtype.uses_pickled_array()),
        }
    }

    /// Converts a parsed `descr` value (either a plain type string, or
    /// a list of 2/3-element tuples for a structured/record dtype)
    /// into a `DType` - mirrors `npyz::DType::from_descr` and its
    /// `convert_tuple_to_record_field` helper, including a 3-tuple's
    /// third element (a shape) nesting `Array` from the innermost
    /// dimension outward, verified against a real
    /// `numpy.save`-produced sub-array field (`('vec', '<f4', (3,))`).
    fn from_descr(v: &PyValue) -> Result<Self> {
        match v {
            PyValue::Str(s) => Ok(DType::Plain(parse_type_str(s)?)),
            PyValue::Seq(items) => {
                let fields = items
                        .iter()
                        .map(|item| {
                            let PyValue::Seq(tuple) = item else {
                                bail!("malformed NPY header: record dtype entry must be a tuple");
                            };
                            if tuple.len() != 2 && tuple.len() != 3 {
                                bail!(
                                    "malformed NPY header: record dtype entry must have 2 or 3 items, got {}",
                                    tuple.len()
                                );
                            }
                            let PyValue::Str(name) = &tuple[0] else {
                                bail!("malformed NPY header: record dtype entry name must be a string");
                            };
                            let mut dtype = DType::from_descr(&tuple[1])?;
                            if let Some(shape_val) = tuple.get(2) {
                                let PyValue::Seq(dims) = shape_val else {
                                    bail!(
                                        "malformed NPY header: record dtype sub-array shape must be a tuple"
                                    );
                                };
                                let mut dims_u64 = dims
                                    .iter()
                                    .map(|d| match d {
                                        PyValue::Int(n) if *n >= 0 => Ok(*n as u64),
                                        _ => bail!(
                                            "malformed NPY header: sub-array shape must contain non-negative integers"
                                        ),
                                    })
                                    .collect::<Result<Vec<u64>>>()?;
                                while let Some(dim) = dims_u64.pop() {
                                    dtype = DType::Array(dim, Box::new(dtype));
                                }
                            }
                            Ok(Field {
                                name: name.clone(),
                                dtype,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                Ok(DType::Record(fields))
            }
            _ => bail!("malformed NPY header: 'descr' must be a string or a list"),
        }
    }
}

// ---------------------------------------------------------------
// Header parsing (NPY format spec, verified against npyz's own
// `header.rs` - magic/version layout, the version-dependent header-
// length field width, and the trailing-newline-stripped header text
// being a single Python dict literal - and against four real
// `numpy.save` outputs inspected byte-for-byte: a plain 1D array, a
// structured array, a Fortran-order 2D array, and a sub-array field).
// ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    C,
    Fortran,
}

struct NpyHeader {
    dtype: DType,
    shape: Vec<u64>,
    order: Order,
}

fn read_npy_header<R: std::io::Read>(reader: &mut R) -> Result<NpyHeader> {
    let mut magic_version = [0u8; 8];
    reader
        .read_exact(&mut magic_version)
        .context("truncated .npy file: missing magic/version bytes")?;
    if &magic_version[0..6] != b"\x93NUMPY" {
        bail!("not a valid .npy file (bad magic bytes)");
    }
    let major = magic_version[6];
    let header_size = match major {
        1 => {
            let mut b = [0u8; 2];
            reader
                .read_exact(&mut b)
                .context("truncated .npy file: missing header length")?;
            u16::from_le_bytes(b) as usize
        }
        2 | 3 => {
            let mut b = [0u8; 4];
            reader
                .read_exact(&mut b)
                .context("truncated .npy file: missing header length")?;
            u32::from_le_bytes(b) as usize
        }
        other => bail!(
            "unsupported .npy format version {other}.{} - only versions 1.x, 2.x, and 3.x are supported",
            magic_version[7]
        ),
    };

    let mut header_text = vec![0u8; header_size];
    reader
        .read_exact(&mut header_text)
        .context("truncated .npy file: missing header text")?;
    let text = std::str::from_utf8(&header_text)
        .context("malformed .npy file: header is not valid UTF-8")?;
    let text = text.strip_suffix('\n').unwrap_or(text);

    let pairs = PyParser::new(text)
        .parse_dict()
        .context("malformed .npy file: could not parse header dict")?;

    let mut descr = None;
    let mut fortran_order = None;
    let mut shape_val = None;
    for (key, value) in pairs {
        match key.as_str() {
            "descr" => descr = Some(value),
            "fortran_order" => fortran_order = Some(value),
            "shape" => shape_val = Some(value),
            _ => {} // forward-compatible: ignore any other key
        }
    }

    let dtype =
        DType::from_descr(&descr.context("malformed .npy file: header is missing 'descr'")?)?;
    let fortran_order =
        match fortran_order.context("malformed .npy file: header is missing 'fortran_order'")? {
            PyValue::Bool(b) => b,
            _ => bail!("malformed .npy file: 'fortran_order' must be a bool"),
        };
    let shape = match shape_val.context("malformed .npy file: header is missing 'shape'")? {
        PyValue::Seq(items) => items
            .iter()
            .map(|v| match v {
                PyValue::Int(n) if *n >= 0 => Ok(*n as u64),
                _ => bail!("malformed .npy file: 'shape' must contain non-negative integers"),
            })
            .collect::<Result<Vec<u64>>>()?,
        _ => bail!("malformed .npy file: 'shape' must be a tuple"),
    };

    Ok(NpyHeader {
        dtype,
        shape,
        order: if fortran_order {
            Order::Fortran
        } else {
            Order::C
        },
    })
}

// ---------------------------------------------------------------
// Value stringification - ported unchanged in spirit from this
// project's previous npyz-backed version, just retargeted at the
// local TypeStr/DType above instead of npyz's own types.
// ---------------------------------------------------------------

fn npy_read_uint(bytes: &[u8], big_endian: bool) -> Option<u64> {
    Some(match bytes.len() {
        1 => bytes[0] as u64,
        2 => {
            let b: [u8; 2] = bytes.try_into().ok()?;
            if big_endian {
                u16::from_be_bytes(b)
            } else {
                u16::from_le_bytes(b)
            }
            .into()
        }
        4 => {
            let b: [u8; 4] = bytes.try_into().ok()?;
            if big_endian {
                u32::from_be_bytes(b)
            } else {
                u32::from_le_bytes(b)
            }
            .into()
        }
        8 => {
            let b: [u8; 8] = bytes.try_into().ok()?;
            if big_endian {
                u64::from_be_bytes(b)
            } else {
                u64::from_le_bytes(b)
            }
        }
        _ => return None,
    })
}

fn npy_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn npy_scalar_to_string(ty: &TypeStr, bytes: &[u8]) -> String {
    let big_endian = ty.endianness == Endianness::Big;
    match ty.type_char {
        TypeChar::Bool => (bytes.first() == Some(&1)).to_string(),
        TypeChar::Int => match (bytes.len(), npy_read_uint(bytes, big_endian)) {
            (1, Some(v)) => (v as u8 as i8).to_string(),
            (2, Some(v)) => (v as u16 as i16).to_string(),
            (4, Some(v)) => (v as u32 as i32).to_string(),
            (8, Some(v)) => (v as i64).to_string(),
            _ => npy_hex(bytes),
        },
        TypeChar::Uint | TypeChar::TimeDelta | TypeChar::DateTime => {
            npy_read_uint(bytes, big_endian).map_or_else(|| npy_hex(bytes), |v| v.to_string())
        }
        TypeChar::Float => match bytes.len() {
            4 => {
                let b: [u8; 4] = bytes.try_into().unwrap();
                if big_endian {
                    f32::from_be_bytes(b)
                } else {
                    f32::from_le_bytes(b)
                }
                .to_string()
            }
            8 => {
                let b: [u8; 8] = bytes.try_into().unwrap();
                if big_endian {
                    f64::from_be_bytes(b)
                } else {
                    f64::from_le_bytes(b)
                }
                .to_string()
            }
            _ => npy_hex(bytes), // f16/f128 - rare, not worth a half-precision dependency
        },
        TypeChar::ByteStr => {
            let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
            String::from_utf8_lossy(trimmed).into_owned()
        }
        TypeChar::UnicodeStr => {
            let mut s = String::new();
            for chunk in bytes.chunks_exact(4) {
                let code = npy_read_uint(chunk, big_endian).unwrap_or(0) as u32;
                if code == 0 {
                    break; // right-zero-padded, like ByteStr
                }
                if let Some(c) = char::from_u32(code) {
                    s.push(c);
                }
            }
            s
        }
        // Complex, Object (pickled - caught earlier via uses_pickled_array),
        // RawData: hex is always safe.
        _ => npy_hex(bytes),
    }
}

fn npy_value_to_string(dtype: &DType, bytes: &[u8]) -> String {
    match dtype {
        DType::Plain(ty) => npy_scalar_to_string(ty, bytes),
        DType::Array(n, inner) => {
            let Some(elem_size) = inner.num_bytes() else {
                return npy_hex(bytes);
            };
            (0..*n as usize)
                .filter_map(|i| bytes.get(i * elem_size..(i + 1) * elem_size))
                .map(|chunk| npy_value_to_string(inner, chunk))
                .collect::<Vec<_>>()
                .join(";")
        }
        DType::Record(_) => npy_hex(bytes), // a field nested inside a field - rare
    }
}

/// The declared numpy dtype, mapped to this tool's type labels - this is
/// `current_type`, i.e. what the format *says* it is (mirrors
/// `arrow_type_label` for Parquet/Arrow IPC). `profile_column` still
/// independently re-derives `ideal_type` from the stringified values
/// regardless of this label, same as every other format.
fn npy_type_label(dtype: &DType) -> String {
    match dtype {
        DType::Plain(ty) => match ty.type_char {
            TypeChar::Bool => "bool".to_string(),
            TypeChar::Int | TypeChar::Uint => "i64".to_string(),
            TypeChar::Float => "f64".to_string(),
            TypeChar::ByteStr | TypeChar::UnicodeStr => "String".to_string(),
            TypeChar::TimeDelta | TypeChar::DateTime => "Timestamp".to_string(),
            TypeChar::Complex => "Complex".to_string(),
            TypeChar::RawData => "Bytes".to_string(),
            TypeChar::Object => "Object".to_string(),
        },
        DType::Array(_, inner) => format!("Vec<{}>", npy_type_label(inner)),
        DType::Record(_) => "Struct".to_string(),
    }
}

/// One array element as a JSON leaf, typed by the dtype (an integer
/// stays an integer, a finite float a float, a bool a bool; anything
/// else - or a float that's NaN or infinite, which JSON can't hold - is
/// its text).
fn npy_leaf_to_json(dtype: &DType, bytes: &[u8]) -> JsonValue {
    let DType::Plain(ty) = dtype else {
        return JsonValue::String(npy_value_to_string(dtype, bytes));
    };
    let text = npy_scalar_to_string(ty, bytes);
    match ty.type_char {
        TypeChar::Bool => match text.as_str() {
            "true" => JsonValue::Bool(true),
            "false" => JsonValue::Bool(false),
            _ => JsonValue::String(text),
        },
        TypeChar::Int | TypeChar::Uint => text
            .parse::<i64>()
            .map(JsonValue::from)
            .or_else(|_| text.parse::<u64>().map(JsonValue::from))
            .unwrap_or(JsonValue::String(text)),
        TypeChar::Float => match text.parse::<f64>() {
            Ok(f) if f.is_finite() => JsonValue::from(f),
            _ => JsonValue::String(text),
        },
        _ => JsonValue::String(text),
    }
}

/// `bytes` (row-major, `dims` trailing axes) as nested JSON arrays.
fn npy_nested_c(dtype: &DType, dims: &[usize], bytes: &[u8], elem: usize) -> JsonValue {
    if dims.len() == 1 {
        return JsonValue::Array(
            (0..dims[0])
                .map(|j| npy_leaf_to_json(dtype, &bytes[j * elem..(j + 1) * elem]))
                .collect(),
        );
    }
    let chunk = dims[1..].iter().product::<usize>() * elem;
    JsonValue::Array(
        (0..dims[0])
            .map(|j| npy_nested_c(dtype, &dims[1..], &bytes[j * chunk..(j + 1) * chunk], elem))
            .collect(),
    )
}

/// The same for a column-major buffer: element `(i0, i1, ...)` lives at
/// `i0 + i1 * s1 + ...`, `strides` being the trailing axes' `s`.
fn npy_nested_f(
    dtype: &DType,
    dims: &[usize],
    strides: &[usize],
    base: usize,
    bytes: &[u8],
    elem: usize,
) -> JsonValue {
    if dims.len() == 1 {
        return JsonValue::Array(
            (0..dims[0])
                .map(|j| {
                    let at = (base + j * strides[0]) * elem;
                    npy_leaf_to_json(dtype, &bytes[at..at + elem])
                })
                .collect(),
        );
    }
    JsonValue::Array(
        (0..dims[0])
            .map(|j| {
                npy_nested_f(
                    dtype,
                    &dims[1..],
                    &strides[1..],
                    base + j * strides[0],
                    bytes,
                    elem,
                )
            })
            .collect(),
    )
}

/// Walks a plain array of 3 or more axes one slice of the first axis
/// at a time (`on_sample(index, nested values)`; return `false` to
/// stop). Row-major data streams a slice at a time; column-major data
/// scatters a slice across the whole file, so it's read whole first -
/// the same disclosed exception 2D Fortran order already has.
/// `nrows` bounds the slices read.
fn npy_nd_for_each_sample<R: std::io::Read>(
    dtype: &DType,
    shape: &[u64],
    order: Order,
    mut reader: R,
    nrows: Option<usize>,
    mut on_sample: impl FnMut(usize, JsonValue) -> Result<bool>,
) -> Result<()> {
    let elem = dtype
        .num_bytes()
        .context("this array's dtype has no fixed byte size")?;
    let n0 = usize::try_from(shape[0]).context("array length overflows usize")?;
    let dims: Vec<usize> = shape[1..]
        .iter()
        .map(|d| usize::try_from(*d).context("array axis overflows usize"))
        .collect::<Result<_>>()?;
    let per = dims
        .iter()
        .try_fold(1usize, |acc, d| acc.checked_mul(*d))
        .context("array size overflows usize")?;
    let limit = nrows.map_or(n0, |l| l.min(n0));
    if order == Order::C {
        let mut buf = vec![
            0u8;
            per.checked_mul(elem)
                .context("array size overflows usize")?
        ];
        for i in 0..limit {
            reader
                .read_exact(&mut buf)
                .with_context(|| format!("failed reading slice {i}"))?;
            if !on_sample(i, npy_nested_c(dtype, &dims, &buf, elem))? {
                break;
            }
        }
    } else {
        let total = n0
            .checked_mul(per)
            .and_then(|n| n.checked_mul(elem))
            .context("array size overflows usize")?;
        let mut buf = vec![0u8; total];
        reader
            .read_exact(&mut buf)
            .context("failed reading the array body")?;
        let mut strides = Vec::with_capacity(shape.len());
        let mut acc = 1usize;
        for d in std::iter::once(&n0).chain(dims.iter()) {
            strides.push(acc);
            acc = acc.saturating_mul(*d);
        }
        for i in 0..limit {
            let value = npy_nested_f(dtype, &dims, &strides[1..], i * strides[0], &buf, elem);
            if !on_sample(i, value)? {
                break;
            }
        }
    }
    Ok(())
}

fn npy_nd_record(index: usize, value: JsonValue) -> JsonValue {
    let mut record = json_support::Map::with_capacity(2);
    record.push_unique("index".to_string(), JsonValue::from(index as u64));
    record.push_unique("value".to_string(), value);
    JsonValue::Object(record)
}

/// The text `describe_npy_nd` gives the `value` column - also what
/// `npy_profiles_are_nd` recognizes one by.
const NPY_ND_MARKER: &str = "NumPy array of shape ";

/// A plain array of 3 or more axes as a table of `index` (position
/// along the first axis) and `value` (that slice, a pooled array of
/// the dtype's values) - one row per slice, like the samples of an
/// image set.
fn profile_npy_nd<R: std::io::Read>(
    dtype: &DType,
    shape: &[u64],
    order: Order,
    reader: R,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    npy_nd_for_each_sample(dtype, shape, order, reader, nrows, |i, value| {
        profiler.push(&npy_nd_record(i, value));
        Ok(true)
    })?;
    let mut columns = profiler.finish();
    let shape_text = format!(
        "({})",
        shape
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    for column in &mut columns {
        match column.name.as_str() {
            "index" => {
                column.description = format!("position along the first axis of {shape_text}");
            }
            "value" => {
                column.description = format!(
                    "{NPY_ND_MARKER}{shape_text}: one row per index along the first axis, \
                         the slice's values flattened in row-major order"
                );
            }
            _ => {}
        }
    }
    Ok(columns)
}

/// Whether `profiles` came from `profile_npy_nd`.
pub(crate) fn npy_profiles_are_nd(profiles: &[ColumnProfile]) -> bool {
    matches!(profiles, [index, value]
            if index.name == "index"
                && value.name == "value"
                && value.description.starts_with(NPY_ND_MARKER))
}

/// Reads one already-parsed `.npy` header plus its data stream (a
/// standalone file, or one array inside a `.npz` archive - the two
/// share this same core). A structured dtype gives one column per
/// field; a plain dtype gets positional `col_0..col_N` columns for a
/// 2D array, or a single `value` column for 1D.
fn columns_from_npy_reader<R: std::io::Read>(
    header: NpyHeader,
    mut reader: R,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let NpyHeader {
        dtype,
        shape,
        order,
    } = header;
    if dtype.uses_pickled_array() {
        bail!(
            "this array uses numpy's pickled 'object' dtype, which isn't a fixed byte layout \
                 this tool can read - re-save it with a concrete dtype"
        );
    }

    let fields: Vec<Field> = match &dtype {
        DType::Record(fields) => fields.clone(),
        other => vec![Field {
            name: "value".to_string(),
            dtype: other.clone(),
        }],
    };
    let is_record = matches!(dtype, DType::Record(_));

    // A plain (unnamed) dtype with a 2D shape gets one positional column per
    // trailing-axis element instead of a single "value" column - the closest
    // honest equivalent of a headerless CSV's columns. Anything with more
    // axes than that has no natural row/column reading, so it's a clear
    // error instead of silently flattening or guessing.
    // 3 or more axes have no positional-column reading, so each slice
    // along the first axis becomes one row: its index, and the slice
    // itself as a value.
    if !is_record && shape.len() >= 3 {
        return profile_npy_nd(&dtype, &shape, order, reader, nrows, n_samples);
    }
    let n_cols = if is_record {
        1
    } else {
        match shape.len() {
            0 | 1 => 1,
            _ => usize::try_from(shape[1]).context("array width overflows usize")?,
        }
    };
    let n_rows = usize::try_from(shape.first().copied().unwrap_or(1))
        .context("array length overflows usize")?;

    let field_sizes: Vec<usize> = fields
        .iter()
        .map(|f| {
            f.dtype
                .num_bytes()
                .with_context(|| format!("field '{}' has no fixed byte size", f.name))
        })
        .collect::<Result<_>>()?;

    let n_states = if is_record { fields.len() } else { n_cols };
    let mut columns: Vec<ColumnAccumulatorState> = (0..n_states)
        .map(|_| ColumnAccumulatorState::new())
        .collect();
    let rows_to_read = nrows.map_or(n_rows, |limit| limit.min(n_rows));

    if is_record {
        // A structured array's records are always laid out contiguously one
        // after another (there's no "order" concept for records), so this
        // can stream one record at a time.
        let record_size: usize = field_sizes.iter().sum();
        let mut buf = vec![0u8; record_size];
        for row in 0..rows_to_read {
            reader
                .read_exact(&mut buf)
                .with_context(|| format!("failed reading row {row}"))?;
            let mut offset = 0;
            for (col_idx, (field, size)) in fields.iter().zip(&field_sizes).enumerate() {
                let value = npy_value_to_string(&field.dtype, &buf[offset..offset + size]);
                columns[col_idx].push(value, n_samples);
                offset += size;
            }
        }
    } else if order == Order::C || n_cols <= 1 {
        // Row-major (or a 1D array, where "order" makes no real
        // difference - a single column is trivially contiguous
        // either way): rows are laid out one after another exactly
        // like the structured/record case above, so this streams one
        // row at a time too instead of reading the whole array body
        // into memory up front. --nrows genuinely bounds real I/O
        // here as well - once rows_to_read rows have been read,
        // nothing further is pulled from the file at all.
        let elem_size = field_sizes[0];
        let mut buf = vec![0u8; n_cols * elem_size];
        for row in 0..rows_to_read {
            reader
                .read_exact(&mut buf)
                .with_context(|| format!("failed reading row {row}"))?;
            for (col_idx, column) in columns.iter_mut().enumerate() {
                let start = col_idx * elem_size;
                let value = npy_value_to_string(&fields[0].dtype, &buf[start..start + elem_size]);
                column.push(value, n_samples);
            }
        }
    } else {
        // Fortran (column-major) order with more than one column: a
        // single row's elements are scattered stride-n_rows apart
        // through the whole file, not contiguous, and `reader` isn't
        // guaranteed to support seeking (a `.npz` entry is a
        // decompression stream, not a real file) - so this deliberately
        // stays a whole-buffer read rather than the row-at-a-time
        // streaming above, a disclosed scope boundary (see docs/history's
        // Streaming reads section) rather than an oversight. `--nrows`
        // still only trims the *kept* output here, not real I/O.
        let elem_size = field_sizes[0];
        let total_elems = n_rows * n_cols;
        let mut buf = vec![0u8; total_elems * elem_size];
        reader
            .read_exact(&mut buf)
            .with_context(|| format!("failed reading the array body ({total_elems} elements)"))?;
        for row in 0..rows_to_read {
            for (col_idx, column) in columns.iter_mut().enumerate() {
                let flat_index = col_idx * n_rows + row;
                let start = flat_index * elem_size;
                let value = npy_value_to_string(&fields[0].dtype, &buf[start..start + elem_size]);
                column.push(value, n_samples);
            }
        }
    }

    let names: Vec<String> = if is_record {
        fields.iter().map(|f| f.name.clone()).collect()
    } else if n_cols == 1 {
        vec!["value".to_string()]
    } else {
        (0..n_cols).map(|i| format!("col_{i}")).collect()
    };
    let current_types: Vec<String> = if is_record {
        fields.iter().map(|f| npy_type_label(&f.dtype)).collect()
    } else {
        vec![npy_type_label(&fields[0].dtype); n_cols]
    };

    Ok(names
        .into_iter()
        .zip(current_types)
        .zip(columns)
        .map(|((name, current_type), state)| {
            state.into_profile_with_declared_type(name, rows_to_read, current_type)
        })
        .collect())
}

pub(crate) fn columns_from_npy(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    use std::fs::File;
    use std::io::BufReader;

    let file = File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut reader = BufReader::new(file);
    let header = read_npy_header(&mut reader)
        .with_context(|| format!("failed to parse {path:?} as a .npy file"))?;
    columns_from_npy_reader(header, reader, nrows, n_samples)
}

/// The `.npy` row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass - mirrors `columns_from_npy_reader`'s own
/// three-way dispatch (structured/record dtype, row-major or 1D,
/// Fortran-order multi-column) exactly, folding each decoded row
/// straight into `sink.accept` instead of a per-column accumulator.
/// NumPy has no native missing-value concept at all (every element
/// is always present, see this format's own Architecture-section
/// entry), so every value is wrapped `Some(...)` - the same
/// convention CSV/fixed-width/the log formats already use, letting
/// `sql_literal_for_value`'s own text-based sentinel check do the
/// (rare, coincidental) work if a value's rendered text ever happens
/// to match one. The row-major/record branches match `columns_from_
/// npy_reader`'s own real-I/O-bounding `nrows` behavior (`rows_to_
/// read` caps how many rows are ever read from disk); the Fortran-
/// order branch matches its own disclosed exception instead (the
/// whole array body is read regardless of `nrows`, since a
/// `.npz`-entry reader can't seek to skip the unneeded trailing rows
/// of each column). `.npy` has no header row and no `--skip-rows`
/// concept, so `sink.has_header` must already be `false`.
pub(crate) fn stream_npy_rows_for_sql(
    path: &Path,
    nrows: Option<usize>,
    json: Option<(&[(String, bool)], bool)>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    use std::fs::File;
    use std::io::BufReader;

    let file = File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut reader = BufReader::new(file);
    let header = read_npy_header(&mut reader)
        .with_context(|| format!("failed to parse {path:?} as a .npy file"))?;
    stream_npy_reader_rows_for_sql(header, reader, nrows, json, sink)
}

fn stream_npy_reader_rows_for_sql<R: std::io::Read>(
    header: NpyHeader,
    mut reader: R,
    nrows: Option<usize>,
    json: Option<(&[(String, bool)], bool)>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let NpyHeader {
        dtype,
        shape,
        order,
    } = header;
    if dtype.uses_pickled_array() {
        bail!(
            "this array uses numpy's pickled 'object' dtype, which isn't a fixed byte layout \
                 this tool can read - re-save it with a concrete dtype"
        );
    }

    let fields: Vec<Field> = match &dtype {
        DType::Record(fields) => fields.clone(),
        other => vec![Field {
            name: "value".to_string(),
            dtype: other.clone(),
        }],
    };
    let is_record = matches!(dtype, DType::Record(_));

    if !is_record && shape.len() >= 3 {
        let (columns, records_mode) = json.context(
            "a 3+-dimensional array's rows come from its slices, which need its profile",
        )?;
        return npy_nd_for_each_sample(&dtype, &shape, order, reader, nrows, |i, value| {
            json_emit_row_for_sql(&npy_nd_record(i, value), columns, records_mode, sink)?;
            Ok(!sink.done)
        });
    }
    let n_cols = if is_record {
        1
    } else {
        match shape.len() {
            0 | 1 => 1,
            _ => usize::try_from(shape[1]).context("array width overflows usize")?,
        }
    };
    let n_rows = usize::try_from(shape.first().copied().unwrap_or(1))
        .context("array length overflows usize")?;

    let field_sizes: Vec<usize> = fields
        .iter()
        .map(|f| {
            f.dtype
                .num_bytes()
                .with_context(|| format!("field '{}' has no fixed byte size", f.name))
        })
        .collect::<Result<_>>()?;

    let rows_to_read = nrows.map_or(n_rows, |limit| limit.min(n_rows));

    if is_record {
        let record_size: usize = field_sizes.iter().sum();
        let mut buf = vec![0u8; record_size];
        for row in 0..rows_to_read {
            if sink.done {
                break;
            }
            reader
                .read_exact(&mut buf)
                .with_context(|| format!("failed reading row {row}"))?;
            let mut offset = 0;
            let mut values: Vec<Option<String>> = Vec::with_capacity(fields.len());
            for (field, size) in fields.iter().zip(&field_sizes) {
                values.push(Some(npy_value_to_string(
                    &field.dtype,
                    &buf[offset..offset + size],
                )));
                offset += size;
            }
            sink.accept(values)?;
        }
    } else if order == Order::C || n_cols <= 1 {
        let elem_size = field_sizes[0];
        let mut buf = vec![0u8; n_cols * elem_size];
        for row in 0..rows_to_read {
            if sink.done {
                break;
            }
            reader
                .read_exact(&mut buf)
                .with_context(|| format!("failed reading row {row}"))?;
            let values: Vec<Option<String>> = (0..n_cols)
                .map(|col_idx| {
                    let start = col_idx * elem_size;
                    Some(npy_value_to_string(
                        &fields[0].dtype,
                        &buf[start..start + elem_size],
                    ))
                })
                .collect();
            sink.accept(values)?;
        }
    } else {
        // Fortran (column-major) order with more than one column - see
        // `columns_from_npy_reader`'s own matching branch for why this
        // stays a disclosed whole-buffer read rather than streaming.
        let elem_size = field_sizes[0];
        let total_elems = n_rows * n_cols;
        let mut buf = vec![0u8; total_elems * elem_size];
        reader
            .read_exact(&mut buf)
            .with_context(|| format!("failed reading the array body ({total_elems} elements)"))?;
        for row in 0..rows_to_read {
            if sink.done {
                break;
            }
            let values: Vec<Option<String>> = (0..n_cols)
                .map(|col_idx| {
                    let flat_index = col_idx * n_rows + row;
                    let start = flat_index * elem_size;
                    Some(npy_value_to_string(
                        &fields[0].dtype,
                        &buf[start..start + elem_size],
                    ))
                })
                .collect();
            sink.accept(values)?;
        }
    }
    Ok(())
}

/// Numpy's own convention for which zip entries count as arrays inside
/// an `.npz` (mirrors `npyz::npz::array_name_from_file_name`): case-
/// sensitive `.npy` suffix, with an interior null byte (if any)
/// truncating the name first.
fn array_name_from_entry_name(entry_name: &str) -> Option<&str> {
    let name = match entry_name.find('\0') {
        Some(idx) => &entry_name[..idx],
        None => entry_name,
    };
    name.strip_suffix(".npy")
}

pub(crate) fn columns_from_npz(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let mut archive = zip_support::ZipArchive::open(path)
        .with_context(|| format!("failed to open {path:?} as a .npz archive"))?;
    let names: Vec<(String, String)> = archive
        .names()
        .filter_map(|entry_name| {
            array_name_from_entry_name(entry_name)
                .map(|array_name| (array_name.to_string(), entry_name.to_string()))
        })
        .collect();
    if names.is_empty() {
        bail!("no arrays found in {path:?}");
    }

    // Found via real-world testing (MNIST's own .npz - x_train/x_test are
    // genuine 3-D image arrays with no natural row/column reading, a real,
    // documented boundary, not a bug - but y_train/y_test in the *same
    // file* are perfectly ordinary 1-D label arrays): one array's shape or
    // dtype not being representable shouldn't cost every other array in
    // the same archive its own profile. Each array's read is caught
    // independently and disclosed on just that array's own "table" rather
    // than aborting the whole archive, the same principle already applied
    // to a single unconvertible nested column in Parquet/Arrow.
    let mut out = Vec::new();
    for (array_name, entry_name) in names {
        let read_result = archive
            .read_to_temp(&entry_name)
            .with_context(|| format!("failed reading array '{array_name}' from {path:?}"))
            .and_then(|mut tmp| {
                let header = read_npy_header(tmp.as_file_mut()).with_context(|| {
                    format!("failed to parse array '{array_name}' in {path:?} as .npy data")
                })?;
                columns_from_npy_reader(header, tmp.as_file_mut(), nrows, n_samples)
            });

        let profiles = match read_result {
            Ok(profiles) => profiles,
            Err(e) => vec![ColumnProfile {
                name: "value".to_string(),
                current_type: "unknown".to_string(),
                ideal_type: "String".to_string(),
                description: String::new(),
                missing_pct: 0.0,
                sample_values: Vec::new(),
                notes: format!("array '{array_name}' could not be profiled: {e}"),
                row_count: 0, // unreadable - no real row count is knowable
                numeric_stats: None,
                content: None,
                references: Vec::new(),
                value_sketch: None,
                temporal_format: None,
            }],
        };
        out.push((array_name, profiles));
    }
    Ok(out)
}

/// The `.npz` row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass, for one named array at a time - decompresses
/// the requested entry to a temp file exactly the way `columns_from_
/// npz` already does (`ZipArchive::read_to_temp` + `read_npy_header`),
/// then hands it straight to the *already-shipped* `stream_npy_
/// reader_rows_for_sql` - the identical `.npy`-array decode logic
/// `.npy` files themselves use, since a `.npz` entry's own content is
/// byte-for-byte an ordinary `.npy` stream once decompressed. No new
/// decode logic at all, only the archive/entry-resolution glue.
///
/// An array that can't be profiled at all (the same disclosed-
/// placeholder shape `columns_from_npz` already gives a genuinely
/// 3-D array like MNIST's own `x_train`/`x_test`) has no honest
/// literal to emit - re-attempting the read here and surfacing
/// whatever error it hits directly, rather than a guess, the same
/// "no data to emit" boundary SQLite's own `WITHOUT ROWID` check and
/// ORC's own nested-column check already established.
pub(crate) fn stream_npz_array_rows_for_sql(
    path: &Path,
    array_name: &str,
    nrows: Option<usize>,
    json: Option<(&[(String, bool)], bool)>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut archive = zip_support::ZipArchive::open(path)
        .with_context(|| format!("failed to open {path:?} as a .npz archive"))?;
    let entry_name = archive
        .names()
        .find_map(|entry_name| {
            (array_name_from_entry_name(entry_name) == Some(array_name))
                .then(|| entry_name.to_string())
        })
        .with_context(|| format!("array '{array_name}' not found in {path:?}"))?;

    let mut tmp = archive
        .read_to_temp(&entry_name)
        .with_context(|| format!("failed reading array '{array_name}' from {path:?}"))?;
    let header = read_npy_header(tmp.as_file_mut()).with_context(|| {
        format!("failed to parse array '{array_name}' in {path:?} as .npy data")
    })?;
    stream_npy_reader_rows_for_sql(header, tmp.as_file_mut(), nrows, json, sink)
}
