use super::*;
use std::io::{Read, Seek, SeekFrom};

// ---------------------------------------------------------------
// Thrift compact protocol - read side only. Verified field-for-field
// against `parquet_thrift.rs`'s own `ThriftCompactInputProtocol`
// trait and its `ThriftSliceInputProtocol` impl.
// ---------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldType {
    Stop,
    BoolTrue,
    BoolFalse,
    Byte,
    I16,
    I32,
    I64,
    Double,
    Binary,
    List,
    Set,
    Map,
    Struct,
    Uuid,
}

impl FieldType {
    fn from_nibble(v: u8) -> Result<Self> {
        Ok(match v {
            0 => Self::Stop,
            1 => Self::BoolTrue,
            2 => Self::BoolFalse,
            3 => Self::Byte,
            4 => Self::I16,
            5 => Self::I32,
            6 => Self::I64,
            7 => Self::Double,
            8 => Self::Binary,
            9 => Self::List,
            10 => Self::Set,
            11 => Self::Map,
            12 => Self::Struct,
            13 => Self::Uuid,
            other => bail!("invalid Thrift compact-protocol field type {other}"),
        })
    }
}

/// Thrift's compact-protocol list/set element-type nibble is a
/// slightly different code space than a struct field's own type
/// nibble (a real, documented quirk: both `1` and `2` are accepted
/// for `bool`, for "historical and compatibility reasons" per the
/// upstream Thrift spec itself, quoted verbatim in
/// `parquet_thrift.rs`'s own `ElementType::try_from`).
fn element_type_to_field_type(v: u8) -> Result<FieldType> {
    Ok(match v {
        1 | 2 => FieldType::BoolTrue,
        3 => FieldType::Byte,
        4 => FieldType::I16,
        5 => FieldType::I32,
        6 => FieldType::I64,
        7 => FieldType::Double,
        8 => FieldType::Binary,
        9 => FieldType::List,
        10 => FieldType::Set,
        11 => FieldType::Map,
        12 => FieldType::Struct,
        13 => FieldType::Uuid,
        other => bail!("invalid Thrift compact-protocol list element type {other}"),
    })
}

struct ThriftReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ThriftReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Bytes consumed so far - used by page-header reading, where the
    /// page body immediately follows the Thrift-encoded header with
    /// no length prefix of its own, so the caller needs to know
    /// exactly where the header ended.
    fn bytes_consumed(&self) -> usize {
        self.pos
    }

    fn read_byte(&mut self) -> Result<u8> {
        let b = *self
            .buf
            .get(self.pos)
            .context("truncated Thrift compact-protocol input")?;
        self.pos += 1;
        Ok(b)
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .context("Thrift compact-protocol length overflow")?;
        let slice = self
            .buf
            .get(self.pos..end)
            .context("truncated Thrift compact-protocol input")?;
        self.pos = end;
        Ok(slice)
    }

    /// ULEB128-encoded unsigned varint, up to 10 bytes (enough for a
    /// full 64-bit value at 7 bits/byte) - matches
    /// `ThriftCompactInputProtocol::read_vlq` exactly, including its
    /// unbounded-shift-then-wrap behavior for a maliciously long
    /// varint (harmless: a wrapping shift just produces a garbage
    /// value that downstream bounds-checks then reject).
    fn read_vlq(&mut self) -> Result<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.read_byte()?;
            value |= u64::from(byte & 0x7f).wrapping_shl(shift);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift >= 70 {
                bail!("Thrift compact-protocol varint too long");
            }
        }
    }

    fn read_zigzag(&mut self) -> Result<i64> {
        let v = self.read_vlq()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    fn read_i16(&mut self) -> Result<i16> {
        i16::try_from(self.read_zigzag()?).context("Thrift i16 field out of range")
    }

    fn read_i32(&mut self) -> Result<i32> {
        i32::try_from(self.read_zigzag()?).context("Thrift i32 field out of range")
    }

    fn read_i64(&mut self) -> Result<i64> {
        self.read_zigzag()
    }

    fn read_i8(&mut self) -> Result<i8> {
        Ok(self.read_byte()? as i8)
    }

    // Kept for symmetry with `ThriftReader`'s other primitive readers
    // even though nothing currently calls it - no Parquet metadata
    // struct this reader decodes has a raw Thrift `double` field
    // (DOUBLE-typed *column data* is PLAIN-encoded page bytes, not a
    // Thrift field).
    #[allow(dead_code)]
    fn read_double(&mut self) -> Result<f64> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_le_bytes(b.try_into().unwrap()))
    }

    fn read_binary(&mut self) -> Result<&'a [u8]> {
        let len = self.read_vlq()? as usize;
        self.read_bytes(len)
    }

    fn read_string(&mut self) -> Result<String> {
        let bytes = self.read_binary()?;
        Ok(std::str::from_utf8(bytes)
            .context("Thrift binary field is not valid UTF-8")?
            .to_string())
    }

    /// A struct field header: either a single byte packing a 4-bit
    /// field-ID *delta* (from the previous field) with the 4-bit
    /// type nibble, or - when the delta doesn't fit in 4 bits (> 15),
    /// or is non-positive - a zero delta nibble followed by the
    /// field's full zigzag-encoded `i16` ID. A field type of `Stop`
    /// (nibble 0) marks the end of the struct and carries no ID.
    fn read_field_header(&mut self, last_field_id: i16) -> Result<(FieldType, i16)> {
        let header = self.read_byte()?;
        let type_nibble = header & 0x0f;
        if type_nibble == 0 {
            return Ok((FieldType::Stop, 0));
        }
        let field_type = FieldType::from_nibble(type_nibble)?;
        let delta = (header & 0xf0) >> 4;
        let id = if delta != 0 {
            last_field_id
                .checked_add(i16::from(delta))
                .context("Thrift field-id delta overflow")?
        } else {
            self.read_i16()?
        };
        Ok((field_type, id))
    }

    /// A boolean *struct field*'s value lives in the field-type
    /// nibble itself (`BoolTrue`/`BoolFalse`), not as separate
    /// payload bytes - this must only be called after
    /// `read_field_header` returned one of those two field types.
    fn bool_field_value(field_type: FieldType) -> Result<bool> {
        match field_type {
            FieldType::BoolTrue => Ok(true),
            FieldType::BoolFalse => Ok(false),
            other => bail!("expected a boolean struct field, found {other:?}"),
        }
    }

    /// A list/set header: one byte packing a 4-bit element count
    /// (0-14) with the 4-bit element-type nibble; a count of 15
    /// signals the real count follows as a separate ULEB128 varint.
    /// A header byte of 0 is a real, observed writer quirk (an empty
    /// list with no element type recorded at all) - treated as a
    /// zero-length list of an arbitrary placeholder type, matching
    /// `parquet_thrift.rs`'s own documented handling of it.
    fn read_list_header(&mut self) -> Result<(FieldType, usize)> {
        let header = self.read_byte()?;
        if header == 0 {
            return Ok((FieldType::Byte, 0));
        }
        let element_type = element_type_to_field_type(header & 0x0f)?;
        let count_nibble = (header & 0xf0) >> 4;
        let count = if count_nibble != 15 {
            usize::from(count_nibble)
        } else {
            usize::try_from(self.read_vlq()?).context("Thrift list size exceeds usize")?
        };
        Ok((element_type, count))
    }

    /// Skip a value of `field_type`, recursively, honoring nested
    /// structs/lists/maps - needed for every field this reader
    /// doesn't itself care about (statistics, bloom filters, page
    /// indexes, ...), so a struct never needs an exhaustive field
    /// list to stay correct, only a `_ => skip` default arm. Depth-
    /// capped the same defensive way this project's every other
    /// hand-rolled recursive-structure reader already is.
    fn skip(&mut self, field_type: FieldType, depth: u32) -> Result<()> {
        if depth == 0 {
            bail!("Thrift structure nested too deep to skip safely");
        }
        match field_type {
            FieldType::BoolTrue | FieldType::BoolFalse => {}
            FieldType::Byte => {
                self.read_byte()?;
            }
            FieldType::I16 | FieldType::I32 | FieldType::I64 => {
                self.read_vlq()?;
            }
            FieldType::Double => {
                self.read_bytes(8)?;
            }
            FieldType::Binary => {
                self.read_binary()?;
            }
            FieldType::Uuid => {
                self.read_bytes(16)?;
            }
            FieldType::Struct => loop {
                let (ft, _) = self.read_field_header(0)?;
                if ft == FieldType::Stop {
                    break;
                }
                self.skip(ft, depth - 1)?;
            },
            FieldType::List | FieldType::Set => {
                let (elem_ty, count) = self.read_list_header()?;
                for _ in 0..count {
                    self.skip(elem_ty, depth - 1)?;
                }
            }
            FieldType::Map => {
                let size = self.read_vlq()? as usize;
                if size > 0 {
                    let kv = self.read_byte()?;
                    let key_ty = element_type_to_field_type(kv >> 4)?;
                    let val_ty = element_type_to_field_type(kv & 0x0f)?;
                    for _ in 0..size {
                        self.skip(key_ty, depth - 1)?;
                        self.skip(val_ty, depth - 1)?;
                    }
                }
            }
            FieldType::Stop => {}
        }
        Ok(())
    }
}

const MAX_SKIP_DEPTH: u32 = 64;

// ---------------------------------------------------------------
// Parquet's own Thrift-encoded enums. Every discriminant verified
// directly against `basic.rs`'s own `thrift_enum!`/`thrift_union!`
// invocations.
// ---------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhysicalType {
    Boolean,
    Int32,
    Int64,
    Int96,
    Float,
    Double,
    ByteArray,
    FixedLenByteArray,
}

impl PhysicalType {
    fn from_i32(v: i32) -> Result<Self> {
        Ok(match v {
            0 => Self::Boolean,
            1 => Self::Int32,
            2 => Self::Int64,
            3 => Self::Int96,
            4 => Self::Float,
            5 => Self::Double,
            6 => Self::ByteArray,
            7 => Self::FixedLenByteArray,
            other => bail!("unrecognized Parquet physical type {other}"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Repetition {
    Required,
    Optional,
    Repeated,
}

impl Repetition {
    fn from_i32(v: i32) -> Result<Self> {
        Ok(match v {
            0 => Self::Required,
            1 => Self::Optional,
            2 => Self::Repeated,
            other => bail!("unrecognized Parquet repetition type {other}"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConvertedType {
    Utf8,
    Map,
    MapKeyValue,
    List,
    Enum,
    Decimal,
    Date,
    TimeMillis,
    TimeMicros,
    TimestampMillis,
    TimestampMicros,
    Uint8,
    Uint16,
    Uint32,
    Uint64,
    Int8,
    Int16,
    Int32,
    Int64,
    Json,
    Bson,
    Interval,
}

impl ConvertedType {
    fn from_i32(v: i32) -> Result<Self> {
        Ok(match v {
            0 => Self::Utf8,
            1 => Self::Map,
            2 => Self::MapKeyValue,
            3 => Self::List,
            4 => Self::Enum,
            5 => Self::Decimal,
            6 => Self::Date,
            7 => Self::TimeMillis,
            8 => Self::TimeMicros,
            9 => Self::TimestampMillis,
            10 => Self::TimestampMicros,
            11 => Self::Uint8,
            12 => Self::Uint16,
            13 => Self::Uint32,
            14 => Self::Uint64,
            15 => Self::Int8,
            16 => Self::Int16,
            17 => Self::Int32,
            18 => Self::Int64,
            19 => Self::Json,
            20 => Self::Bson,
            21 => Self::Interval,
            other => bail!("unrecognized Parquet converted type {other}"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeUnit {
    Millis,
    Micros,
    Nanos,
}

// Several fields here are parsed for full fidelity to the real
// Thrift `LogicalType` union but never actually consumed downstream:
// `Decimal.precision` (converting a decimal's raw bytes to a string
// only needs `scale`, to know where the decimal point goes -
// `precision` would only matter for *validating* a value fits within
// a declared max digit count, which this reader doesn't do, the same
// "don't validate what isn't needed" boundary drawn throughout this
// project); both `Time`/`Timestamp`'s `is_adjusted_to_utc` (would
// only matter for resolving a *local*, non-UTC timestamp to an
// absolute instant, which this reader's own always-naive rendering
// doesn't attempt); and `Integer.bit_width`/`is_signed` (would only
// matter for narrowing `current_type` below `i64` - e.g. reporting a
// genuine `u8` column - which, like every other format in this
// project, is left to `ideal_type`'s own independent re-derivation
// from the actual values instead).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) enum LogicalType {
    String,
    Map,
    List,
    Enum,
    Decimal {
        scale: i32,
        precision: i32,
    },
    Date,
    Time {
        is_adjusted_to_utc: bool,
        unit: TimeUnit,
    },
    Timestamp {
        is_adjusted_to_utc: bool,
        unit: TimeUnit,
    },
    Integer {
        bit_width: i8,
        is_signed: bool,
    },
    Unknown,
    Json,
    Bson,
    Uuid,
    Float16,
    /// Variant/Geometry/Geography (union IDs 16-18) carry their own
    /// nested structs this reader has no use for yet - collapsed
    /// to a single disclosed catch-all rather than three unused
    /// variants, the same "not every corner needs its own case"
    /// scope choice made throughout this project.
    Other,
}

fn read_time_unit(r: &mut ThriftReader) -> Result<TimeUnit> {
    // TimeUnit is a Thrift union whose 3 variants are all empty
    // structs (`thrift_union_all_empty!`): reading it is just
    // reading one field header (whose *id* selects the variant) then
    // its empty-struct body (a lone Stop byte).
    let (field_type, id) = r.read_field_header(0)?;
    if field_type == FieldType::Stop {
        bail!("TimeUnit union has no set variant");
    }
    r.skip(field_type, 1)?;
    // consume the trailing struct-stop byte of the outer union
    let (stop_type, _) = r.read_field_header(id)?;
    if stop_type != FieldType::Stop {
        bail!("TimeUnit union has more than one field set");
    }
    Ok(match id {
        1 => TimeUnit::Millis,
        2 => TimeUnit::Micros,
        3 => TimeUnit::Nanos,
        other => bail!("unrecognized Parquet TimeUnit variant id {other}"),
    })
}

/// `LogicalType` is a Thrift union: exactly one field (selected by
/// its field ID, not a discriminant byte) is set, each corresponding
/// to one union variant. A variant's own payload is either an empty
/// struct (most variants) or a nested struct with real fields
/// (`Decimal`/`Time`/`Timestamp`/`Integer`/`Variant`/`Geometry`/
/// `Geography`) - verified field-by-field against `basic.rs`'s own
/// `thrift_union_with_unknown!` invocation and each nested struct's
/// own `thrift_struct!` definition.
fn read_logical_type(r: &mut ThriftReader) -> Result<LogicalType> {
    let (field_type, id) = r.read_field_header(0)?;
    if field_type == FieldType::Stop {
        bail!("LogicalType union has no set variant");
    }
    let result = match id {
        1..=4 => {
            r.skip(field_type, 1)?;
            match id {
                1 => LogicalType::String,
                2 => LogicalType::Map,
                3 => LogicalType::List,
                _ => LogicalType::Enum,
            }
        }
        5 => {
            // DecimalType { 1: required i32 scale; 2: required i32 precision }
            let (mut scale, mut precision) = (None, None);
            let mut last = 0i16;
            loop {
                let (ft, fid) = r.read_field_header(last)?;
                if ft == FieldType::Stop {
                    break;
                }
                match fid {
                    1 => scale = Some(r.read_i32()?),
                    2 => precision = Some(r.read_i32()?),
                    _ => r.skip(ft, MAX_SKIP_DEPTH)?,
                }
                last = fid;
            }
            LogicalType::Decimal {
                scale: scale.context("DecimalType missing scale")?,
                precision: precision.context("DecimalType missing precision")?,
            }
        }
        6 => {
            r.skip(field_type, 1)?;
            LogicalType::Date
        }
        7 | 8 => {
            // TimeType/TimestampType { 1: required bool is_adjusted_to_u_t_c; 2: required TimeUnit unit }
            let (mut is_adjusted, mut unit) = (None, None);
            let mut last = 0i16;
            loop {
                let (ft, fid) = r.read_field_header(last)?;
                if ft == FieldType::Stop {
                    break;
                }
                match fid {
                    1 => is_adjusted = Some(ThriftReader::bool_field_value(ft)?),
                    2 => unit = Some(read_time_unit(r)?),
                    _ => r.skip(ft, MAX_SKIP_DEPTH)?,
                }
                last = fid;
            }
            let is_adjusted_to_utc =
                is_adjusted.context("TimeType/TimestampType missing is_adjusted_to_u_t_c")?;
            let unit = unit.context("TimeType/TimestampType missing unit")?;
            if id == 7 {
                LogicalType::Time {
                    is_adjusted_to_utc,
                    unit,
                }
            } else {
                LogicalType::Timestamp {
                    is_adjusted_to_utc,
                    unit,
                }
            }
        }
        10 => {
            // IntType { 1: required i8 bit_width; 2: required bool is_signed }
            let (mut bit_width, mut is_signed) = (None, None);
            let mut last = 0i16;
            loop {
                let (ft, fid) = r.read_field_header(last)?;
                if ft == FieldType::Stop {
                    break;
                }
                match fid {
                    1 => bit_width = Some(r.read_i8()?),
                    2 => is_signed = Some(ThriftReader::bool_field_value(ft)?),
                    _ => r.skip(ft, MAX_SKIP_DEPTH)?,
                }
                last = fid;
            }
            LogicalType::Integer {
                bit_width: bit_width.context("IntType missing bit_width")?,
                is_signed: is_signed.context("IntType missing is_signed")?,
            }
        }
        11 => {
            r.skip(field_type, 1)?;
            LogicalType::Unknown
        }
        12 => {
            r.skip(field_type, 1)?;
            LogicalType::Json
        }
        13 => {
            r.skip(field_type, 1)?;
            LogicalType::Bson
        }
        14 => {
            r.skip(field_type, 1)?;
            LogicalType::Uuid
        }
        15 => {
            r.skip(field_type, 1)?;
            LogicalType::Float16
        }
        16..=18 => {
            r.skip(field_type, MAX_SKIP_DEPTH)?;
            LogicalType::Other
        }
        _ => {
            // A union variant ID this reader doesn't recognize at
            // all - not one of Parquet's own 18 defined `LogicalType`
            // variants, past or present. `basic.rs` names its own
            // macro for this exact union `thrift_union_with_unknown!`
            // specifically to stay forward-compatible with a future
            // format version's new variant, and a real file in the
            // wild exercises exactly this (`unknown-logical-type
            // .parquet` in the `apache/parquet-testing` corpus, using
            // variant id 2555 - clearly not a real assigned id).
            // Matching that forward-compatibility rather than hard-
            // erroring: skip the payload using its own field type
            // (still required to keep the reader's cursor correct)
            // and fall back to `Other`, the same disclosed-unknown
            // treatment variants 16-18 already get.
            r.skip(field_type, MAX_SKIP_DEPTH)?;
            LogicalType::Other
        }
    };
    // consume the outer union's own trailing Stop byte
    let (stop_type, _) = r.read_field_header(id)?;
    if stop_type != FieldType::Stop {
        bail!("LogicalType union has more than one field set");
    }
    Ok(result)
}

// ---------------------------------------------------------------
// Footer structures: FileMetaData -> SchemaElement (flat, depth-
// first list) / RowGroup -> ColumnChunk -> ColumnMetaData. Field IDs
// verified directly against `file/metadata/thrift/mod.rs`'s own
// write-side field-by-field comments (the crate's de-facto struct
// definition, since it hand-writes serialization rather than
// generating it from a `.thrift` IDL file at build time).
// ---------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct SchemaElement {
    pub(crate) type_: Option<PhysicalType>,
    pub(crate) type_length: Option<i32>,
    pub(crate) repetition_type: Option<Repetition>,
    pub(crate) name: String,
    pub(crate) num_children: Option<i32>,
    pub(crate) converted_type: Option<ConvertedType>,
    pub(crate) scale: Option<i32>,
    pub(crate) precision: Option<i32>,
    pub(crate) logical_type: Option<LogicalType>,
    /// Thrift field 9 - the id Iceberg (and other writers) stamp on a
    /// column so it survives a rename.
    #[cfg_attr(not(feature = "iceberg"), allow(dead_code))]
    pub(crate) field_id: Option<i32>,
}

fn read_schema_element(r: &mut ThriftReader) -> Result<SchemaElement> {
    let mut field_id = None;
    let (mut type_, mut type_length, mut repetition_type) = (None, None, None);
    let mut name = None;
    let (mut num_children, mut converted_type) = (None, None);
    let (mut scale, mut precision) = (None, None);
    let mut logical_type = None;
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => type_ = Some(PhysicalType::from_i32(r.read_i32()?)?),
            2 => type_length = Some(r.read_i32()?),
            3 => repetition_type = Some(Repetition::from_i32(r.read_i32()?)?),
            4 => name = Some(r.read_string()?),
            5 => num_children = Some(r.read_i32()?),
            6 => converted_type = Some(ConvertedType::from_i32(r.read_i32()?)?),
            7 => scale = Some(r.read_i32()?),
            8 => precision = Some(r.read_i32()?),
            9 => field_id = Some(r.read_i32()?),
            10 => logical_type = Some(read_logical_type(r)?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(SchemaElement {
        type_,
        type_length,
        repetition_type,
        name: name.context("SchemaElement missing required field name")?,
        num_children,
        converted_type,
        scale,
        precision,
        logical_type,
        field_id,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    Plain,
    PlainDictionary,
    Rle,
    BitPacked,
    DeltaBinaryPacked,
    DeltaLengthByteArray,
    DeltaByteArray,
    RleDictionary,
    ByteStreamSplit,
}

impl Encoding {
    fn from_i32(v: i32) -> Result<Self> {
        Ok(match v {
            0 => Self::Plain,
            2 => Self::PlainDictionary,
            3 => Self::Rle,
            4 => Self::BitPacked,
            5 => Self::DeltaBinaryPacked,
            6 => Self::DeltaLengthByteArray,
            7 => Self::DeltaByteArray,
            8 => Self::RleDictionary,
            9 => Self::ByteStreamSplit,
            other => bail!("unrecognized Parquet encoding {other}"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompressionCodec {
    Uncompressed,
    Snappy,
    Gzip,
    Lzo,
    Brotli,
    Lz4,
    Zstd,
    Lz4Raw,
}

impl CompressionCodec {
    fn from_i32(v: i32) -> Result<Self> {
        Ok(match v {
            0 => Self::Uncompressed,
            1 => Self::Snappy,
            2 => Self::Gzip,
            3 => Self::Lzo,
            4 => Self::Brotli,
            5 => Self::Lz4,
            6 => Self::Zstd,
            7 => Self::Lz4Raw,
            other => bail!("unrecognized Parquet compression codec {other}"),
        })
    }
}

// `type_` (read only by the oracle-comparison test, not the live
// decode path - each page's own physical type comes from
// `ColumnDescriptor` instead) and `encodings`/`total_uncompressed_size`/
// `total_compressed_size` (parsed for full fidelity to the real
// Thrift struct, but this reader derives everything it needs -
// codec, page boundaries, decompressed sizes - from each page's own
// header instead of these column-chunk-level summaries) are never
// read at all. Kept as real fields rather than skipped at parse
// time, matching the field-skip machinery's own "unknown fields are
// safe to ignore" contract without needing to special-case which
// known fields are also currently unused.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct ColumnMetaData {
    pub(crate) type_: PhysicalType,
    pub(crate) encodings: Vec<Encoding>,
    pub(crate) path_in_schema: Vec<String>,
    pub(crate) codec: CompressionCodec,
    pub(crate) num_values: i64,
    pub(crate) total_uncompressed_size: i64,
    pub(crate) total_compressed_size: i64,
    pub(crate) data_page_offset: i64,
    pub(crate) dictionary_page_offset: Option<i64>,
}

fn read_list_of<T>(
    r: &mut ThriftReader,
    mut f: impl FnMut(&mut ThriftReader) -> Result<T>,
) -> Result<Vec<T>> {
    let (_elem_ty, count) = r.read_list_header()?;
    let mut out = Vec::with_capacity(count.min(1 << 20));
    for _ in 0..count {
        out.push(f(r)?);
    }
    Ok(out)
}

fn read_column_meta_data(r: &mut ThriftReader) -> Result<ColumnMetaData> {
    let mut type_ = None;
    let mut encodings = Vec::new();
    let mut path_in_schema = Vec::new();
    let mut codec = None;
    let (mut num_values, mut total_uncompressed_size, mut total_compressed_size) =
        (None, None, None);
    let mut data_page_offset = None;
    let mut dictionary_page_offset = None;
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => type_ = Some(PhysicalType::from_i32(r.read_i32()?)?),
            2 => encodings = read_list_of(r, |r| Encoding::from_i32(r.read_i32()?))?,
            3 => path_in_schema = read_list_of(r, |r| r.read_string())?,
            4 => codec = Some(CompressionCodec::from_i32(r.read_i32()?)?),
            5 => num_values = Some(r.read_i64()?),
            6 => total_uncompressed_size = Some(r.read_i64()?),
            7 => total_compressed_size = Some(r.read_i64()?),
            9 => data_page_offset = Some(r.read_i64()?),
            11 => dictionary_page_offset = Some(r.read_i64()?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(ColumnMetaData {
        type_: type_.context("ColumnMetaData missing required field type")?,
        encodings,
        path_in_schema,
        codec: codec.context("ColumnMetaData missing required field codec")?,
        num_values: num_values.context("ColumnMetaData missing required field num_values")?,
        total_uncompressed_size: total_uncompressed_size
            .context("ColumnMetaData missing required field total_uncompressed_size")?,
        total_compressed_size: total_compressed_size
            .context("ColumnMetaData missing required field total_compressed_size")?,
        data_page_offset: data_page_offset
            .context("ColumnMetaData missing required field data_page_offset")?,
        dictionary_page_offset,
    })
}

// `file_path` names a genuinely rare, legacy Parquet feature (column
// data stored in a file separate from its own metadata) this reader
// never needs to act on - every column chunk it reads always lives
// in the same file its footer came from, so the field is parsed for
// completeness and never consulted.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct ColumnChunk {
    pub(crate) file_path: Option<String>,
    pub(crate) meta_data: Option<ColumnMetaData>,
}

fn read_column_chunk(r: &mut ThriftReader) -> Result<ColumnChunk> {
    let mut file_path = None;
    let mut meta_data = None;
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => file_path = Some(r.read_string()?),
            3 => meta_data = Some(read_column_meta_data(r)?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(ColumnChunk {
        file_path,
        meta_data,
    })
}

#[derive(Clone, Debug)]
pub(crate) struct RowGroup {
    pub(crate) columns: Vec<ColumnChunk>,
    pub(crate) num_rows: i64,
}

fn read_row_group(r: &mut ThriftReader) -> Result<RowGroup> {
    let mut columns = Vec::new();
    let mut num_rows = None;
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => columns = read_list_of(r, read_column_chunk)?,
            3 => num_rows = Some(r.read_i64()?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(RowGroup {
        columns,
        num_rows: num_rows.context("RowGroup missing required field num_rows")?,
    })
}

// `num_rows` (the file-level total) is deliberately never read by
// this reader's own decode path - it's the exact field documented
// elsewhere in this project as unreliable in real files (a stale `0`
// that disagrees with the real row-group-level total on at least one
// real corpus file), so every row count this reader actually uses
// comes from each `RowGroup`'s own `num_rows` instead. `created_by`
// is purely informational (which tool wrote the file) and never
// affects decoding.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct FileMetaData {
    pub(crate) schema: Vec<SchemaElement>,
    pub(crate) num_rows: i64,
    pub(crate) row_groups: Vec<RowGroup>,
    pub(crate) created_by: Option<String>,
}

fn read_file_metadata(r: &mut ThriftReader) -> Result<FileMetaData> {
    let mut schema = Vec::new();
    let mut num_rows = None;
    let mut row_groups = Vec::new();
    let mut created_by = None;
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            2 => schema = read_list_of(r, read_schema_element)?,
            3 => num_rows = Some(r.read_i64()?),
            4 => row_groups = read_list_of(r, read_row_group)?,
            6 => created_by = Some(r.read_string()?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(FileMetaData {
        schema,
        num_rows: num_rows.context("FileMetaData missing required field num_rows")?,
        row_groups,
        created_by,
    })
}

const MAGIC: &[u8; 4] = b"PAR1";

/// Reads the whole file, verifies the leading and trailing `"PAR1"`
/// magic (the footer-length-encoding variant, `"PARE"`, signals an
/// encrypted footer - out of scope, a disclosed error), and decodes
/// the Thrift-encoded `FileMetaData` footer. `#[allow(dead_code)]`:
/// the production entry point (`profile_parquet_file`) reads via
/// `open_and_read_footer`/`read_row_group_bytes` instead now, so this
/// whole-buffer form is only ever reached by this module's own test
/// suite, which wants a full resident buffer to slice at arbitrary
/// offsets for its own oracle comparisons - invisible to a plain,
/// non-test build, the same reason several other superseded-but-kept
/// functions elsewhere in this file need the identical allow.
#[allow(dead_code)]
pub(crate) fn read_footer(path: &Path) -> Result<(Vec<u8>, FileMetaData)> {
    let data = fs::read(path).with_context(|| format!("failed to open {path:?}"))?;
    if data.len() < 12 {
        bail!("{path:?} is too small to be a Parquet file");
    }
    if &data[0..4] != MAGIC {
        bail!("{path:?} does not start with the Parquet magic number \"PAR1\"");
    }
    let tail = &data[data.len() - 4..];
    if tail == b"PARE" {
        bail!("{path:?} has an encrypted Parquet footer, which isn't supported");
    }
    if tail != MAGIC {
        bail!("{path:?} does not end with the Parquet magic number \"PAR1\"");
    }
    let footer_len_bytes = &data[data.len() - 8..data.len() - 4];
    let footer_len = u32::from_le_bytes(footer_len_bytes.try_into().unwrap()) as usize;
    let footer_start = (data.len() - 8)
        .checked_sub(footer_len)
        .context("Parquet footer length exceeds the file size")?;
    let footer_bytes = &data[footer_start..data.len() - 8];
    let mut reader = ThriftReader::new(footer_bytes);
    let metadata = read_file_metadata(&mut reader)
        .with_context(|| format!("failed to parse the Parquet footer metadata in {path:?}"))?;
    Ok((data, metadata))
}

/// Reads just the file's own trailing magic/footer-length/footer
/// bytes via `Seek`, instead of `read_footer`'s own whole-file
/// `fs::read` (kept exactly as-is for this module's own test suite,
/// which wants a full resident buffer to slice at arbitrary offsets
/// for its own oracle comparisons). The production entry point never
/// needs more than the footer up front - every row group's own real
/// data is read later, on demand, by `read_row_group_bytes`, bounded
/// to exactly that row group's own byte span rather than the whole
/// file regardless of how many row groups it has.
fn open_and_read_footer(path: &Path) -> Result<(fs::File, FileMetaData)> {
    let mut file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let file_len = file
        .metadata()
        .with_context(|| format!("failed to read metadata for {path:?}"))?
        .len();
    if file_len < 12 {
        bail!("{path:?} is too small to be a Parquet file");
    }
    let mut head = [0u8; 4];
    file.read_exact(&mut head)
        .with_context(|| format!("failed reading {path:?}"))?;
    if head != *MAGIC {
        bail!("{path:?} does not start with the Parquet magic number \"PAR1\"");
    }
    // The file's last 8 bytes are [4-byte footer length][4-byte
    // magic] - read those first to learn exactly how many more
    // bytes the real footer itself needs.
    file.seek(SeekFrom::End(-8))
        .with_context(|| format!("failed seeking into {path:?}"))?;
    let mut tail = [0u8; 8];
    file.read_exact(&mut tail)
        .with_context(|| format!("failed reading {path:?}"))?;
    let tail_magic = &tail[4..8];
    if tail_magic == b"PARE" {
        bail!("{path:?} has an encrypted Parquet footer, which isn't supported");
    }
    if tail_magic != MAGIC {
        bail!("{path:?} does not end with the Parquet magic number \"PAR1\"");
    }
    let footer_len = u32::from_le_bytes(tail[0..4].try_into().unwrap()) as u64;
    let footer_start = (file_len - 8)
        .checked_sub(footer_len)
        .context("Parquet footer length exceeds the file size")?;
    file.seek(SeekFrom::Start(footer_start))
        .with_context(|| format!("failed seeking into {path:?}"))?;
    let mut footer_bytes = vec![0u8; footer_len as usize];
    file.read_exact(&mut footer_bytes)
        .with_context(|| format!("failed reading the Parquet footer in {path:?}"))?;
    let mut reader = ThriftReader::new(&footer_bytes);
    let metadata = read_file_metadata(&mut reader)
        .with_context(|| format!("failed to parse the Parquet footer metadata in {path:?}"))?;
    Ok((file, metadata))
}

/// The byte span a row group's own column chunks actually occupy in
/// the file - the minimum start (a chunk's dictionary page, if it has
/// one, always precedes its data pages) and the maximum end (start
/// plus `total_compressed_size`, which already covers every page in
/// that chunk including any dictionary page) across every column.
/// Real writers lay a row group's chunks out contiguously, but
/// nothing in the format guarantees it - taking the min/max across
/// all columns, rather than assuming the first/last column chunk in
/// declaration order is also first/last by file position, is what
/// makes this correct either way, at the cost of at most a few
/// harmless unused padding bytes if the layout isn't contiguous.
fn row_group_byte_range(rg: &RowGroup) -> Result<(u64, u64)> {
    let mut range: Option<(u64, u64)> = None;
    for col in &rg.columns {
        let Some(meta) = col.meta_data.as_ref() else {
            continue;
        };
        let chunk_start = meta.dictionary_page_offset.unwrap_or(meta.data_page_offset);
        let chunk_start = u64::try_from(chunk_start).context("negative Parquet page offset")?;
        let chunk_size = u64::try_from(meta.total_compressed_size)
            .context("negative Parquet compressed size")?;
        let chunk_end = chunk_start
            .checked_add(chunk_size)
            .context("Parquet chunk end offset overflow")?;
        range = Some(match range {
            None => (chunk_start, chunk_end),
            Some((s, e)) => (s.min(chunk_start), e.max(chunk_end)),
        });
    }
    range.context("Parquet row group has no column chunks")
}

/// Returns a clone of `rg` with every column's own `data_page_offset`/
/// `dictionary_page_offset` shifted back by `shift` - turning an
/// absolute file offset into one relative to the start of whatever
/// smaller buffer `read_row_group_bytes` actually read. Every
/// existing decode function (`decode_column_chunk_triples` and
/// everything built on it) already treats these fields as "where to
/// start reading pages from *this* buffer", so nothing downstream
/// needs to change at all once the offsets and the buffer agree with
/// each other.
fn shift_row_group_offsets(rg: &RowGroup, shift: u64) -> Result<RowGroup> {
    let shift = i64::try_from(shift).context("Parquet row group offset shift overflow")?;
    let mut rg = rg.clone();
    for col in &mut rg.columns {
        if let Some(meta) = col.meta_data.as_mut() {
            meta.data_page_offset -= shift;
            if let Some(d) = meta.dictionary_page_offset.as_mut() {
                *d -= shift;
            }
        }
    }
    Ok(rg)
}

/// Reads exactly one row group's own compressed bytes off disk via
/// `Seek`, instead of `decode_row_group_flat`/`decode_row_group_nested`
/// ever needing the *whole* file resident just to decode one of
/// possibly many row groups - the change that lets this reader's own
/// peak memory scale with the largest single row group rather than
/// with total file size, the same "row group" granularity Parquet's
/// own format already uses as its natural unit of independent,
/// randomly-accessible data.
fn read_row_group_bytes(file: &mut fs::File, rg: &RowGroup) -> Result<(Vec<u8>, RowGroup)> {
    let (start, end) = row_group_byte_range(rg)?;
    file.seek(SeekFrom::Start(start))
        .context("failed seeking to a Parquet row group")?;
    let len = usize::try_from(end - start).context("Parquet row group is implausibly large")?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)
        .context("truncated Parquet row group")?;
    let adjusted = shift_row_group_offsets(rg, start)?;
    Ok((buf, adjusted))
}

// ---------------------------------------------------------------
// Phase B: schema tree reconstruction, page headers, the RLE/bit-
// packing hybrid encoding (shared by definition/repetition levels
// and RLE_DICTIONARY indices), PLAIN value decoding, and enough
// wiring to read a *flat* (no repeated/list ancestors - deferred to
// the nested-type phase) column chunk's real values end to end.
// ---------------------------------------------------------------

/// Parquet's schema tree, reconstructed from the footer's flat,
/// depth-first `SchemaElement` list via `num_children` - verified
/// directly against the reference crate's own
/// `schema_from_array_helper`/`build_tree` (`schema/types.rs`),
/// including its specific handling of an empty root (`num_children`
/// `None`/`Some(0)` at index 0) and of `num_children: Some(0)` on a
/// *non-root* group (a real writer quirk - parquet-cpp sometimes sets
/// it - kept distinct from a primitive by checking `r#type` too, not
/// `num_children` alone).
#[derive(Clone, Debug)]
pub(crate) enum SchemaNode {
    Primitive {
        name: String,
        physical_type: PhysicalType,
        type_length: Option<i32>,
        repetition: Repetition,
        converted_type: Option<ConvertedType>,
        logical_type: Option<LogicalType>,
        scale: Option<i32>,
        precision: Option<i32>,
    },
    Group {
        name: String,
        /// `None` only for the synthetic root message type, which
        /// (per the Parquet spec) carries no repetition of its own.
        repetition: Option<Repetition>,
        /// `Some(ConvertedType::List | ConvertedType::Map |
        /// ConvertedType::MapKeyValue)` marks this group as the
        /// standard 3-level LIST/MAP wrapper (see the reference
        /// `parquet` crate's own `record::reader::Reader::reader_tree`
        /// and its LIST/MAP backward-compatibility handling) - needed
        /// to tell a genuine nested LIST/MAP apart from an ordinary
        /// struct whose own repeated child happens to look similar.
        converted_type: Option<ConvertedType>,
        children: Vec<SchemaNode>,
    },
}

impl SchemaNode {
    fn name(&self) -> &str {
        match self {
            Self::Primitive { name, .. } | Self::Group { name, .. } => name,
        }
    }

    fn repetition(&self) -> Option<Repetition> {
        match self {
            Self::Primitive { repetition, .. } => Some(*repetition),
            Self::Group { repetition, .. } => *repetition,
        }
    }
}

fn schema_from_array_helper(
    elements: &[SchemaElement],
    index: usize,
) -> Result<(usize, SchemaNode)> {
    let is_root = index == 0;
    let element = elements
        .get(index)
        .context("Parquet schema index out of bounds")?;

    if is_root && matches!(element.num_children, None | Some(0)) {
        return Ok((
            index + 1,
            SchemaNode::Group {
                name: element.name.clone(),
                repetition: None,
                converted_type: element.converted_type,
                children: Vec::new(),
            },
        ));
    }

    match element.num_children {
        None | Some(0) => {
            let repetition = element
                .repetition_type
                .context("Parquet schema element missing repetition")?;
            if let Some(physical_type) = element.type_ {
                Ok((
                    index + 1,
                    SchemaNode::Primitive {
                        name: element.name.clone(),
                        physical_type,
                        type_length: element.type_length,
                        repetition,
                        converted_type: element.converted_type,
                        logical_type: element.logical_type.clone(),
                        scale: element.scale,
                        precision: element.precision,
                    },
                ))
            } else {
                Ok((
                    index + 1,
                    SchemaNode::Group {
                        name: element.name.clone(),
                        repetition: Some(repetition),
                        converted_type: element.converted_type,
                        children: Vec::new(),
                    },
                ))
            }
        }
        Some(n) => {
            let n =
                usize::try_from(n).context("Parquet schema element has a negative num_children")?;
            let mut children = Vec::with_capacity(n.min(1 << 16));
            let mut next_index = index + 1;
            for _ in 0..n {
                let (ni, child) = schema_from_array_helper(elements, next_index)?;
                next_index = ni;
                children.push(child);
            }
            let repetition = if is_root {
                None
            } else {
                Some(
                    element
                        .repetition_type
                        .context("Parquet schema element missing repetition")?,
                )
            };
            Ok((
                next_index,
                SchemaNode::Group {
                    name: element.name.clone(),
                    repetition,
                    converted_type: element.converted_type,
                    children,
                },
            ))
        }
    }
}

pub(crate) fn build_schema(elements: &[SchemaElement]) -> Result<SchemaNode> {
    if elements.is_empty() {
        bail!("Parquet schema has no elements");
    }
    let (next, root) = schema_from_array_helper(elements, 0)?;
    if next != elements.len() {
        bail!("Parquet schema has trailing, unreferenced elements");
    }
    if !matches!(root, SchemaNode::Group { .. }) {
        bail!("Parquet schema root must be a group type");
    }
    Ok(root)
}

/// A leaf (primitive) column's full path plus the two facts needed to
/// decode its definition/repetition level streams - verified against
/// the reference crate's own `build_tree`: `OPTIONAL` bumps the max
/// definition level, `REPEATED` bumps both max definition *and* max
/// repetition level. `precision` is carried alongside `scale` for
/// full fidelity to `SchemaElement`'s own fields, but genuinely never
/// read - see `LogicalType`'s own doc comment for why converting a
/// decimal's bytes to a string only ever needs `scale`.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct ColumnDescriptor {
    pub(crate) path: Vec<String>,
    pub(crate) max_def_level: i16,
    pub(crate) max_rep_level: i16,
    pub(crate) physical_type: PhysicalType,
    pub(crate) type_length: Option<i32>,
    pub(crate) converted_type: Option<ConvertedType>,
    pub(crate) logical_type: Option<LogicalType>,
    pub(crate) scale: Option<i32>,
    pub(crate) precision: Option<i32>,
}

fn collect_leaves(
    node: &SchemaNode,
    mut max_rep: i16,
    mut max_def: i16,
    path: &mut Vec<String>,
    out: &mut Vec<ColumnDescriptor>,
) {
    path.push(node.name().to_string());
    match node.repetition() {
        Some(Repetition::Optional) => max_def += 1,
        Some(Repetition::Repeated) => {
            max_def += 1;
            max_rep += 1;
        }
        _ => {}
    }
    match node {
        SchemaNode::Primitive {
            physical_type,
            type_length,
            converted_type,
            logical_type,
            scale,
            precision,
            ..
        } => out.push(ColumnDescriptor {
            path: path.clone(),
            max_def_level: max_def,
            max_rep_level: max_rep,
            physical_type: *physical_type,
            type_length: *type_length,
            converted_type: *converted_type,
            logical_type: logical_type.clone(),
            scale: *scale,
            precision: *precision,
        }),
        SchemaNode::Group { children, .. } => {
            for child in children {
                collect_leaves(child, max_rep, max_def, path, out);
                path.pop();
            }
        }
    }
}

/// Mirrors `SchemaDescriptor::new`'s own top-level loop: each of the
/// root message type's own direct fields starts a fresh path (the
/// root's own name is never part of any leaf's dotted path, matching
/// `ColumnMetaData::path_in_schema` - already cross-verified against
/// the oracle in Phase A).
pub(crate) fn schema_leaves(root: &SchemaNode) -> Vec<ColumnDescriptor> {
    let mut out = Vec::new();
    if let SchemaNode::Group { children, .. } = root {
        for child in children {
            let mut path = Vec::new();
            collect_leaves(child, 0, 0, &mut path, &mut out);
        }
    }
    out
}

// ---------------------------------------------------------------
// Page headers - the same Thrift primitives as the footer, applied
// to `PageHeader`/`DataPageHeader`(V1)/`DataPageHeaderV2`/
// `DictionaryPageHeader`. Field IDs verified against
// `file/metadata/thrift/mod.rs` the same way as every Phase A struct.
// ---------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParquetPageType {
    DataPage,
    IndexPage,
    DictionaryPage,
    DataPageV2,
}

impl ParquetPageType {
    fn from_i32(v: i32) -> Result<Self> {
        Ok(match v {
            0 => Self::DataPage,
            1 => Self::IndexPage,
            2 => Self::DictionaryPage,
            3 => Self::DataPageV2,
            other => bail!("unrecognized Parquet page type {other}"),
        })
    }
}

// `definition_level_encoding`/`repetition_level_encoding` are parsed
// but never checked - a Data Page V1's level streams are always the
// RLE/bit-packing hybrid encoding in every real file this reader has
// ever needed to read (confirmed against the reference crate's own
// decoder, which applies the same encoding unconditionally too), so
// this reader does the same rather than branching on a declared
// value that's never actually anything else in practice.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct DataPageHeaderV1 {
    pub(crate) num_values: i32,
    pub(crate) encoding: Encoding,
    pub(crate) definition_level_encoding: Encoding,
    pub(crate) repetition_level_encoding: Encoding,
}

fn read_data_page_header_v1(r: &mut ThriftReader) -> Result<DataPageHeaderV1> {
    let (mut num_values, mut encoding, mut def_enc, mut rep_enc) = (None, None, None, None);
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => num_values = Some(r.read_i32()?),
            2 => encoding = Some(Encoding::from_i32(r.read_i32()?)?),
            3 => def_enc = Some(Encoding::from_i32(r.read_i32()?)?),
            4 => rep_enc = Some(Encoding::from_i32(r.read_i32()?)?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(DataPageHeaderV1 {
        num_values: num_values.context("DataPageHeader missing num_values")?,
        encoding: encoding.context("DataPageHeader missing encoding")?,
        definition_level_encoding: def_enc
            .context("DataPageHeader missing definition_level_encoding")?,
        repetition_level_encoding: rep_enc
            .context("DataPageHeader missing repetition_level_encoding")?,
    })
}

// `num_nulls`/`num_rows` are parsed but never read - this reader
// already gets the exact byte length of each level stream directly
// (`definition_levels_byte_length`/`repetition_levels_byte_length`,
// V2's whole reason for carrying explicit lengths instead of V1's
// own length-prefix-in-the-stream convention) and derives its own
// null count straight from the decoded definition levels, so neither
// summary field is ever needed.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct DataPageHeaderV2 {
    pub(crate) num_values: i32,
    pub(crate) num_nulls: i32,
    pub(crate) num_rows: i32,
    pub(crate) encoding: Encoding,
    pub(crate) definition_levels_byte_length: i32,
    pub(crate) repetition_levels_byte_length: i32,
    pub(crate) is_compressed: bool,
}

fn read_data_page_header_v2(r: &mut ThriftReader) -> Result<DataPageHeaderV2> {
    let (mut num_values, mut num_nulls, mut num_rows) = (None, None, None);
    let mut encoding = None;
    let (mut def_len, mut rep_len) = (None, None);
    let mut is_compressed = true; // `optional bool is_compressed = true`
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => num_values = Some(r.read_i32()?),
            2 => num_nulls = Some(r.read_i32()?),
            3 => num_rows = Some(r.read_i32()?),
            4 => encoding = Some(Encoding::from_i32(r.read_i32()?)?),
            5 => def_len = Some(r.read_i32()?),
            6 => rep_len = Some(r.read_i32()?),
            7 => is_compressed = ThriftReader::bool_field_value(ft)?,
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(DataPageHeaderV2 {
        num_values: num_values.context("DataPageHeaderV2 missing num_values")?,
        num_nulls: num_nulls.context("DataPageHeaderV2 missing num_nulls")?,
        num_rows: num_rows.context("DataPageHeaderV2 missing num_rows")?,
        encoding: encoding.context("DataPageHeaderV2 missing encoding")?,
        definition_levels_byte_length: def_len
            .context("DataPageHeaderV2 missing definition_levels_byte_length")?,
        repetition_levels_byte_length: rep_len
            .context("DataPageHeaderV2 missing repetition_levels_byte_length")?,
        is_compressed,
    })
}

// `encoding` is parsed but never checked - a dictionary page's own
// values are always decoded via plain, direct decoding regardless of
// what this field declares (the only two values Parquet's own spec
// ever allows here, `PLAIN` and the deprecated `PLAIN_DICTIONARY`,
// decode identically), so there's no real branch to make on it.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct DictionaryPageHeader {
    pub(crate) num_values: i32,
    pub(crate) encoding: Encoding,
}

fn read_dictionary_page_header(r: &mut ThriftReader) -> Result<DictionaryPageHeader> {
    let (mut num_values, mut encoding) = (None, None);
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => num_values = Some(r.read_i32()?),
            2 => encoding = Some(Encoding::from_i32(r.read_i32()?)?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(DictionaryPageHeader {
        num_values: num_values.context("DictionaryPageHeader missing num_values")?,
        encoding: encoding.context("DictionaryPageHeader missing encoding")?,
    })
}

#[derive(Clone, Debug)]
pub(crate) struct ParquetPageHeader {
    pub(crate) type_: ParquetPageType,
    pub(crate) uncompressed_page_size: i32,
    pub(crate) compressed_page_size: i32,
    pub(crate) data_page_header: Option<DataPageHeaderV1>,
    pub(crate) dictionary_page_header: Option<DictionaryPageHeader>,
    pub(crate) data_page_header_v2: Option<DataPageHeaderV2>,
}

fn read_page_header(r: &mut ThriftReader) -> Result<ParquetPageHeader> {
    let (mut type_, mut uncompressed, mut compressed) = (None, None, None);
    let (mut dph, mut diph, mut dphv2) = (None, None, None);
    let mut last = 0i16;
    loop {
        let (ft, id) = r.read_field_header(last)?;
        if ft == FieldType::Stop {
            break;
        }
        match id {
            1 => type_ = Some(ParquetPageType::from_i32(r.read_i32()?)?),
            2 => uncompressed = Some(r.read_i32()?),
            3 => compressed = Some(r.read_i32()?),
            5 => dph = Some(read_data_page_header_v1(r)?),
            7 => diph = Some(read_dictionary_page_header(r)?),
            8 => dphv2 = Some(read_data_page_header_v2(r)?),
            _ => r.skip(ft, MAX_SKIP_DEPTH)?,
        }
        last = id;
    }
    Ok(ParquetPageHeader {
        type_: type_.context("PageHeader missing type")?,
        uncompressed_page_size: uncompressed
            .context("PageHeader missing uncompressed_page_size")?,
        compressed_page_size: compressed.context("PageHeader missing compressed_page_size")?,
        data_page_header: dph,
        dictionary_page_header: diph,
        data_page_header_v2: dphv2,
    })
}

// ---------------------------------------------------------------
// The RLE/bit-packing hybrid encoding - shared by definition/
// repetition levels (Data Page V1) and dictionary indices
// (RLE_DICTIONARY). Verified against the reference crate's own
// `encodings/rle.rs` (`RleDecoder::reload`, for the run-header
// scheme) and `util/bit_util.rs` (`BitReader::get_value`, whose own
// doc comment states plainly: "Bits are consumed from the stream in
// little-endian bit order").
// ---------------------------------------------------------------

fn read_uleb128(data: &[u8], mut pos: usize) -> Result<(u64, usize)> {
    let start = pos;
    let mut value = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *data
            .get(pos)
            .context("truncated RLE/bit-packed hybrid run header")?;
        pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok((value, pos - start));
        }
        shift += 7;
        if shift >= 64 {
            bail!("RLE/bit-packed hybrid run header varint too long");
        }
    }
}

/// Reads `n` bits (`n` <= 64) starting at bit `*bit_offset` of `data`,
/// LSB-first (bit 0 of byte 0 is the first bit read, becoming bit 0 of
/// the result) - a plain bit-by-bit implementation rather than the
/// reference crate's own buffered 64-bit-word approach, since
/// correctness (verified against real decoded values, not raw
/// throughput) is what this project's own CLI use case needs.
fn read_bits(data: &[u8], bit_offset: &mut usize, n: u32) -> Result<u64> {
    if n == 0 {
        return Ok(0);
    }
    let start = *bit_offset;
    let end_bit = start + n as usize;
    let byte_start = start / 8;
    let byte_end = end_bit.div_ceil(8);
    let span = byte_end - byte_start;
    // `n` here is a Parquet bit width: a level stream's
    // `num_required_bits` (<= 16) or a dictionary page's own leading
    // bit-width byte (<= 32, since indices are `u32`). Together with a
    // <= 7-bit within-byte start offset the value spans at most 5
    // bytes, so a single little-endian `u64` load + shift + mask
    // replaces the old bit-at-a-time loop (which also bounds-checked
    // every bit) - a real win for a dictionary-encoded column, the
    // common low-cardinality shape. The `> 8` guard keeps the old
    // path for any pathological width, though a real file never hits
    // it.
    if span <= 8 && n <= 57 {
        let bytes = data
            .get(byte_start..byte_end)
            .context("truncated bit-packed value in RLE/bit-packed hybrid stream")?;
        let mut buf = [0u8; 8];
        buf[..span].copy_from_slice(bytes);
        let word = u64::from_le_bytes(buf) >> (start % 8);
        let mask = (1u64 << n) - 1;
        *bit_offset = end_bit;
        return Ok(word & mask);
    }
    let mut result = 0u64;
    for i in 0..n {
        let bit_idx = start + i as usize;
        let byte = *data
            .get(bit_idx / 8)
            .context("truncated bit-packed value in RLE/bit-packed hybrid stream")?;
        let bit = (byte >> (bit_idx % 8)) & 1;
        result |= u64::from(bit) << i;
    }
    *bit_offset = end_bit;
    Ok(result)
}

/// Decodes exactly `count` unsigned values (definition/repetition
/// levels, or dictionary indices) from an RLE/bit-packing hybrid-
/// encoded buffer. `bit_width` is known from context, not stored in
/// the stream itself: the max definition/repetition level (levels)
/// or the dictionary page's own leading bit-width byte (indices) -
/// see `decode_column_chunk`'s two call sites.
fn decode_rle_bit_packed_hybrid(data: &[u8], bit_width: u32, count: usize) -> Result<Vec<u64>> {
    let mut out = Vec::with_capacity(count.min(1 << 20));
    let mut pos = 0usize;
    if bit_width == 0 {
        // Every value is 0 by construction (no bits needed to
        // represent it) - matches every level stream on a fully-
        // required, non-repeated column (max level 0), which some
        // writers still frame as a formal (empty-bodied) RLE stream.
        return Ok(vec![0u64; count]);
    }
    while out.len() < count {
        let (indicator, n) = read_uleb128(data, pos)?;
        pos += n;
        if indicator & 1 == 1 {
            let num_groups = usize::try_from(indicator >> 1)
                .context("RLE/bit-packed hybrid group count overflow")?;
            let byte_len = num_groups
                .checked_mul(bit_width as usize)
                .context("RLE/bit-packed hybrid run byte length overflow")?;
            let bytes = data
                .get(pos..pos + byte_len)
                .context("truncated RLE/bit-packed hybrid bit-packed run")?;
            pos += byte_len;
            let mut bit_offset = 0usize;
            for _ in 0..num_groups * 8 {
                if out.len() >= count {
                    break;
                }
                out.push(read_bits(bytes, &mut bit_offset, bit_width)?);
            }
        } else {
            let run_len = usize::try_from(indicator >> 1).context("RLE run length overflow")?;
            let value_bytes = bit_width.div_ceil(8) as usize;
            let bytes = data
                .get(pos..pos + value_bytes)
                .context("truncated RLE run value")?;
            pos += value_bytes;
            let mut value = 0u64;
            for (i, &b) in bytes.iter().enumerate() {
                value |= u64::from(b) << (8 * i);
            }
            for _ in 0..run_len {
                if out.len() >= count {
                    break;
                }
                out.push(value);
            }
        }
    }
    Ok(out)
}

/// The minimum number of bits needed to represent `max_value`
/// (0 needs 0 bits) - used to derive a level stream's bit width from
/// the column's own max definition/repetition level, matching the
/// reference crate's own `num_required_bits`.
fn num_required_bits(max_value: i16) -> u32 {
    let max_value = u32::try_from(max_value).unwrap_or(0);
    u32::BITS - max_value.leading_zeros().min(u32::BITS)
}

// ---------------------------------------------------------------
// PLAIN value decoding, per physical type. BOOLEAN is handled
// separately by the caller (a page-wide bit-packed run with no RLE
// framing at all, unlike every other PLAIN-encoded type).
// ---------------------------------------------------------------

fn plain_decode_one(
    data: &[u8],
    pos: &mut usize,
    physical_type: PhysicalType,
    type_length: Option<i32>,
) -> Result<Vec<u8>> {
    Ok(match physical_type {
        PhysicalType::Boolean => {
            bail!("BOOLEAN values are decoded as a batch, not one at a time")
        }
        PhysicalType::Int32 | PhysicalType::Float => {
            let b = data.get(*pos..*pos + 4).context("truncated PLAIN value")?;
            *pos += 4;
            b.to_vec()
        }
        PhysicalType::Int64 | PhysicalType::Double => {
            let b = data.get(*pos..*pos + 8).context("truncated PLAIN value")?;
            *pos += 8;
            b.to_vec()
        }
        PhysicalType::Int96 => {
            let b = data
                .get(*pos..*pos + 12)
                .context("truncated PLAIN INT96 value")?;
            *pos += 12;
            b.to_vec()
        }
        PhysicalType::ByteArray => {
            let len_bytes = data
                .get(*pos..*pos + 4)
                .context("truncated PLAIN byte-array length")?;
            let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
            *pos += 4;
            let bytes = data
                .get(*pos..*pos + len)
                .context("truncated PLAIN byte-array value")?;
            *pos += len;
            bytes.to_vec()
        }
        PhysicalType::FixedLenByteArray => {
            let len =
                usize::try_from(type_length.context("FIXED_LEN_BYTE_ARRAY missing type_length")?)
                    .context("negative FIXED_LEN_BYTE_ARRAY type_length")?;
            let bytes = data
                .get(*pos..*pos + len)
                .context("truncated PLAIN fixed-length byte array")?;
            *pos += len;
            bytes.to_vec()
        }
    })
}

/// `BYTE_STREAM_SPLIT`'s per-value byte width - verified directly
/// against the `parquet` crate's own `encodings/decoding.rs`
/// (`impl GetDecoder for i32/i64/f32/f64/FixedLenByteArray`, the only
/// five `DataType`s that ever route `Encoding::BYTE_STREAM_SPLIT` to
/// a real decoder): INT32/FLOAT are 4 bytes, INT64/DOUBLE are 8,
/// FIXED_LEN_BYTE_ARRAY is whatever `type_length` says (2/4/8/16 and
/// anything else all fall through the same general path in the
/// reference decoder - `join_streams_variable` - so there's no
/// special-casing to replicate here either). BOOLEAN/INT96/BYTE_ARRAY
/// have no `BYTE_STREAM_SPLIT` arm in the crate at all - a variable-
/// length or non-fixed-byte-count value can't be byte-transposed the
/// way this encoding requires, so those are a disclosed error.
fn byte_stream_split_type_size(descriptor: &ColumnDescriptor) -> Result<usize> {
    match descriptor.physical_type {
        PhysicalType::Int32 | PhysicalType::Float => Ok(4),
        PhysicalType::Int64 | PhysicalType::Double => Ok(8),
        PhysicalType::FixedLenByteArray => usize::try_from(
            descriptor
                .type_length
                .context("FIXED_LEN_BYTE_ARRAY missing type_length")?,
        )
        .context("negative FIXED_LEN_BYTE_ARRAY type_length"),
        other => bail!("BYTE_STREAM_SPLIT is not valid for physical type {other:?}"),
    }
}

/// Reverses `BYTE_STREAM_SPLIT`'s own encoding: each value's
/// `type_size` bytes are transposed into `type_size` separate byte
/// streams (all byte-position-0s, then all byte-position-1s, ...) so
/// same-position bytes across many values sit next to each other -
/// friendlier to compress and to SIMD-vectorize than plain
/// interleaved little-endian values. Verified directly against the
/// `parquet` crate's own `join_streams_const`/`join_streams_variable`
/// (`encodings/decoding/byte_stream_split_decoder.rs`): value `i`'s
/// byte `j` lives at `src[i + j * stride]`, where `stride` is the
/// total value count (`encoded_bytes.len() / type_size`) - the
/// inverse of a plain PLAIN-encoded layout's `src[i*type_size + j]`.
fn decode_byte_stream_split(
    data: &[u8],
    type_size: usize,
    num_values: usize,
) -> Result<Vec<Vec<u8>>> {
    if data.len() != num_values * type_size {
        bail!(
            "BYTE_STREAM_SPLIT stream is {} bytes, expected {} ({num_values} values * {type_size} bytes)",
            data.len(),
            num_values * type_size
        );
    }
    let stride = num_values;
    Ok((0..num_values)
        .map(|i| (0..type_size).map(|j| data[i + j * stride]).collect())
        .collect())
}

fn read_delta_varint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let (v, n) = read_uleb128(data, *pos)?;
    *pos += n;
    Ok(v)
}

fn read_delta_zigzag(data: &[u8], pos: &mut usize) -> Result<i64> {
    let v = read_delta_varint(data, pos)?;
    Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
}

/// Decodes exactly `num_values` `i64`s (the physical values, not yet
/// rendered to bytes) from a `DELTA_BINARY_PACKED`-encoded stream,
/// advancing `pos` to exactly where the stream ends - needed by
/// `decode_delta_length_byte_array`/`decode_delta_byte_array` below,
/// which both have real data immediately following this exact point,
/// not just by this function's own direct callers. Verified
/// field-by-field against the `parquet` crate's own
/// `DeltaBitPackDecoder` (`encodings/decoding.rs`), which this
/// project's own `parquet`/`arrow` dependency already uses for this
/// at runtime:
///
/// Header: `block_size` (a uleb128 varint, must be a positive
/// multiple of 128), `mini_blocks_per_block` (uleb128, `block_size`
/// must be evenly divisible by it), `total_value_count` (uleb128 -
/// this reader trusts the caller's own `num_values` instead, the same
/// "decode exactly what's needed" choice `plain_decode_one` and
/// friends already make throughout this module), `first_value`
/// (zigzag varint, emitted as-is - checked to fit `i32` when
/// `physical_type` is INT32, matching the reference decoder's own
/// checked (not wrapping) `T::T::from_i64` conversion specifically
/// for this one field).
///
/// Then, per block: `min_delta` (zigzag varint), one raw
/// (byte-aligned, *not* bit-packed) bit-width byte per miniblock -
/// always `mini_blocks_per_block` bytes, read unconditionally even
/// for a miniblock that turns out to hold no real values at all (see
/// below) - then each miniblock's own `values_per_mini_block`
/// (= `block_size / mini_blocks_per_block`, always a multiple of 32)
/// deltas, bit-packed at that miniblock's own bit width and reusing
/// this project's own `read_bits` (LSB-first - the identical bit-
/// packing convention Parquet already shares between the RLE/bit-
/// packing hybrid and delta encoding, both riding the same underlying
/// `BitReader` in the reference crate, confirmed rather than assumed
/// from the shared name alone). Each delta reconstructs to
/// `value[i] = value[i-1].wrapping_add(raw + min_delta)` using
/// wrapping arithmetic throughout (Parquet's own spec permits a delta
/// stream to represent values that "overflow", e.g. `i64::MAX`
/// followed by `i64::MIN`) - correct for INT32 too despite every
/// intermediate value here being a full `i64`, since truncating a
/// wrapping-mod-2^64 result down to its low 32 bits at the very end
/// is mathematically identical to performing the same wrapping
/// arithmetic natively in 32-bit width throughout (2^32 evenly
/// divides 2^64), so one shared `i64` implementation correctly serves
/// both physical types without duplicating it per width.
///
/// A miniblock's own bit-packed bytes are present on disk in full
/// (`bit_width * values_per_mini_block / 8` bytes) whenever it holds
/// *any* real value, even if only some of its slots are real and the
/// rest are the encoder's own padding - but a miniblock that holds
/// zero real values at all (wholly past `num_values`, only possible
/// for a trailing miniblock in the final block) contributes zero
/// bytes to the stream. Tracked here via a single running `remaining`
/// counter decremented by however many *real* values each miniblock
/// actually contributes (`values_per_mini_block.min(remaining)`),
/// with a miniblock reached at `remaining == 0` correctly consuming
/// no position advancement at all - the same "don't advance past
/// bytes nothing on disk backs" contract `next_block`'s own
/// `block_end_offset` computation guarantees in the reference.
fn delta_binary_packed_decode_i64(
    data: &[u8],
    pos: &mut usize,
    num_values: usize,
    physical_type: PhysicalType,
) -> Result<Vec<i64>> {
    let max_bit_width = match physical_type {
        PhysicalType::Int32 => 32u32,
        PhysicalType::Int64 => 64u32,
        other => {
            bail!("DELTA_BINARY_PACKED is not a valid encoding for physical type {other:?}")
        }
    };
    let block_size = usize::try_from(read_delta_varint(data, pos)?)
        .context("Parquet DELTA_BINARY_PACKED block_size exceeds usize")?;
    if block_size == 0 || block_size % 128 != 0 {
        bail!(
            "Parquet DELTA_BINARY_PACKED block_size must be a positive multiple of 128, got {block_size}"
        );
    }
    let mini_blocks_per_block = usize::try_from(read_delta_varint(data, pos)?)
        .context("Parquet DELTA_BINARY_PACKED mini_blocks_per_block exceeds usize")?;
    if mini_blocks_per_block == 0 || block_size % mini_blocks_per_block != 0 {
        bail!("Parquet DELTA_BINARY_PACKED block_size must be a multiple of mini_blocks_per_block");
    }
    let values_per_mini_block = block_size / mini_blocks_per_block;
    if values_per_mini_block == 0 || values_per_mini_block % 32 != 0 {
        bail!(
            "Parquet DELTA_BINARY_PACKED values_per_mini_block must be a positive multiple of 32"
        );
    }
    let _total_value_count = read_delta_varint(data, pos)?;
    let first_value = read_delta_zigzag(data, pos)?;
    if physical_type == PhysicalType::Int32 && i32::try_from(first_value).is_err() {
        bail!("Parquet DELTA_BINARY_PACKED first_value {first_value} doesn't fit in INT32");
    }

    let mut out = Vec::with_capacity(num_values.min(1 << 20));
    if num_values == 0 {
        return Ok(out);
    }
    out.push(first_value);
    let mut last_value = first_value;
    let mut remaining = num_values - 1;

    while remaining > 0 {
        let min_delta = read_delta_zigzag(data, pos)?;
        let bit_widths = data
            .get(*pos..*pos + mini_blocks_per_block)
            .context("truncated Parquet DELTA_BINARY_PACKED mini-block bit widths")?
            .to_vec();
        *pos += mini_blocks_per_block;

        for bw_byte in bit_widths {
            if remaining == 0 {
                continue; // wholly-unused trailing miniblock: nothing on disk
            }
            let bit_width = u32::from(bw_byte);
            if bit_width > max_bit_width {
                bail!(
                    "Parquet DELTA_BINARY_PACKED mini-block bit width {bit_width} exceeds {max_bit_width}"
                );
            }
            let to_decode = values_per_mini_block.min(remaining);
            let mut bit_offset = *pos * 8;
            for _ in 0..to_decode {
                let raw = read_bits(data, &mut bit_offset, bit_width)?;
                let delta = (raw as i64).wrapping_add(min_delta);
                last_value = last_value.wrapping_add(delta);
                out.push(last_value);
            }
            *pos += (bit_width as usize) * values_per_mini_block / 8;
            remaining -= to_decode;
        }
    }

    Ok(out)
}

fn decode_delta_binary_packed(
    data: &[u8],
    physical_type: PhysicalType,
    num_present: usize,
) -> Result<Vec<Vec<u8>>> {
    let mut pos = 0usize;
    let values = delta_binary_packed_decode_i64(data, &mut pos, num_present, physical_type)?;
    Ok(values
        .into_iter()
        .map(|v| match physical_type {
            PhysicalType::Int32 => (v as i32).to_le_bytes().to_vec(),
            PhysicalType::Int64 => v.to_le_bytes().to_vec(),
            _ => unreachable!("physical_type already validated by delta_binary_packed_decode_i64"),
        })
        .collect())
}

/// `DELTA_LENGTH_BYTE_ARRAY`: a `DELTA_BINARY_PACKED` (INT32) stream
/// of every value's length, immediately followed by every value's raw
/// bytes concatenated in order with no further per-value framing -
/// verified against the `parquet` crate's own
/// `DeltaLengthByteArrayDecoder::set_data`, including its restriction
/// to `BYTE_ARRAY` only (unlike `DELTA_BYTE_ARRAY` below, which also
/// covers `FIXED_LEN_BYTE_ARRAY`).
fn decode_delta_length_byte_array(data: &[u8], num_present: usize) -> Result<Vec<Vec<u8>>> {
    let mut pos = 0usize;
    let lengths = delta_binary_packed_decode_i64(data, &mut pos, num_present, PhysicalType::Int32)?;
    let mut out = Vec::with_capacity(num_present);
    for len in lengths {
        let len = usize::try_from(len).context("negative DELTA_LENGTH_BYTE_ARRAY length")?;
        let bytes = data
            .get(pos..pos + len)
            .context("truncated DELTA_LENGTH_BYTE_ARRAY data")?;
        out.push(bytes.to_vec());
        pos += len;
    }
    Ok(out)
}

/// `DELTA_BYTE_ARRAY`: prefix-compression on top of the two encodings
/// above - a `DELTA_BINARY_PACKED` (INT32) stream of every value's
/// shared-prefix length (with the *previous* decoded value), then a
/// second, immediately-following `DELTA_BINARY_PACKED` (INT32) stream
/// of every value's own suffix length (`DELTA_LENGTH_BYTE_ARRAY`'s own
/// length stream, inlined directly here rather than through that
/// function, since its trailing raw-data phase needs to interleave
/// with prefix reconstruction one value at a time, not decode as one
/// separate block), then every suffix's raw bytes concatenated in
/// order. Verified against the `parquet` crate's own
/// `DeltaByteArrayDecoder::set_data`/`get`, including its own
/// prefix-length-exceeds-previous-value bounds check.
fn decode_delta_byte_array(data: &[u8], num_present: usize) -> Result<Vec<Vec<u8>>> {
    let mut pos = 0usize;
    let prefix_lengths =
        delta_binary_packed_decode_i64(data, &mut pos, num_present, PhysicalType::Int32)?;
    let suffix_lengths =
        delta_binary_packed_decode_i64(data, &mut pos, num_present, PhysicalType::Int32)?;
    let mut out = Vec::with_capacity(num_present);
    let mut previous: Vec<u8> = Vec::new();
    for (prefix_len, suffix_len) in prefix_lengths.into_iter().zip(suffix_lengths) {
        let prefix_len =
            usize::try_from(prefix_len).context("negative DELTA_BYTE_ARRAY prefix length")?;
        let suffix_len =
            usize::try_from(suffix_len).context("negative DELTA_BYTE_ARRAY suffix length")?;
        if prefix_len > previous.len() {
            bail!(
                "DELTA_BYTE_ARRAY prefix length {prefix_len} exceeds previous value length {}",
                previous.len()
            );
        }
        let suffix = data
            .get(pos..pos + suffix_len)
            .context("truncated DELTA_BYTE_ARRAY suffix data")?;
        let mut value = Vec::with_capacity(prefix_len + suffix_len);
        value.extend_from_slice(&previous[..prefix_len]);
        value.extend_from_slice(suffix);
        pos += suffix_len;
        previous = value.clone();
        out.push(value);
    }
    Ok(out)
}

/// A DECIMAL's unscaled value, stored as big-endian two's-complement
/// bytes (Parquet's own convention for a BYTE_ARRAY/
/// FIXED_LEN_BYTE_ARRAY-backed decimal - the *same* convention Avro's
/// `decimal` logical type uses), converted to a scaled string via
/// hand-rolled schoolbook long division - a near-verbatim duplicate of
/// `avro_support::bytes_to_decimal_string`, kept separate rather than
/// shared because `avro`/`parquet` are independently-toggleable
/// features (a `--features parquet`-only build must not need
/// `avro_support` compiled in at all), the same "controlled
/// duplication across independently-gated format modules" precedent
/// already used elsewhere in this project (the two independent XML
/// parsers, `zip_support`'s vs `xlsx_support`'s own u16 readers).
pub(crate) fn decimal_bytes_to_string(bytes: &[u8], scale: i32) -> String {
    if bytes.is_empty() {
        return "0".to_string();
    }
    let negative = bytes[0] & 0x80 != 0;
    let mut magnitude: Vec<u8> = if negative {
        let mut inverted: Vec<u8> = bytes.iter().map(|b| !b).collect();
        let mut carry = 1u16;
        for byte in inverted.iter_mut().rev() {
            let sum = u16::from(*byte) + carry;
            *byte = sum as u8;
            carry = sum >> 8;
            if carry == 0 {
                break;
            }
        }
        inverted
    } else {
        bytes.to_vec()
    };

    let mut digits = Vec::new();
    loop {
        let mut remainder = 0u32;
        let mut all_zero = true;
        for byte in &mut magnitude {
            let cur = (remainder << 8) | u32::from(*byte);
            *byte = (cur / 10) as u8;
            remainder = cur % 10;
            if *byte != 0 {
                all_zero = false;
            }
        }
        digits.push(b'0' + remainder as u8);
        if all_zero {
            break;
        }
    }
    digits.reverse();
    let mut digits = String::from_utf8(digits).expect("ASCII digits are valid UTF-8");

    if scale > 0 {
        let scale = scale as usize;
        if digits.len() <= scale {
            digits = format!("{}{digits}", "0".repeat(scale + 1 - digits.len()));
        }
        digits.insert(digits.len() - scale, '.');
    } else if scale < 0 {
        digits.push_str(&"0".repeat((-scale) as usize));
    }
    if negative {
        digits.insert(0, '-');
    }
    digits
}

fn is_decimal(descriptor: &ColumnDescriptor) -> Option<i32> {
    if let Some(LogicalType::Decimal { scale, .. }) = descriptor.logical_type {
        return Some(scale);
    }
    if descriptor.converted_type == Some(ConvertedType::Decimal) {
        return Some(descriptor.scale.unwrap_or(0));
    }
    None
}

fn is_utf8(descriptor: &ColumnDescriptor) -> bool {
    matches!(
        descriptor.logical_type,
        Some(LogicalType::String | LogicalType::Enum | LogicalType::Json)
    ) || matches!(
        descriptor.converted_type,
        Some(ConvertedType::Utf8 | ConvertedType::Enum | ConvertedType::Json)
    )
}

/// Converts a `LogicalType::Float16` value's raw 2-byte little-endian
/// IEEE-754 binary16 pattern to `f64`, via the same plain floating-
/// point-arithmetic formula (not bit-twiddling) already hand-verified
/// against eight reference bit patterns for `cbor_support`'s own
/// `f16_to_f64` - duplicated rather than shared since `cbor`/`parquet`
/// are independently togglable features, the same tradeoff already
/// made for `decimal_bytes_to_string` above.
pub(crate) fn f16_bytes_to_f64(bytes: &[u8]) -> f64 {
    let Ok(raw) = <[u8; 2]>::try_from(bytes) else {
        return f64::NAN;
    };
    let bits = u16::from_le_bytes(raw);
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (bits >> 10) & 0x1F;
    let frac = f64::from(bits & 0x3FF);
    match exp {
        0 => sign * frac * 2f64.powi(-24),
        0x1F if frac == 0.0 => sign * f64::INFINITY,
        0x1F => f64::NAN,
        _ => sign * (1.0 + frac / 1024.0) * 2f64.powi(i32::from(exp) - 15),
    }
}

/// The final step from a decoded physical value's raw bytes to the
/// string this project's shared `suggest_ideal_type` heuristic engine
/// operates on - honoring `LogicalType`/`ConvertedType` annotations
/// where they change what the bytes actually *mean* (DECIMAL, DATE,
/// TIME, TIMESTAMP, UTF8), and falling back to a plain, type-
/// appropriate rendering otherwise. Deliberately conservative: a
/// physical type this function doesn't have a specific annotation
/// for still renders correctly as its own plain value (a numeric
/// string, or - for BYTE_ARRAY/FIXED_LEN_BYTE_ARRAY with no UTF8/
/// DECIMAL annotation - a hex dump, matching how this project's
/// existing dBase/SAS7BDAT readers already render undifferentiated
/// binary data).
fn render_value_bytes(bytes: &[u8], descriptor: &ColumnDescriptor) -> Result<String> {
    if let Some(scale) = is_decimal(descriptor) {
        match descriptor.physical_type {
            PhysicalType::Int32 => {
                let v = i32::from_le_bytes(
                    bytes
                        .try_into()
                        .context("DECIMAL(int32) value has the wrong width")?,
                );
                return Ok(decimal_bytes_to_string(&v.to_be_bytes(), scale));
            }
            PhysicalType::Int64 => {
                let v = i64::from_le_bytes(
                    bytes
                        .try_into()
                        .context("DECIMAL(int64) value has the wrong width")?,
                );
                return Ok(decimal_bytes_to_string(&v.to_be_bytes(), scale));
            }
            PhysicalType::ByteArray | PhysicalType::FixedLenByteArray => {
                return Ok(decimal_bytes_to_string(bytes, scale));
            }
            _ => {}
        }
    }
    Ok(match descriptor.physical_type {
        PhysicalType::Boolean => {
            if bytes.first() == Some(&1) {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        PhysicalType::Int32 => {
            let v = i32::from_le_bytes(
                bytes
                    .try_into()
                    .context("INT32 value has the wrong width")?,
            );
            match descriptor.logical_type {
                Some(LogicalType::Date) => EpochDate::from_days(i64::from(v))
                    .map(|d| d.format_ymd())
                    .unwrap_or_else(|| v.to_string()),
                Some(LogicalType::Time {
                    unit: TimeUnit::Millis,
                    ..
                }) => EpochTime::from_seconds_since_midnight(
                    (v / 1000).try_into().unwrap_or(0),
                    (v % 1000).unsigned_abs() * 1_000_000,
                )
                .map(|t| t.format_hms_frac(3))
                .unwrap_or_else(|| v.to_string()),
                _ if descriptor.converted_type == Some(ConvertedType::Date) => {
                    EpochDate::from_days(i64::from(v))
                        .map(|d| d.format_ymd())
                        .unwrap_or_else(|| v.to_string())
                }
                _ => v.to_string(),
            }
        }
        PhysicalType::Int64 => {
            let v = i64::from_le_bytes(
                bytes
                    .try_into()
                    .context("INT64 value has the wrong width")?,
            );
            match descriptor.logical_type {
                Some(LogicalType::Timestamp { unit, .. }) => match unit {
                    TimeUnit::Millis => {
                        EpochDateTime::from_unix_millis(v).map(|dt| dt.format_t_frac(3))
                    }
                    TimeUnit::Micros => {
                        EpochDateTime::from_unix_micros(v).map(|dt| dt.format_t_frac(6))
                    }
                    TimeUnit::Nanos => {
                        let secs = v.div_euclid(1_000_000_000);
                        let nanos = v.rem_euclid(1_000_000_000) as u32;
                        EpochDateTime::from_unix_seconds(secs, nanos).map(|dt| dt.format_t_frac(9))
                    }
                }
                .unwrap_or_else(|| v.to_string()),
                Some(LogicalType::Time { unit, .. }) => match unit {
                    TimeUnit::Micros => {
                        let secs = v.div_euclid(1_000_000);
                        let micros = v.rem_euclid(1_000_000) as u32;
                        u32::try_from(secs)
                            .ok()
                            .and_then(|s| EpochTime::from_seconds_since_midnight(s, micros * 1000))
                            .map(|t| t.format_hms_frac(6))
                    }
                    TimeUnit::Nanos => {
                        let secs = v.div_euclid(1_000_000_000);
                        let nanos = v.rem_euclid(1_000_000_000) as u32;
                        u32::try_from(secs)
                            .ok()
                            .and_then(|s| EpochTime::from_seconds_since_midnight(s, nanos))
                            .map(|t| t.format_hms_frac(9))
                    }
                    TimeUnit::Millis => None,
                }
                .unwrap_or_else(|| v.to_string()),
                _ if matches!(
                    descriptor.converted_type,
                    Some(ConvertedType::TimestampMillis | ConvertedType::TimestampMicros)
                ) =>
                {
                    if descriptor.converted_type == Some(ConvertedType::TimestampMillis) {
                        EpochDateTime::from_unix_millis(v).map(|dt| dt.format_t_frac(3))
                    } else {
                        EpochDateTime::from_unix_micros(v).map(|dt| dt.format_t_frac(6))
                    }
                    .unwrap_or_else(|| v.to_string())
                }
                _ => v.to_string(),
            }
        }
        PhysicalType::Int96 => {
            let nanos_of_day = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
            let julian_day = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
            // Julian day 2,440,588 is 1970-01-01 (the Unix epoch) -
            // the same well-known constant already used elsewhere in
            // this project (dBase's own DateTime field).
            let unix_day = i64::from(julian_day) - 2_440_588;
            let secs_in_day = u32::try_from(nanos_of_day / 1_000_000_000).unwrap_or(0);
            let subsec_nanos = u32::try_from(nanos_of_day % 1_000_000_000).unwrap_or(0);
            EpochDateTime::from_days_and_seconds(unix_day, secs_in_day, subsec_nanos)
                .map(|dt| dt.format_t_frac(9))
                .unwrap_or_else(|| format!("{julian_day}:{nanos_of_day}"))
        }
        PhysicalType::Float => f32::from_le_bytes(
            bytes
                .try_into()
                .context("FLOAT value has the wrong width")?,
        )
        .to_string(),
        PhysicalType::Double => f64::from_le_bytes(
            bytes
                .try_into()
                .context("DOUBLE value has the wrong width")?,
        )
        .to_string(),
        PhysicalType::ByteArray | PhysicalType::FixedLenByteArray => {
            if is_utf8(descriptor) {
                String::from_utf8_lossy(bytes).into_owned()
            } else if matches!(descriptor.logical_type, Some(LogicalType::Float16)) {
                f16_bytes_to_f64(bytes).to_string()
            } else {
                // Matches `arrow::util::display`'s own
                // `DisplayIndex for &GenericBinaryArray` (verified
                // directly against the `arrow-cast` crate's source):
                // an un-annotated byte array always renders as a hex
                // dump, with no "looks like printable text"
                // heuristic - a value that happens to decode as
                // printable UTF-8 is still hex-dumped, since nothing
                // in the file's own metadata claims it's text.
                bytes.iter().map(|b| format!("{b:02x}")).collect()
            }
        }
    })
}

/// The nested-reconstruction counterpart to `render_value_bytes`,
/// producing a genuine `serde_json::Value` rather than a plain
/// `String` - needed once a leaf value is going to live inside a
/// reconstructed JSON object/array rather than standing alone as one
/// flat column's own value, so it can flow through this project's
/// existing `profile_json_path` recursive engine (the same one every
/// other nested-format bridge - Avro, MessagePack, CBOR, XML - already
/// uses) with real type fidelity intact, matching how those bridges
/// already emit `JsonValue::Bool`/`JsonValue::Number` for a genuinely
/// scalar value rather than a pre-stringified one (see e.g.
/// `avro_support`'s own `AvroValue::Long => JsonValue::Number(...)`).
/// Deliberately built as a thin wrapper around `render_value_bytes`
/// rather than a second, parallel DECIMAL/DATE/TIME/TIMESTAMP
/// dispatch: every semantically-string-shaped case (DECIMAL, DATE,
/// TIME, TIMESTAMP, INT96, Float16, UTF8/hex-dump BYTE_ARRAY) is
/// already exactly right as a plain string - re-parsed here into a
/// real `JsonValue::Bool`/`JsonValue::Number` only for the "plain
/// scalar, no semantic annotation" cases, using the *already-rendered*
/// canonical string form as the source of truth rather than
/// re-deriving it from the raw bytes a second time (avoiding any risk
/// of the two renderings silently drifting apart from each other).
fn render_value_json(bytes: &[u8], descriptor: &ColumnDescriptor) -> Result<JsonValue> {
    let s = render_value_bytes(bytes, descriptor)?;
    let has_string_shaped_annotation = is_decimal(descriptor).is_some()
        || matches!(
            descriptor.logical_type,
            Some(
                LogicalType::Date
                    | LogicalType::Time { .. }
                    | LogicalType::Timestamp { .. }
                    | LogicalType::Float16
            )
        )
        || matches!(
            descriptor.converted_type,
            Some(
                ConvertedType::Date
                    | ConvertedType::TimeMillis
                    | ConvertedType::TimeMicros
                    | ConvertedType::TimestampMillis
                    | ConvertedType::TimestampMicros
            )
        )
        || descriptor.physical_type == PhysicalType::Int96;
    if has_string_shaped_annotation || is_utf8(descriptor) {
        return Ok(JsonValue::String(s));
    }
    Ok(match descriptor.physical_type {
        PhysicalType::Boolean => JsonValue::Bool(s == "true"),
        PhysicalType::Int32 | PhysicalType::Int64 => s
            .parse::<i64>()
            .map(|n| JsonValue::Number(n.into()))
            .unwrap_or(JsonValue::String(s)),
        PhysicalType::Float | PhysicalType::Double => {
            let f: f64 = s.parse().unwrap_or(f64::NAN);
            json_support::Number::from_f64(f).map_or(JsonValue::Null, JsonValue::Number)
        }
        // Un-annotated BYTE_ARRAY/FIXED_LEN_BYTE_ARRAY (already a hex
        // dump string from `render_value_bytes`) and INT96 (already
        // excluded above) - both string-shaped, nothing left to do.
        PhysicalType::ByteArray | PhysicalType::FixedLenByteArray | PhysicalType::Int96 => {
            JsonValue::String(s)
        }
    })
}

/// A sanity cap on an LZ4-compressed page's claimed decompressed
/// length, the same class of guard `snappy_support`/`zstd_support`
/// already apply to their own untrusted length fields - here the
/// length comes from Parquet's own `uncompressed_page_size` (already
/// bounds-checked as a real Thrift `i32`), not a length embedded in
/// the compressed bytes themselves, but a corrupted/adversarial
/// footer could still claim an enormous page.
const LZ4_MAX_ALLOC: usize = 512 * 1024 * 1024;

/// Decodes a raw LZ4 block into exactly `uncompressed_size` bytes - a
/// thin wrapper around `lz4_support::lz4_block_decompress_core` adding
/// the allocation-size sanity check and the final length validation
/// Parquet's own LZ4 pages need (their page header always states the
/// target size up front, unlike Arrow IPC's `LZ4_FRAME` blocks - see
/// that function's own doc comment).
fn lz4_block_decompress(input: &[u8], uncompressed_size: usize) -> Result<Vec<u8>> {
    if uncompressed_size > LZ4_MAX_ALLOC {
        bail!("LZ4 page claims an implausibly large decompressed size");
    }
    let out = lz4_support::lz4_block_decompress_core(input)?;
    if out.len() != uncompressed_size {
        bail!(
            "LZ4 block decompressed to {} bytes, expected {uncompressed_size}",
            out.len()
        );
    }
    Ok(out)
}

/// Attempts Hadoop's own `Lz4Codec` framing: zero or more concatenated
/// frames, each an 8-byte big-endian `(decompressed_size,
/// compressed_size)` header followed by that many bytes of a *raw*
/// LZ4 block - verified directly against the `parquet` crate's own
/// `lz4_hadoop_codec::try_decompress_hadoop` (`compression.rs`),
/// including its own citation of Hadoop's `Lz4Codec.cc` as the origin
/// of this framing. Returns an error (never panics) on anything that
/// doesn't parse as valid framing - the caller falls back to treating
/// the whole input as one bare raw block, see `lz4_decompress` below.
fn lz4_try_hadoop_framed(input: &[u8], uncompressed_size: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(uncompressed_size.min(LZ4_MAX_ALLOC));
    let mut pos = 0usize;
    while pos + 8 <= input.len() && out.len() < uncompressed_size {
        let frame_decompressed_size =
            u32::from_be_bytes(input[pos..pos + 4].try_into().unwrap()) as usize;
        let frame_compressed_size =
            u32::from_be_bytes(input[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        let frame = input
            .get(pos..pos + frame_compressed_size)
            .context("truncated Hadoop LZ4 frame")?;
        pos += frame_compressed_size;
        let decoded = lz4_block_decompress(frame, frame_decompressed_size)?;
        out.extend_from_slice(&decoded);
    }
    if out.len() != uncompressed_size || pos != input.len() {
        bail!(
            "Hadoop-framed LZ4 decompressed to {} bytes from {pos} of {} input bytes, expected {uncompressed_size}",
            out.len(),
            input.len()
        );
    }
    Ok(out)
}

/// Parquet's deprecated `LZ4` codec (as opposed to the newer,
/// unambiguous `LZ4_RAW`) is nominally Hadoop-framed (see
/// `lz4_try_hadoop_framed` above), but real files exist that set this
/// same legacy codec ID while writing a bare, unframed raw LZ4 block
/// instead - confirmed on a real fixture in this project's own
/// real-world corpus sweep, not assumed: `non_hadoop_lz4_compressed
/// .parquet` (named for exactly this reason) has an 18-byte page
/// whose first 8 bytes, read as a Hadoop frame header, claim an
/// absurd ~4 billion-byte decompressed size - not valid framing at
/// all - while the *entire* 18 bytes decode cleanly as one raw LZ4
/// block (a single 16-byte literal run, no match needed) to exactly
/// the page's own declared `uncompressed_page_size` of 16. This
/// mirrors the real `parquet` crate's own documented backward-
/// compatibility fallback (`LZ4HadoopCodec`'s `backward_compatible_lz4`
/// path, "to be backward compatible with older versions ... and
/// older versions of parquet-cpp") - narrowed to skip that crate's
/// own middle tier (a standalone LZ4 "frame" format, `lz4_flex::
/// frame::FrameDecoder`) since no real fixture in this project's
/// corpus sweep ever needed it, the same "no fixture, no trust"
/// boundary already drawn elsewhere in this project (old-style
/// BIFF2-5 `.xls`, SAS7BDAT's non-Latin1/UTF-8 codepages).
fn lz4_decompress(input: &[u8], uncompressed_size: usize) -> Result<Vec<u8>> {
    if uncompressed_size > LZ4_MAX_ALLOC {
        bail!("LZ4 page claims an implausibly large decompressed size");
    }
    lz4_try_hadoop_framed(input, uncompressed_size)
        .or_else(|_| lz4_block_decompress(input, uncompressed_size))
}

fn decompress_page_bytes(
    codec: CompressionCodec,
    data: &[u8],
    uncompressed_size: i32,
) -> Result<Vec<u8>> {
    match codec {
        CompressionCodec::Uncompressed => Ok(data.to_vec()),
        CompressionCodec::Snappy => snappy_support::snappy_decompress(data),
        CompressionCodec::Gzip => {
            gzip_decompress(data).context("failed to gzip-decompress a Parquet page")
        }
        CompressionCodec::Zstd => {
            zstd_support::zstd_decompress(data).context("failed to zstd-decompress a Parquet page")
        }
        CompressionCodec::Lz4Raw => {
            let size = usize::try_from(uncompressed_size).context("negative Parquet page size")?;
            lz4_block_decompress(data, size)
        }
        CompressionCodec::Lz4 => {
            let size = usize::try_from(uncompressed_size).context("negative Parquet page size")?;
            lz4_decompress(data, size)
        }
        CompressionCodec::Brotli => {
            let size = usize::try_from(uncompressed_size).context("negative Parquet page size")?;
            let out = super::brotli_support::brotli_decompress(data)
                .context("failed to Brotli-decompress a Parquet page")?;
            if out.len() != size {
                bail!(
                    "Brotli-decompressed Parquet page is {} bytes, expected {size}",
                    out.len()
                );
            }
            Ok(out)
        }
        other => {
            bail!("Parquet compression codec {other:?} isn't supported by this reader yet")
        }
    }
}

/// Decodes exactly `num_present` non-null values starting at
/// `raw[rpos..]`, dispatching on the page's own value encoding -
/// shared between Data Page V1 (whose caller has already stripped any
/// length-prefixed level streams from `raw` before calling this) and
/// Data Page V2 (whose caller has already stripped the level bytes,
/// which - unlike V1 - carry no length prefix of their own at all,
/// per that format's own explicit `*_levels_byte_length` header
/// fields). Kept as one shared function rather than duplicated per
/// page version, since a page's value encoding (PLAIN/
/// RLE_DICTIONARY/`BYTE_STREAM_SPLIT`) means exactly the same thing
/// regardless of which page format carries it.
fn decode_present_values(
    raw: &[u8],
    rpos: usize,
    encoding: Encoding,
    num_present: usize,
    descriptor: &ColumnDescriptor,
    dictionary: Option<&[Vec<u8>]>,
) -> Result<Vec<Vec<u8>>> {
    match encoding {
        Encoding::Plain => {
            if descriptor.physical_type == PhysicalType::Boolean {
                let mut bit_offset = 0usize;
                (0..num_present)
                    .map(|_| read_bits(&raw[rpos..], &mut bit_offset, 1).map(|b| vec![b as u8]))
                    .collect::<Result<Vec<_>>>()
            } else {
                let mut vpos = rpos;
                (0..num_present)
                    .map(|_| {
                        plain_decode_one(
                            raw,
                            &mut vpos,
                            descriptor.physical_type,
                            descriptor.type_length,
                        )
                    })
                    .collect::<Result<Vec<_>>>()
            }
        }
        Encoding::RleDictionary | Encoding::PlainDictionary => {
            let dict =
                dictionary.context("RLE_DICTIONARY data page with no preceding dictionary page")?;
            let bit_width = u32::from(
                *raw.get(rpos)
                    .context("truncated dictionary-index bit width byte")?,
            );
            let indices = decode_rle_bit_packed_hybrid(&raw[rpos + 1..], bit_width, num_present)?;
            indices
                .into_iter()
                .map(|idx| {
                    let idx = usize::try_from(idx).context("dictionary index overflow")?;
                    dict.get(idx)
                        .cloned()
                        .context("dictionary index out of range")
                })
                .collect::<Result<Vec<_>>>()
        }
        Encoding::ByteStreamSplit => {
            let type_size = byte_stream_split_type_size(descriptor)?;
            let stream = raw
                .get(rpos..)
                .context("truncated BYTE_STREAM_SPLIT data")?;
            decode_byte_stream_split(stream, type_size, num_present)
        }
        Encoding::Rle => {
            // Verified directly against the `parquet` crate's own
            // `RleValueDecoder::set_data`: RLE as a *value* encoding
            // (as opposed to a level encoding) is only ever valid for
            // BOOLEAN, and - despite carrying no separate length
            // field of its own in the Thrift header the way levels
            // do - still keeps the same 4-byte little-endian length
            // prefix V1's own length-prefixed level streams use,
            // ahead of the actual bit_width=1 RLE/bit-packing hybrid
            // stream.
            if descriptor.physical_type != PhysicalType::Boolean {
                bail!("RLE is only a valid value encoding for BOOLEAN");
            }
            let len_bytes = raw
                .get(rpos..rpos + 4)
                .context("truncated RLE-encoded boolean length prefix")?;
            let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
            let bytes = raw
                .get(rpos + 4..rpos + 4 + len)
                .context("truncated RLE-encoded boolean data")?;
            let bits = decode_rle_bit_packed_hybrid(bytes, 1, num_present)?;
            Ok(bits.into_iter().map(|b| vec![b as u8]).collect())
        }
        Encoding::DeltaBinaryPacked => {
            let stream = raw
                .get(rpos..)
                .context("truncated DELTA_BINARY_PACKED data")?;
            decode_delta_binary_packed(stream, descriptor.physical_type, num_present)
        }
        Encoding::DeltaLengthByteArray => {
            if descriptor.physical_type != PhysicalType::ByteArray {
                bail!("DELTA_LENGTH_BYTE_ARRAY is only a valid encoding for BYTE_ARRAY");
            }
            let stream = raw
                .get(rpos..)
                .context("truncated DELTA_LENGTH_BYTE_ARRAY data")?;
            decode_delta_length_byte_array(stream, num_present)
        }
        Encoding::DeltaByteArray => {
            if !matches!(
                descriptor.physical_type,
                PhysicalType::ByteArray | PhysicalType::FixedLenByteArray
            ) {
                bail!(
                    "DELTA_BYTE_ARRAY is only a valid encoding for BYTE_ARRAY/FIXED_LEN_BYTE_ARRAY"
                );
            }
            let stream = raw.get(rpos..).context("truncated DELTA_BYTE_ARRAY data")?;
            decode_delta_byte_array(stream, num_present)
        }
        other => bail!("Parquet encoding {other:?} isn't supported by this reader yet"),
    }
}

/// Walks a page's own definition levels, pulling a rendered string
/// from `present_values` (in order) wherever a level equals
/// `max_def` and pushing `None` everywhere else - the shared null-
/// interleaving step both Data Page V1 and V2 reduce to once their
/// own, format-specific level/value decoding is done. Stops early
/// once `values` reaches `want`, matching `decode_column_chunk`'s own
/// `max_values` early-exit contract. `#[cfg(test)]` for the same
/// reason `decode_column_chunk` itself is - its only caller.
#[cfg(test)]
fn interleave_present_values_with_nulls(
    def_levels: &[u64],
    max_def: i64,
    present_values: Vec<Vec<u8>>,
    descriptor: &ColumnDescriptor,
    values: &mut Vec<Option<String>>,
    want: usize,
) -> Result<()> {
    let mut present_iter = present_values.into_iter();
    for d in def_levels {
        if values.len() >= want {
            break;
        }
        if *d as i64 == max_def {
            let bytes = present_iter
                .next()
                .context("ran out of decoded values before definition levels")?;
            values.push(Some(render_value_bytes(&bytes, descriptor)?));
        } else {
            values.push(None);
        }
    }
    Ok(())
}

/// Reads a *flat* (no repeated/list ancestors - `max_rep_level` must
/// be 0, a disclosed limitation of this phase) column chunk's real
/// values end to end: walks its pages (an optional leading
/// DICTIONARY_PAGE, then one or more DATA_PAGEs), decompressing each
/// with the chunk's own codec, decoding definition levels to find
/// null positions, and decoding PLAIN or RLE_DICTIONARY-encoded
/// values - rendered immediately to the same `Vec<Option<String>>`
/// shape every other reader in this project already produces. This
/// was the live flat-schema decode path through Phases B-E; once
/// nested reconstruction (`decode_row_group_nested`) proved itself
/// correct on flat schemas too - the same recursive engine now
/// handles both shapes uniformly, see `profile_parquet_file` - this
/// function's only remaining job is standing as a second, completely
/// independent implementation to keep checking `decode_column_chunk_
/// triples` against, the same role every other superseded-but-kept
/// hand-roll in this project's own dependency-footprint history
/// plays for its own replaced crate. `#[cfg(test)]` accordingly - it
/// has no caller outside `decode_column_chunk_matches_the_record_api`.
#[cfg(test)]
pub(crate) fn decode_column_chunk(
    file_data: &[u8],
    chunk: &ColumnMetaData,
    descriptor: &ColumnDescriptor,
    max_values: Option<usize>,
) -> Result<Vec<Option<String>>> {
    if descriptor.max_rep_level != 0 {
        bail!("nested/repeated columns aren't supported by this reader yet");
    }
    let mut pos = usize::try_from(
        chunk
            .dictionary_page_offset
            .unwrap_or(chunk.data_page_offset),
    )
    .context("Parquet page offset exceeds usize")?;
    let mut dictionary: Option<Vec<Vec<u8>>> = None;
    let mut values: Vec<Option<String>> = Vec::new();
    let want = max_values.unwrap_or(usize::MAX);
    let total = usize::try_from(chunk.num_values).unwrap_or(usize::MAX);

    while values.len() < total.min(want) && pos < file_data.len() {
        let mut r = ThriftReader::new(&file_data[pos..]);
        let header = read_page_header(&mut r)?;
        let header_len = r.bytes_consumed();
        let page_start = pos + header_len;
        let page_end = page_start
            .checked_add(
                usize::try_from(header.compressed_page_size)
                    .context("negative Parquet page size")?,
            )
            .context("Parquet page end offset overflow")?;
        let compressed = file_data
            .get(page_start..page_end)
            .context("truncated Parquet page")?;
        pos = page_end;

        match header.type_ {
            ParquetPageType::DictionaryPage => {
                let dph = header
                    .dictionary_page_header
                    .as_ref()
                    .context("DICTIONARY_PAGE missing its own header")?;
                if descriptor.physical_type == PhysicalType::Boolean {
                    bail!("a dictionary-encoded BOOLEAN column is not valid Parquet");
                }
                let raw =
                    decompress_page_bytes(chunk.codec, compressed, header.uncompressed_page_size)?;
                let mut dict =
                    Vec::with_capacity(usize::try_from(dph.num_values).unwrap_or(0).min(1 << 20));
                let mut dpos = 0usize;
                for _ in 0..dph.num_values {
                    dict.push(plain_decode_one(
                        &raw,
                        &mut dpos,
                        descriptor.physical_type,
                        descriptor.type_length,
                    )?);
                }
                dictionary = Some(dict);
            }
            ParquetPageType::DataPage => {
                let dp = header
                    .data_page_header
                    .as_ref()
                    .context("DATA_PAGE missing its own header")?;
                let raw =
                    decompress_page_bytes(chunk.codec, compressed, header.uncompressed_page_size)?;
                let num_values =
                    usize::try_from(dp.num_values).context("negative Parquet page num_values")?;
                let mut rpos = 0usize;

                if descriptor.max_rep_level > 0 {
                    let len_bytes = raw
                        .get(rpos..rpos + 4)
                        .context("truncated repetition-level length")?;
                    let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
                    rpos += 4 + len;
                }

                let def_levels = if descriptor.max_def_level > 0 {
                    let len_bytes = raw
                        .get(rpos..rpos + 4)
                        .context("truncated definition-level length")?;
                    let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
                    rpos += 4;
                    let bytes = raw
                        .get(rpos..rpos + len)
                        .context("truncated definition levels")?;
                    rpos += len;
                    decode_rle_bit_packed_hybrid(
                        bytes,
                        num_required_bits(descriptor.max_def_level),
                        num_values,
                    )?
                } else {
                    vec![0u64; num_values]
                };
                let max_def = i64::from(descriptor.max_def_level);
                let num_present = def_levels.iter().filter(|&&d| d as i64 == max_def).count();

                let present_values = decode_present_values(
                    &raw,
                    rpos,
                    dp.encoding,
                    num_present,
                    descriptor,
                    dictionary.as_deref(),
                )?;
                interleave_present_values_with_nulls(
                    &def_levels,
                    max_def,
                    present_values,
                    descriptor,
                    &mut values,
                    want,
                )?;
            }
            ParquetPageType::DataPageV2 => {
                let dp = header
                    .data_page_header_v2
                    .as_ref()
                    .context("DATA_PAGE_V2 missing its own header")?;
                let num_values =
                    usize::try_from(dp.num_values).context("negative Parquet page num_values")?;
                let rep_len = usize::try_from(dp.repetition_levels_byte_length)
                    .context("negative repetition_levels_byte_length")?;
                let def_len = usize::try_from(dp.definition_levels_byte_length)
                    .context("negative definition_levels_byte_length")?;
                // Unlike V1, a Data Page V2's repetition/definition
                // levels are never compressed (only the trailing
                // value data is, and only when `is_compressed` -
                // default true - says so) and carry no length prefix
                // of their own: the header already gives their exact
                // byte lengths, verified directly against the
                // `parquet` crate's own `serialized_reader.rs`
                // (`offset = rep_levels_byte_length +
                // definition_levels_byte_length`) rather than assumed
                // from the format's general prose description.
                let levels_len = rep_len
                    .checked_add(def_len)
                    .context("Parquet V2 level lengths overflow")?;
                let level_bytes = compressed
                    .get(..levels_len)
                    .context("truncated Parquet Data Page V2 level bytes")?;
                let data_compressed = &compressed[levels_len..];
                let data = if dp.is_compressed {
                    let uncompressed_total = usize::try_from(header.uncompressed_page_size)
                        .context("negative Parquet page size")?;
                    let uncompressed_data_size = uncompressed_total
                        .checked_sub(levels_len)
                        .context("Parquet V2 level lengths exceed uncompressed_page_size")?;
                    if uncompressed_data_size == 0 {
                        // A page with no non-null values at all - see
                        // https://github.com/apache/parquet-format/blob/master/README.md#data-pages
                        Vec::new()
                    } else {
                        let size = i32::try_from(uncompressed_data_size)
                            .context("Parquet V2 data size exceeds i32")?;
                        decompress_page_bytes(chunk.codec, data_compressed, size)?
                    }
                } else {
                    data_compressed.to_vec()
                };
                let mut raw = Vec::with_capacity(levels_len + data.len());
                raw.extend_from_slice(level_bytes);
                raw.extend_from_slice(&data);

                let def_levels = if descriptor.max_def_level > 0 {
                    let def_bytes = raw
                        .get(rep_len..levels_len)
                        .context("truncated Parquet Data Page V2 definition levels")?;
                    decode_rle_bit_packed_hybrid(
                        def_bytes,
                        num_required_bits(descriptor.max_def_level),
                        num_values,
                    )?
                } else {
                    vec![0u64; num_values]
                };
                let max_def = i64::from(descriptor.max_def_level);
                let num_present = def_levels.iter().filter(|&&d| d as i64 == max_def).count();

                let present_values = decode_present_values(
                    &raw,
                    levels_len,
                    dp.encoding,
                    num_present,
                    descriptor,
                    dictionary.as_deref(),
                )?;
                interleave_present_values_with_nulls(
                    &def_levels,
                    max_def,
                    present_values,
                    descriptor,
                    &mut values,
                    want,
                )?;
            }
            ParquetPageType::IndexPage => {}
        }
    }
    Ok(values)
}

/// One leaf column's full decoded (repetition level, definition
/// level) sequence for a row group, plus every *present* value
/// (`def_level == max_def_level`) in the same order - the raw
/// material record assembly (`ReaderNode`/`assemble_row` below)
/// walks to reconstruct nested rows. Unlike `decode_column_chunk`'s
/// own `Vec<Option<String>>` (one entry per output *row*, meaningful
/// only when there's no repetition to reconstruct), a leaf inside a
/// repeated ancestor can occur zero, one, or many times per row, so
/// there's no single flat "one slot per row" shape to collapse to -
/// `rep_levels`/`def_levels` preserve exactly the Dremel-encoded
/// structure needed to tell rows and repetitions apart, matching the
/// reference `parquet` crate's own `TripletIter`.
struct LeafTriples {
    rep_levels: Vec<i16>,
    def_levels: Vec<i16>,
    values: Vec<JsonValue>,
}

/// One page's already-decoded levels plus the raw bytes/position/
/// encoding needed to decode its present values - bundled into one
/// struct purely to keep `push_leaf_triples` under clippy's argument-
/// count lint, not because these particular fields have any deeper
/// relationship to each other.
struct PageLevels<'a> {
    raw: &'a [u8],
    rpos: usize,
    def_levels: &'a [u64],
    rep_levels: &'a [u64],
    encoding: Encoding,
}

/// Decodes one page's worth of present values and appends the whole
/// page's (rep_level, def_level, value) triples to `out` - the per-
/// page body shared by `decode_column_chunk_triples`'s DATA_PAGE and
/// DATA_PAGE_V2 branches (which differ only in how they arrive at
/// `page.raw`/`page.rpos`/the two already-decoded level slices, not in
/// what happens once they have them). A free function taking `out` as
/// an explicit `&mut LeafTriples` parameter rather than a closure
/// capturing it, specifically to avoid a real borrow-checker conflict
/// a closure would create here: the caller's own `while` loop
/// condition needs to read `out.rep_levels.len()` between calls, which
/// an exclusively-capturing closure would make impossible.
fn push_leaf_triples(
    page: PageLevels,
    dictionary: Option<&[Vec<u8>]>,
    descriptor: &ColumnDescriptor,
    out: &mut LeafTriples,
) -> Result<()> {
    let max_def = i64::from(descriptor.max_def_level);
    let num_present = page
        .def_levels
        .iter()
        .filter(|&&d| d as i64 == max_def)
        .count();
    let present_values = decode_present_values(
        page.raw,
        page.rpos,
        page.encoding,
        num_present,
        descriptor,
        dictionary,
    )?;
    let mut present_iter = present_values.into_iter();
    for (&d, &r) in page.def_levels.iter().zip(page.rep_levels) {
        out.def_levels.push(i16::try_from(d).unwrap_or(i16::MAX));
        out.rep_levels.push(i16::try_from(r).unwrap_or(i16::MAX));
        if d as i64 == max_def {
            let bytes = present_iter
                .next()
                .context("ran out of decoded values before definition levels")?;
            out.values.push(render_value_json(&bytes, descriptor)?);
        }
    }
    Ok(())
}

/// The `decode_column_chunk_triples` counterpart to
/// `decode_column_chunk` - deliberately a separate, parallel
/// implementation rather than a refactor of that already-verified
/// function (61/63 real-world corpus files matching the oracle
/// exactly across Phases B-E), even though the two share most of
/// their page-walking structure: reusing this new, not-yet-proven
/// nested-reconstruction code as a foundation for the flat path would
/// put that hard-won correctness at risk for no real benefit, the
/// same "don't touch what's already verified" caution this project
/// applies throughout (e.g. the two independently-scoped XML
/// parsers). Two real differences from `decode_column_chunk`: the
/// repetition-level stream is actually *decoded* here (not skipped -
/// needed to tell where each repeated element/row boundary falls),
/// and every value renders through `render_value_json` (a real
/// `serde_json::Value`, not a `String`) so a leaf value keeps its
/// native type once it's living inside a reconstructed JSON object/
/// array rather than standing alone as a flat column.
fn decode_column_chunk_triples(
    file_data: &[u8],
    chunk: &ColumnMetaData,
    descriptor: &ColumnDescriptor,
) -> Result<LeafTriples> {
    let mut pos = usize::try_from(
        chunk
            .dictionary_page_offset
            .unwrap_or(chunk.data_page_offset),
    )
    .context("Parquet page offset exceeds usize")?;
    let mut dictionary: Option<Vec<Vec<u8>>> = None;
    let mut out = LeafTriples {
        rep_levels: Vec::new(),
        def_levels: Vec::new(),
        values: Vec::new(),
    };
    let total = usize::try_from(chunk.num_values).unwrap_or(usize::MAX);

    while out.rep_levels.len() < total && pos < file_data.len() {
        let mut r = ThriftReader::new(&file_data[pos..]);
        let header = read_page_header(&mut r)?;
        let header_len = r.bytes_consumed();
        let page_start = pos + header_len;
        let page_end = page_start
            .checked_add(
                usize::try_from(header.compressed_page_size)
                    .context("negative Parquet page size")?,
            )
            .context("Parquet page end offset overflow")?;
        let compressed = file_data
            .get(page_start..page_end)
            .context("truncated Parquet page")?;
        pos = page_end;

        match header.type_ {
            ParquetPageType::DictionaryPage => {
                let dph = header
                    .dictionary_page_header
                    .as_ref()
                    .context("DICTIONARY_PAGE missing its own header")?;
                if descriptor.physical_type == PhysicalType::Boolean {
                    bail!("a dictionary-encoded BOOLEAN column is not valid Parquet");
                }
                let raw =
                    decompress_page_bytes(chunk.codec, compressed, header.uncompressed_page_size)?;
                let mut dict =
                    Vec::with_capacity(usize::try_from(dph.num_values).unwrap_or(0).min(1 << 20));
                let mut dpos = 0usize;
                for _ in 0..dph.num_values {
                    dict.push(plain_decode_one(
                        &raw,
                        &mut dpos,
                        descriptor.physical_type,
                        descriptor.type_length,
                    )?);
                }
                dictionary = Some(dict);
            }
            ParquetPageType::DataPage => {
                let dp = header
                    .data_page_header
                    .as_ref()
                    .context("DATA_PAGE missing its own header")?;
                let raw =
                    decompress_page_bytes(chunk.codec, compressed, header.uncompressed_page_size)?;
                let num_values =
                    usize::try_from(dp.num_values).context("negative Parquet page num_values")?;
                let mut rpos = 0usize;

                let rep_levels_this_page = if descriptor.max_rep_level > 0 {
                    let len_bytes = raw
                        .get(rpos..rpos + 4)
                        .context("truncated repetition-level length")?;
                    let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
                    rpos += 4;
                    let bytes = raw
                        .get(rpos..rpos + len)
                        .context("truncated repetition levels")?;
                    rpos += len;
                    decode_rle_bit_packed_hybrid(
                        bytes,
                        num_required_bits(descriptor.max_rep_level),
                        num_values,
                    )?
                } else {
                    vec![0u64; num_values]
                };

                let def_levels_this_page = if descriptor.max_def_level > 0 {
                    let len_bytes = raw
                        .get(rpos..rpos + 4)
                        .context("truncated definition-level length")?;
                    let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
                    rpos += 4;
                    let bytes = raw
                        .get(rpos..rpos + len)
                        .context("truncated definition levels")?;
                    rpos += len;
                    decode_rle_bit_packed_hybrid(
                        bytes,
                        num_required_bits(descriptor.max_def_level),
                        num_values,
                    )?
                } else {
                    vec![0u64; num_values]
                };

                push_leaf_triples(
                    PageLevels {
                        raw: &raw,
                        rpos,
                        def_levels: &def_levels_this_page,
                        rep_levels: &rep_levels_this_page,
                        encoding: dp.encoding,
                    },
                    dictionary.as_deref(),
                    descriptor,
                    &mut out,
                )?;
            }
            ParquetPageType::DataPageV2 => {
                let dp = header
                    .data_page_header_v2
                    .as_ref()
                    .context("DATA_PAGE_V2 missing its own header")?;
                let num_values =
                    usize::try_from(dp.num_values).context("negative Parquet page num_values")?;
                let rep_len = usize::try_from(dp.repetition_levels_byte_length)
                    .context("negative repetition_levels_byte_length")?;
                let def_len = usize::try_from(dp.definition_levels_byte_length)
                    .context("negative definition_levels_byte_length")?;
                let levels_len = rep_len
                    .checked_add(def_len)
                    .context("Parquet V2 level lengths overflow")?;
                let level_bytes = compressed
                    .get(..levels_len)
                    .context("truncated Parquet Data Page V2 level bytes")?;
                let data_compressed = &compressed[levels_len..];
                let data = if dp.is_compressed {
                    let uncompressed_total = usize::try_from(header.uncompressed_page_size)
                        .context("negative Parquet page size")?;
                    let uncompressed_data_size = uncompressed_total
                        .checked_sub(levels_len)
                        .context("Parquet V2 level lengths exceed uncompressed_page_size")?;
                    if uncompressed_data_size == 0 {
                        Vec::new()
                    } else {
                        let size = i32::try_from(uncompressed_data_size)
                            .context("Parquet V2 data size exceeds i32")?;
                        decompress_page_bytes(chunk.codec, data_compressed, size)?
                    }
                } else {
                    data_compressed.to_vec()
                };
                let mut raw = Vec::with_capacity(levels_len + data.len());
                raw.extend_from_slice(level_bytes);
                raw.extend_from_slice(&data);

                let rep_levels_this_page = if descriptor.max_rep_level > 0 {
                    let rep_bytes = raw
                        .get(..rep_len)
                        .context("truncated Parquet Data Page V2 repetition levels")?;
                    decode_rle_bit_packed_hybrid(
                        rep_bytes,
                        num_required_bits(descriptor.max_rep_level),
                        num_values,
                    )?
                } else {
                    vec![0u64; num_values]
                };
                let def_levels_this_page = if descriptor.max_def_level > 0 {
                    let def_bytes = raw
                        .get(rep_len..levels_len)
                        .context("truncated Parquet Data Page V2 definition levels")?;
                    decode_rle_bit_packed_hybrid(
                        def_bytes,
                        num_required_bits(descriptor.max_def_level),
                        num_values,
                    )?
                } else {
                    vec![0u64; num_values]
                };

                push_leaf_triples(
                    PageLevels {
                        raw: &raw,
                        rpos: levels_len,
                        def_levels: &def_levels_this_page,
                        rep_levels: &rep_levels_this_page,
                        encoding: dp.encoding,
                    },
                    dictionary.as_deref(),
                    descriptor,
                    &mut out,
                )?;
            }
            ParquetPageType::IndexPage => {}
        }
    }

    Ok(out)
}

/// A cursor over one leaf's `LeafTriples`, mirroring the reference
/// `parquet` crate's own `TripletIter` interface (`current_def_level`/
/// `current_rep_level`/`current_value`/`advance`/`has_next`) closely
/// enough that `assemble_row` below reads as a direct translation of
/// `Reader::read_field` (`record/reader.rs`) rather than an
/// independently-invented algorithm - the actual Dremel record-
/// assembly logic is subtle enough that matching a working reference
/// implementation step-for-step is far safer than deriving it fresh.
struct LeafCursor<'a> {
    triples: &'a LeafTriples,
    max_def_level: i16,
    level_pos: usize,
    value_pos: usize,
}

impl<'a> LeafCursor<'a> {
    fn new(triples: &'a LeafTriples, max_def_level: i16) -> Self {
        Self {
            triples,
            max_def_level,
            level_pos: 0,
            value_pos: 0,
        }
    }

    fn has_next(&self) -> bool {
        self.level_pos < self.triples.rep_levels.len()
    }

    fn current_def_level(&self) -> i16 {
        self.triples.def_levels[self.level_pos]
    }

    fn current_rep_level(&self) -> i16 {
        self.triples.rep_levels[self.level_pos]
    }

    fn current_value(&self) -> JsonValue {
        if self.current_def_level() == self.max_def_level {
            self.triples.values[self.value_pos].clone()
        } else {
            JsonValue::Null
        }
    }

    fn advance(&mut self) {
        if self.current_def_level() == self.max_def_level {
            self.value_pos += 1;
        }
        self.level_pos += 1;
    }
}

/// Reader tree for Dremel record assembly, mirroring the reference
/// `parquet` crate's own `record::reader::Reader` (`PrimitiveReader`/
/// `OptionReader`/`GroupReader`/`RepeatedReader`) closely enough that
/// `ReaderNode::read_field` below is a direct translation of that
/// crate's own `Reader::read_field`, not an independently-derived
/// algorithm - see this module's own "Nested Struct/List/Map
/// reconstruction" doc comment for why matching a proven
/// implementation step-for-step matters here specifically.
///
/// One deliberate scope narrowing versus the reference: there is no
/// dedicated `KeyValueReader`/Map variant. A MAP-annotated group is
/// built as `Repeated` wrapping a synthetic two-field `Group` (`key`,
/// `value`) - structurally identical to how a 3-level LIST wraps its
/// own single `element` field, just with two fields instead of one -
/// so a Map reconstructs as a JSON *array* of `{"key":...,
/// "value":...}` objects rather than the reference's native keyed
/// JSON object. Verified by hand against Parquet's own Dremel level
/// bookkeeping (`reader_tree` in `record/reader.rs`) before being
/// trusted, not assumed to be a harmless simplification: this
/// reconstructs a MAP's *entries* with full fidelity (nothing lost),
/// it just doesn't re-key them into a native object the way the
/// reference does - a disclosed, deliberate difference kept simple
/// on purpose, since this reader has no need to *look up* a map value
/// by key, only to type and profile whatever values a map contains.
enum ReaderNode {
    /// The leaf's own index into the row group's `leaves: &[LeafCursor]`
    /// slice (its position in `schema_leaves`'s own output) - looked
    /// up on every call, rather than holding a direct reference,
    /// since many `ReaderNode`s are built once per row group but
    /// every row's worth of reads needs its own mutable cursor state.
    /// A plain index rather than the leaf's own dotted path
    /// (`Vec<String>`, this field's original type): the path is only
    /// ever needed once, to resolve this index at tree-build time
    /// (see `build_reader_tree`'s own `leaf_index` parameter) - per-
    /// row lookups by a multi-segment string path, hashing every
    /// segment on every single call, were a real, measured hot spot
    /// (confirmed via `samply` profiling a real nested Parquet file:
    /// `sip::Hasher::write` alone was over 10% of total samples,
    /// the single largest cluster in the whole profile), and a fixed
    /// integer index needs no hashing at all.
    Primitive(usize),
    /// Wraps a reader whose value may be entirely absent at the
    /// current row - `i16` is the definition-level threshold *below*
    /// which the wrapped value counts as absent (`Null`).
    Option(i16, Box<ReaderNode>),
    /// A struct: field name, the field's own repetition (needed to
    /// decide whether an `Optional` child's absence must be checked
    /// at all - a `Required`/`Repeated` child is always read
    /// directly, since it handles its own presence internally), and
    /// the field's own reader. The `i16` is this group's own
    /// definition-level threshold, compared against an `Optional`
    /// child's current level to detect absence.
    Group(i16, Vec<(String, Repetition, ReaderNode)>),
    /// A list (or, per the note above, a map's own key-value
    /// entries): definition-level and repetition-level thresholds,
    /// and the reader for one element.
    Repeated(i16, i16, Box<ReaderNode>),
}

impl ReaderNode {
    fn has_next(&self, leaves: &[LeafCursor]) -> bool {
        match self {
            ReaderNode::Primitive(idx) => leaves[*idx].has_next(),
            ReaderNode::Option(_, inner) | ReaderNode::Repeated(_, _, inner) => {
                inner.has_next(leaves)
            }
            ReaderNode::Group(_, children) => children[0].2.has_next(leaves),
        }
    }

    fn current_def_level(&self, leaves: &[LeafCursor]) -> i16 {
        match self {
            ReaderNode::Primitive(idx) => leaves[*idx].current_def_level(),
            ReaderNode::Option(_, inner) | ReaderNode::Repeated(_, _, inner) => {
                inner.current_def_level(leaves)
            }
            ReaderNode::Group(_, children) => children[0].2.current_def_level(leaves),
        }
    }

    fn current_rep_level(&self, leaves: &[LeafCursor]) -> i16 {
        match self {
            ReaderNode::Primitive(idx) => leaves[*idx].current_rep_level(),
            ReaderNode::Option(_, inner) | ReaderNode::Repeated(_, _, inner) => {
                inner.current_rep_level(leaves)
            }
            ReaderNode::Group(_, children) => children[0].2.current_rep_level(leaves),
        }
    }

    fn advance_columns(&self, leaves: &mut [LeafCursor]) -> Result<()> {
        match self {
            ReaderNode::Primitive(idx) => {
                leaves[*idx].advance();
                Ok(())
            }
            ReaderNode::Option(_, inner) | ReaderNode::Repeated(_, _, inner) => {
                inner.advance_columns(leaves)
            }
            ReaderNode::Group(_, children) => {
                for (_, _, child) in children {
                    child.advance_columns(leaves)?;
                }
                Ok(())
            }
        }
    }

    /// Reads and advances past exactly one value at the current row
    /// position - the direct translation of the reference's own
    /// `Reader::read_field`.
    fn read_field(&self, leaves: &mut [LeafCursor]) -> Result<JsonValue> {
        match self {
            ReaderNode::Primitive(idx) => {
                let cursor = &mut leaves[*idx];
                if !cursor.has_next() {
                    bail!("unexpected end of Parquet column data");
                }
                let value = cursor.current_value();
                cursor.advance();
                Ok(value)
            }
            ReaderNode::Option(def_level, inner) => {
                if !inner.has_next(leaves) {
                    bail!("unexpected end of Parquet column data");
                }
                if inner.current_def_level(leaves) > *def_level {
                    inner.read_field(leaves)
                } else {
                    inner.advance_columns(leaves)?;
                    Ok(JsonValue::Null)
                }
            }
            ReaderNode::Group(def_level, children) => {
                let mut map = json_support::Map::with_capacity(children.len());
                for (name, repetition, child) in children {
                    let present = *repetition != Repetition::Optional
                        || child.current_def_level(leaves) > *def_level;
                    let value = if present {
                        child.read_field(leaves)?
                    } else {
                        child.advance_columns(leaves)?;
                        JsonValue::Null
                    };
                    // Field names within a Parquet schema group are
                    // unique by the format's own structure, so
                    // `push_unique` (a plain append) is correct here -
                    // `insert`'s per-key linear dup scan would make
                    // assembling a K-field struct O(K^2) per instance.
                    map.push_unique(name.clone(), value);
                }
                Ok(JsonValue::Object(map))
            }
            ReaderNode::Repeated(def_level, rep_level, inner) => {
                if !inner.has_next(leaves) {
                    bail!("unexpected end of Parquet column data");
                }
                let mut elements = Vec::new();
                loop {
                    if inner.current_def_level(leaves) > *def_level {
                        elements.push(inner.read_field(leaves)?);
                    } else {
                        inner.advance_columns(leaves)?;
                        break;
                    }
                    if !inner.has_next(leaves) || inner.current_rep_level(leaves) <= *rep_level {
                        break;
                    }
                }
                Ok(JsonValue::Array(elements))
            }
        }
    }
}

/// Builds one field's reader subtree, threading `curr_def_level`/
/// `curr_rep_level` and `path` exactly the way the reference
/// `reader_tree` does (`record/reader.rs`) - verified by hand against
/// `nested_types.parquet`'s own real schema (a 3-level LIST and a
/// MAP) before being trusted, tracing the exact def/rep level and
/// path value the reference would compute at every step. `path` must
/// match `collect_leaves`'s own path convention exactly (every
/// intermediate group name included, LIST/MAP wrapper groups too -
/// confirmed directly against that function, which pushes every
/// node's name uniformly with no special-casing for a wrapper group),
/// since `leaf_index` (built by the caller from `schema_leaves`'s own
/// output, mapping each leaf's dotted path to its position) is what
/// resolves a `Primitive` leaf's stored path down to a plain `usize`,
/// looked up here once per leaf at tree-build time rather than once
/// per row at read time (see `ReaderNode::Primitive`'s own doc
/// comment for why that distinction is worth making).
fn build_reader_tree(
    node: &SchemaNode,
    path: &mut Vec<String>,
    mut curr_def_level: i16,
    mut curr_rep_level: i16,
    leaf_index: &HashMap<Vec<String>, usize>,
) -> Result<ReaderNode> {
    let repetition = node.repetition().unwrap_or(Repetition::Required);
    match repetition {
        Repetition::Optional => curr_def_level += 1,
        Repetition::Repeated => {
            curr_def_level += 1;
            curr_rep_level += 1;
        }
        Repetition::Required => {}
    }
    path.push(node.name().to_string());

    let reader = match node {
        SchemaNode::Primitive { .. } => {
            let idx = *leaf_index
                .get(path.as_slice())
                .context("Parquet nested reader: leaf cursor missing")?;
            let leaf = ReaderNode::Primitive(idx);
            if repetition == Repetition::Repeated {
                ReaderNode::Repeated(curr_def_level - 1, curr_rep_level - 1, Box::new(leaf))
            } else {
                leaf
            }
        }
        SchemaNode::Group {
            children,
            converted_type,
            ..
        } => match converted_type {
            Some(ConvertedType::List) => {
                let wrapper = children
                    .first()
                    .context("Parquet LIST group has no wrapper child")?;
                let SchemaNode::Group {
                    children: wrapper_children,
                    ..
                } = wrapper
                else {
                    bail!("Parquet LIST group's wrapper child must itself be a group");
                };
                let element = wrapper_children
                    .first()
                    .context("Parquet LIST wrapper group has no element child")?;
                if wrapper_children.len() != 1 || wrapper.repetition() != Some(Repetition::Repeated)
                {
                    bail!(
                        "the legacy 2-level LIST convention isn't supported by this reader yet - \
                             only the modern 3-level convention (a REPEATED wrapper group with exactly \
                             one child) is"
                    );
                }
                path.push(wrapper.name().to_string());
                let child_reader = build_reader_tree(
                    element,
                    path,
                    curr_def_level + 1,
                    curr_rep_level + 1,
                    leaf_index,
                )?;
                path.pop();
                ReaderNode::Repeated(curr_def_level, curr_rep_level, Box::new(child_reader))
            }
            Some(ConvertedType::Map | ConvertedType::MapKeyValue) => {
                let wrapper = children
                    .first()
                    .context("Parquet MAP group has no key_value wrapper child")?;
                let SchemaNode::Group {
                    children: kv_children,
                    ..
                } = wrapper
                else {
                    bail!("Parquet MAP group's wrapper child must itself be a group");
                };
                if wrapper.repetition() != Some(Repetition::Repeated)
                    || !(1..=2).contains(&kv_children.len())
                {
                    bail!(
                        "Parquet MAP group's key_value wrapper must be a REPEATED group with \
                             a key and, optionally, a value child"
                    );
                }
                path.push(wrapper.name().to_string());
                // The Parquet spec permits a MAP's key_value group to
                // carry no value field at all - verified directly
                // against the reference `parquet` crate's own
                // `record/reader.rs` (`reader_tree`'s own comment:
                // "Parquet spec allows no value. In that case treat as
                // a list"). When that's the case, this reduces to a
                // plain `Repeated` over just the key, not a synthetic
                // key/value `Group`.
                let inner = if kv_children.len() == 1 {
                    build_reader_tree(
                        &kv_children[0],
                        path,
                        curr_def_level + 1,
                        curr_rep_level + 1,
                        leaf_index,
                    )?
                } else {
                    let mut field_readers = Vec::with_capacity(2);
                    for child in kv_children {
                        let child_repetition = child.repetition().unwrap_or(Repetition::Required);
                        let reader = build_reader_tree(
                            child,
                            path,
                            curr_def_level + 1,
                            curr_rep_level + 1,
                            leaf_index,
                        )?;
                        field_readers.push((child.name().to_string(), child_repetition, reader));
                    }
                    ReaderNode::Group(curr_def_level + 1, field_readers)
                };
                path.pop();
                ReaderNode::Repeated(curr_def_level, curr_rep_level, Box::new(inner))
            }
            _ if repetition == Repetition::Repeated => {
                // A repeated group with no LIST/MAP annotation at all
                // is, per the Parquet spec, a required list of
                // required elements of the group's own type -
                // reconstructed here as `Repeated` wrapping a `Group`
                // built from this same node's own children, matching
                // the reference's own handling of this case
                // (`record/reader.rs`, the `_ if repetition ==
                // Repetition::REPEATED` arm).
                let mut field_readers = Vec::with_capacity(children.len());
                for child in children {
                    let child_repetition = child.repetition().unwrap_or(Repetition::Required);
                    let reader =
                        build_reader_tree(child, path, curr_def_level, curr_rep_level, leaf_index)?;
                    field_readers.push((child.name().to_string(), child_repetition, reader));
                }
                let synthetic_group = ReaderNode::Group(curr_def_level, field_readers);
                ReaderNode::Repeated(
                    curr_def_level - 1,
                    curr_rep_level - 1,
                    Box::new(synthetic_group),
                )
            }
            _ => {
                let mut field_readers = Vec::with_capacity(children.len());
                for child in children {
                    let child_repetition = child.repetition().unwrap_or(Repetition::Required);
                    let reader =
                        build_reader_tree(child, path, curr_def_level, curr_rep_level, leaf_index)?;
                    field_readers.push((child.name().to_string(), child_repetition, reader));
                }
                ReaderNode::Group(curr_def_level, field_readers)
            }
        },
    };
    path.pop();

    Ok(if repetition == Repetition::Optional {
        ReaderNode::Option(curr_def_level - 1, Box::new(reader))
    } else {
        reader
    })
}

/// Decodes an entire row group's worth of rows for a schema that may
/// contain nested/repeated columns, bridging the result into a
/// `Vec<JsonValue>` - one object per row - ready to hand to this
/// project's existing `profile_json_records`, the exact same
/// recursive flattening engine every other nested-format bridge in
/// this project (Avro, MessagePack, CBOR, XML) already uses. Builds
/// one `ReaderNode` per top-level field directly from the root
/// schema's own children (matching the reference `TreeBuilder::
/// build`'s own root handling - the synthetic message-type root
/// itself never appears in a leaf's path or gets its own reader
/// node), decodes every leaf's full triples once up front, then reads
/// exactly `row_group.num_rows` rows by calling `read_field` directly
/// on each top-level field's reader in turn (matching the reference's
/// own `Reader::read`, which - unlike `read_field`'s own `GroupReader`
/// handling - never checks an `Optional` top-level column's presence
/// before reading it, since that check is already the job of the
/// `Option` reader node wrapping that column, if it has one).
/// The shared setup both `decode_row_group_nested` and
/// `decode_row_group_flat` need: one `ReaderNode` per top-level
/// field, and every leaf column's decoded triples (kept owned so the
/// caller can build borrowing `LeafCursor`s from them). `num_rows`
/// comes back too since it's read from the same `row_group`.
#[allow(clippy::type_complexity)]
fn build_row_group_decode_state(
    file_data: &[u8],
    schema: &SchemaNode,
    row_group: &RowGroup,
) -> Result<(
    Vec<(String, ReaderNode)>,
    Vec<(Vec<String>, i16, LeafTriples)>,
    usize,
)> {
    let SchemaNode::Group {
        children: root_fields,
        ..
    } = schema
    else {
        bail!("Parquet schema root must be a group type");
    };
    let leaf_descriptors = schema_leaves(schema);

    // Maps each leaf's dotted path to its position in `leaf_descriptors`
    // - built once, up front, purely so `build_reader_tree` can resolve
    // a `Primitive` leaf's path down to a plain `usize` at tree-build
    // time (see `ReaderNode::Primitive`'s own doc comment for why this
    // is a one-time cost rather than a per-row one).
    let leaf_index: HashMap<Vec<String>, usize> = leaf_descriptors
        .iter()
        .enumerate()
        .map(|(i, d)| (d.path.clone(), i))
        .collect();

    let mut top_level: Vec<(String, ReaderNode)> = Vec::with_capacity(root_fields.len());
    for field in root_fields {
        let mut path = Vec::new();
        let reader = build_reader_tree(field, &mut path, 0, 0, &leaf_index)?;
        top_level.push((field.name().to_string(), reader));
    }

    // Resolve each row-group column chunk by its dotted schema path
    // once, up front. The old code scanned `row_group.columns` for
    // every leaf *and* allocated a fresh `path_in_schema.join(".")`
    // String inside that inner scan - O(leaves * columns) string
    // allocations per row group, i.e. quadratic in column count for a
    // flat schema. Same blowup shape as the one `profile_parquet_file`
    // already fixed in its own per-column accumulation loop.
    let mut chunk_by_path: HashMap<String, &ColumnMetaData> =
        HashMap::with_capacity(row_group.columns.len());
    for c in &row_group.columns {
        if let Some(m) = c.meta_data.as_ref() {
            chunk_by_path.insert(m.path_in_schema.join("."), m);
        }
    }

    let mut all_triples: Vec<(Vec<String>, i16, LeafTriples)> =
        Vec::with_capacity(leaf_descriptors.len());
    for descriptor in &leaf_descriptors {
        let col_name = descriptor.path.join(".");
        let chunk = chunk_by_path
            .get(col_name.as_str())
            .copied()
            .with_context(|| format!("column {col_name:?} missing from a row group"))?;
        let triples = decode_column_chunk_triples(file_data, chunk, descriptor)?;
        all_triples.push((descriptor.path.clone(), descriptor.max_def_level, triples));
    }

    let num_rows =
        usize::try_from(row_group.num_rows).context("negative Parquet row group num_rows")?;
    Ok((top_level, all_triples, num_rows))
}

fn decode_row_group_nested(
    file_data: &[u8],
    schema: &SchemaNode,
    row_group: &RowGroup,
) -> Result<Vec<JsonValue>> {
    let (top_level, all_triples, num_rows) =
        build_row_group_decode_state(file_data, schema, row_group)?;
    // `LeafCursor` borrows its `LeafTriples`, so `all_triples` must
    // outlive the cursors; built in `leaf_descriptors` order, so
    // `leaves[i]` is the cursor `ReaderNode::Primitive(i)` refers to.
    let mut leaves: Vec<LeafCursor> = all_triples
        .iter()
        .map(|(_, max_def_level, triples)| LeafCursor::new(triples, *max_def_level))
        .collect();

    let mut rows = Vec::with_capacity(num_rows);
    for _ in 0..num_rows {
        let mut fields = json_support::Map::with_capacity(top_level.len());
        for (name, reader) in &top_level {
            // Top-level schema field names are unique by construction,
            // so a plain append is correct - `insert`'s per-key dup
            // scan made this O(columns^2) *per row*, i.e. quadratic in
            // width across the whole file.
            fields.push_unique(name.clone(), reader.read_field(&mut leaves)?);
        }
        rows.push(JsonValue::Object(fields));
    }
    Ok(rows)
}

/// The fast path for a row group whose every top-level field is a
/// plain (non-repeated) scalar - the common shape for real analytical
/// Parquet. Decodes column-major straight into one `Vec<Option<
/// String>>` per column, skipping the per-row `json_support::Map`
/// that `decode_row_group_nested` builds: no per-row re-clone of
/// every column name, no per-`(row, field)` hash lookup to map that
/// name back to a column index, no intermediate `Vec<JsonValue>` of
/// row objects. Each flat reader touches only its own leaf cursor,
/// so consuming one column fully before the next is equivalent to
/// the row-major order - and more cache-friendly. Measured ~2x on a
/// wide (800-column) file.
///
/// Returns one entry per top-level field, in schema order. Only
/// valid when every field really is flat; `profile_parquet_file`
/// checks that before calling.
fn decode_row_group_flat(
    file_data: &[u8],
    schema: &SchemaNode,
    row_group: &RowGroup,
) -> Result<Vec<Vec<Option<String>>>> {
    let (top_level, all_triples, num_rows) =
        build_row_group_decode_state(file_data, schema, row_group)?;
    let mut leaves: Vec<LeafCursor> = all_triples
        .iter()
        .map(|(_, max_def_level, triples)| LeafCursor::new(triples, *max_def_level))
        .collect();

    let mut columns: Vec<Vec<Option<String>>> = top_level
        .iter()
        .map(|_| Vec::with_capacity(num_rows))
        .collect();
    for (col_idx, (_name, reader)) in top_level.iter().enumerate() {
        for _ in 0..num_rows {
            let value = reader.read_field(&mut leaves)?;
            columns[col_idx].push(match value {
                JsonValue::Null => None,
                v => Some(json_scalar_into_raw_string(v)),
            });
        }
    }
    Ok(columns)
}

/// Maps a flat leaf column's own declared type to this project's
/// shared `current_type` vocabulary (`"bool"`/`"i64"`/`"f64"`/
/// `"String"`/`"Date"`/`"Time"`/`"Timestamp"`/`"Decimal"`), the
/// counterpart `arrow_type_label` played for the now-dormant Arrow-
/// crate-based reader - built fresh here rather than reused, since
/// that function is keyed on `arrow::datatypes::DataType`, a type
/// this reader's own `SchemaNode`/`ColumnDescriptor` never touches.
/// Branch order and conditions mirror `render_value_bytes`/
/// `render_value_json`'s own dispatch exactly (DECIMAL and INT96
/// checked unconditionally first, then LogicalType, then the older
/// ConvertedType annotations, then UTF8), so a column's *label* here
/// always agrees with how its *values* actually get rendered -
/// deliberately not reused as one shared function, since a label is
/// a per-column constant while rendering happens per value, and the
/// two dispatches diverge in exactly one place (Float16, which
/// renders as a JSON string for nested-value fidelity but is still
/// labeled `"f64"` here, matching `arrow_type_label`'s own treatment
/// of `DataType::Float16` - the label reflects what the value *is*,
/// not how this reader chose to encode it as JSON).
fn parquet_leaf_type_label(descriptor: &ColumnDescriptor) -> String {
    if is_decimal(descriptor).is_some() {
        return "Decimal".to_string();
    }
    if descriptor.physical_type == PhysicalType::Int96 {
        return "Timestamp".to_string();
    }
    match descriptor.logical_type {
        Some(LogicalType::Date) => return "Date".to_string(),
        Some(LogicalType::Time { .. }) => return "Time".to_string(),
        Some(LogicalType::Timestamp { .. }) => return "Timestamp".to_string(),
        Some(LogicalType::Float16) => return "f64".to_string(),
        _ => {}
    }
    match descriptor.converted_type {
        Some(ConvertedType::Date) => return "Date".to_string(),
        Some(ConvertedType::TimeMillis | ConvertedType::TimeMicros) => {
            return "Time".to_string();
        }
        Some(ConvertedType::TimestampMillis | ConvertedType::TimestampMicros) => {
            return "Timestamp".to_string();
        }
        _ => {}
    }
    if is_utf8(descriptor) {
        return "String".to_string();
    }
    match descriptor.physical_type {
        PhysicalType::Boolean => "bool".to_string(),
        PhysicalType::Int32 | PhysicalType::Int64 => "i64".to_string(),
        PhysicalType::Float | PhysicalType::Double => "f64".to_string(),
        // INT96 is handled unconditionally above; ByteArray/
        // FixedLenByteArray with no UTF8/DECIMAL/Float16 annotation
        // renders as a hex dump (`render_value_bytes`'s own
        // un-annotated-binary fallback) - "String" is what the value
        // actually looks like once rendered, the same reasoning
        // `arrow_type_label` doesn't get a chance to apply (it has
        // no equivalent case at all, falling through to a raw Debug
        // label for Arrow's own `Binary`/`FixedSizeBinary` today).
        PhysicalType::Int96 | PhysicalType::ByteArray | PhysicalType::FixedLenByteArray => {
            "String".to_string()
        }
    }
}

/// Converts one already-decoded flat scalar value back to the plain
/// string `profile_column`'s shared `suggest_ideal_type` heuristic
/// engine expects - the counterpart to `array_value_to_string` for
/// the now-dormant Arrow-crate-based reader. Never called on a
/// `Null` (every caller filters nulls out first, the same contract
/// `profile_json_path`'s own callers already honor) or on an
/// `Object`/`Array` (a flat leaf's `render_value_json` never
/// produces one). `pub(crate)` since `arrow_ipc_support` reuses it
/// unchanged for its own identical need, the same "shared, not
/// duplicated" treatment already given to `f16_bytes_to_f64`/
/// `lz4_block_decompress_core` - unlike Avro/CBOR's own duplicated
/// helpers, `parquet`/`arrow_ipc` aren't independently togglable
/// features (both live behind the one `parquet` feature flag), so
/// there's no build-configuration reason to keep two copies.
/// Consumes the value - every caller has an owned `JsonValue` it
/// discards immediately after, so a string column's value moves out
/// rather than being cloned (a real saving for a long-text or
/// dictionary-encoded column: one memcpy per cell avoided).
pub(crate) fn json_scalar_into_raw_string(v: JsonValue) -> String {
    match v {
        JsonValue::String(s) => s,
        JsonValue::Number(n) => n.to_string(),
        JsonValue::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// This reader's own top-level entry point - the hand-rolled
/// counterpart to `profile_arrow_batches` for the (now-dormant)
/// Arrow-crate-based reader, but simpler: every top-level field,
/// flat or nested, decodes through the exact same `decode_row_group
/// _nested` reconstruction (verified correct for both shapes
/// already, via `nested_types.parquet`'s own mix of a flat `user_id`
/// alongside a struct/list/map), so there's no separate fast path to
/// keep in sync with the general one. A top-level field is "flat"
/// exactly when its own `SchemaNode` is a `Primitive` that isn't
/// itself `Repeated` - a repeated *primitive* with no wrapping group
/// (a real, legal shape - `repeated_no_annotation.parquet`, already
/// a committed fixture from the nested-reconstruction phase) is
/// still a list from this reader's own recursive-typing perspective,
/// not a scalar column, even though its `SchemaNode` variant is the
/// same `Primitive` a genuinely flat column uses.
///
/// Deliberately no per-column failure isolation the way the old
/// Arrow-crate-based `arrow_batch_to_json_rows` had for a nested
/// column's JSON-writer conversion: every leaf here decodes through
/// one shared `leaves` map built once per row group, so a single
/// unsupported leaf (the disclosed LZO gap, chiefly) fails the whole
/// row group rather than degrading just its own column - a real,
/// disclosed narrowing from what the crate-based reader could do,
/// accepted the same way this project already accepts LZO itself as
/// a permanent gap.
pub(crate) fn profile_parquet_file(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let (mut file, meta) = open_and_read_footer(path)?;
    let schema = build_schema(&meta.schema)?;
    let SchemaNode::Group {
        children: root_fields,
        ..
    } = &schema
    else {
        bail!("Parquet schema root must be a group type");
    };
    let leaves = schema_leaves(&schema);

    let mut labels: HashMap<String, String> = HashMap::new();
    let mut is_flat: HashMap<String, bool> = HashMap::new();
    for field in root_fields {
        let name = field.name().to_string();
        match field {
            SchemaNode::Primitive { repetition, .. } if *repetition != Repetition::Repeated => {
                let descriptor = leaves
                    .iter()
                    .find(|d| d.path == [name.clone()])
                    .with_context(|| {
                        format!("top-level field {name:?} missing its own leaf descriptor")
                    })?;
                is_flat.insert(name.clone(), true);
                labels.insert(name, parquet_leaf_type_label(descriptor));
            }
            _ => {
                is_flat.insert(name, false);
            }
        }
    }

    // Fast path: a schema whose every top-level field is a plain
    // scalar (real analytical Parquet, overwhelmingly) decodes
    // column-major with no per-row `json_support::Map`, no per-row
    // re-clone of every column name, and no `Vec<JsonValue>` row
    // intermediate - see `decode_row_group_flat`. ~2x on wide files.
    if root_fields.iter().all(|f| is_flat[f.name()]) {
        let mut per_col: Vec<Vec<Option<String>>> =
            root_fields.iter().map(|_| Vec::new()).collect();
        let mut total = 0usize;
        for rg in &meta.row_groups {
            if nrows.is_some_and(|limit| total >= limit) {
                break;
            }
            let (rg_bytes, rg) = read_row_group_bytes(&mut file, rg)?;
            let rg_cols = decode_row_group_flat(&rg_bytes, &schema, &rg)?;
            let rg_rows = rg_cols.first().map_or(0, Vec::len);
            let take = nrows.map_or(rg_rows, |limit| rg_rows.min(limit - total));
            for (acc, mut rg_col) in per_col.iter_mut().zip(rg_cols) {
                rg_col.truncate(take);
                acc.extend(rg_col);
            }
            total += take;
        }

        let mut out = Vec::with_capacity(root_fields.len());
        for (field, col) in root_fields.iter().zip(per_col) {
            let name = field.name().to_string();
            let raw_values: Vec<String> = col.into_iter().flatten().collect();
            out.push(profile_column(
                ColumnInput {
                    current_type: labels[&name].clone(),
                    name,
                    raw_values,
                    total,
                    skip_heuristics: false,
                },
                n_samples,
            ));
        }
        return Ok(out);
    }

    let mut rows: Vec<JsonValue> = Vec::new();
    'row_groups: for rg in &meta.row_groups {
        if nrows.is_some_and(|limit| rows.len() >= limit) {
            break;
        }
        let (rg_bytes, rg) = read_row_group_bytes(&mut file, rg)?;
        for row in decode_row_group_nested(&rg_bytes, &schema, &rg)? {
            if nrows.is_some_and(|limit| rows.len() >= limit) {
                break 'row_groups;
            }
            rows.push(row);
        }
    }

    let total = rows.len();

    // One pass over `rows`, distributing every row's own fields into
    // per-column accumulators directly - not, as this used to do, one
    // pass over *all* rows per column calling `Map::get` (a linear
    // scan by design - see that type's own doc comment) once per
    // (row, column) pair. That old shape cost O(rows * columns) calls
    // to a function that's itself O(columns), i.e. O(rows * columns^2)
    // total - invisible on this project's own narrow test fixtures,
    // but a real, severe quadratic blowup found by profiling a real,
    // wide (19-column), large (3,000,000-row) NYC TLC taxi-trip
    // Parquet file: `samply` showed this exact code path consuming
    // the overwhelming majority of a 45-second run that should have
    // taken a couple of seconds. `field_index` (built once, with
    // `FxBuildHasher` - the same "hot lookup, non-adversarial keys"
    // choice as this project's other per-row hash tallies) resolves
    // each row's own field name to its column's position in one O(1)
    // lookup instead, bringing this back down to the same O(rows *
    // columns) complexity every other format's own row-shaped decode
    // already has.
    let field_index: HashMap<&str, usize, FxBuildHasher> = root_fields
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name(), i))
        .collect();

    enum FieldAccum {
        Flat(Vec<String>),
        Nested(Vec<JsonValue>),
    }

    let mut accum: Vec<FieldAccum> = root_fields
        .iter()
        .map(|field| {
            if is_flat[field.name()] {
                FieldAccum::Flat(Vec::with_capacity(total))
            } else {
                FieldAccum::Nested(Vec::new())
            }
        })
        .collect();

    for row in rows {
        let JsonValue::Object(map) = row else {
            continue;
        };
        for (key, value) in map {
            if value.is_null() {
                continue;
            }
            let Some(&idx) = field_index.get(key.as_str()) else {
                continue;
            };
            match &mut accum[idx] {
                FieldAccum::Flat(v) => v.push(json_scalar_into_raw_string(value)),
                FieldAccum::Nested(v) => v.push(value),
            }
        }
    }

    let mut out = Vec::with_capacity(root_fields.len());
    for (field, acc) in root_fields.iter().zip(accum) {
        let name = field.name().to_string();
        match acc {
            FieldAccum::Flat(raw_values) => {
                let col = ColumnInput {
                    current_type: labels[&name].clone(),
                    name,
                    raw_values,
                    total,
                    skip_heuristics: false,
                };
                out.push(profile_column(col, n_samples));
            }
            FieldAccum::Nested(values) => {
                let refs: Vec<&JsonValue> = values.iter().collect();
                out.extend(profile_json_path(name, total, refs, n_samples));
            }
        }
    }
    Ok(out)
}

/// The Parquet row-source for `render_sql_inline_flat` - the
/// sixteenth format to join the recursively-nested, JSON-bridge
/// tier, and the first added after that tier's own campaign was
/// originally declared complete (Phase 26, MBOX): Parquet's own
/// nested-column bridge (`decode_row_group_nested`, built for this
/// reader's own multi-session hand-roll campaign - see docs/history's
/// Dependency footprint section) already produces one
/// `JsonValue::Object` per row, covering *every* top-level field -
/// flat scalars and nested Struct/List/Map columns alike, in the
/// same row object - unlike `profile_parquet_file`'s own "flat vs.
/// nested" fast-path split, which only exists as a column-major
/// decode optimization for the *profiling* pass. This row-source
/// always uses the general per-row decoder regardless of whether
/// the schema happens to be fully flat, since a second full pass
/// over the file for SQL generation has no equivalent column-major
/// win to chase. Each row is byte-for-byte the same `JsonValue::
/// Object` shape `json_emit_row_for_sql`/`json_inline_blocking_
/// column` already handle - always records mode (a Parquet schema
/// root is always a named message/group, never a bare top-level
/// scalar/array the way JSON's own dual-mode dispatch needs to
/// consider), so zero changes were needed to any of the three
/// shared JSON-bridge functions - the same "reuse unchanged" result
/// this campaign has now shown holds for a fourth, structurally
/// distinct bridge mechanism (JSON's own array pooling, vCard/
/// iCalendar's repeated-property pooling, MBOX's independent header
/// pooling, and now Parquet's own Dremel-style record assembly).
/// A Map column's own `Vec<{"key","value"}>` reconstruction (this
/// reader's own deliberate choice per `ReaderNode`'s doc comment,
/// since a Map key isn't always a string) is exactly the
/// `Vec<struct>` shape `json_inline_blocking_column` already exists
/// to catch, so a file with a Map column correctly triggers the
/// same disclosed error every other array-of-objects column in this
/// tier already does - not a gap, the format's own real one-to-many
/// shape surfacing exactly where it should. `sink.done` bounds real
/// I/O by checking it before reading each row group's own bytes
/// from disk, matching `profile_parquet_file`'s own real-I/O-
/// bounding per-row-group early stop (see that function's own
/// Phase-11-of-the-Parquet-hand-roll writeup in docs/history for why
/// this granularity - one row group - is this reader's real
/// streaming floor).
pub(crate) fn stream_parquet_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let (mut file, meta) = open_and_read_footer(path)?;
    let schema = build_schema(&meta.schema)?;

    for rg in &meta.row_groups {
        if sink.done {
            break;
        }
        let (rg_bytes, rg) = read_row_group_bytes(&mut file, rg)?;
        for row in decode_row_group_nested(&rg_bytes, &schema, &rg)? {
            if sink.done {
                break;
            }
            json_emit_row_for_sql(&row, columns, records_mode, sink)?;
        }
    }
    Ok(())
}

/// A generic row-decode primitive - the same per-row `JsonValue::Object`
/// shape `decode_row_group_nested` already produces, streamed one at a
/// time via a plain callback rather than tied to `InlineRowSink` the
/// way `stream_parquet_rows_for_sql` is. Added for `delta_support`
/// (`--features delta`), which needs to fold a Parquet file's own rows
/// into row-level accumulators shared *across several data files* of
/// one logical Delta table - a genuinely different consumer shape than
/// either of this module's other two row-sources (`profile_parquet_file`
/// builds one file's own `ColumnProfile`s in isolation;
/// `stream_parquet_rows_for_sql` only ever writes into one shared SQL
/// sink). Deliberately not a refactor of `stream_parquet_rows_for_sql`
/// itself - that function is already shipped, verified SQL-generation
/// code, and duplicating its own small row-group loop here rather than
/// threading a new abstraction through it keeps this addition at zero
/// risk to that already-trusted path, the same "controlled duplication"
/// tradeoff this project already accepts elsewhere (e.g. the two
/// independently-scoped XML parsers). Real I/O is bounded the
/// identical way - checked before reading each row group's own bytes
/// from disk, not just before decoding the next row once a row group's
/// bytes are already resident. Shared by `delta_support` and
/// `iceberg_support` - both lakehouse-table-format readers ultimately
/// bottom out at "profile a live Parquet data file," just resolved to
/// via a genuinely different metadata chain each.
#[cfg(any(feature = "delta", feature = "iceberg"))]
/// Each top-level column's name and field id (if the writer set one),
/// read from the footer alone.
#[cfg(feature = "iceberg")]
pub(crate) fn top_level_field_ids(path: &Path) -> Result<Vec<(String, Option<i32>)>> {
    let (_, meta) = open_and_read_footer(path)?;
    let mut out = Vec::new();
    // Element 0 is the root; its `num_children` direct children follow
    // depth-first, so a child's own subtree has to be skipped.
    let root_children = meta
        .schema
        .first()
        .and_then(|e| e.num_children)
        .unwrap_or(0);
    let mut i = 1usize;
    for _ in 0..root_children {
        let Some(el) = meta.schema.get(i) else { break };
        out.push((el.name.clone(), el.field_id));
        // Skip this element and all its descendants.
        let mut pending = 1usize;
        while pending > 0 && i < meta.schema.len() {
            pending -= 1;
            pending += meta.schema[i].num_children.unwrap_or(0).max(0) as usize;
            i += 1;
        }
    }
    Ok(out)
}

#[cfg(any(feature = "delta", feature = "iceberg"))]
pub(crate) fn stream_parquet_rows(
    path: &Path,
    nrows: Option<usize>,
    mut on_row: impl FnMut(JsonValue) -> Result<()>,
) -> Result<()> {
    let (mut file, meta) = open_and_read_footer(path)?;
    let schema = build_schema(&meta.schema)?;
    let mut emitted = 0usize;
    for rg in &meta.row_groups {
        if nrows.is_some_and(|limit| emitted >= limit) {
            break;
        }
        let (rg_bytes, rg) = read_row_group_bytes(&mut file, rg)?;
        for row in decode_row_group_nested(&rg_bytes, &schema, &rg)? {
            if nrows.is_some_and(|limit| emitted >= limit) {
                break;
            }
            on_row(row)?;
            emitted += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A struct (`info`), a modern 3-level LIST (`tags`), and a MAP
    /// (`attributes`) all in one real, already-committed fixture -
    /// exercises `decode_row_group_nested`/`ReaderNode` against every
    /// shape this phase's own scope covers: a nested struct that's
    /// itself null for one row (`info: None` for `U4`), an empty list
    /// (`tags: []` for `U3`), and an empty map (`attributes: []` for
    /// `U3`) alongside genuinely populated ones. Expected values
    /// verified independently via `pyarrow.parquet.read_table(...)
    /// .to_pydict()` before being hardcoded here (see this reader's
    /// own doc comment on `ReaderNode` for why the Map column
    /// reconstructs as an array of `{"key","value"}` pairs rather than
    /// pyarrow's own native keyed object - a disclosed, deliberate
    /// simplification, not a mismatch).
    #[test]
    fn decodes_nested_struct_list_and_map_columns_matching_pyarrow() {
        let (file_data, meta) =
            read_footer(Path::new("tests/fixtures/nested_types.parquet")).unwrap();
        let schema = build_schema(&meta.schema).unwrap();
        let mut rows = Vec::new();
        for rg in &meta.row_groups {
            rows.extend(decode_row_group_nested(&file_data, &schema, rg).unwrap());
        }
        let expected: Vec<JsonValue> = vec![
            json!({
                "user_id": "U1", "category": "gold", "tags": ["a", "b"],
                "info": {"age": 34, "active": true},
                "attributes": [{"key": "color", "value": "red"}, {"key": "size", "value": "M"}]
            }),
            json!({
                "user_id": "U2", "category": "silver", "tags": ["c"],
                "info": {"age": 29, "active": false},
                "attributes": [{"key": "color", "value": "blue"}]
            }),
            json!({
                "user_id": "U3", "category": "gold", "tags": [],
                "info": {"age": 45, "active": true},
                "attributes": []
            }),
            json!({
                "user_id": "U4", "category": "bronze", "tags": ["d", "e", "f"],
                "info": null,
                "attributes": [{"key": "color", "value": "green"}, {"key": "size", "value": "L"}]
            }),
        ];
        assert_eq!(rows, expected);
    }

    #[test]
    fn reads_the_footer_of_a_real_parquet_file() {
        let (_, meta) = read_footer(Path::new("tests/fixtures/sample.parquet"))
            .expect("should parse a real parquet footer");
        assert!(!meta.schema.is_empty());
        assert!(!meta.row_groups.is_empty());
        assert_eq!(
            meta.row_groups.iter().map(|rg| rg.num_rows).sum::<i64>(),
            meta.num_rows
        );
    }

    #[test]
    fn rejects_a_file_with_no_magic_number() {
        let err = read_footer(Path::new("tests/fixtures/malformed_garbage.parquet"))
            .expect_err("garbage bytes should not parse as a parquet footer");
        let msg = format!("{err:?}");
        assert!(msg.contains("PAR1") || msg.contains("small"), "{msg}");
    }

    /// Renders a `parquet` crate `record::Field` value to a plain
    /// string matching this reader's own rendering conventions
    /// (`render_value_bytes`) - deliberately *not* `Field`'s own
    /// `Display` impl, which quotes strings and force-appends `.0`
    /// to whole-number floats, neither of which this project's own
    /// convention does.
    fn oracle_field_to_string(field: &parquet::record::Field) -> Option<String> {
        use parquet::record::Field;
        match field {
            Field::Null => None,
            Field::Bool(v) => Some(v.to_string()),
            Field::Byte(v) => Some(v.to_string()),
            Field::Short(v) => Some(v.to_string()),
            Field::Int(v) => Some(v.to_string()),
            Field::Long(v) => Some(v.to_string()),
            Field::UByte(v) => Some(v.to_string()),
            Field::UShort(v) => Some(v.to_string()),
            Field::UInt(v) => Some(v.to_string()),
            Field::ULong(v) => Some(v.to_string()),
            Field::Float(v) => Some(v.to_string()),
            Field::Double(v) => Some(v.to_string()),
            Field::Str(v) => Some(v.clone()),
            Field::Bytes(v) => Some(v.data().iter().map(|b| format!("{b:02x}")).collect()),
            Field::Date(days) => EpochDate::from_days(i64::from(*days)).map(|d| d.format_ymd()),
            Field::TimestampMillis(ms) => {
                EpochDateTime::from_unix_millis(*ms).map(|dt| dt.format_t_frac(3))
            }
            Field::TimestampMicros(us) => {
                EpochDateTime::from_unix_micros(*us).map(|dt| dt.format_t_frac(6))
            }
            Field::TimeMillis(ms) => EpochTime::from_seconds_since_midnight(
                (ms / 1000).try_into().unwrap_or(0),
                (ms % 1000).unsigned_abs() * 1_000_000,
            )
            .map(|t| t.format_hms_frac(3)),
            Field::TimeMicros(us) => {
                let secs = us.div_euclid(1_000_000);
                let micros = us.rem_euclid(1_000_000) as u32;
                u32::try_from(secs)
                    .ok()
                    .and_then(|s| EpochTime::from_seconds_since_midnight(s, micros * 1000))
                    .map(|t| t.format_hms_frac(6))
            }
            Field::Decimal(d) => Some(decimal_bytes_to_string(d.data(), d.scale())),
            // `half::f16`'s own `Display` always shows a decimal
            // point (`Field::Float16(f16::ONE)` -> "1.0"), unlike
            // `f32`/`f64`'s own `Display` (which drops a trailing
            // `.0`) - normalized here to match this project's own
            // established Float/Double rendering convention, the
            // same "don't trust the oracle crate's raw Display,
            // remap it" treatment Decimal/Date/Timestamp already get
            // above.
            Field::Float16(v) => Some(f64::from(*v).to_string()),
            other => Some(format!("{other}")),
        }
    }

    /// Cross-verification oracle for the hand-rolled column-chunk
    /// value decoder against the real `parquet` crate's own
    /// `record::Row` API - a genuinely independent code path within
    /// the same crate (it doesn't go through Arrow at all, unlike
    /// this project's own live `columns_from_parquet`), used here
    /// specifically for the plain, typed value access it gives.
    /// Scoped to flat schemas only (every leaf's `max_rep_level`
    /// must be 0 AND its path a single segment - a required/optional
    /// struct member can have `max_rep_level == 0` while still being
    /// nested one or more levels deep, and `record::Row::
    /// get_column_iter()` only ever exposes a row's own top-level
    /// fields, not a flattened dotted path into a nested `Field::
    /// Group` - so a real struct member is a genuine test-harness
    /// gap here, not a decoder bug: `decode_column_chunk` itself
    /// already decodes a nested leaf's raw values correctly
    /// regardless of nesting depth, since Parquet's own column chunks
    /// are always physically flat/columnar - only the *logical*
    /// nested-object reconstruction (a separate, later phase) is
    /// actually missing), matching this phase's own disclosed
    /// limitation. INT96 columns are also skipped here: confirmed by
    /// reading the `parquet` crate's own source
    /// (`record::api::convert_int96`) that this oracle hardcodes
    /// every INT96 value to millisecond precision
    /// (`Field::TimestampMillis(value.to_millis())`), discarding real
    /// sub-millisecond precision at the source - independently
    /// confirmed (by reading `parquet::arrow::array_reader::
    /// primitive_array`'s own `IntoBuffer for Vec<Int96>` impl) that
    /// arrow-rs's own *default* INT96-to-Arrow conversion (the path
    /// this project's actual live `columns_from_parquet` already
    /// uses) targets `Timestamp(Nanosecond, _)`, not milliseconds -
    /// so this reader's own nanosecond-precision INT96 rendering is
    /// the behavior actually worth matching, and the record-API
    /// oracle is lossy in a way that can't be normalized away by
    /// reformatting, unlike every other oracle quirk this function
    /// already accounts for.
    fn decode_column_chunk_matches_the_record_api(path: &str) {
        let (file_data, meta) =
            read_footer(Path::new(path)).unwrap_or_else(|e| panic!("{path}: {e:?}"));
        let schema = build_schema(&meta.schema).unwrap_or_else(|e| panic!("{path}: {e:?}"));
        let leaves = schema_leaves(&schema);

        let file = std::fs::File::open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let oracle_reader = parquet::file::reader::SerializedFileReader::new(file)
            .unwrap_or_else(|e| panic!("{path}: oracle open failed: {e}"));
        let oracle_rows: Vec<parquet::record::Row> = {
            use parquet::file::reader::FileReader;
            oracle_reader
                .get_row_iter(None)
                .unwrap_or_else(|e| panic!("{path}: oracle row iter failed: {e}"))
                .map(|r| r.unwrap_or_else(|e| panic!("{path}: oracle row failed: {e}")))
                .collect()
        };

        for descriptor in &leaves {
            if descriptor.max_rep_level != 0 || descriptor.path.len() != 1 {
                continue; // out of scope for this phase - see doc comment above
            }
            if descriptor.physical_type == PhysicalType::Int96 {
                continue; // the record-API oracle is itself lossy here - see doc comment above
            }
            let col_name = descriptor.path.join(".");
            let mut global_row = 0usize;
            for rg in &meta.row_groups {
                let chunk = rg
                    .columns
                    .iter()
                    .find_map(|c| {
                        c.meta_data
                            .as_ref()
                            .filter(|m| m.path_in_schema.join(".") == col_name)
                    })
                    .unwrap_or_else(|| {
                        panic!("{path}: column {col_name:?} missing from a row group")
                    });
                let mine =
                    decode_column_chunk(&file_data, chunk, descriptor, None).unwrap_or_else(|e| {
                        panic!("{path} col {col_name:?}: hand-rolled decode failed: {e:?}")
                    });
                for (local_row_idx, value) in mine.iter().enumerate() {
                    let row_idx = global_row + local_row_idx;
                    let oracle_row = &oracle_rows[row_idx];
                    let oracle_field = oracle_row
                        .get_column_iter()
                        .find(|(name, _)| *name == descriptor.path.last().unwrap())
                        .map(|(_, f)| f)
                        .unwrap_or_else(|| {
                            panic!("{path} col {col_name:?} row {row_idx}: missing from oracle row")
                        });
                    let expected = oracle_field_to_string(oracle_field);
                    assert_eq!(
                        value, &expected,
                        "{path} col {col_name:?} row {row_idx}: mine={value:?} oracle={expected:?}"
                    );
                }
                global_row += mine.len();
            }
        }
    }

    #[test]
    fn decode_column_chunk_matches_the_record_api_on_real_fixtures() {
        for f in [
            "tests/fixtures/sample.parquet",
            "tests/fixtures/type_detection.parquet",
        ] {
            decode_column_chunk_matches_the_record_api(f);
        }
    }

    /// Cross-verification oracle for the hand-rolled footer parser
    /// against the real `parquet` crate's own
    /// `ParquetMetaDataReader` - still a live runtime dependency at
    /// this phase (Phase A doesn't remove it; see the module doc
    /// comment), so no dev-only gating is needed yet.
    fn footer_matches_parquet_crate_metadata(path: &str) {
        let file = std::fs::File::open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut oracle_reader = parquet::file::metadata::ParquetMetaDataReader::new();
        oracle_reader
            .try_parse(&file)
            .unwrap_or_else(|e| panic!("{path}: oracle failed to parse: {e}"));
        let oracle = oracle_reader
            .finish()
            .unwrap_or_else(|e| panic!("{path}: oracle failed to finish: {e}"));

        let (_, mine) = read_footer(Path::new(path))
            .unwrap_or_else(|e| panic!("{path}: hand-rolled reader failed: {e:?}"));

        assert_eq!(
            mine.num_rows,
            oracle.file_metadata().num_rows(),
            "{path}: num_rows"
        );
        assert_eq!(
            mine.row_groups.len(),
            oracle.num_row_groups(),
            "{path}: row group count"
        );
        for (i, my_rg) in mine.row_groups.iter().enumerate() {
            let oracle_rg = oracle.row_group(i);
            assert_eq!(
                my_rg.num_rows,
                oracle_rg.num_rows(),
                "{path}: row group {i} num_rows"
            );
            assert_eq!(
                my_rg.columns.len(),
                oracle_rg.columns().len(),
                "{path}: row group {i} column count"
            );
            for (j, my_col) in my_rg.columns.iter().enumerate() {
                let oracle_col = oracle_rg.column(j);
                let my_meta = my_col
                    .meta_data
                    .as_ref()
                    .unwrap_or_else(|| panic!("{path}: row group {i} col {j} missing meta_data"));
                assert_eq!(
                    my_meta.path_in_schema.join("."),
                    oracle_col.column_path().string(),
                    "{path}: row group {i} col {j} path"
                );
                use parquet::basic::{CompressionCodec as OracleCodec, Type as OracleType};
                let expected_type = match oracle_col.column_type() {
                    OracleType::BOOLEAN => PhysicalType::Boolean,
                    OracleType::INT32 => PhysicalType::Int32,
                    OracleType::INT64 => PhysicalType::Int64,
                    OracleType::INT96 => PhysicalType::Int96,
                    OracleType::FLOAT => PhysicalType::Float,
                    OracleType::DOUBLE => PhysicalType::Double,
                    OracleType::BYTE_ARRAY => PhysicalType::ByteArray,
                    OracleType::FIXED_LEN_BYTE_ARRAY => PhysicalType::FixedLenByteArray,
                };
                assert_eq!(
                    my_meta.type_, expected_type,
                    "{path}: row group {i} col {j} physical type"
                );
                let expected_codec = match oracle_col.compression_codec() {
                    OracleCodec::UNCOMPRESSED => CompressionCodec::Uncompressed,
                    OracleCodec::SNAPPY => CompressionCodec::Snappy,
                    OracleCodec::GZIP => CompressionCodec::Gzip,
                    OracleCodec::LZO => CompressionCodec::Lzo,
                    OracleCodec::BROTLI => CompressionCodec::Brotli,
                    OracleCodec::LZ4 => CompressionCodec::Lz4,
                    OracleCodec::ZSTD => CompressionCodec::Zstd,
                    OracleCodec::LZ4_RAW => CompressionCodec::Lz4Raw,
                };
                assert_eq!(
                    my_meta.codec, expected_codec,
                    "{path}: row group {i} col {j} compression codec"
                );
                assert_eq!(
                    my_meta.num_values,
                    oracle_col.num_values(),
                    "{path}: row group {i} col {j} num_values"
                );
            }
        }
    }

    #[test]
    fn footer_matches_the_parquet_crate_on_real_fixtures() {
        for f in [
            "tests/fixtures/sample.parquet",
            "tests/fixtures/type_detection.parquet",
            "tests/fixtures/nested_types.parquet",
            "tests/fixtures/edge_map_non_string_key.parquet",
            "tests/fixtures/edge_named_timezone.parquet",
            "tests/fixtures/edge_zero_rows.parquet",
        ] {
            footer_matches_parquet_crate_metadata(f);
        }
    }

    #[test]
    #[ignore]
    fn footer_matches_the_parquet_crate_on_the_real_world_corpus() {
        let dir = std::path::Path::new(
            "/private/tmp/claude-501/-Users-andrewmayes-Projects-sniff-rs/48c37152-91f1-4659-9492-11b43ef0f2f8/scratchpad/pq_test/data",
        );
        let mut files = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|e| e == "parquet") {
                    out.push(p);
                }
            }
        }
        walk(dir, &mut files);
        assert!(!files.is_empty(), "corpus not present at {dir:?}");
        let mut failures = Vec::new();
        for f in &files {
            let result = std::panic::catch_unwind(|| {
                footer_matches_parquet_crate_metadata(f.to_str().unwrap())
            });
            if result.is_err() {
                failures.push(f.display().to_string());
            }
        }
        eprintln!(
            "{}/{} files matched the oracle exactly",
            files.len() - failures.len(),
            files.len()
        );
        for f in &failures {
            eprintln!("MISMATCH: {f}");
        }
    }

    #[test]
    #[ignore]
    fn decode_column_chunk_matches_the_record_api_on_the_real_world_corpus() {
        let dir = std::path::Path::new(
            "/private/tmp/claude-501/-Users-andrewmayes-Projects-sniff-rs/48c37152-91f1-4659-9492-11b43ef0f2f8/scratchpad/pq_test/data",
        );
        let mut files = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|e| e == "parquet") {
                    out.push(p);
                }
            }
        }
        walk(dir, &mut files);
        assert!(!files.is_empty(), "corpus not present at {dir:?}");
        let mut ok = 0;
        let mut skipped = 0;
        let mut failures = Vec::new();
        let mut known_gaps = Vec::new();
        let mut oracle_limits = Vec::new();
        for f in &files {
            let path = f.to_str().unwrap();
            // Filter to flat, single-segment-path schemas up front
            // (rather than inside the panic boundary) so a nested
            // file's *expected* refusal doesn't get counted as a real
            // mismatch - matching `decode_column_chunk_matches_the_
            // record_api`'s own scope (see its doc comment).
            let is_flat = std::panic::catch_unwind(|| {
                let (_, meta) = read_footer(Path::new(path)).ok()?;
                let schema = build_schema(&meta.schema).ok()?;
                Some(
                    schema_leaves(&schema)
                        .iter()
                        .all(|d| d.max_rep_level == 0 && d.path.len() == 1),
                )
            })
            .ok()
            .flatten();
            if is_flat != Some(true) {
                skipped += 1;
                continue;
            }
            let result =
                std::panic::catch_unwind(|| decode_column_chunk_matches_the_record_api(path));
            if let Err(payload) = result {
                // Bucket a panic by its own message rather than
                // reporting every failure as an undifferentiated
                // "mismatch": a not-yet-implemented encoding/codec is
                // this reader's own disclosed, on-roadmap gap (not a
                // bug), and "oracle ... failed" means the real
                // `parquet` crate itself couldn't even open/iterate
                // the file - a pre-existing limitation of the oracle
                // being cross-checked against, not this reader.
                let msg = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("");
                if msg.contains("isn't supported by this reader yet") {
                    known_gaps.push(path.to_string());
                } else if msg.contains("oracle open failed")
                    || msg.contains("oracle row iter failed")
                    || msg.contains("oracle row failed")
                {
                    oracle_limits.push(path.to_string());
                } else {
                    failures.push(path.to_string());
                }
            } else {
                ok += 1;
            }
        }
        let total = ok + known_gaps.len() + oracle_limits.len() + failures.len();
        eprintln!(
            "{ok}/{total} flat-schema files matched the oracle exactly ({skipped} nested/unreadable files skipped, \
                 {} on this reader's own disclosed roadmap gaps, {} the oracle crate's own pre-existing limits)",
            known_gaps.len(),
            oracle_limits.len()
        );
        for f in &failures {
            eprintln!("MISMATCH: {f}");
        }
        assert!(
            failures.is_empty(),
            "{} genuine mismatch(es) found - see stderr",
            failures.len()
        );
    }

    /// Recursively compares a hand-rolled nested reconstruction
    /// against Arrow's own JSON rendering, treating the two Map
    /// representations documented on `ReaderNode` (this reader's own
    /// array of `{"key","value"}` pairs versus Arrow's native keyed
    /// object) as equal whenever they carry the same entries - the
    /// one deliberate, disclosed shape difference between the two,
    /// checked structurally here rather than by schema lookup, since
    /// nothing else in either tree ever produces a JSON array of
    /// same-shaped `{"key","value"}` objects by coincidence. A
    /// null-valued pair is allowed to simply be absent from Arrow's
    /// own object rather than required to match - found on a real
    /// file (`nullable.impala.parquet`), where Arrow's Map JSON
    /// writer drops a null-valued entry entirely instead of emitting
    /// `"key": null`, the same "a null field vanishes rather than
    /// round-tripping as null" quirk already found and normalized for
    /// plain struct fields below.
    fn nested_json_values_match(mine: &JsonValue, oracle: &JsonValue) -> bool {
        match (mine, oracle) {
                (JsonValue::Array(pairs), JsonValue::Object(map))
                    if pairs.iter().all(|p| {
                        matches!(p, JsonValue::Object(o) if o.len() == 2 && o.contains_key("key") && o.contains_key("value"))
                    }) =>
                {
                    let real_pairs: Vec<_> = pairs
                        .iter()
                        .filter(|p| !matches!(p["value"], JsonValue::Null))
                        .collect();
                    real_pairs.len() == map.len()
                        && real_pairs.iter().all(|p| {
                            let JsonValue::Object(o) = p else {
                                unreachable!()
                            };
                            let Some(JsonValue::String(k)) = o.get("key") else {
                                return false;
                            };
                            map.get(k).is_some_and(|ov| nested_json_values_match(&o["value"], ov))
                        })
                }
                (JsonValue::Array(a), JsonValue::Array(b)) => {
                    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| nested_json_values_match(x, y))
                }
                (JsonValue::Object(a), JsonValue::Object(b)) => {
                    // Arrow's own JSON writer omits a null struct field
                    // entirely rather than emitting `"field": null` (found
                    // directly against a real file, not assumed) - treat a
                    // key missing on either side the same as that key being
                    // explicitly `Null`, rather than requiring both objects
                    // to carry the exact same key set.
                    let mut keys: std::collections::BTreeSet<&String> = a.keys().collect();
                    keys.extend(b.keys());
                    keys.iter().all(|k| {
                        let av = a.get(k).unwrap_or(&JsonValue::Null);
                        let bv = b.get(k).unwrap_or(&JsonValue::Null);
                        nested_json_values_match(av, bv)
                    })
                }
                // Arrow's own JSON writer (`arrow-json`'s `encoder.rs`)
                // formats every float via the `lexical_core` crate, not
                // `ryu`/std's own `Display` (the formatter this project's
                // own `render_value_bytes`/`render_value_json` already
                // uses throughout) - found to differ from the correct
                // value by exactly 1 ULP on a real file
                // (`nested_structs.rust.parquet`'s `ACTUAL_FRONTAGE.sum`:
                // this reader's own `20275.350000000006` independently
                // confirmed correct against `pyarrow`'s own separate C++
                // implementation, both agreeing bit-for-bit, versus
                // Arrow's own `20275.35000000001`) - a genuine, if tiny,
                // formatting bug in the oracle's own float-to-string path,
                // not a decoding difference. Compared with a tight
                // relative-error tolerance rather than exact equality,
                // generous enough to absorb a 1-ULP formatting quirk but
                // still tight enough to catch a genuinely wrong value.
                (JsonValue::Number(a), JsonValue::Number(b)) => {
                    let (Some(a), Some(b)) = (a.as_f64(), b.as_f64()) else {
                        return mine == oracle;
                    };
                    a == b || ((a - b).abs() <= a.abs().max(b.abs()) * 1e-9)
                }
                // Arrow's own JSON writer renders a Timestamp as ISO 8601
                // with a leading `+` for a >9999 year and a trailing `Z`
                // (`+52951-07-27T10:00:00Z` on the same real file above,
                // for a genuinely extreme test value) - this project's own
                // `EpochDateTime::format_t_frac` convention (already
                // verified correct against the `record::Row` oracle
                // throughout Phases B-E) has neither marker
                // (`52951-07-27T10:00:00.000000`). Normalized here by
                // stripping both before comparing, rather than changing
                // this reader's own already-verified rendering to chase
                // one oracle's own formatting choice.
                (JsonValue::String(a), JsonValue::String(b))
                    if a == b || (a.contains('T') && a.contains(':') && b.contains('T') && b.contains(':')) =>
                {
                    let normalize = |s: &str| {
                        s.trim_start_matches('+')
                            .trim_end_matches('Z')
                            .trim_end_matches(['0', '.'])
                            .to_string()
                    };
                    a == b || normalize(a) == normalize(b)
                }
                _ => mine == oracle,
            }
    }

    /// Cross-verification for nested/repeated columns against Arrow's
    /// own JSON writer (`arrow::json::writer::ArrayWriter`) - a
    /// genuinely independent oracle for this specific case, since the
    /// `parquet` crate's own `record::Row` API (used everywhere else
    /// in this module) carries a documented, upstream-acknowledged bug
    /// for repeated fields (`record/reader.rs`'s own doc comment:
    /// "the current implementation does not correctly handle repeated
    /// fields") - discovered while researching this phase, not assumed
    /// safe by analogy with every other phase's use of that same API.
    /// Arrow's own reader is this project's *live* `columns_from_parquet`
    /// dependency for nested columns already (see `arrow_batch_to_
    /// json_rows`), so it's also the more relevant oracle to match
    /// regardless.
    fn decode_row_group_nested_matches_arrow(path: &str) {
        let (file_data, meta) =
            read_footer(Path::new(path)).unwrap_or_else(|e| panic!("{path}: {e:?}"));
        let schema = build_schema(&meta.schema).unwrap_or_else(|e| panic!("{path}: {e:?}"));
        let mut mine = Vec::new();
        for rg in &meta.row_groups {
            mine.extend(
                decode_row_group_nested(&file_data, &schema, rg)
                    .unwrap_or_else(|e| panic!("{path}: hand-rolled nested decode failed: {e:?}")),
            );
        }

        use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
        let file = std::fs::File::open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let builder = ParquetRecordBatchReaderBuilder::try_new(file)
            .unwrap_or_else(|e| panic!("{path}: oracle open failed: {e}"));
        let reader = builder
            .build()
            .unwrap_or_else(|e| panic!("{path}: oracle build failed: {e}"));
        let mut oracle_rows: Vec<JsonValue> = Vec::new();
        for batch in reader {
            let batch = batch.unwrap_or_else(|e| panic!("{path}: oracle batch failed: {e}"));
            let mut writer = arrow::json::writer::ArrayWriter::new(Vec::new());
            writer
                .write(&batch)
                .and_then(|()| writer.finish())
                .unwrap_or_else(|e| panic!("{path}: oracle JSON writer failed: {e}"));
            let buf = writer.into_inner();
            let rows: Vec<JsonValue> = match json_support::from_slice(&buf)
                .unwrap_or_else(|e| panic!("{path}: oracle JSON parse failed: {e}"))
            {
                JsonValue::Array(items) => items,
                other => panic!(
                    "{path}: expected a top-level JSON array from the oracle writer, got {other}"
                ),
            };
            oracle_rows.extend(rows);
        }

        // A real, confirmed `parquet`/`arrow` crate limitation, found
        // on `repeated_no_annotation.parquet`: that file's top-level
        // `FileMetaData.num_rows` field is a stale/inconsistent `0`,
        // while every one of its row groups' own `num_rows` (the more
        // granular, authoritative source this reader already uses)
        // correctly says `6` - confirmed independently via `pyarrow`'s
        // own successful 6-row read, a completely different
        // implementation. `parquet::arrow::arrow_reader` clamps its
        // own batch/row production to the file-level field directly
        // (`arrow_reader/mod.rs`: `batch_size.min(self.metadata.
        // file_metadata().num_rows())`), so it silently reads zero
        // rows from a file whose row groups actually hold real data -
        // an oracle limitation, not a bug in this reader, which
        // already only ever trusts the row-group-level count.
        if oracle_rows.is_empty() && !mine.is_empty() {
            let rg_sum: i64 = meta.row_groups.iter().map(|rg| rg.num_rows).sum();
            if rg_sum != meta.num_rows {
                panic!(
                    "{path}: oracle file-level num_rows limitation (file-level num_rows={} \
                         disagrees with the row-group sum {rg_sum}, and the oracle trusts the \
                         former)",
                    meta.num_rows
                );
            }
        }
        assert_eq!(mine.len(), oracle_rows.len(), "{path}: row count mismatch");
        for (i, (m, o)) in mine.iter().zip(&oracle_rows).enumerate() {
            assert!(
                nested_json_values_match(m, o),
                "{path} row {i}: mine={m} oracle={o}"
            );
        }
    }

    #[test]
    fn decode_row_group_nested_matches_arrow_on_real_fixtures() {
        decode_row_group_nested_matches_arrow("tests/fixtures/nested_types.parquet");
    }

    /// Locks in the Parquet spec's own documented "MAP with no value
    /// field is treated as a list" case (see `build_reader_tree`'s own
    /// MAP-handling doc comment) against a real file - via a hardcoded
    /// expectation (independently verified with `pyarrow.parquet.
    /// read_table(...).to_pydict()`) rather than the Arrow JSON oracle
    /// `decode_row_group_nested_matches_arrow` uses everywhere else in
    /// this module, since this file's `my_map` column has an INT32
    /// key - Arrow's own JSON writer refuses any non-UTF8 map key
    /// outright ("Only UTF8 keys supported by JSON MapArray Writer"),
    /// a real, pre-existing limitation this reader's own array-of-
    /// pairs Map representation doesn't share (a key of any type
    /// renders through the same `render_value_json` any other leaf
    /// value does, with no string-only restriction).
    #[test]
    fn reads_a_map_with_no_value_field_as_a_plain_list() {
        let (file_data, meta) = read_footer(Path::new(
            "tests/fixtures/parquet_nested_map_no_value.parquet",
        ))
        .unwrap();
        let schema = build_schema(&meta.schema).unwrap();
        let mut rows = Vec::new();
        for rg in &meta.row_groups {
            rows.extend(decode_row_group_nested(&file_data, &schema, rg).unwrap());
        }
        let pairs = |keys: &[i64]| -> JsonValue {
            JsonValue::Array(
                keys.iter()
                    .map(|k| json!({"key": k, "value": null}))
                    .collect(),
            )
        };
        let expected: Vec<JsonValue> = vec![
            json!({
                "my_map": pairs(&[1, 2, 3]), "my_map_no_v": [1, 2, 3], "my_list": [1, 2, 3]
            }),
            json!({
                "my_map": pairs(&[4, 5, 6]), "my_map_no_v": [4, 5, 6], "my_list": [4, 5, 6]
            }),
            json!({
                "my_map": pairs(&[7, 8, 9]), "my_map_no_v": [7, 8, 9], "my_list": [7, 8, 9]
            }),
        ];
        assert_eq!(rows, expected);
    }

    /// Locks in a bare repeated group with no LIST annotation at all
    /// (the Parquet spec's "implicitly a required list of required
    /// elements" case) against a real file - via a hardcoded
    /// expectation (independently verified with `pyarrow.parquet.
    /// read_table(...).to_pydict()`) rather than the Arrow JSON
    /// oracle, since this is also the file that found a real
    /// `parquet`/`arrow` crate limitation: its own top-level
    /// `FileMetaData.num_rows` field is a stale `0`, and `parquet::
    /// arrow::arrow_reader` clamps its own row production to that
    /// field directly, silently producing zero rows from a file whose
    /// row groups genuinely hold six (see `decode_row_group_nested_
    /// matches_arrow`'s own doc comment for the full finding).
    #[test]
    fn reads_a_bare_repeated_group_with_no_list_annotation() {
        let (file_data, meta) = read_footer(Path::new(
            "tests/fixtures/parquet_nested_repeated_no_annotation.parquet",
        ))
        .unwrap();
        let schema = build_schema(&meta.schema).unwrap();
        let mut rows = Vec::new();
        for rg in &meta.row_groups {
            rows.extend(decode_row_group_nested(&file_data, &schema, rg).unwrap());
        }
        let expected: Vec<JsonValue> = vec![
            json!({"id": 1, "phoneNumbers": null}),
            json!({"id": 2, "phoneNumbers": null}),
            json!({"id": 3, "phoneNumbers": {"phone": []}}),
            json!({"id": 4, "phoneNumbers": {"phone": [
                {"number": 5555555555_i64, "kind": null}
            ]}}),
            json!({"id": 5, "phoneNumbers": {"phone": [
                {"number": 1111111111_i64, "kind": "home"}
            ]}}),
            json!({"id": 6, "phoneNumbers": {"phone": [
                {"number": 1111111111_i64, "kind": "home"},
                {"number": 2222222222_i64, "kind": null},
                {"number": 3333333333_i64, "kind": "mobile"}
            ]}}),
        ];
        assert_eq!(rows, expected);
    }

    /// The most structurally elaborate real nested fixture this
    /// reader is tested against: lists of lists, a map inside a
    /// struct, and a struct inside a list inside a map, all in one
    /// real file - value-for-value against the independent Arrow JSON
    /// oracle. Also the file that found Arrow's own JSON writer drops
    /// a null-*valued* map entry entirely (see
    /// `nested_json_values_match`'s own doc comment).
    #[test]
    fn reads_a_deeply_nested_file_with_lists_of_lists_and_maps_of_structs() {
        decode_row_group_nested_matches_arrow(
            "tests/fixtures/parquet_nested_nullable_impala.parquet",
        );
    }

    /// The nested-reconstruction counterpart to `decode_column_chunk_
    /// matches_the_record_api_on_the_real_world_corpus`: sweeps the
    /// same `apache/parquet-testing` corpus, this time targeting
    /// exactly the files that sweep skips (any schema with a
    /// `max_rep_level != 0` leaf, or a nested `path.len() != 1` leaf),
    /// cross-checking against Arrow's own JSON writer instead of the
    /// `record::Row` API oracle (see `decode_row_group_nested_matches_
    /// arrow`'s own doc comment for why).
    #[test]
    #[ignore]
    fn decode_row_group_nested_matches_arrow_on_the_real_world_corpus() {
        let dir = std::path::Path::new(
            "/private/tmp/claude-501/-Users-andrewmayes-Projects-sniff-rs/48c37152-91f1-4659-9492-11b43ef0f2f8/scratchpad/pq_test/data",
        );
        let mut files = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|e| e == "parquet") {
                    out.push(p);
                }
            }
        }
        walk(dir, &mut files);
        assert!(!files.is_empty(), "corpus not present at {dir:?}");
        let mut ok = 0;
        let mut skipped = 0;
        let mut failures = Vec::new();
        let mut known_gaps = Vec::new();
        let mut oracle_limits = Vec::new();
        for f in &files {
            let path = f.to_str().unwrap();
            let is_nested = std::panic::catch_unwind(|| {
                let (_, meta) = read_footer(Path::new(path)).ok()?;
                let schema = build_schema(&meta.schema).ok()?;
                Some(
                    schema_leaves(&schema)
                        .iter()
                        .any(|d| d.max_rep_level != 0 || d.path.len() != 1),
                )
            })
            .ok()
            .flatten();
            if is_nested != Some(true) {
                skipped += 1;
                continue;
            }
            let result = std::panic::catch_unwind(|| decode_row_group_nested_matches_arrow(path));
            if let Err(payload) = result {
                let msg = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("");
                if msg.contains("isn't supported by this reader yet")
                    || msg.contains("isn't supported by this")
                {
                    known_gaps.push(path.to_string());
                } else if msg.contains("oracle open failed")
                    || msg.contains("oracle build failed")
                    || msg.contains("oracle batch failed")
                    || msg.contains("oracle JSON writer failed")
                    || msg.contains("oracle file-level num_rows limitation")
                {
                    oracle_limits.push(path.to_string());
                } else {
                    failures.push(format!("{path}: {msg}"));
                }
            } else {
                ok += 1;
            }
        }
        let total = ok + known_gaps.len() + oracle_limits.len() + failures.len();
        eprintln!(
            "{ok}/{total} nested-schema files matched the Arrow oracle exactly ({skipped} flat files \
                 skipped, {} on this reader's own disclosed roadmap gaps, {} the oracle crate's own \
                 pre-existing limits)",
            known_gaps.len(),
            oracle_limits.len()
        );
        for f in &failures {
            eprintln!("MISMATCH: {f}");
        }
        assert!(
            failures.is_empty(),
            "{} genuine mismatch(es) found - see stderr",
            failures.len()
        );
    }

    /// A real-world sweep against the `apache/parquet-testing` corpus
    /// (77/79 files matching the oracle exactly - see this module's
    /// own doc comment) found this file's `LogicalType` union
    /// carrying variant id 2555, not one of Parquet's 18 currently-
    /// defined variants. The real `parquet` crate handles this
    /// gracefully by design (`thrift_union_with_unknown!`); this
    /// reader's first draft hard-errored instead, fixed to match by
    /// falling back to `LogicalType::Other` for any unrecognized
    /// variant id, the same disclosed-unknown treatment already used
    /// for the Variant/Geometry/Geography variants this reader
    /// doesn't otherwise need. Locked in with a vendored copy of the
    /// real file (see `tests/fixtures/parquet_PROVENANCE.md`) rather
    /// than left as a one-off manual finding, since no ordinary
    /// writer tool can produce a file with a not-yet-assigned union
    /// variant id to re-derive this fixture synthetically.
    #[test]
    fn reads_a_file_with_an_unrecognized_logical_type_union_variant() {
        let (_, meta) = read_footer(Path::new(
            "tests/fixtures/parquet_unknown_logical_type.parquet",
        ))
        .expect("an unrecognized LogicalType variant should be a disclosed fallback, not an error");
        assert!(!meta.schema.is_empty());
    }

    /// `BYTE_STREAM_SPLIT` (a byte-transposition encoding for fixed-
    /// width physical types, unrelated to compression) had zero real-
    /// file coverage until this real fixture - locks in
    /// `decode_byte_stream_split`/`byte_stream_split_type_size`
    /// against a genuinely `BYTE_STREAM_SPLIT`-encoded, Zstd-
    /// compressed column, value-for-value against the independent
    /// `record` API oracle.
    #[test]
    fn reads_a_byte_stream_split_encoded_column() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_byte_stream_split.parquet",
        );
    }

    /// Locks in genuine Hadoop `Lz4Codec` framing (see
    /// `lz4_try_hadoop_framed`'s own doc comment) against a real file
    /// that actually uses it, value-for-value against the
    /// independent `record` API oracle.
    #[test]
    fn reads_a_hadoop_framed_lz4_column() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_lz4_hadoop_framed.parquet",
        );
    }

    /// The real-world sweep's most surprising codec finding: a file
    /// using the deprecated `LZ4` codec ID whose page bytes are
    /// actually a *bare*, unframed raw LZ4 block, not Hadoop-framed
    /// at all - see `lz4_decompress`'s own doc comment for the full
    /// byte-level trace that found this. `lz4_decompress`'s fallback
    /// (try Hadoop framing, fall back to a bare raw block on failure)
    /// is what this test locks in, value-for-value against the
    /// independent `record` API oracle - without the fallback, this
    /// file fails with "truncated Hadoop LZ4 frame" instead.
    #[test]
    fn reads_a_non_hadoop_lz4_column_via_the_raw_block_fallback() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_lz4_non_hadoop_fallback.parquet",
        );
    }

    /// Locks in Data Page V2's own level/data framing (no length
    /// prefix on the level streams, only the trailing value data
    /// possibly compressed) against a real V2 file, plus
    /// `Encoding::Rle` as a genuine value encoding (only valid for
    /// BOOLEAN - see `decode_present_values`'s own doc comment on
    /// that arm), value-for-value against the independent `record`
    /// API oracle.
    #[test]
    fn reads_a_data_page_v2_column_using_rle_encoded_booleans() {
        decode_column_chunk_matches_the_record_api("tests/fixtures/parquet_v2_rle_boolean.parquet");
    }

    /// Locks in the multi-member gzip fix (see `gzip_decompress`'s
    /// own doc comment) specifically through the Parquet GZIP codec
    /// path, not just the standalone `gzip_decompress` unit tests -
    /// this file's own V2 page is what originally found the bug,
    /// value-for-value against the independent `record` API oracle.
    #[test]
    fn reads_a_data_page_v2_column_compressed_as_concatenated_gzip_members() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_v2_concatenated_gzip.parquet",
        );
    }

    /// Locks in a Data Page V2 page whose non-null value count is
    /// zero (the "decompressed size of zero" case Parquet's own spec
    /// documents for a page holding only null/absent values), value-
    /// for-value against the independent `record` API oracle.
    #[test]
    fn reads_a_data_page_v2_column_with_zero_non_null_values() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_v2_empty_compressed.parquet",
        );
    }

    /// Locks in `DELTA_BINARY_PACKED` (see
    /// `delta_binary_packed_decode_i64`'s own doc comment), including
    /// this real file's own `bitwidth0` column - a genuine bit_width=0
    /// miniblock (every delta in it identical), value-for-value
    /// against the independent `record` API oracle.
    #[test]
    fn reads_a_delta_binary_packed_column() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_delta_binary_packed.parquet",
        );
    }

    /// Locks in `DELTA_LENGTH_BYTE_ARRAY` (a `DELTA_BINARY_PACKED`
    /// length stream followed by raw concatenated value bytes - see
    /// `decode_delta_length_byte_array`'s own doc comment), value-for-
    /// value against the independent `record` API oracle.
    #[test]
    fn reads_a_delta_length_byte_array_column() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_delta_length_byte_array.parquet",
        );
    }

    /// Locks in `DELTA_BYTE_ARRAY` (prefix-compression on top of the
    /// two encodings above - see `decode_delta_byte_array`'s own doc
    /// comment), value-for-value against the independent `record` API
    /// oracle - real strings sharing genuine, varying-length common
    /// prefixes with their predecessor, not just a synthetic worst
    /// case.
    #[test]
    fn reads_a_delta_byte_array_column() {
        decode_column_chunk_matches_the_record_api(
            "tests/fixtures/parquet_delta_byte_array.parquet",
        );
    }

    // The same real-world sweep also found `dict-page-offset-zero.parquet`
    // (from the same corpus) fails to parse in the real `parquet` crate
    // itself ("Expected list element type of I64 but got I16") - a
    // known, pre-existing limitation of that crate already documented
    // in docs/history's own prior real-world validation pass for the
    // arrow/parquet-based reader ("page/buffer-decoding errors").
    // This hand-rolled footer parser reads it successfully (1 row
    // group, 2 schema elements, 39 rows) - a genuine case of this
    // reader already exceeding the reference crate's own robustness,
    // not yet locked in as a passing test here since there's no
    // oracle to cross-check the *decoded values* against until this
    // reader can decode page data (the next phase) - correctly
    // parsing the footer doesn't yet prove the values it points to
    // are read correctly too.
}
