
use super::*;
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};

// ---------------------------------------------------------------
// FlatBuffers read-side primitives - verified directly against the
// real `flatbuffers` crate's own source, not derived from the format's
// prose specification alone. Every FlatBuffers scalar is stored
// little-endian; a "table" begins with a 4-byte signed offset (an
// `SOffsetT`) pointing *backward* to its vtable, and a vtable is a
// sequence of 2-byte unsigned offsets (`VOffsetT`): its own byte size,
// the table's own inline byte size, then one entry per declared field
// (0 meaning "field absent, use the default"), giving that field's
// byte offset *within the table's own inline data*. A "reference"
// field (string/vector/nested table/union payload) stores a 4-byte
// unsigned *forward* offset (`UOffsetT`) at that inline position,
// itself relative to its own position, which must be followed once
// more to reach the real data.
// ---------------------------------------------------------------

/// Reads the FlatBuffers root table's own absolute location: a single
/// forward `UOffsetT` at the very start of the buffer.
fn fb_root(buf: &[u8]) -> Result<usize> {
    let off = fb_u32(buf, 0)?;
    Ok(off as usize)
}

fn fb_u32(buf: &[u8], loc: usize) -> Result<u32> {
    let bytes = buf.get(loc..loc + 4).context("truncated FlatBuffers u32")?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn fb_i32(buf: &[u8], loc: usize) -> Result<i32> {
    let bytes = buf.get(loc..loc + 4).context("truncated FlatBuffers i32")?;
    Ok(i32::from_le_bytes(bytes.try_into().unwrap()))
}

fn fb_u16(buf: &[u8], loc: usize) -> Result<u16> {
    let bytes = buf.get(loc..loc + 2).context("truncated FlatBuffers u16")?;
    Ok(u16::from_le_bytes(bytes.try_into().unwrap()))
}

/// A table's own vtable location: `table_loc` holds a backward
/// `SOffsetT` (a signed 4-byte int) that must be *subtracted* from
/// `table_loc` itself - verified directly against `flatbuffers`'s own
/// `BackwardsSOffset::follow` (`primitives.rs`).
fn fb_vtable_loc(buf: &[u8], table_loc: usize) -> Result<usize> {
    let soffset = i64::from(fb_i32(buf, table_loc)?);
    let vloc =
        i64::try_from(table_loc).context("FlatBuffers table location exceeds i64")? - soffset;
    usize::try_from(vloc).context("FlatBuffers vtable location out of range")
}

/// The byte offset (relative to `table_loc`) where field `field_id`'s
/// own value lives within the table's inline data, or `None` if the
/// field is absent (either the vtable is too short to mention it at
/// all - a real, common case for a field added in a newer schema
/// version than the file was written with - or its own vtable entry
/// is explicitly `0`). Verified against `VTable::get_field`/`get`
/// (`vtable.rs`): the field's own vtable entry lives at byte offset
/// `4 + 2*field_id` within the vtable (the first two `VOffsetT` slots
/// are the vtable's own metadata, not a field).
fn fb_field_slot(buf: &[u8], table_loc: usize, field_id: u16) -> Result<Option<usize>> {
    let vloc = fb_vtable_loc(buf, table_loc)?;
    let vtable_num_bytes = usize::from(fb_u16(buf, vloc)?);
    let entry_offset = 4 + 2 * usize::from(field_id);
    if entry_offset + 2 > vtable_num_bytes {
        return Ok(None);
    }
    let field_rel = fb_u16(buf, vloc + entry_offset)?;
    if field_rel == 0 {
        return Ok(None);
    }
    Ok(Some(table_loc + usize::from(field_rel)))
}

fn fb_get_bool(buf: &[u8], table_loc: usize, field_id: u16, default: bool) -> Result<bool> {
    match fb_field_slot(buf, table_loc, field_id)? {
        None => Ok(default),
        Some(loc) => Ok(*buf.get(loc).context("truncated FlatBuffers bool")? != 0),
    }
}

fn fb_get_i16(buf: &[u8], table_loc: usize, field_id: u16, default: i16) -> Result<i16> {
    match fb_field_slot(buf, table_loc, field_id)? {
        None => Ok(default),
        Some(loc) => {
            let bytes = buf.get(loc..loc + 2).context("truncated FlatBuffers i16")?;
            Ok(i16::from_le_bytes(bytes.try_into().unwrap()))
        }
    }
}

fn fb_get_i32(buf: &[u8], table_loc: usize, field_id: u16, default: i32) -> Result<i32> {
    match fb_field_slot(buf, table_loc, field_id)? {
        None => Ok(default),
        Some(loc) => fb_i32(buf, loc),
    }
}

fn fb_get_i64(buf: &[u8], table_loc: usize, field_id: u16, default: i64) -> Result<i64> {
    match fb_field_slot(buf, table_loc, field_id)? {
        None => Ok(default),
        Some(loc) => {
            let bytes = buf.get(loc..loc + 8).context("truncated FlatBuffers i64")?;
            Ok(i64::from_le_bytes(bytes.try_into().unwrap()))
        }
    }
}

fn fb_get_u8(buf: &[u8], table_loc: usize, field_id: u16, default: u8) -> Result<u8> {
    match fb_field_slot(buf, table_loc, field_id)? {
        None => Ok(default),
        Some(loc) => Ok(*buf.get(loc).context("truncated FlatBuffers u8")?),
    }
}

/// Resolves a "reference" field (string/vector/nested table/union
/// payload) to its real, absolute location - the inline slot itself
/// holds a forward `UOffsetT` relative to *its own* position, which
/// must be followed once more (`ForwardsUOffset::follow`,
/// `primitives.rs`) to reach the real data.
fn fb_get_ref(buf: &[u8], table_loc: usize, field_id: u16) -> Result<Option<usize>> {
    let Some(slot) = fb_field_slot(buf, table_loc, field_id)? else {
        return Ok(None);
    };
    let rel = fb_u32(buf, slot)? as usize;
    Ok(Some(slot + rel))
}

/// Follows a forward `UOffsetT` that isn't behind a table field slot -
/// used for the FlatBuffers root itself and for elements of a vector
/// of references (each vector slot is itself a bare forward offset,
/// not preceded by a vtable-mediated field lookup).
fn fb_follow_uoffset(buf: &[u8], loc: usize) -> Result<usize> {
    let rel = fb_u32(buf, loc)? as usize;
    Ok(loc + rel)
}

/// Reads a FlatBuffers string at `loc`: a `UOffsetT` length prefix
/// followed by that many UTF-8 bytes (plus a mandatory, uncounted NUL
/// terminator this reader doesn't need to skip explicitly, since the
/// length prefix alone already bounds the real content).
fn fb_read_string(buf: &[u8], loc: usize) -> Result<&str> {
    let len = fb_u32(buf, loc)? as usize;
    let bytes = buf
        .get(loc + 4..loc + 4 + len)
        .context("truncated FlatBuffers string")?;
    std::str::from_utf8(bytes).context("FlatBuffers string is not valid UTF-8")
}

fn fb_get_string(buf: &[u8], table_loc: usize, field_id: u16) -> Result<Option<&str>> {
    match fb_get_ref(buf, table_loc, field_id)? {
        None => Ok(None),
        Some(loc) => Ok(Some(fb_read_string(buf, loc)?)),
    }
}

/// The element count of a FlatBuffers vector at `loc` (a `UOffsetT`
/// length prefix; elements immediately follow, packed for scalars/
/// structs or as one forward-offset-per-element for
/// strings/tables/unions).
fn fb_vector_len(buf: &[u8], loc: usize) -> Result<usize> {
    Ok(fb_u32(buf, loc)? as usize)
}

/// The absolute location of element `i` in a vector-of-references
/// (strings/tables) at `loc`.
fn fb_vector_ref_at(buf: &[u8], loc: usize, i: usize) -> Result<usize> {
    let elem_slot = loc + 4 + i * 4;
    fb_follow_uoffset(buf, elem_slot)
}

/// The absolute location of element `i` in a vector of fixed-size
/// inline structs (e.g. `Block`/`Buffer`/`FieldNode`, each packed
/// directly with no offset indirection) at `loc`, given the struct's
/// own fixed byte width.
fn fb_vector_struct_at(loc: usize, i: usize, struct_size: usize) -> usize {
    loc + 4 + i * struct_size
}

/// Reads a FlatBuffers vector of packed (non-offset-indirect) `i32`
/// scalars at `loc` - `Union::typeIds` is the one case this reader
/// needs it for.
fn fb_read_i32_vector(buf: &[u8], loc: usize) -> Result<Vec<i32>> {
    let len = fb_vector_len(buf, loc)?;
    (0..len)
        .map(|i| fb_i32(buf, fb_vector_struct_at(loc, i, 4)))
        .collect()
}

/// Reads a FlatBuffers vector of packed `i64` scalars at `loc` -
/// `RecordBatch::variadicBufferCounts` (the per-column buffer count
/// for a variadic type like `Utf8View`/`BinaryView`) is the one case
/// this reader needs it for.
fn fb_read_i64_vector(buf: &[u8], loc: usize) -> Result<Vec<i64>> {
    let len = fb_vector_len(buf, loc)?;
    (0..len)
        .map(|i| {
            let elem_loc = fb_vector_struct_at(loc, i, 8);
            let bytes = buf
                .get(elem_loc..elem_loc + 8)
                .context("truncated FlatBuffers i64 vector element")?;
            Ok(i64::from_le_bytes(bytes.try_into().unwrap()))
        })
        .collect()
}

// ---------------------------------------------------------------
// Arrow IPC file-level framing and Schema/Field parsing.
// ---------------------------------------------------------------

const ARROW_MAGIC: &[u8; 6] = b"ARROW1";
const CONTINUATION_MARKER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];

/// Verified against `arrow-ipc`'s own `gen/Schema.rs` (`Type` enum) -
/// the FlatBuffers union tag selecting which `DataType` table a
/// `Field`'s own `type_` payload is. Only the variants this reader
/// actually supports get a named case; everything else (Union,
/// RunEndEncoded, the *View family, Interval, Duration) is a
/// disclosed, explicit gap - the same "confident common case" scope
/// this project's own Parquet reader already draws for its own set of
/// supported logical types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrowTypeTag {
    Null,
    Int,
    FloatingPoint,
    Binary,
    Utf8,
    Bool,
    Decimal,
    Date,
    Time,
    Timestamp,
    Interval,
    List,
    Struct,
    Union,
    FixedSizeBinary,
    FixedSizeList,
    Map,
    Duration,
    LargeBinary,
    LargeUtf8,
    LargeList,
    RunEndEncoded,
    BinaryView,
    Utf8View,
    ListView,
    LargeListView,
    Other(u8),
}

impl ArrowTypeTag {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Null,
            2 => Self::Int,
            3 => Self::FloatingPoint,
            4 => Self::Binary,
            5 => Self::Utf8,
            6 => Self::Bool,
            7 => Self::Decimal,
            8 => Self::Date,
            9 => Self::Time,
            10 => Self::Timestamp,
            11 => Self::Interval,
            12 => Self::List,
            13 => Self::Struct,
            14 => Self::Union,
            15 => Self::FixedSizeBinary,
            16 => Self::FixedSizeList,
            17 => Self::Map,
            18 => Self::Duration,
            19 => Self::LargeBinary,
            20 => Self::LargeUtf8,
            21 => Self::LargeList,
            22 => Self::RunEndEncoded,
            23 => Self::BinaryView,
            24 => Self::Utf8View,
            25 => Self::ListView,
            26 => Self::LargeListView,
            other => Self::Other(other),
        }
    }
}

/// `gen/Schema.rs`'s own `IntervalUnit` (`YEAR_MONTH` = 0, `DAY_TIME` =
/// 1, `MONTH_DAY_NANO` = 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrowIntervalUnit {
    YearMonth,
    DayTime,
    MonthDayNano,
}

impl ArrowIntervalUnit {
    fn from_i16(v: i16) -> Result<Self> {
        match v {
            0 => Ok(Self::YearMonth),
            1 => Ok(Self::DayTime),
            2 => Ok(Self::MonthDayNano),
            other => bail!("unrecognized Arrow IntervalUnit {other}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrowTimeUnit {
    Second,
    Millisecond,
    Microsecond,
    Nanosecond,
}

impl ArrowTimeUnit {
    fn from_i16(v: i16) -> Result<Self> {
        match v {
            0 => Ok(Self::Second),
            1 => Ok(Self::Millisecond),
            2 => Ok(Self::Microsecond),
            3 => Ok(Self::Nanosecond),
            other => bail!("unrecognized Arrow TimeUnit {other}"),
        }
    }
}

/// This reader's own logical representation of an Arrow `DataType` -
/// deliberately its own small enum rather than a line-for-line port of
/// every `arrow::datatypes::DataType` variant, since only the shapes
/// this reader actually resolves into a rendering ever need a case
/// here (matching `SchemaNode`'s own equivalent role for Parquet).
/// Three fields are parsed but never read: `Decimal.precision` (the
/// same "only `scale` matters for rendering" reasoning as Parquet's
/// own `LogicalType::Decimal`); `Timestamp.timezone` (this reader's
/// own rendering is always a naive, no-offset string - see the
/// oracle comparator's own tolerance for a timezone suffix the
/// oracle adds and this reader doesn't); and `Map.keys_sorted`
/// (whether the entries happen to be pre-sorted by key has no effect
/// on the array-of-pairs representation this reader always produces
/// for a Map, which preserves entry order regardless).
#[allow(dead_code)]
#[derive(Clone, Debug)]
enum ArrowDataType {
    Null,
    Int {
        bit_width: i32,
        is_signed: bool,
    },
    Float16,
    Float32,
    Float64,
    Utf8,
    LargeUtf8,
    Binary,
    LargeBinary,
    FixedSizeBinary {
        byte_width: i32,
    },
    Bool,
    Decimal {
        precision: i32,
        scale: i32,
        bit_width: i32,
    },
    Date {
        unit_is_millisecond: bool,
    },
    Time {
        unit: ArrowTimeUnit,
        bit_width: i32,
    },
    Timestamp {
        unit: ArrowTimeUnit,
        timezone: Option<String>,
    },
    List {
        child: Box<ArrowField>,
    },
    LargeList {
        child: Box<ArrowField>,
    },
    FixedSizeList {
        child: Box<ArrowField>,
        list_size: i32,
    },
    Struct {
        children: Vec<ArrowField>,
    },
    Map {
        entries: Box<ArrowField>,
        keys_sorted: bool,
    },
    Duration {
        unit: ArrowTimeUnit,
    },
    Interval {
        unit: ArrowIntervalUnit,
    },
    Utf8View,
    BinaryView,
    ListView {
        child: Box<ArrowField>,
    },
    LargeListView {
        child: Box<ArrowField>,
    },
    /// Per the IPC spec, `run_ends` and `values` are always exactly
    /// the type's two children, in that fixed order - no field ever
    /// carries a `RunEndEncoded`-specific type table of its own (it's
    /// an empty marker table, the same as `Struct_`/`List`).
    RunEndEncoded {
        run_ends: Box<ArrowField>,
        values: Box<ArrowField>,
    },
    /// `(type_id, field)` pairs in the schema's own declared order -
    /// `type_id` is whatever the file's own `Union.typeIds` vector
    /// says (or, if that vector is absent, the implicit `0..children
    /// .len()`), *not* necessarily a dense `0..n` range, so a row's
    /// runtime type-id byte has to be matched against this list by
    /// value, not used as a direct index.
    Union {
        is_dense: bool,
        children: Vec<(i32, ArrowField)>,
    },
    Other(u8),
}

/// A `Field`'s own `DictionaryEncoding` (`gen/Schema.rs`'s
/// `DictionaryEncoding::VT_ID` = 4, `VT_INDEXTYPE` = 6, `VT_ISORDERED` =
/// 8), present only on a dictionary-encoded field. Confirmed directly
/// against `arrow-ipc`'s own `convert.rs` (`From<crate::Field> for
/// Field`/`get_data_type`) that this is a genuinely separate concept
/// from the field's own `type_type`/`type_` pair: those describe the
/// dictionary's *value* type (what index 0, 1, 2, ... each resolve to),
/// while `dictionary` carries the *index* type (the integer actually
/// stored per row in the `RecordBatch`) plus the id used to look the
/// right `DictionaryBatch` up by.
#[derive(Clone, Copy, Debug)]
struct ArrowDictionaryEncoding {
    id: i64,
    index_bit_width: i32,
    index_is_signed: bool,
}

#[derive(Clone, Debug)]
struct ArrowField {
    name: String,
    nullable: bool,
    data_type: ArrowDataType,
    dictionary: Option<ArrowDictionaryEncoding>,
}

#[derive(Clone, Debug)]
struct ArrowSchema {
    fields: Vec<ArrowField>,
}

/// Parses a `Field` table at `loc` - verified field-by-field against
/// `arrow-ipc`'s own generated `gen/Schema.rs` (`Field::VT_NAME` = 4,
/// `VT_NULLABLE` = 6, `VT_TYPE_TYPE` = 8, `VT_TYPE_` = 10,
/// `VT_DICTIONARY` = 12, `VT_CHILDREN` = 14, `VT_CUSTOM_METADATA` =
/// 16). `children` (used by List/LargeList/FixedSizeList/Struct/Map,
/// and empty for every other type) is itself a vector of nested
/// `Field` tables - Arrow expresses nesting through the schema's own
/// field tree, unlike Parquet's flat, depth-first `SchemaElement`
/// list.
fn parse_field(buf: &[u8], loc: usize) -> Result<ArrowField> {
    let name = fb_get_string(buf, loc, 0)?.unwrap_or("").to_string();
    let nullable = fb_get_bool(buf, loc, 1, false)?;
    let type_tag = ArrowTypeTag::from_u8(fb_get_u8(buf, loc, 2, 0)?);
    let type_loc = fb_get_ref(buf, loc, 3)?;

    // field 4 (`VT_DICTIONARY` = 12) - see `ArrowDictionaryEncoding`'s
    // own doc comment for why this is parsed independently of the
    // `type_type`/`type_` pair just above rather than folded into it.
    let dictionary = match fb_get_ref(buf, loc, 4)? {
        None => None,
        Some(dict_loc) => {
            let id = fb_get_i64(buf, dict_loc, 0, 0)?;
            let index_type_loc = fb_get_ref(buf, dict_loc, 1)?
                .context("Arrow dictionary-encoded field missing its own index type")?;
            let index_bit_width = fb_get_i32(buf, index_type_loc, 0, 0)?;
            let index_is_signed = fb_get_bool(buf, index_type_loc, 1, false)?;
            Some(ArrowDictionaryEncoding {
                id,
                index_bit_width,
                index_is_signed,
            })
        }
    };

    let children = match fb_get_ref(buf, loc, 5)? {
        None => Vec::new(),
        Some(vec_loc) => {
            let len = fb_vector_len(buf, vec_loc)?;
            (0..len)
                .map(|i| {
                    let field_loc = fb_vector_ref_at(buf, vec_loc, i)?;
                    parse_field(buf, field_loc)
                })
                .collect::<Result<Vec<_>>>()?
        }
    };

    let data_type = parse_data_type(buf, type_tag, type_loc, children)?;

    Ok(ArrowField {
        name,
        nullable,
        data_type,
        dictionary,
    })
}

fn one_child(mut children: Vec<ArrowField>, type_name: &str) -> Result<ArrowField> {
    if children.len() != 1 {
        bail!(
            "Arrow {type_name} field must have exactly one child, got {}",
            children.len()
        );
    }
    Ok(children.remove(0))
}

/// Resolves a `Field`'s own `type_type`/`type_`/`children` triple into
/// this reader's `ArrowDataType`. `type_loc` is `None` exactly when
/// the underlying FlatBuffers type table has no fields of its own
/// (verified against `gen/Schema.rs`: `Utf8`/`Binary`/`LargeUtf8`/
/// `LargeBinary`/`Bool`/`Struct_`/`List`/`LargeList` are all empty
/// marker tables - Arrow still writes a zero-length table for them so
/// `type_()` returns `Some`, but this reader never needs to dereference
/// it since there's nothing to read).
fn parse_data_type(
    buf: &[u8],
    tag: ArrowTypeTag,
    type_loc: Option<usize>,
    children: Vec<ArrowField>,
) -> Result<ArrowDataType> {
    Ok(match tag {
        ArrowTypeTag::Null => ArrowDataType::Null,
        ArrowTypeTag::Int => {
            let loc = type_loc.context("Arrow Int field missing its own type table")?;
            let bit_width = fb_get_i32(buf, loc, 0, 0)?;
            let is_signed = fb_get_bool(buf, loc, 1, false)?;
            ArrowDataType::Int {
                bit_width,
                is_signed,
            }
        }
        ArrowTypeTag::FloatingPoint => {
            let loc = type_loc.context("Arrow FloatingPoint field missing its own type table")?;
            match fb_get_i16(buf, loc, 0, 0)? {
                0 => ArrowDataType::Float16,
                1 => ArrowDataType::Float32,
                2 => ArrowDataType::Float64,
                other => bail!("unrecognized Arrow FloatingPoint precision {other}"),
            }
        }
        ArrowTypeTag::Utf8 => ArrowDataType::Utf8,
        ArrowTypeTag::LargeUtf8 => ArrowDataType::LargeUtf8,
        ArrowTypeTag::Binary => ArrowDataType::Binary,
        ArrowTypeTag::LargeBinary => ArrowDataType::LargeBinary,
        ArrowTypeTag::FixedSizeBinary => {
            let loc = type_loc.context("Arrow FixedSizeBinary field missing its own type table")?;
            ArrowDataType::FixedSizeBinary {
                byte_width: fb_get_i32(buf, loc, 0, 0)?,
            }
        }
        ArrowTypeTag::Bool => ArrowDataType::Bool,
        ArrowTypeTag::Decimal => {
            let loc = type_loc.context("Arrow Decimal field missing its own type table")?;
            ArrowDataType::Decimal {
                precision: fb_get_i32(buf, loc, 0, 0)?,
                scale: fb_get_i32(buf, loc, 1, 0)?,
                // Verified against `gen/Schema.rs`'s own `Decimal::
                // bitWidth` accessor: defaults to 128 when absent
                // (only 128 and 256 are ever valid).
                bit_width: fb_get_i32(buf, loc, 2, 128)?,
            }
        }
        ArrowTypeTag::Date => {
            let loc = type_loc.context("Arrow Date field missing its own type table")?;
            ArrowDataType::Date {
                unit_is_millisecond: fb_get_i16(buf, loc, 0, 0)? == 1,
            }
        }
        ArrowTypeTag::Time => {
            let loc = type_loc.context("Arrow Time field missing its own type table")?;
            ArrowDataType::Time {
                // Default is Millisecond (1), not Second (0) - the
                // same real, found-not-assumed default mismatch as
                // `Duration`'s own fix just above, verified directly
                // against `gen/Schema.rs`'s `Time::unit` accessor
                // (`Some(TimeUnit::MILLISECOND)`) and `TimeBuilder::
                // add_unit`'s own `push_slot(..., TimeUnit::
                // MILLISECOND)` (which omits the field whenever the
                // real value equals this default, the standard
                // FlatBuffers convention every compliant writer
                // follows, not just `pyarrow`'s).
                unit: ArrowTimeUnit::from_i16(fb_get_i16(buf, loc, 0, 1)?)?,
                bit_width: fb_get_i32(buf, loc, 1, 32)?,
            }
        }
        ArrowTypeTag::Timestamp => {
            let loc = type_loc.context("Arrow Timestamp field missing its own type table")?;
            let unit = ArrowTimeUnit::from_i16(fb_get_i16(buf, loc, 0, 0)?)?;
            let timezone = fb_get_string(buf, loc, 1)?.map(str::to_string);
            ArrowDataType::Timestamp { unit, timezone }
        }
        ArrowTypeTag::List => ArrowDataType::List {
            child: Box::new(one_child(children, "List")?),
        },
        ArrowTypeTag::LargeList => ArrowDataType::LargeList {
            child: Box::new(one_child(children, "LargeList")?),
        },
        ArrowTypeTag::FixedSizeList => {
            let loc = type_loc.context("Arrow FixedSizeList field missing its own type table")?;
            ArrowDataType::FixedSizeList {
                child: Box::new(one_child(children, "FixedSizeList")?),
                list_size: fb_get_i32(buf, loc, 0, 0)?,
            }
        }
        ArrowTypeTag::Struct => ArrowDataType::Struct { children },
        ArrowTypeTag::Map => {
            let loc = type_loc.context("Arrow Map field missing its own type table")?;
            ArrowDataType::Map {
                entries: Box::new(one_child(children, "Map")?),
                keys_sorted: fb_get_bool(buf, loc, 0, false)?,
            }
        }
        ArrowTypeTag::Duration => {
            let loc = type_loc.context("Arrow Duration field missing its own type table")?;
            // Default is Millisecond (1), not Second (0) - verified
            // directly against `gen/Schema.rs`'s own `Duration::unit`
            // accessor (`Some(TimeUnit::MILLISECOND)`), unlike
            // Time/Timestamp's genuinely-0/Second default. A real,
            // found-not-assumed bug: a `pyarrow`-written Millisecond-
            // unit Duration column omits this field entirely (its
            // value equals the schema's own declared default, so
            // FlatBuffers never writes it), and the wrong fallback
            // silently resolved it as Second instead - caught by the
            // oracle comparison test, not reasoned out in advance.
            ArrowDataType::Duration {
                unit: ArrowTimeUnit::from_i16(fb_get_i16(buf, loc, 0, 1)?)?,
            }
        }
        ArrowTypeTag::Interval => {
            let loc = type_loc.context("Arrow Interval field missing its own type table")?;
            ArrowDataType::Interval {
                unit: ArrowIntervalUnit::from_i16(fb_get_i16(buf, loc, 0, 0)?)?,
            }
        }
        ArrowTypeTag::Utf8View => ArrowDataType::Utf8View,
        ArrowTypeTag::BinaryView => ArrowDataType::BinaryView,
        ArrowTypeTag::ListView => ArrowDataType::ListView {
            child: Box::new(one_child(children, "ListView")?),
        },
        ArrowTypeTag::LargeListView => ArrowDataType::LargeListView {
            child: Box::new(one_child(children, "LargeListView")?),
        },
        ArrowTypeTag::RunEndEncoded => {
            if children.len() != 2 {
                bail!(
                    "Arrow RunEndEncoded field must have exactly two children (run_ends, \
                         values), got {}",
                    children.len()
                );
            }
            let mut it = children.into_iter();
            ArrowDataType::RunEndEncoded {
                run_ends: Box::new(it.next().unwrap()),
                values: Box::new(it.next().unwrap()),
            }
        }
        ArrowTypeTag::Union => {
            let loc = type_loc.context("Arrow Union field missing its own type table")?;
            // `mode` defaults to Sparse when the slot is absent,
            // verified against `gen/Schema.rs`'s own `Union::mode`
            // accessor.
            let is_dense = fb_get_i16(buf, loc, 0, 0)? == 1;
            let type_ids = match fb_get_ref(buf, loc, 1)? {
                Some(vec_loc) => fb_read_i32_vector(buf, vec_loc)?,
                // `typeIds` absent means the implicit `0..children.len()`
                // range, verified against `arrow-ipc`'s own
                // `convert.rs` (`UnionMode`/`UnionFields` resolution).
                None => (0..i32::try_from(children.len()).unwrap_or(0)).collect(),
            };
            if type_ids.len() != children.len() {
                bail!(
                    "Arrow Union has {} children but {} typeIds",
                    children.len(),
                    type_ids.len()
                );
            }
            ArrowDataType::Union {
                is_dense,
                children: type_ids.into_iter().zip(children).collect(),
            }
        }
        ArrowTypeTag::Other(other) => ArrowDataType::Other(other),
    })
}

/// Parses a `Schema` table at `loc` - `Schema::VT_FIELDS` = 6, a
/// vector of nested `Field` tables (verified against `gen/Schema.rs`).
fn parse_schema(buf: &[u8], loc: usize) -> Result<ArrowSchema> {
    let fields = match fb_get_ref(buf, loc, 1)? {
        None => Vec::new(),
        Some(vec_loc) => {
            let len = fb_vector_len(buf, vec_loc)?;
            (0..len)
                .map(|i| {
                    let field_loc = fb_vector_ref_at(buf, vec_loc, i)?;
                    parse_field(buf, field_loc)
                })
                .collect::<Result<Vec<_>>>()?
        }
    };
    Ok(ArrowSchema { fields })
}

/// One `Block` entry from the file footer's own `recordBatches`/
/// `dictionaries` vectors - a fixed-size FlatBuffers *struct* (24
/// bytes, no vtable at all: `offset` (i64) @0, `metaDataLength` (i32)
/// @8, `bodyLength` (i64) @16, verified against `gen/File.rs`), giving
/// the absolute file offset and byte lengths of one encapsulated
/// message.
#[derive(Clone, Copy, Debug)]
struct ArrowBlock {
    offset: i64,
    meta_data_length: i32,
    body_length: i64,
}

fn read_block_struct(buf: &[u8], loc: usize) -> Result<ArrowBlock> {
    let offset_bytes = buf.get(loc..loc + 8).context("truncated Arrow IPC Block")?;
    let meta_bytes = buf
        .get(loc + 8..loc + 12)
        .context("truncated Arrow IPC Block")?;
    let body_bytes = buf
        .get(loc + 16..loc + 24)
        .context("truncated Arrow IPC Block")?;
    Ok(ArrowBlock {
        offset: i64::from_le_bytes(offset_bytes.try_into().unwrap()),
        meta_data_length: i32::from_le_bytes(meta_bytes.try_into().unwrap()),
        body_length: i64::from_le_bytes(body_bytes.try_into().unwrap()),
    })
}

#[derive(Debug)]
struct ArrowFileFooter {
    schema: ArrowSchema,
    dictionaries: Vec<ArrowBlock>,
    record_batches: Vec<ArrowBlock>,
}

/// Reads an Arrow IPC file's own trailing footer, mirroring the
/// reference `arrow-ipc` crate's own `FileReaderBuilder::build`
/// (`reader.rs`): the file's last 10 bytes are a 4-byte little-endian
/// footer length followed by the 6-byte `ARROW1` magic (`gen/
/// File.rs`'s own `Footer` table then lives immediately before that,
/// `footer_len` bytes long). The reference reader never actually
/// verifies the *leading* magic at the start of the file (it seeks
/// straight to the trailing 10 bytes and works backward from there),
/// but this function still checks it as a cheap, real sanity check
/// before trusting the rest of the file - the same "verify what's
/// verifiable" discipline this project applies to every other format's
/// magic-number check.
/// Parses the footer's own FlatBuffers `Footer` table - shared by
/// both `read_footer` (the whole-buffer form kept for this module's
/// own test suite) and `open_and_read_footer` (the `Seek`-based
/// production form): once the footer's own bytes are in hand, every
/// `fb_*` accessor below already addresses positions relative to
/// *that* buffer, not the whole file, so there's nothing left that
/// differs between the two callers from this point on.
fn parse_footer_table(footer_buf: &[u8]) -> Result<ArrowFileFooter> {
    let footer_table = fb_root(footer_buf)?;
    let schema_loc = fb_get_ref(footer_buf, footer_table, 1)?
        .context("Arrow IPC footer missing its own schema")?;
    let schema = parse_schema(footer_buf, schema_loc)?;

    let read_blocks = |field_id: u16| -> Result<Vec<ArrowBlock>> {
        match fb_get_ref(footer_buf, footer_table, field_id)? {
            None => Ok(Vec::new()),
            Some(vec_loc) => {
                let len = fb_vector_len(footer_buf, vec_loc)?;
                (0..len)
                    .map(|i| {
                        let block_loc = fb_vector_struct_at(vec_loc, i, 24);
                        read_block_struct(footer_buf, block_loc)
                    })
                    .collect()
            }
        }
    };
    let dictionaries = read_blocks(2)?;
    let record_batches = read_blocks(3)?;

    Ok(ArrowFileFooter {
        schema,
        dictionaries,
        record_batches,
    })
}

/// `#[allow(dead_code)]`: the production entry point
/// (`profile_arrow_ipc_file`) reads via `open_and_read_footer`
/// instead now, so this whole-buffer form is only ever reached by
/// this module's own `#[cfg(test)]` code (`read_arrow_ipc_file_rows`
/// and its own test suite), invisible to a plain, non-test build -
/// the same reason `parquet_support::read_footer` needs the
/// identical allow.
#[allow(dead_code)]
fn read_footer(file_data: &[u8]) -> Result<ArrowFileFooter> {
    if file_data.len() < 8 || &file_data[..6] != ARROW_MAGIC {
        bail!("not a valid Arrow IPC file (missing leading ARROW1 magic)");
    }
    if file_data.len() < 10 {
        bail!("Arrow IPC file too short to contain a footer");
    }
    let trailer_start = file_data.len() - 10;
    let trailer = &file_data[trailer_start..];
    if &trailer[4..10] != ARROW_MAGIC {
        bail!("not a valid Arrow IPC file (missing trailing ARROW1 magic)");
    }
    let footer_len = u32::from_le_bytes(trailer[0..4].try_into().unwrap()) as usize;
    let footer_start = trailer_start
        .checked_sub(footer_len)
        .context("Arrow IPC footer length exceeds file size")?;
    let footer_buf = &file_data[footer_start..trailer_start];
    parse_footer_table(footer_buf)
}

/// Reads just the file's own leading magic and trailing magic/
/// footer-length/footer bytes via `Seek`, instead of `read_footer`'s
/// own whole-file buffer (kept exactly as-is for this module's test
/// suite). The production entry point never needs more than the
/// footer up front - every dictionary and record batch is read
/// later, on demand, by `read_block_bytes`, bounded to exactly that
/// block's own byte span rather than the whole file regardless of
/// how many blocks it has.
fn open_and_read_footer(path: &Path) -> Result<(fs::File, ArrowFileFooter)> {
    let mut file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let file_len = file
        .metadata()
        .with_context(|| format!("failed to read metadata for {path:?}"))?
        .len();
    if file_len < 10 {
        bail!("Arrow IPC file too short to contain a footer");
    }
    let mut head = [0u8; 6];
    file.read_exact(&mut head)
        .with_context(|| format!("failed reading {path:?}"))?;
    if head != *ARROW_MAGIC {
        bail!("not a valid Arrow IPC file (missing leading ARROW1 magic)");
    }
    file.seek(SeekFrom::End(-10))
        .with_context(|| format!("failed seeking into {path:?}"))?;
    let mut trailer = [0u8; 10];
    file.read_exact(&mut trailer)
        .with_context(|| format!("failed reading {path:?}"))?;
    if trailer[4..10] != *ARROW_MAGIC {
        bail!("not a valid Arrow IPC file (missing trailing ARROW1 magic)");
    }
    let footer_len = u32::from_le_bytes(trailer[0..4].try_into().unwrap()) as u64;
    let trailer_start = file_len - 10;
    let footer_start = trailer_start
        .checked_sub(footer_len)
        .context("Arrow IPC footer length exceeds file size")?;
    file.seek(SeekFrom::Start(footer_start))
        .with_context(|| format!("failed seeking into {path:?}"))?;
    let mut footer_buf = vec![0u8; footer_len as usize];
    file.read_exact(&mut footer_buf)
        .with_context(|| format!("failed reading the Arrow IPC footer in {path:?}"))?;
    let footer = parse_footer_table(&footer_buf)?;
    Ok((file, footer))
}

/// Reads exactly one `Block`'s own bytes (metadata immediately
/// followed by body, per the IPC file format's own framing) off disk
/// via `Seek` - the change that lets a dictionary or record batch be
/// decoded without the whole file, or even every other block, ever
/// being resident at once.
fn read_block_bytes(file: &mut fs::File, block: &ArrowBlock) -> Result<Vec<u8>> {
    let offset = u64::try_from(block.offset).context("negative Arrow IPC Block offset")?;
    let meta_len = u64::try_from(block.meta_data_length)
        .context("negative Arrow IPC Block metadata length")?;
    let body_len =
        u64::try_from(block.body_length).context("negative Arrow IPC Block body length")?;
    let total = meta_len
        .checked_add(body_len)
        .context("Arrow IPC Block length overflow")?;
    file.seek(SeekFrom::Start(offset))
        .context("failed seeking to an Arrow IPC block")?;
    let mut buf =
        vec![0u8; usize::try_from(total).context("Arrow IPC block is implausibly large")?];
    file.read_exact(&mut buf)
        .context("truncated Arrow IPC block")?;
    Ok(buf)
}

// ---------------------------------------------------------------
// Phase 2: RecordBatch/DictionaryBatch message parsing and buffer
// decoding - turning a footer's own `Block` list (or, for the
// streaming format, a sequential run of encapsulated messages) into
// real column values. Verified the same way Phase 1 was: directly
// against `arrow-ipc`'s own generated FlatBuffers bindings
// (`gen/Message.rs`) for every field ID and struct layout below, and
// against `reader.rs`'s own `RecordBatchDecoder` for the per-type
// buffer/node consumption order and the body-compression framing
// (`compression.rs`).
// ---------------------------------------------------------------

/// One `FieldNode` entry - a fixed-size FlatBuffers *struct* (16
/// bytes, no vtable: `length` (i64) @0, `null_count` (i64) @8,
/// verified against `gen/Message.rs`), one per array-producing field
/// in a `RecordBatch`'s depth-first traversal (a nested type gets one
/// node for itself *and* one for each descendant).
#[derive(Clone, Copy, Debug)]
struct ArrowFieldNode {
    length: i64,
    null_count: i64,
}

fn read_field_node_struct(buf: &[u8], loc: usize) -> Result<ArrowFieldNode> {
    let length_bytes = buf
        .get(loc..loc + 8)
        .context("truncated Arrow IPC FieldNode")?;
    let null_count_bytes = buf
        .get(loc + 8..loc + 16)
        .context("truncated Arrow IPC FieldNode")?;
    Ok(ArrowFieldNode {
        length: i64::from_le_bytes(length_bytes.try_into().unwrap()),
        null_count: i64::from_le_bytes(null_count_bytes.try_into().unwrap()),
    })
}

/// One `Buffer` entry - another fixed-size struct (16 bytes: `offset`
/// (i64) @0, `length` (i64) @8, verified against `gen/Message.rs`),
/// giving one buffer's own byte range *relative to the message's own
/// body* (the bytes immediately following the message's metadata,
/// whose total length is `Message::bodyLength`).
#[derive(Clone, Copy, Debug)]
struct ArrowBufferRegion {
    offset: i64,
    length: i64,
}

fn read_buffer_region_struct(buf: &[u8], loc: usize) -> Result<ArrowBufferRegion> {
    let offset_bytes = buf
        .get(loc..loc + 8)
        .context("truncated Arrow IPC Buffer")?;
    let length_bytes = buf
        .get(loc + 8..loc + 16)
        .context("truncated Arrow IPC Buffer")?;
    Ok(ArrowBufferRegion {
        offset: i64::from_le_bytes(offset_bytes.try_into().unwrap()),
        length: i64::from_le_bytes(length_bytes.try_into().unwrap()),
    })
}

/// `RecordBatch::VT_COMPRESSION` = 10's own nested `BodyCompression`
/// table (`VT_CODEC` = 4, `VT_METHOD` = 6, both `i8` unions -
/// `CompressionType::LZ4_FRAME` = 0/`ZSTD` = 1,
/// `BodyCompressionMethod::BUFFER` = 0 - verified against `gen/
/// Message.rs`). Its mere *presence* on a `RecordBatch` (as opposed to
/// any particular codec value) is what signals every buffer in that
/// batch carries the 8-byte uncompressed-length prefix described on
/// `decompress_ipc_buffer` below - an uncompressed `RecordBatch` has
/// no `BodyCompression` table at all, not one with a "no compression"
/// codec value.
#[derive(Clone, Copy, Debug)]
struct ArrowBodyCompression {
    codec: u8,
    method: u8,
}

#[derive(Clone, Debug)]
struct ArrowRecordBatchMeta {
    // Row count of the batch - `profile_arrow_ipc_file`'s own
    // column-oriented path gets its length from the decoded column
    // vectors themselves instead, but the row-object paths
    // (`decode_record_batch`, test-only, and `stream_arrow_ipc_rows_
    // for_sql`'s own per-batch transpose) read this directly.
    length: i64,
    nodes: Vec<ArrowFieldNode>,
    buffers: Vec<ArrowBufferRegion>,
    compression: Option<ArrowBodyCompression>,
    /// `RecordBatch::VT_VARIADICBUFFERCOUNTS` (field 4, offset 12) -
    /// one entry per `Utf8View`/`BinaryView` column in the schema (in
    /// schema-encounter order), giving how many trailing data buffers
    /// that column's own view buffer references in *this* batch. Only
    /// present in files that actually use a variadic type; absent
    /// (an empty `Vec`) otherwise.
    variadic_counts: Vec<i64>,
}

fn parse_record_batch_meta(buf: &[u8], loc: usize) -> Result<ArrowRecordBatchMeta> {
    let length = fb_get_i64(buf, loc, 0, 0)?;
    let nodes = match fb_get_ref(buf, loc, 1)? {
        None => Vec::new(),
        Some(vec_loc) => {
            let len = fb_vector_len(buf, vec_loc)?;
            (0..len)
                .map(|i| read_field_node_struct(buf, fb_vector_struct_at(vec_loc, i, 16)))
                .collect::<Result<Vec<_>>>()?
        }
    };
    let buffers = match fb_get_ref(buf, loc, 2)? {
        None => Vec::new(),
        Some(vec_loc) => {
            let len = fb_vector_len(buf, vec_loc)?;
            (0..len)
                .map(|i| read_buffer_region_struct(buf, fb_vector_struct_at(vec_loc, i, 16)))
                .collect::<Result<Vec<_>>>()?
        }
    };
    let compression = match fb_get_ref(buf, loc, 3)? {
        None => None,
        Some(c_loc) => Some(ArrowBodyCompression {
            codec: fb_get_u8(buf, c_loc, 0, 0)?,
            method: fb_get_u8(buf, c_loc, 1, 0)?,
        }),
    };
    let variadic_counts = match fb_get_ref(buf, loc, 4)? {
        None => Vec::new(),
        Some(vec_loc) => fb_read_i64_vector(buf, vec_loc)?,
    };
    Ok(ArrowRecordBatchMeta {
        length,
        nodes,
        buffers,
        compression,
        variadic_counts,
    })
}

#[derive(Clone, Debug)]
struct ArrowDictionaryBatchMeta {
    id: i64,
    is_delta: bool,
    data: ArrowRecordBatchMeta,
}

fn parse_dictionary_batch_meta(buf: &[u8], loc: usize) -> Result<ArrowDictionaryBatchMeta> {
    let id = fb_get_i64(buf, loc, 0, 0)?;
    let data_loc = fb_get_ref(buf, loc, 1)?
        .context("Arrow IPC DictionaryBatch missing its own nested RecordBatch")?;
    let data = parse_record_batch_meta(buf, data_loc)?;
    let is_delta = fb_get_bool(buf, loc, 2, false)?;
    Ok(ArrowDictionaryBatchMeta { id, is_delta, data })
}

enum ArrowMessageHeader {
    Schema,
    DictionaryBatch(ArrowDictionaryBatchMeta),
    RecordBatch(ArrowRecordBatchMeta),
    None,
}

// `body_length` is only ever needed by the Streaming format's own
// reader (`read_arrow_ipc_stream_rows`) - the File format instead
// gets its message bodies' exact offset/length from the footer's own
// `Block` structs, which is what `read_message_at` actually uses.
#[allow(dead_code)]
struct ArrowMessage {
    header: ArrowMessageHeader,
    body_length: i64,
}

/// Parses one encapsulated message's own metadata block: a 4-byte
/// continuation marker (`0xFFFFFFFF`, always written by every modern -
/// post-0.15 - Arrow IPC producer; this reader doesn't attempt the
/// legacy pre-continuation-marker framing, the same "confident common
/// case, disclosed gap" scope this whole campaign already draws
/// elsewhere), a 4-byte little-endian metadata length (verified
/// directly against `arrow-ipc`'s own `MessageReader::maybe_next` -
/// this length is the *exact* byte count of the FlatBuffers `Message`
/// that follows, already inclusive of whatever padding the writer
/// added to keep the whole prefix+message block 8-byte aligned; a
/// reader never re-derives or rounds it, just reads exactly that many
/// bytes), that many bytes of FlatBuffers-encoded `Message`, and then
/// (for File-format blocks - `ArrowBlock::meta_data_length` already
/// covers the same span) the message body immediately follows.
/// Returns `Ok(None)` for a streaming-format end-of-stream marker (a
/// zero metadata length), which never appears in a File-format block.
fn parse_message(meta_buf: &[u8]) -> Result<Option<ArrowMessage>> {
    let marker = meta_buf
        .get(0..4)
        .context("truncated Arrow IPC message continuation marker")?;
    if marker != CONTINUATION_MARKER {
        bail!(
            "Arrow IPC message is missing its own 0xFFFFFFFF continuation marker - a \
                 pre-0.15 legacy-framed file isn't supported"
        );
    }
    let meta_len = fb_i32(meta_buf, 4)? as usize;
    if meta_len == 0 {
        return Ok(None);
    }
    let fb_buf = meta_buf
        .get(8..8 + meta_len)
        .context("truncated Arrow IPC message metadata")?;
    let root = fb_root(fb_buf)?;
    let header_type = fb_get_u8(fb_buf, root, 1, 0)?;
    let header_loc = fb_get_ref(fb_buf, root, 2)?;
    let body_length = fb_get_i64(fb_buf, root, 3, 0)?;
    let header = match header_type {
        0 => ArrowMessageHeader::None,
        1 => ArrowMessageHeader::Schema,
        2 => {
            let loc =
                header_loc.context("Arrow IPC DictionaryBatch message missing its own header")?;
            ArrowMessageHeader::DictionaryBatch(parse_dictionary_batch_meta(fb_buf, loc)?)
        }
        3 => {
            let loc = header_loc.context("Arrow IPC RecordBatch message missing its own header")?;
            ArrowMessageHeader::RecordBatch(parse_record_batch_meta(fb_buf, loc)?)
        }
        other => bail!(
            "unsupported Arrow IPC message header type {other} (Tensor/SparseTensor aren't \
                 supported - this reader only handles Schema/DictionaryBatch/RecordBatch \
                 messages)"
        ),
    };
    Ok(Some(ArrowMessage {
        header,
        body_length,
    }))
}

/// Reads one message at absolute file offset `offset`, given the whole
/// file's own bytes - the File-format entry point (a `Block`'s own
/// `offset`/`meta_data_length`/`body_length` already say exactly where
/// everything is, so no scanning is needed). Returns the parsed
/// message header plus the message's own body slice (immediately
/// following its metadata).
fn read_message_at(
    file_data: &[u8],
    offset: i64,
    meta_data_length: i32,
    body_length: i64,
) -> Result<(ArrowMessageHeader, &[u8])> {
    let offset = usize::try_from(offset).context("negative Arrow IPC Block offset")?;
    let meta_len =
        usize::try_from(meta_data_length).context("negative Arrow IPC Block metadata length")?;
    let body_len = usize::try_from(body_length).context("negative Arrow IPC Block body length")?;
    let meta_buf = file_data
        .get(offset..offset + meta_len)
        .context("Arrow IPC Block metadata region out of bounds")?;
    let message = parse_message(meta_buf)?
        .context("Arrow IPC Block points at a bare end-of-stream marker, not a real message")?;
    let body = file_data
        .get(offset + meta_len..offset + meta_len + body_len)
        .context("Arrow IPC Block body region out of bounds")?;
    Ok((message.header, body))
}

/// Slices one buffer region out of a message's own body and, if the
/// batch is compressed, decompresses it. A zero-length buffer region
/// is never run through compression at all (matching `arrow-ipc`'s own
/// `read_buffer`'s explicit "empty buffer" special case), since a
/// length-0 slice has no 8-byte uncompressed-length prefix to even
/// read.
fn read_ipc_buffer(
    body: &[u8],
    region: ArrowBufferRegion,
    compression: Option<ArrowBodyCompression>,
) -> Result<Vec<u8>> {
    let start = usize::try_from(region.offset).context("negative Arrow IPC buffer offset")?;
    let len = usize::try_from(region.length).context("negative Arrow IPC buffer length")?;
    let raw = body
        .get(start..start + len)
        .context("Arrow IPC buffer region out of bounds of its own message body")?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    match compression {
        None => Ok(raw.to_vec()),
        Some(c) => decompress_ipc_buffer(raw, c),
    }
}

/// The 8-byte uncompressed-length prefix every compressed buffer
/// carries individually (`BodyCompressionMethod::BUFFER`, the only
/// method this reader supports - `STREAM` mode, which compresses the
/// whole message body as one unit instead of per-buffer, is a
/// disclosed gap), verified directly against `compression.rs`'s own
/// `read_uncompressed_size`/`decompress_to_buffer`: `0` means the
/// buffer is genuinely empty, `-1` means the bytes that follow are
/// already-uncompressed raw data (compression would have made them
/// larger, so the writer skipped it), and any other value is the real
/// target size the compressed bytes that follow must decompress to
/// exactly.
fn decompress_ipc_buffer(raw: &[u8], compression: ArrowBodyCompression) -> Result<Vec<u8>> {
    if compression.method != 0 {
        bail!(
            "Arrow IPC BodyCompressionMethod::STREAM isn't supported - this reader only \
                 handles the (overwhelmingly common) per-buffer BUFFER compression method"
        );
    }
    let prefix = raw
        .get(0..8)
        .context("truncated Arrow IPC compressed-buffer length prefix")?;
    let declared = i64::from_le_bytes(prefix.try_into().unwrap());
    if declared == 0 {
        return Ok(Vec::new());
    }
    if declared == -1 {
        return Ok(raw[8..].to_vec());
    }
    let target = usize::try_from(declared)
        .context("negative/invalid Arrow IPC uncompressed buffer length")?;
    let compressed = &raw[8..];
    let out = match compression.codec {
        0 => lz4_frame_decompress(compressed, target)?,
        1 => super::zstd_support::zstd_decompress(compressed)?,
        other => bail!("unsupported Arrow IPC BodyCompression codec {other}"),
    };
    if out.len() != target {
        bail!(
            "Arrow IPC compressed buffer decompressed to {} bytes, expected {target}",
            out.len()
        );
    }
    Ok(out)
}

/// Decodes a standard LZ4 Frame (magic `0x184D2204`) - the container
/// Arrow IPC's own `LZ4_FRAME` `BodyCompression` codec uses (via
/// `lz4_flex::frame::FrameDecoder`, confirmed directly in `arrow-ipc`'s
/// own `compression.rs`), a meaningfully different envelope from
/// Parquet's own raw-block/Hadoop-framed LZ4 conventions this project
/// already hand-rolled - only the innermost block-decode algorithm
/// (`lz4_support::lz4_block_decompress_into`, its own shared module -
/// see that function's own doc comment) is actually shared between the
/// two. Every block is decoded into one persistent, frame-wide buffer
/// rather than its own throwaway one - real, found via testing rather
/// than reasoned about in advance: a real `pyarrow`-written multi-
/// block LZ4 feather file (anything past a few thousand rows) failed
/// outright with "LZ4 match offset out of bounds", because the LZ4
/// Frame format's default "linked blocks" mode lets a block's own
/// matches reference up to 64KB of *already-decoded bytes from a
/// previous block* in the same frame - a real, common, spec-legal
/// shape this project's own small, single-block committed fixture
/// never exercised. Decoding every block into a single, ever-growing
/// buffer (rather than resetting to empty per block) handles this
/// correctly regardless of whether the frame declared itself
/// independent or linked - a valid encoder never emits a backward
/// reference past what it declared, so accepting more than a strict
/// "independent" mode requires is harmless in practice, and this
/// project has no independent-blocks fixture to justify a second,
/// narrower code path.
/// Verified directly against the reference LZ4 Frame Format spec
/// (github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md): a 4-byte
/// magic, a frame descriptor (FLG byte - version/block-independence/
/// block-checksum/content-size/content-checksum/dict-id flag bits; BD
/// byte - block max-size, unused for decoding, since every block
/// already states its own size; optional 8-byte content size; optional
/// 4-byte dictionary ID, never expected here since this project's own
/// use case never *writes* Arrow IPC, only reads it; a 1-byte header
/// checksum, not verified - the same "skip, don't verify, an optional
/// checksum this reader has no independent need to check" treatment
/// already given to gzip/zstd's own optional checksums where this
/// project doesn't need write-side round-tripping), then a sequence of
/// blocks, each a 4-byte little-endian size word (the high bit flags
/// "already uncompressed", the low 31 bits are the byte count; an
/// all-zero word ends the sequence) followed by that many bytes -
/// either raw, or a standard LZ4 block decoded via the same core loop
/// Parquet's own LZ4 pages use - and an optional trailing 4-byte block
/// checksum (skipped, not verified, same reasoning as the header
/// checksum), ending with an optional 4-byte content checksum (also
/// skipped).
fn lz4_frame_decompress(input: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(expected_len);
    super::lz4_support::lz4_frame_decode(input, &mut out)?;
    if out.len() != expected_len {
        bail!(
            "LZ4 frame decompressed to {} bytes, expected {expected_len}",
            out.len()
        );
    }
    Ok(out)
}

/// Reads one bit from a validity (or boolean-values) bitmap - LSB-
/// first within each byte, `1` meaning present/true, the standard
/// convention every Arrow buffer of this kind uses (verified directly
/// against `arrow-buffer`'s own `bit_util::get_bit` -
/// `(byte >> (i % 8)) & 1 != 0`). A `None` bitmap (Arrow permits
/// omitting the validity buffer entirely when a `FieldNode`'s own
/// `null_count` is 0) means "every value present".
fn bitmap_get(bitmap: Option<&[u8]>, index: usize) -> bool {
    match bitmap {
        None => true,
        Some(bits) => match bits.get(index / 8) {
            None => true,
            Some(byte) => (byte >> (index % 8)) & 1 != 0,
        },
    }
}

fn read_i32_offsets(buf: &[u8], count: usize) -> Result<Vec<i32>> {
    (0..=count)
        .map(|i| {
            let b = buf
                .get(i * 4..i * 4 + 4)
                .context("truncated Arrow IPC offsets buffer")?;
            Ok(i32::from_le_bytes(b.try_into().unwrap()))
        })
        .collect()
}

fn read_i64_offsets(buf: &[u8], count: usize) -> Result<Vec<i64>> {
    (0..=count)
        .map(|i| {
            let b = buf
                .get(i * 8..i * 8 + 8)
                .context("truncated Arrow IPC offsets buffer")?;
            Ok(i64::from_le_bytes(b.try_into().unwrap()))
        })
        .collect()
}

/// Reads exactly `count` packed `i32` values (not `count + 1`
/// cumulative offsets) - `ListView`/`LargeListView`'s own `sizes`
/// buffer, and `Union`'s Dense-mode value-offsets buffer, both carry
/// one independent value per row rather than List's N+1-boundary
/// convention.
fn read_i32_n(buf: &[u8], count: usize) -> Result<Vec<i32>> {
    (0..count)
        .map(|i| {
            let b = buf
                .get(i * 4..i * 4 + 4)
                .context("truncated Arrow IPC fixed-width buffer")?;
            Ok(i32::from_le_bytes(b.try_into().unwrap()))
        })
        .collect()
}

/// The `i64` counterpart of [`read_i32_n`], for `LargeListView`'s own
/// `offsets`/`sizes` buffers.
fn read_i64_n(buf: &[u8], count: usize) -> Result<Vec<i64>> {
    (0..count)
        .map(|i| {
            let b = buf
                .get(i * 8..i * 8 + 8)
                .context("truncated Arrow IPC fixed-width buffer")?;
            Ok(i64::from_le_bytes(b.try_into().unwrap()))
        })
        .collect()
}

/// The fixed byte width of one value in a primitive type's own values
/// buffer - every case this reader routes through `decode_primitive`
/// (everything except Null/Utf8/Binary/LargeUtf8/LargeBinary/List/
/// LargeList/FixedSizeList/Struct/Map/dictionary-encoded fields, all
/// handled separately in `decode_field`). `Bool` is deliberately not
/// covered here - unlike every other case, a bool's own "values"
/// buffer is itself a packed bitmap, not a slice of fixed-width bytes,
/// so `decode_primitive` reads it via `bitmap_get` directly rather
/// than through this function at all.
fn arrow_primitive_byte_width(data_type: &ArrowDataType) -> Result<usize> {
    Ok(match data_type {
        ArrowDataType::Int { bit_width, .. } => usize::try_from(*bit_width).unwrap_or(0) / 8,
        ArrowDataType::Float16 => 2,
        ArrowDataType::Float32 => 4,
        ArrowDataType::Float64 => 8,
        ArrowDataType::Decimal { bit_width, .. } => usize::try_from(*bit_width).unwrap_or(0) / 8,
        ArrowDataType::Date {
            unit_is_millisecond,
        } => {
            if *unit_is_millisecond {
                8
            } else {
                4
            }
        }
        ArrowDataType::Time { bit_width, .. } => usize::try_from(*bit_width).unwrap_or(0) / 8,
        ArrowDataType::Timestamp { .. } => 8,
        ArrowDataType::FixedSizeBinary { byte_width } => usize::try_from(*byte_width).unwrap_or(0),
        ArrowDataType::Duration { .. } => 8,
        ArrowDataType::Interval { unit } => match unit {
            ArrowIntervalUnit::YearMonth => 4,
            ArrowIntervalUnit::DayTime => 8,
            ArrowIntervalUnit::MonthDayNano => 16,
        },
        other => bail!("{other:?} isn't a fixed-width primitive type"),
    })
}

/// Renders a Duration's raw native `i64` (in `unit`'s own scale) as
/// the exact ISO 8601 string `chrono::TimeDelta`'s own `Display`
/// produces - the format Arrow's own JSON writer renders a Duration
/// column through, verified directly against `chrono-0.4.45`'s own
/// `time_delta.rs` (`TimeDelta::fmt`) and `arrow-array`'s own
/// `temporal_conversions.rs` (`try_duration_s_to_duration` ->
/// `TimeDelta::try_seconds`, `try_duration_ms_to_duration` ->
/// `TimeDelta::try_milliseconds`, `duration_us_to_duration` ->
/// `TimeDelta::microseconds`, `duration_ns_to_duration` ->
/// `TimeDelta::nanoseconds`) rather than assumed. Returns `None`
/// exactly when the real `chrono::TimeDelta` constructor would have -
/// `TimeDelta::try_seconds` rejects `raw > i64::MAX/1000` or `raw <
/// -i64::MAX/1000`, `TimeDelta::try_milliseconds` rejects only
/// `raw == i64::MIN` - in which case the oracle renders the literal
/// string `"<invalid>"` instead.
fn format_arrow_duration(raw: i64, unit: ArrowTimeUnit) -> Option<String> {
    let scale: i128 = match unit {
        ArrowTimeUnit::Second => {
            if !(-i64::MAX / 1000..=i64::MAX / 1000).contains(&raw) {
                return None;
            }
            1_000_000_000
        }
        ArrowTimeUnit::Millisecond => {
            if raw == i64::MIN {
                return None;
            }
            1_000_000
        }
        ArrowTimeUnit::Microsecond => 1_000,
        ArrowTimeUnit::Nanosecond => 1,
    };
    let total_ns = i128::from(raw) * scale;
    let sign = if total_ns < 0 { "-" } else { "" };
    let abs_ns = total_ns.unsigned_abs();
    let abs_secs = abs_ns / 1_000_000_000;
    let frac_ns = abs_ns % 1_000_000_000;
    if abs_secs == 0 && frac_ns == 0 {
        return Some("P0D".to_string());
    }
    if frac_ns == 0 {
        return Some(format!("{sign}PT{abs_secs}S"));
    }
    // Strips trailing zeros from the 9-digit fraction, keeping at
    // least one digit - matching chrono's own significant-digit loop
    // exactly rather than always printing all 9.
    let mut figures = 9usize;
    let mut frac = frac_ns;
    loop {
        let last = frac % 10;
        if last != 0 {
            break;
        }
        frac /= 10;
        figures -= 1;
    }
    Some(format!("{sign}PT{abs_secs}.{frac:0figures$}S"))
}

/// Renders one scalar (non-nested, non-dictionary) value's raw bytes
/// to a `serde_json::Value`, the Arrow IPC counterpart to
/// `parquet_support`'s own `render_value_json` - the same physical-
/// bytes-to-typed-JSON-value final step every nested-format bridge in
/// this project eventually needs, keyed off `ArrowDataType` instead of
/// Parquet's `ColumnDescriptor` triple. Date/Time/Timestamp/Decimal/
/// Float16 all render as strings, matching how Arrow's own JSON writer
/// (`arrow-json`, this reader's cross-verification oracle) renders
/// them too - confirmed empirically via this module's own oracle test
/// rather than assumed from Parquet's already-verified convention
/// carrying over unchanged.
fn render_arrow_scalar(bytes: &[u8], data_type: &ArrowDataType) -> Result<JsonValue> {
    Ok(match data_type {
        ArrowDataType::Int {
            bit_width,
            is_signed,
        } => match (bit_width, is_signed) {
            (8, true) => JsonValue::Number((bytes[0] as i8).into()),
            (8, false) => JsonValue::Number(bytes[0].into()),
            (16, true) => JsonValue::Number(
                i16::from_le_bytes(
                    bytes
                        .try_into()
                        .context("Int16 value has the wrong width")?,
                )
                .into(),
            ),
            (16, false) => JsonValue::Number(
                u16::from_le_bytes(
                    bytes
                        .try_into()
                        .context("UInt16 value has the wrong width")?,
                )
                .into(),
            ),
            (32, true) => JsonValue::Number(
                i32::from_le_bytes(
                    bytes
                        .try_into()
                        .context("Int32 value has the wrong width")?,
                )
                .into(),
            ),
            (32, false) => JsonValue::Number(
                u32::from_le_bytes(
                    bytes
                        .try_into()
                        .context("UInt32 value has the wrong width")?,
                )
                .into(),
            ),
            (64, true) => JsonValue::Number(
                i64::from_le_bytes(
                    bytes
                        .try_into()
                        .context("Int64 value has the wrong width")?,
                )
                .into(),
            ),
            (64, false) => {
                let v = u64::from_le_bytes(
                    bytes
                        .try_into()
                        .context("UInt64 value has the wrong width")?,
                );
                i64::try_from(v)
                    .map(|n| JsonValue::Number(n.into()))
                    .unwrap_or_else(|_| JsonValue::String(v.to_string()))
            }
            (width, signed) => bail!("unsupported Arrow Int width {width} (signed={signed})"),
        },
        ArrowDataType::Float16 => {
            let f = super::parquet_support::f16_bytes_to_f64(bytes);
            json_support::Number::from_f64(f).map_or(JsonValue::Null, JsonValue::Number)
        }
        ArrowDataType::Float32 => {
            let f = f32::from_le_bytes(
                bytes
                    .try_into()
                    .context("Float32 value has the wrong width")?,
            );
            json_support::Number::from_f64(f64::from(f)).map_or(JsonValue::Null, JsonValue::Number)
        }
        ArrowDataType::Float64 => {
            let f = f64::from_le_bytes(
                bytes
                    .try_into()
                    .context("Float64 value has the wrong width")?,
            );
            json_support::Number::from_f64(f).map_or(JsonValue::Null, JsonValue::Number)
        }
        ArrowDataType::Utf8 | ArrowDataType::LargeUtf8 => {
            JsonValue::String(String::from_utf8_lossy(bytes).into_owned())
        }
        ArrowDataType::Binary
        | ArrowDataType::LargeBinary
        | ArrowDataType::FixedSizeBinary { .. } => {
            JsonValue::String(bytes.iter().map(|b| format!("{b:02x}")).collect())
        }
        ArrowDataType::Decimal { scale, .. } => {
            // Arrow's own Decimal128/256 buffers are little-endian
            // two's-complement (every Arrow buffer is); the shared
            // `decimal_bytes_to_string` core expects Parquet's
            // big-endian convention instead, so the bytes are
            // reversed first. Unlike Parquet's own JSON rendering
            // (where a Decimal is always string-shaped, since that's
            // the only lossless option `render_value_json` has),
            // Arrow's own JSON writer renders a Decimal128/256 array
            // as a genuine JSON *number* (via an f64 conversion,
            // confirmed empirically against this reader's own oracle
            // test rather than assumed) - matched here the same way
            // rather than staying string-shaped, so this reader's
            // output actually lines up with the format it's reading.
            let mut be = bytes.to_vec();
            be.reverse();
            let s = super::parquet_support::decimal_bytes_to_string(&be, *scale);
            let f: f64 = s.parse().unwrap_or(f64::NAN);
            json_support::Number::from_f64(f).map_or(JsonValue::Null, JsonValue::Number)
        }
        ArrowDataType::Date {
            unit_is_millisecond,
        } => {
            let days = if *unit_is_millisecond {
                let ms = i64::from_le_bytes(
                    bytes
                        .try_into()
                        .context("Date64 value has the wrong width")?,
                );
                ms.div_euclid(86_400_000)
            } else {
                i64::from(i32::from_le_bytes(
                    bytes
                        .try_into()
                        .context("Date32 value has the wrong width")?,
                ))
            };
            EpochDate::from_days(days)
                .map(|d| JsonValue::String(d.format_ymd()))
                .unwrap_or(JsonValue::Null)
        }
        ArrowDataType::Time { unit, bit_width } => {
            let raw: i64 = if *bit_width == 32 {
                i64::from(i32::from_le_bytes(
                    bytes
                        .try_into()
                        .context("Time32 value has the wrong width")?,
                ))
            } else {
                i64::from_le_bytes(
                    bytes
                        .try_into()
                        .context("Time64 value has the wrong width")?,
                )
            };
            let rendered = match unit {
                ArrowTimeUnit::Second => u32::try_from(raw)
                    .ok()
                    .and_then(|s| EpochTime::from_seconds_since_midnight(s, 0))
                    .map(|t| t.format_hms()),
                ArrowTimeUnit::Millisecond => {
                    let secs = raw.div_euclid(1000);
                    let nanos = (raw.rem_euclid(1000) as u32) * 1_000_000;
                    u32::try_from(secs)
                        .ok()
                        .and_then(|s| EpochTime::from_seconds_since_midnight(s, nanos))
                        .map(|t| t.format_hms_frac(3))
                }
                ArrowTimeUnit::Microsecond => {
                    let secs = raw.div_euclid(1_000_000);
                    let nanos = (raw.rem_euclid(1_000_000) as u32) * 1000;
                    u32::try_from(secs)
                        .ok()
                        .and_then(|s| EpochTime::from_seconds_since_midnight(s, nanos))
                        .map(|t| t.format_hms_frac(6))
                }
                ArrowTimeUnit::Nanosecond => {
                    let secs = raw.div_euclid(1_000_000_000);
                    let nanos = raw.rem_euclid(1_000_000_000) as u32;
                    u32::try_from(secs)
                        .ok()
                        .and_then(|s| EpochTime::from_seconds_since_midnight(s, nanos))
                        .map(|t| t.format_hms_frac(9))
                }
            };
            rendered.map(JsonValue::String).unwrap_or(JsonValue::Null)
        }
        ArrowDataType::Timestamp { unit, .. } => {
            let raw = i64::from_le_bytes(
                bytes
                    .try_into()
                    .context("Timestamp value has the wrong width")?,
            );
            let rendered = match unit {
                ArrowTimeUnit::Second => EpochDateTime::from_unix_seconds(raw, 0)
                    .map(|dt| format!("{}T{}", dt.date.format_ymd(), dt.time.format_hms())),
                ArrowTimeUnit::Millisecond => {
                    EpochDateTime::from_unix_millis(raw).map(|dt| dt.format_t_frac(3))
                }
                ArrowTimeUnit::Microsecond => {
                    EpochDateTime::from_unix_micros(raw).map(|dt| dt.format_t_frac(6))
                }
                ArrowTimeUnit::Nanosecond => {
                    let secs = raw.div_euclid(1_000_000_000);
                    let nanos = raw.rem_euclid(1_000_000_000) as u32;
                    EpochDateTime::from_unix_seconds(secs, nanos).map(|dt| dt.format_t_frac(9))
                }
            };
            rendered.map(JsonValue::String).unwrap_or(JsonValue::Null)
        }
        ArrowDataType::Duration { unit } => {
            let raw = i64::from_le_bytes(
                bytes
                    .try_into()
                    .context("Duration value has the wrong width")?,
            );
            JsonValue::String(
                format_arrow_duration(raw, *unit).unwrap_or_else(|| "<invalid>".to_string()),
            )
        }
        // Deliberately this reader's own structured rendering, not a
        // byte-for-byte match of `arrow-cast`'s own Display for
        // Interval ("N years M mons" / "N days N.NNN secs", etc.) -
        // unlike Duration's genuine ISO 8601 format, that convention
        // is an ad hoc English-sentence format with no real standard
        // behind it, so it isn't worth chasing exactly; a plain
        // object naming the type's own real fields is at least as
        // informative and far simpler to keep correct. See
        // `render_arrow_scalar`'s own test coverage for why this is
        // verified against a hardcoded, pyarrow-checked expectation
        // rather than the Arrow JSON-writer oracle for this one type.
        ArrowDataType::Interval { unit } => match unit {
            ArrowIntervalUnit::YearMonth => {
                let months = i32::from_le_bytes(
                    bytes
                        .try_into()
                        .context("IntervalYearMonth value has the wrong width")?,
                );
                json!({ "months": months })
            }
            ArrowIntervalUnit::DayTime => {
                let days = i32::from_le_bytes(
                    bytes[0..4]
                        .try_into()
                        .context("IntervalDayTime value has the wrong width")?,
                );
                let milliseconds = i32::from_le_bytes(
                    bytes[4..8]
                        .try_into()
                        .context("IntervalDayTime value has the wrong width")?,
                );
                json!({ "days": days, "milliseconds": milliseconds })
            }
            ArrowIntervalUnit::MonthDayNano => {
                let months = i32::from_le_bytes(
                    bytes[0..4]
                        .try_into()
                        .context("IntervalMonthDayNano value has the wrong width")?,
                );
                let days = i32::from_le_bytes(
                    bytes[4..8]
                        .try_into()
                        .context("IntervalMonthDayNano value has the wrong width")?,
                );
                let nanoseconds = i64::from_le_bytes(
                    bytes[8..16]
                        .try_into()
                        .context("IntervalMonthDayNano value has the wrong width")?,
                );
                json!({ "months": months, "days": days, "nanoseconds": nanoseconds })
            }
        },
        other => bail!("render_arrow_scalar called on a non-scalar type: {other:?}"),
    })
}

/// Walks the not-yet-consumed `FieldNode`/buffer streams of one
/// `RecordBatch` (or a `DictionaryBatch`'s own nested one) in schema
/// order, decoding each top-level field's entire column - and, for a
/// nested type, recursing into its children - into one `JsonValue` per
/// row. The consumption order every branch below follows was verified
/// directly against `RecordBatchDecoder::create_array`
/// (`arrow-ipc`'s own `reader.rs`), not derived from the format's
/// prose specification alone.
struct ArrowArrayDecoder<'a> {
    nodes: std::slice::Iter<'a, ArrowFieldNode>,
    buffers: std::slice::Iter<'a, Vec<u8>>,
    dictionaries: &'a HashMap<i64, Vec<JsonValue>>,
    /// One entry per `Utf8View`/`BinaryView` column encountered so
    /// far in schema order, each giving how many trailing variable-
    /// length data buffers that column's own view buffer references -
    /// popped from the front, mirroring `arrow-ipc`'s own
    /// `variadic_counts.pop_front()` in `reader.rs`. Comes from the
    /// `RecordBatch` message's own `variadicBufferCounts` field, not
    /// the schema (the same value type can vary its own buffer count
    /// batch to batch).
    variadic_counts: VecDeque<i64>,
}

impl<'a> ArrowArrayDecoder<'a> {
    fn next_node(&mut self, field_name: &str) -> Result<ArrowFieldNode> {
        self.nodes.next().copied().with_context(|| {
            format!("Arrow IPC RecordBatch is missing a FieldNode for {field_name:?}")
        })
    }

    fn next_buffer(&mut self, field_name: &str) -> Result<&'a [u8]> {
        self.buffers.next().map(Vec::as_slice).with_context(|| {
            format!("Arrow IPC RecordBatch is missing a buffer for {field_name:?}")
        })
    }

    fn decode_field(&mut self, field: &ArrowField) -> Result<Vec<JsonValue>> {
        if let Some(dict) = &field.dictionary {
            return self.decode_dictionary_field(field, dict);
        }
        match &field.data_type {
            ArrowDataType::Null => {
                let node = self.next_node(&field.name)?;
                Ok(vec![
                    JsonValue::Null;
                    usize::try_from(node.length).unwrap_or(0)
                ])
            }
            ArrowDataType::Utf8 | ArrowDataType::Binary => {
                self.decode_variable_length(field, false)
            }
            ArrowDataType::LargeUtf8 | ArrowDataType::LargeBinary => {
                self.decode_variable_length(field, true)
            }
            ArrowDataType::List { child } | ArrowDataType::Map { entries: child, .. } => {
                self.decode_list(field, child, false)
            }
            ArrowDataType::LargeList { child } => self.decode_list(field, child, true),
            ArrowDataType::FixedSizeList { child, list_size } => {
                self.decode_fixed_size_list(field, child, *list_size)
            }
            ArrowDataType::Struct { children } => self.decode_struct(field, children),
            ArrowDataType::Utf8View | ArrowDataType::BinaryView => self.decode_view(field),
            ArrowDataType::ListView { child } => self.decode_list_view(field, child, false),
            ArrowDataType::LargeListView { child } => self.decode_list_view(field, child, true),
            ArrowDataType::RunEndEncoded { run_ends, values } => {
                self.decode_run_end_encoded(field, run_ends, values)
            }
            ArrowDataType::Union { is_dense, children } => {
                self.decode_union(field, *is_dense, children)
            }
            ArrowDataType::Other(tag) => {
                bail!("Arrow type tag {tag} isn't recognized by this reader")
            }
            // Bool/Int/Float16/Float32/Float64/FixedSizeBinary/
            // Decimal/Date/Time/Timestamp/Duration/Interval all share
            // the same node + [validity, values] shape.
            _ => self.decode_primitive(field),
        }
    }

    fn decode_primitive(&mut self, field: &ArrowField) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let validity_raw = self.next_buffer(&field.name)?;
        let values = self.next_buffer(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        if matches!(field.data_type, ArrowDataType::Bool) {
            return (0..len)
                .map(|i| {
                    if bitmap_get(validity, i) {
                        Ok(JsonValue::Bool(bitmap_get(Some(values), i)))
                    } else {
                        Ok(JsonValue::Null)
                    }
                })
                .collect();
        }
        let width = arrow_primitive_byte_width(&field.data_type)?;
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let bytes = values
                    .get(i * width..i * width + width)
                    .context("Arrow IPC primitive values buffer too short")?;
                render_arrow_scalar(bytes, &field.data_type)
            })
            .collect()
    }

    fn decode_variable_length(
        &mut self,
        field: &ArrowField,
        is_large: bool,
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let validity_raw = self.next_buffer(&field.name)?;
        let offsets_raw = self.next_buffer(&field.name)?;
        let values = self.next_buffer(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        let is_utf8 = matches!(
            field.data_type,
            ArrowDataType::Utf8 | ArrowDataType::LargeUtf8
        );
        let offsets: Vec<i64> = if is_large {
            read_i64_offsets(offsets_raw, len)?
        } else {
            read_i32_offsets(offsets_raw, len)?
                .into_iter()
                .map(i64::from)
                .collect()
        };
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let start = usize::try_from(offsets[i]).context("negative Arrow IPC offset")?;
                let end = usize::try_from(offsets[i + 1]).context("negative Arrow IPC offset")?;
                let bytes = values
                    .get(start..end)
                    .context("Arrow IPC values buffer too short")?;
                Ok(if is_utf8 {
                    JsonValue::String(String::from_utf8_lossy(bytes).into_owned())
                } else {
                    JsonValue::String(bytes.iter().map(|b| format!("{b:02x}")).collect())
                })
            })
            .collect()
    }

    fn decode_list(
        &mut self,
        field: &ArrowField,
        child: &ArrowField,
        is_large: bool,
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let validity_raw = self.next_buffer(&field.name)?;
        let offsets_raw = self.next_buffer(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        let offsets: Vec<i64> = if is_large {
            read_i64_offsets(offsets_raw, len)?
        } else {
            read_i32_offsets(offsets_raw, len)?
                .into_iter()
                .map(i64::from)
                .collect()
        };
        let child_values = self.decode_field(child)?;
        let is_map = matches!(field.data_type, ArrowDataType::Map { .. });
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let start = usize::try_from(offsets[i]).context("negative Arrow IPC offset")?;
                let end = usize::try_from(offsets[i + 1]).context("negative Arrow IPC offset")?;
                let slice = child_values
                    .get(start..end)
                    .context("Arrow IPC list offsets out of bounds of the child array")?;
                if is_map {
                    // `entries` is a non-nullable Struct{key, value} -
                    // matching Arrow's own JSON writer, a Map column
                    // renders as a genuine JSON object (last-key-wins
                    // on a duplicate key, the same as any JSON object
                    // literal), not an array of {key, value} pairs.
                    // `.collect()` -> `Map::from_iter`, whose hash-set
                    // fast path keeps this O(entries) rather than
                    // `insert`'s O(entries^2); a duplicate key still
                    // resolves last-wins, same as a JSON object literal.
                    let obj: json_support::Map = slice
                        .iter()
                        .filter_map(|entry| {
                            let JsonValue::Object(pair) = entry else {
                                return None;
                            };
                            let Some(JsonValue::String(k)) = pair.get("key") else {
                                return None;
                            };
                            Some((
                                k.clone(),
                                pair.get("value").cloned().unwrap_or(JsonValue::Null),
                            ))
                        })
                        .collect();
                    Ok(JsonValue::Object(obj))
                } else {
                    Ok(JsonValue::Array(slice.to_vec()))
                }
            })
            .collect()
    }

    fn decode_fixed_size_list(
        &mut self,
        field: &ArrowField,
        child: &ArrowField,
        list_size: i32,
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let validity_raw = self.next_buffer(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        let size =
            usize::try_from(list_size).context("negative Arrow IPC FixedSizeList list_size")?;
        let child_values = self.decode_field(child)?;
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let start = i * size;
                let end = start + size;
                let slice = child_values
                    .get(start..end)
                    .context("Arrow IPC FixedSizeList size out of bounds of the child array")?;
                Ok(JsonValue::Array(slice.to_vec()))
            })
            .collect()
    }

    fn decode_struct(
        &mut self,
        field: &ArrowField,
        children: &[ArrowField],
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let validity_raw = self.next_buffer(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        let mut child_columns: Vec<(String, Vec<JsonValue>)> = Vec::with_capacity(children.len());
        for c in children {
            child_columns.push((c.name.clone(), self.decode_field(c)?));
        }
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let mut obj = json_support::Map::with_capacity(child_columns.len());
                for (name, col) in &child_columns {
                    // Arrow struct child names are unique by the
                    // schema's own structure - plain append, not
                    // `insert`'s per-key O(children) dup scan.
                    obj.push_unique(name.clone(), col.get(i).cloned().unwrap_or(JsonValue::Null));
                }
                Ok(JsonValue::Object(obj))
            })
            .collect()
    }

    /// Decodes a `Utf8View`/`BinaryView` column - the "German string"
    /// view layout (RFC verified directly against `arrow-data`'s own
    /// `byte_view.rs`, `ByteView`/`MAX_INLINE_VIEW_LEN`): 3+N buffers
    /// (`[validity, views, data_buffer_0, ..., data_buffer_{N-1}]`,
    /// `N` popped from this batch's own `variadicBufferCounts` side
    /// channel - it isn't derivable from the schema alone, since the
    /// same column can use a different number of backing buffers in
    /// different batches). Each 16-byte view is `length: u32` then
    /// either up to 12 inline data bytes (when `length <= 12`) or
    /// `prefix: u32` (redundant with the real data, so not read
    /// here) + `buffer_index: u32` + `offset: u32` pointing into one
    /// of the trailing data buffers.
    fn decode_view(&mut self, field: &ArrowField) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let count = self.variadic_counts.pop_front().with_context(|| {
            format!(
                "Arrow IPC RecordBatch is missing a variadic buffer count for {:?}",
                field.name
            )
        })?;
        let count = usize::try_from(count).context("negative Arrow IPC variadic buffer count")?;
        let validity_raw = self.next_buffer(&field.name)?;
        let views_raw = self.next_buffer(&field.name)?;
        let data_buffers = (0..count)
            .map(|_| self.next_buffer(&field.name))
            .collect::<Result<Vec<_>>>()?;
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        let is_utf8 = matches!(field.data_type, ArrowDataType::Utf8View);
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let view = views_raw
                    .get(i * 16..i * 16 + 16)
                    .context("Arrow IPC view buffer too short")?;
                let length = u32::from_le_bytes(view[0..4].try_into().unwrap()) as usize;
                let bytes: &[u8] = if length <= 12 {
                    &view[4..4 + length]
                } else {
                    let buffer_index = u32::from_le_bytes(view[8..12].try_into().unwrap()) as usize;
                    let offset = u32::from_le_bytes(view[12..16].try_into().unwrap()) as usize;
                    data_buffers
                        .get(buffer_index)
                        .context("Arrow IPC view buffer_index out of range")?
                        .get(offset..offset + length)
                        .context("Arrow IPC view offset/length out of bounds")?
                };
                Ok(if is_utf8 {
                    JsonValue::String(String::from_utf8_lossy(bytes).into_owned())
                } else {
                    JsonValue::String(bytes.iter().map(|b| format!("{b:02x}")).collect())
                })
            })
            .collect()
    }

    /// Decodes a `ListView`/`LargeListView` column - 3 buffers
    /// (`[validity, offsets, sizes]`, verified directly against
    /// `RecordBatchDecoder::create_list_view_array`), unlike plain
    /// `List`'s 2 (`[validity, offsets]`): each row `i` independently
    /// covers `child[offsets[i]..offsets[i] + sizes[i]]` rather than
    /// `List`'s N+1-cumulative-boundary convention, which is what
    /// lets a `ListView` array's rows reference non-contiguous or
    /// reordered spans of its child array.
    fn decode_list_view(
        &mut self,
        field: &ArrowField,
        child: &ArrowField,
        is_large: bool,
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let validity_raw = self.next_buffer(&field.name)?;
        let offsets_raw = self.next_buffer(&field.name)?;
        let sizes_raw = self.next_buffer(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        let (offsets, sizes): (Vec<i64>, Vec<i64>) = if is_large {
            (read_i64_n(offsets_raw, len)?, read_i64_n(sizes_raw, len)?)
        } else {
            (
                read_i32_n(offsets_raw, len)?
                    .into_iter()
                    .map(i64::from)
                    .collect(),
                read_i32_n(sizes_raw, len)?
                    .into_iter()
                    .map(i64::from)
                    .collect(),
            )
        };
        let child_values = self.decode_field(child)?;
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let start =
                    usize::try_from(offsets[i]).context("negative Arrow IPC ListView offset")?;
                let size = usize::try_from(sizes[i]).context("negative Arrow IPC ListView size")?;
                let slice = child_values
                    .get(start..start + size)
                    .context("Arrow IPC ListView offset/size out of bounds of the child array")?;
                Ok(JsonValue::Array(slice.to_vec()))
            })
            .collect()
    }

    /// Decodes a `RunEndEncoded` column. The type itself carries no
    /// buffers of its own beyond a `FieldNode` (for its own logical
    /// row count) - its two children (`run_ends`, `values`, always in
    /// that fixed order) are decoded as complete, ordinary arrays
    /// right after it, verified directly against
    /// `RecordBatchDecoder::create_array`'s own `RunEndEncoded(...)`
    /// arm. Per the IPC spec, `run_ends[k]` is the exclusive upper
    /// bound (in the *logical*, expanded row space) of run `k`, with
    /// run 0 implicitly starting at 0 - so expanding back to one
    /// value per logical row is a matter of repeating `values[k]`
    /// `run_ends[k] - run_ends[k-1]` times. Every run's repeat count
    /// is capped at however many logical rows are still needed
    /// (rather than trusted verbatim from the file), so a corrupted
    /// or adversarial `run_ends` value can't force an unbounded
    /// allocation.
    fn decode_run_end_encoded(
        &mut self,
        field: &ArrowField,
        run_ends: &ArrowField,
        values: &ArrowField,
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let logical_len = usize::try_from(node.length).unwrap_or(0);
        let run_ends_values = self.decode_field(run_ends)?;
        let values_values = self.decode_field(values)?;
        let mut out = Vec::with_capacity(logical_len);
        let mut prev: i64 = 0;
        for (end_json, value) in run_ends_values.iter().zip(values_values.iter()) {
            if out.len() >= logical_len {
                break;
            }
            let end = end_json
                .as_i64()
                .context("Arrow RunEndEncoded run_ends value isn't an integer")?;
            let run_len = usize::try_from(end.saturating_sub(prev).max(0)).unwrap_or(0);
            let run_len = run_len.min(logical_len - out.len());
            for _ in 0..run_len {
                out.push(value.clone());
            }
            prev = end;
        }
        out.resize(logical_len, JsonValue::Null);
        Ok(out)
    }

    /// Decodes a `Union` column - Sparse or Dense mode, verified
    /// directly against `RecordBatchDecoder::create_array`'s own
    /// `Union(fields, mode)` arm. This reader targets IPC format
    /// version V5 onward only (the version every modern writer,
    /// including this project's own fixture generator, emits) - a
    /// legacy V4 file's extra leading validity buffer isn't read, a
    /// disclosed scope boundary matching this reader's existing
    /// "no pre-continuation-marker framing" one. `type_ids` is one
    /// signed byte per row (not length-prefixed - the buffer is read
    /// for exactly `len` bytes, matching how `arrow-ipc` slices it);
    /// Dense mode additionally carries one `i32` value-offset per row
    /// into that row's own resolved child array, while Sparse mode
    /// has no offsets buffer at all - a Sparse child is always the
    /// same length as the parent, so the same row index `i` is used
    /// directly. A row's rendered value is the resolved child's own
    /// value unwrapped, not `{field_name: value}` - Union has no
    /// single field name to wrap it in, and (unlike every other type
    /// this reader decodes) there's no oracle to match here at all:
    /// Arrow's own JSON writer has no encoder for `DataType::Union`
    /// whatsoever (confirmed directly in `arrow-json`'s own
    /// `encoder.rs` - it falls through to a hard
    /// `"Unsupported data type for JSON encoding"` error), so this
    /// rendering is verified against a hardcoded, `pyarrow`-checked
    /// expectation instead.
    fn decode_union(
        &mut self,
        field: &ArrowField,
        is_dense: bool,
        children: &[(i32, ArrowField)],
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let type_ids_raw = self.next_buffer(&field.name)?;
        let type_ids: Vec<i8> = type_ids_raw
            .get(0..len)
            .context("Arrow IPC Union type_ids buffer too short")?
            .iter()
            .map(|&b| b as i8)
            .collect();
        let offsets: Option<Vec<i32>> = if is_dense {
            let offsets_raw = self.next_buffer(&field.name)?;
            Some(read_i32_n(offsets_raw, len)?)
        } else {
            None
        };
        let mut child_columns: Vec<Vec<JsonValue>> = Vec::with_capacity(children.len());
        for (_, child_field) in children {
            child_columns.push(self.decode_field(child_field)?);
        }
        (0..len)
            .map(|i| {
                let type_id = i32::from(type_ids[i]);
                let ci = children
                    .iter()
                    .position(|(id, _)| *id == type_id)
                    .with_context(|| {
                        format!(
                            "Arrow IPC Union row {i} has type_id {type_id} with no matching child"
                        )
                    })?;
                let row_idx = match &offsets {
                    Some(offs) => {
                        usize::try_from(offs[i]).context("negative Arrow IPC Union offset")?
                    }
                    None => i,
                };
                Ok(child_columns[ci]
                    .get(row_idx)
                    .cloned()
                    .unwrap_or(JsonValue::Null))
            })
            .collect()
    }

    fn decode_dictionary_field(
        &mut self,
        field: &ArrowField,
        dict: &ArrowDictionaryEncoding,
    ) -> Result<Vec<JsonValue>> {
        let node = self.next_node(&field.name)?;
        let validity_raw = self.next_buffer(&field.name)?;
        let indices_raw = self.next_buffer(&field.name)?;
        let len = usize::try_from(node.length).unwrap_or(0);
        let validity = if node.null_count == 0 {
            None
        } else {
            Some(validity_raw)
        };
        let width = usize::try_from(dict.index_bit_width).unwrap_or(0) / 8;
        // Per the IPC spec, a `DictionaryBatch` may be omitted
        // entirely when every value in the column is null - matching
        // `RecordBatchDecoder`'s own fallback in `arrow-ipc`'s
        // `reader.rs`, an unresolved dict_id degrades to an empty
        // dictionary rather than a hard error, since every actual
        // lookup below is already gated on the value being non-null.
        let empty = Vec::new();
        let values = self.dictionaries.get(&dict.id).unwrap_or(&empty);
        (0..len)
            .map(|i| {
                if !bitmap_get(validity, i) {
                    return Ok(JsonValue::Null);
                }
                let bytes = indices_raw
                    .get(i * width..i * width + width)
                    .context("Arrow IPC dictionary index buffer too short")?;
                let idx: i64 = match (dict.index_bit_width, dict.index_is_signed) {
                    (8, true) => i64::from(bytes[0] as i8),
                    (8, false) => i64::from(bytes[0]),
                    (16, true) => i64::from(i16::from_le_bytes(bytes.try_into().unwrap())),
                    (16, false) => i64::from(u16::from_le_bytes(bytes.try_into().unwrap())),
                    (32, true) => i64::from(i32::from_le_bytes(bytes.try_into().unwrap())),
                    (32, false) => i64::from(u32::from_le_bytes(bytes.try_into().unwrap())),
                    (64, true) => i64::from_le_bytes(bytes.try_into().unwrap()),
                    (64, false) => i64::try_from(u64::from_le_bytes(bytes.try_into().unwrap()))
                        .unwrap_or(i64::MAX),
                    (w, s) => {
                        bail!("unsupported Arrow dictionary index width {w} (signed={s})")
                    }
                };
                let idx = usize::try_from(idx).context("negative Arrow dictionary index")?;
                Ok(values.get(idx).cloned().unwrap_or(JsonValue::Null))
            })
            .collect()
    }
}

/// Walks a schema (recursively, since a dictionary-encoded field can
/// appear nested inside a List/Struct/Map) collecting one
/// `dict_id -> value-typed field` entry per distinct dictionary -
/// needed because a `DictionaryBatch` message carries only an id and a
/// values array, not a self-describing type of its own; the type to
/// decode those bytes as has to come from the schema's own field that
/// referenced this id in the first place.
fn collect_dictionary_fields(field: &ArrowField, out: &mut HashMap<i64, ArrowField>) {
    if let Some(dict) = &field.dictionary {
        let value_field = ArrowField {
            name: field.name.clone(),
            nullable: field.nullable,
            data_type: field.data_type.clone(),
            dictionary: None,
        };
        out.entry(dict.id).or_insert(value_field);
    }
    match &field.data_type {
        ArrowDataType::List { child }
        | ArrowDataType::LargeList { child }
        | ArrowDataType::FixedSizeList { child, .. }
        | ArrowDataType::Map { entries: child, .. }
        | ArrowDataType::ListView { child }
        | ArrowDataType::LargeListView { child } => {
            collect_dictionary_fields(child, out);
        }
        ArrowDataType::Struct { children } => {
            for c in children {
                collect_dictionary_fields(c, out);
            }
        }
        ArrowDataType::RunEndEncoded { run_ends, values } => {
            collect_dictionary_fields(run_ends, out);
            collect_dictionary_fields(values, out);
        }
        ArrowDataType::Union { children, .. } => {
            for (_, c) in children {
                collect_dictionary_fields(c, out);
            }
        }
        _ => {}
    }
}

/// Decodes one `RecordBatch` message into row objects (`{field name:
/// value}` per row, matching how Arrow's own JSON writer - this
/// reader's cross-verification oracle - renders a batch), given the
/// schema and the message's own body bytes plus already-resolved
/// dictionaries.
/// Decodes one `RecordBatch` column-major: one `(name, values)` per
/// top-level schema field, in schema order, each `values` vector
/// `meta.length` long (`Null` where absent). This is the natural
/// shape - transposing to row objects (`decode_record_batch`) is
/// only for the row-consuming callers (the streaming reader, tests).
fn decode_record_batch_columns(
    schema: &ArrowSchema,
    meta: &ArrowRecordBatchMeta,
    body: &[u8],
    dictionaries: &HashMap<i64, Vec<JsonValue>>,
) -> Result<Vec<(String, Vec<JsonValue>)>> {
    let buffers: Vec<Vec<u8>> = meta
        .buffers
        .iter()
        .map(|region| read_ipc_buffer(body, *region, meta.compression))
        .collect::<Result<Vec<_>>>()?;
    let mut decoder = ArrowArrayDecoder {
        nodes: meta.nodes.iter(),
        buffers: buffers.iter(),
        dictionaries,
        variadic_counts: meta.variadic_counts.iter().copied().collect(),
    };
    let mut columns: Vec<(String, Vec<JsonValue>)> = Vec::with_capacity(schema.fields.len());
    for field in &schema.fields {
        columns.push((field.name.clone(), decoder.decode_field(field)?));
    }
    Ok(columns)
}

/// Row-object form of `decode_record_batch_columns` - only the
/// row-consuming callers need it now (`read_arrow_ipc_stream_rows`
/// and the tests); `profile_arrow_ipc_file` itself is column-oriented
/// end to end.
#[cfg(test)]
fn decode_record_batch(
    schema: &ArrowSchema,
    meta: &ArrowRecordBatchMeta,
    body: &[u8],
    dictionaries: &HashMap<i64, Vec<JsonValue>>,
) -> Result<Vec<JsonValue>> {
    let columns = decode_record_batch_columns(schema, meta, body, dictionaries)?;
    let row_count = usize::try_from(meta.length).unwrap_or(0);
    Ok((0..row_count)
        .map(|i| {
            let mut obj = json_support::Map::with_capacity(columns.len());
            for (name, col) in &columns {
                // Top-level Arrow field names are unique by
                // construction - plain append, not `insert`'s per-key
                // dup scan (which made row assembly O(columns^2) per
                // row).
                obj.push_unique(name.clone(), col.get(i).cloned().unwrap_or(JsonValue::Null));
            }
            JsonValue::Object(obj)
        })
        .collect())
}

/// Decodes one `DictionaryBatch`'s own nested `RecordBatch` - always
/// exactly one top-level array, the dictionary's own values, typed as
/// `value_field` (the schema field that referenced this id, with its
/// own `dictionary` wrapper stripped - see `collect_dictionary_fields`).
fn decode_dictionary_batch(
    value_field: &ArrowField,
    meta: &ArrowRecordBatchMeta,
    body: &[u8],
    dictionaries: &HashMap<i64, Vec<JsonValue>>,
) -> Result<Vec<JsonValue>> {
    let buffers: Vec<Vec<u8>> = meta
        .buffers
        .iter()
        .map(|region| read_ipc_buffer(body, *region, meta.compression))
        .collect::<Result<Vec<_>>>()?;
    let mut decoder = ArrowArrayDecoder {
        nodes: meta.nodes.iter(),
        buffers: buffers.iter(),
        dictionaries,
        variadic_counts: meta.variadic_counts.iter().copied().collect(),
    };
    decoder.decode_field(value_field)
}

/// Reads the footer and resolves every `DictionaryBatch` in file
/// order (a delta batch appends to, rather than replaces, its id's
/// existing values - the IPC spec's own "streaming dictionary"
/// mechanism for a dictionary that grows across a file) - the
/// whole-buffer counterpart to `resolve_dictionaries_streaming`,
/// used only by this module's own `#[cfg(test)]` code now
/// (`read_arrow_ipc_file_rows`); `#[allow(dead_code)]` since the
/// production path reads via that streaming form instead, making
/// this one invisible to a plain, non-test build.
#[allow(dead_code)]
fn read_arrow_ipc_footer_and_dicts(
    file_data: &[u8],
) -> Result<(ArrowFileFooter, HashMap<i64, Vec<JsonValue>>)> {
    let footer = read_footer(file_data)?;
    let mut dict_field_by_id = HashMap::new();
    for field in &footer.schema.fields {
        collect_dictionary_fields(field, &mut dict_field_by_id);
    }

    let mut dictionaries: HashMap<i64, Vec<JsonValue>> = HashMap::new();
    for block in &footer.dictionaries {
        let (header, body) = read_message_at(
            file_data,
            block.offset,
            block.meta_data_length,
            block.body_length,
        )?;
        let ArrowMessageHeader::DictionaryBatch(dict_meta) = header else {
            bail!(
                "Arrow IPC footer's own dictionaries list points at a non-DictionaryBatch \
                     message"
            );
        };
        let value_field = dict_field_by_id.get(&dict_meta.id).with_context(|| {
            format!(
                "Arrow IPC DictionaryBatch id {} has no matching schema field",
                dict_meta.id
            )
        })?;
        let values = decode_dictionary_batch(value_field, &dict_meta.data, body, &dictionaries)?;
        if dict_meta.is_delta {
            dictionaries.entry(dict_meta.id).or_default().extend(values);
        } else {
            dictionaries.insert(dict_meta.id, values);
        }
    }
    Ok((footer, dictionaries))
}

/// Row-object form of `read_arrow_ipc_file_columns` - test-only now
/// (`profile_arrow_ipc_file` is column-oriented end to end).
#[cfg(test)]
fn read_arrow_ipc_file_rows(file_data: &[u8]) -> Result<Vec<JsonValue>> {
    let (footer, dictionaries) = read_arrow_ipc_footer_and_dicts(file_data)?;
    let mut rows = Vec::new();
    for block in &footer.record_batches {
        let (header, body) = read_message_at(
            file_data,
            block.offset,
            block.meta_data_length,
            block.body_length,
        )?;
        let ArrowMessageHeader::RecordBatch(batch_meta) = header else {
            bail!(
                "Arrow IPC footer's own recordBatches list points at a non-RecordBatch \
                     message"
            );
        };
        rows.extend(decode_record_batch(
            &footer.schema,
            &batch_meta,
            body,
            &dictionaries,
        )?);
    }
    Ok(rows)
}

/// The `Seek`-based counterpart to `read_arrow_ipc_footer_and_dicts`,
/// used only by the production streaming path
/// (`read_arrow_ipc_file_columns_streaming`) - reads each
/// `DictionaryBatch`'s own bytes via `read_block_bytes` instead of
/// slicing a whole-file buffer. Dictionaries are typically small
/// relative to a file's real record batches (a dictionary holds only
/// the *unique* values a column actually uses, not one entry per
/// row), so reading every one of them up front - the same as this
/// project's other "small, bounded, resolve-once" metadata reads -
/// is a reasonable, deliberate cost, not a gap.
fn resolve_dictionaries_streaming(
    file: &mut fs::File,
    footer: &ArrowFileFooter,
) -> Result<HashMap<i64, Vec<JsonValue>>> {
    let mut dict_field_by_id = HashMap::new();
    for field in &footer.schema.fields {
        collect_dictionary_fields(field, &mut dict_field_by_id);
    }

    let mut dictionaries: HashMap<i64, Vec<JsonValue>> = HashMap::new();
    for block in &footer.dictionaries {
        let block_bytes = read_block_bytes(file, block)?;
        let (header, body) =
            read_message_at(&block_bytes, 0, block.meta_data_length, block.body_length)?;
        let ArrowMessageHeader::DictionaryBatch(dict_meta) = header else {
            bail!(
                "Arrow IPC footer's own dictionaries list points at a non-DictionaryBatch \
                     message"
            );
        };
        let value_field = dict_field_by_id.get(&dict_meta.id).with_context(|| {
            format!(
                "Arrow IPC DictionaryBatch id {} has no matching schema field",
                dict_meta.id
            )
        })?;
        let values = decode_dictionary_batch(value_field, &dict_meta.data, body, &dictionaries)?;
        if dict_meta.is_delta {
            dictionaries.entry(dict_meta.id).or_default().extend(values);
        } else {
            dictionaries.insert(dict_meta.id, values);
        }
    }
    Ok(dictionaries)
}

/// The column-oriented, `Seek`-based counterpart to
/// `read_arrow_ipc_file_rows`: every `RecordBatch` is already decoded
/// column-major internally (`decode_record_batch_columns`), so this
/// concatenates those per-column vectors across batches directly
/// rather than transposing to row objects and letting
/// `profile_arrow_ipc_file` transpose them straight back. One
/// `Vec<JsonValue>` per top-level schema field, in schema order.
/// `nrows` is checked *before* reading the next record batch's own
/// bytes from disk, not just before keeping its rows once already
/// decoded - a real batch never gets read at all once enough rows
/// have already been collected from earlier ones, the same
/// "row-group" granularity `parquet_support::profile_parquet_file`
/// already bounds its own row-group reads by.
fn read_arrow_ipc_file_columns_streaming(
    file: &mut fs::File,
    footer: &ArrowFileFooter,
    nrows: Option<usize>,
) -> Result<Vec<Vec<JsonValue>>> {
    let dictionaries = resolve_dictionaries_streaming(file, footer)?;
    let mut columns: Vec<Vec<JsonValue>> =
        footer.schema.fields.iter().map(|_| Vec::new()).collect();
    let mut total = 0usize;
    for block in &footer.record_batches {
        if nrows.is_some_and(|limit| total >= limit) {
            break;
        }
        let block_bytes = read_block_bytes(file, block)?;
        let (header, body) =
            read_message_at(&block_bytes, 0, block.meta_data_length, block.body_length)?;
        let ArrowMessageHeader::RecordBatch(batch_meta) = header else {
            bail!(
                "Arrow IPC footer's own recordBatches list points at a non-RecordBatch \
                     message"
            );
        };
        let batch_cols =
            decode_record_batch_columns(&footer.schema, &batch_meta, body, &dictionaries)?;
        let batch_rows = batch_cols.first().map_or(0, |(_, vals)| vals.len());
        for (acc, (_, vals)) in columns.iter_mut().zip(batch_cols) {
            acc.extend(vals);
        }
        total += batch_rows;
    }
    Ok(columns)
}

/// Whether a field's own declared type needs `profile_json_path`
/// (an object/array-shaped value at some row) rather than a plain
/// scalar column - checked from the *static* schema type rather than
/// the decoded values themselves, unlike Parquet's own equivalent
/// check, specifically because an empty (zero-row or all-null)
/// nested column would otherwise have no Object/Array value to check
/// against at all. `RunEndEncoded`/`Union` recurse into their own child
/// type(s), since either can legally wrap an already-nested type
/// (a `Union` variant that's itself a `Struct`, for instance) - the
/// one place this reader's own type system doesn't fix "nested or
/// not" statically the way Parquet's `SchemaNode` tree already does.
fn arrow_data_type_is_nested(dt: &ArrowDataType) -> bool {
    match dt {
        ArrowDataType::List { .. }
        | ArrowDataType::LargeList { .. }
        | ArrowDataType::FixedSizeList { .. }
        | ArrowDataType::ListView { .. }
        | ArrowDataType::LargeListView { .. }
        | ArrowDataType::Struct { .. }
        | ArrowDataType::Map { .. } => true,
        ArrowDataType::RunEndEncoded { values, .. } => arrow_data_type_is_nested(&values.data_type),
        ArrowDataType::Union { children, .. } => children
            .iter()
            .any(|(_, f)| arrow_data_type_is_nested(&f.data_type)),
        ArrowDataType::Null
        | ArrowDataType::Int { .. }
        | ArrowDataType::Float16
        | ArrowDataType::Float32
        | ArrowDataType::Float64
        | ArrowDataType::Utf8
        | ArrowDataType::LargeUtf8
        | ArrowDataType::Utf8View
        | ArrowDataType::Binary
        | ArrowDataType::LargeBinary
        | ArrowDataType::BinaryView
        | ArrowDataType::FixedSizeBinary { .. }
        | ArrowDataType::Bool
        | ArrowDataType::Decimal { .. }
        | ArrowDataType::Date { .. }
        | ArrowDataType::Time { .. }
        | ArrowDataType::Timestamp { .. }
        | ArrowDataType::Duration { .. }
        | ArrowDataType::Interval { .. }
        | ArrowDataType::Other(_) => false,
    }
}

/// Maps a flat field's own declared type to this project's shared
/// `current_type` vocabulary - the counterpart `arrow_type_label`
/// played for the now-dormant Arrow-crate-based reader (which is
/// keyed on `arrow::datatypes::DataType`, not this reader's own
/// `ArrowDataType`). Only ever called on a field
/// `arrow_data_type_is_nested` already said isn't nested, so List/
/// Struct/Map/RunEndEncoded/Union/`Other` never reach here in
/// practice - written out explicitly anyway (no wildcard arm) so a
/// future new `ArrowDataType` variant fails to compile here instead
/// of silently falling through to a wrong label. Time/Duration/
/// Interval/Union/RunEndEncoded get their own clean labels instead
/// of perpetuating `arrow_type_label`'s own Debug-formatted fallback
/// for these exact types (`"Duration(Millisecond)"` and friends) -
/// that fallback was never a deliberate, documented design, just an
/// acknowledged wart from before this reader could decode them at
/// all, so there's nothing to preserve by keeping it.
fn arrow_ipc_type_label(dt: &ArrowDataType) -> String {
    match dt {
        ArrowDataType::Null => "Null".to_string(),
        ArrowDataType::Int { .. } => "i64".to_string(),
        ArrowDataType::Float16 | ArrowDataType::Float32 | ArrowDataType::Float64 => {
            "f64".to_string()
        }
        ArrowDataType::Utf8 | ArrowDataType::LargeUtf8 | ArrowDataType::Utf8View => {
            "String".to_string()
        }
        // No un-annotated-binary/UTF8 split to make here the way
        // Parquet's own label function needs - this reader always
        // hex-dumps Binary/BinaryView/FixedSizeBinary (see
        // `render_arrow_scalar`), so "String" is what the rendered
        // value actually looks like, the same reasoning
        // `parquet_leaf_type_label` already applies to its own
        // un-annotated ByteArray case.
        ArrowDataType::Binary
        | ArrowDataType::LargeBinary
        | ArrowDataType::BinaryView
        | ArrowDataType::FixedSizeBinary { .. } => "String".to_string(),
        ArrowDataType::Bool => "bool".to_string(),
        ArrowDataType::Decimal { .. } => "Decimal".to_string(),
        ArrowDataType::Date { .. } => "Date".to_string(),
        ArrowDataType::Time { .. } => "Time".to_string(),
        ArrowDataType::Timestamp { .. } => "Timestamp".to_string(),
        ArrowDataType::Duration { .. } => "Duration".to_string(),
        ArrowDataType::Interval { .. } => "Interval".to_string(),
        ArrowDataType::List { .. }
        | ArrowDataType::LargeList { .. }
        | ArrowDataType::FixedSizeList { .. }
        | ArrowDataType::ListView { .. }
        | ArrowDataType::LargeListView { .. } => "List".to_string(),
        ArrowDataType::Struct { .. } => "Struct".to_string(),
        ArrowDataType::Map { .. } => "Map".to_string(),
        ArrowDataType::RunEndEncoded { .. } => "RunEndEncoded".to_string(),
        ArrowDataType::Union { .. } => "Union".to_string(),
        ArrowDataType::Other(tag) => format!("Other({tag})"),
    }
}

/// This reader's own top-level entry point for the Arrow IPC *File*
/// format (`.arrow`/`.feather`, the only shape `columns_from_arrow_ipc`
/// ever needs - the Streaming format's own `read_arrow_ipc_stream_rows`
/// exists purely for this hand-roll's own completeness/test coverage,
/// not because this project's CLI reads a raw Arrow stream file at
/// all). The hand-rolled counterpart to `profile_arrow_batches` for
/// the now-dormant Arrow-crate-based reader, structured exactly like
/// `parquet_support::profile_parquet_file`: every field, flat or
/// nested, decodes through the one shared `read_arrow_ipc_file_rows`
/// reconstruction, and `arrow_data_type_is_nested` alone decides
/// which of `profile_column`/`profile_json_path` a given field goes
/// through - no separate fast path, no per-field decode failure
/// isolation (a single unsupported field - Union/RunEndEncoded/View
/// nested inside something this reader can't yet resolve, or a
/// `BodyCompression` codec beyond `LZ4_FRAME`/`ZSTD` - fails the
/// whole file, the same accepted narrowing `profile_parquet_file`'s
/// own doc comment already discloses for Parquet's own LZO gap).
pub(crate) fn profile_arrow_ipc_file(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    if arrow_ipc_is_stream(path)? {
        return profile_arrow_ipc_stream(path, nrows, n_samples);
    }
    let (mut file, footer) = open_and_read_footer(path)?;
    // Column-oriented from end to end: every RecordBatch is decoded
    // column-major already, so this reads straight into one
    // `Vec<JsonValue>` per field rather than building row objects
    // (re-cloning every field name into every row) only to transpose
    // them straight back to columns. Fields line up with
    // `footer.schema.fields` by position, so no name lookup is
    // needed at all.
    let columns = read_arrow_ipc_file_columns_streaming(&mut file, &footer, nrows)?;
    Ok(profile_arrow_columns(
        &footer.schema.fields,
        columns,
        nrows,
        n_samples,
    ))
}

/// Profiles one decoded column per schema field - the shared tail of
/// the File and Streaming format readers.
fn profile_arrow_columns(
    fields: &[ArrowField],
    mut columns: Vec<Vec<JsonValue>>,
    nrows: Option<usize>,
    n_samples: usize,
) -> Vec<ColumnProfile> {
    if let Some(limit) = nrows {
        for col in &mut columns {
            col.truncate(limit);
        }
    }
    let total = columns.first().map_or(0, Vec::len);

    let mut out = Vec::with_capacity(fields.len());
    for (field, values) in fields.iter().zip(columns) {
        let name = field.name.clone();
        if arrow_data_type_is_nested(&field.data_type) {
            let refs: Vec<&JsonValue> = values.iter().filter(|v| !v.is_null()).collect();
            out.extend(profile_json_path(name, total, refs, n_samples));
        } else {
            let raw_values: Vec<String> = values
                .into_iter()
                .filter(|v| !v.is_null())
                .map(super::parquet_support::json_scalar_into_raw_string)
                .collect();
            let col = ColumnInput {
                name,
                current_type: arrow_ipc_type_label(&field.data_type),
                raw_values,
                total,
                skip_heuristics: false,
            };
            out.push(profile_column(col, n_samples));
        }
    }
    out
}

/// Whether `path` is an Arrow IPC *Streaming* file (`.arrows`): it
/// opens with the 0xFFFFFFFF continuation marker of its first message
/// instead of the File format's `ARROW1` magic.
fn arrow_ipc_is_stream(path: &Path) -> Result<bool> {
    let mut file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut head = [0u8; 4];
    Ok(file.read_exact(&mut head).is_ok() && head == [0xFF; 4])
}

/// Walks an Arrow IPC *Streaming* file message by message, straight
/// off the file: each `RecordBatch` is decoded column-major and handed
/// to `on_batch` (schema, columns, row count; return `false` to stop),
/// then dropped, so memory is one batch. There's no footer to find the
/// schema or the batch offsets in, hence the sequential walk - the
/// first message is the schema, and a zero-length message (or the end
/// of the file) ends the stream. Dictionary batches are folded in as
/// they arrive. Returns the schema.
fn read_arrow_ipc_stream_batches(
    path: &Path,
    mut on_batch: impl FnMut(&ArrowSchema, Vec<(String, Vec<JsonValue>)>, usize) -> Result<bool>,
) -> Result<ArrowSchema> {
    let mut input = std::io::BufReader::new(
        fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?,
    );
    let mut schema: Option<ArrowSchema> = None;
    let mut dict_field_by_id: HashMap<i64, ArrowField> = HashMap::new();
    let mut dictionaries: HashMap<i64, Vec<JsonValue>> = HashMap::new();
    loop {
        let mut prefix = [0u8; 8];
        match input.read_exact(&mut prefix) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e).with_context(|| format!("failed to read {path:?}")),
        }
        if prefix[..4] != [0xFF; 4] {
            bail!(
                "{path:?} isn't an Arrow IPC stream (a message doesn't start with the \
                     0xFFFFFFFF continuation marker)"
            );
        }
        let meta_len = i32::from_le_bytes(prefix[4..8].try_into().unwrap());
        if meta_len == 0 {
            break;
        }
        let meta_len = usize::try_from(meta_len).context("negative Arrow IPC message length")?;
        // A sane metadata block is a few KiB; refuse a corrupt length
        // before allocating for it.
        if meta_len > 64 << 20 {
            bail!("{path:?} has an implausible Arrow IPC message length ({meta_len} bytes)");
        }
        // `parse_message` wants the 8-byte prefix plus the metadata.
        let mut meta_buf = vec![0u8; 8 + meta_len];
        meta_buf[..8].copy_from_slice(&prefix);
        input
            .read_exact(&mut meta_buf[8..])
            .with_context(|| format!("truncated Arrow IPC stream message in {path:?}"))?;
        let Some(message) = parse_message(&meta_buf)? else {
            break;
        };
        let body_len = usize::try_from(message.body_length)
            .context("negative Arrow IPC message body length")?;
        let mut body = Vec::new();
        (&mut input)
            .take(body_len as u64)
            .read_to_end(&mut body)
            .with_context(|| format!("failed to read {path:?}"))?;
        if body.len() != body_len {
            bail!("{path:?} is truncated inside an Arrow IPC message body");
        }

        match message.header {
            ArrowMessageHeader::Schema => {
                // `parse_message` doesn't decode a Schema message's
                // own body, so the schema table is re-found here.
                let fb_buf = &meta_buf[8..];
                let root = fb_root(fb_buf)?;
                let header_loc = fb_get_ref(fb_buf, root, 2)?
                    .context("Arrow IPC stream Schema message missing its own header")?;
                let parsed = parse_schema(fb_buf, header_loc)?;
                let mut map = HashMap::new();
                for field in &parsed.fields {
                    collect_dictionary_fields(field, &mut map);
                }
                dict_field_by_id = map;
                schema = Some(parsed);
            }
            ArrowMessageHeader::DictionaryBatch(dict_meta) => {
                let value_field = dict_field_by_id.get(&dict_meta.id).with_context(|| {
                    format!(
                        "Arrow IPC stream DictionaryBatch id {} has no matching schema field",
                        dict_meta.id
                    )
                })?;
                let values =
                    decode_dictionary_batch(value_field, &dict_meta.data, &body, &dictionaries)?;
                if dict_meta.is_delta {
                    dictionaries.entry(dict_meta.id).or_default().extend(values);
                } else {
                    dictionaries.insert(dict_meta.id, values);
                }
            }
            ArrowMessageHeader::RecordBatch(batch_meta) => {
                let schema = schema.as_ref().context(
                    "Arrow IPC stream has a RecordBatch message before its own Schema message",
                )?;
                let cols = decode_record_batch_columns(schema, &batch_meta, &body, &dictionaries)?;
                let rows = usize::try_from(batch_meta.length).unwrap_or(0);
                if !on_batch(schema, cols, rows)? {
                    break;
                }
            }
            ArrowMessageHeader::None => {}
        }
    }
    schema.context("Arrow IPC stream has no Schema message")
}

/// `profile_arrow_ipc_file` for a Streaming-format file.
fn profile_arrow_ipc_stream(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let mut columns: Vec<Vec<JsonValue>> = Vec::new();
    let mut total = 0usize;
    let schema = read_arrow_ipc_stream_batches(path, |schema, cols, rows| {
        if columns.is_empty() {
            columns = schema.fields.iter().map(|_| Vec::new()).collect();
        }
        for (acc, (_, vals)) in columns.iter_mut().zip(cols) {
            acc.extend(vals);
        }
        total += rows;
        Ok(nrows.is_none_or(|limit| total < limit))
    })?;
    if columns.is_empty() {
        columns = schema.fields.iter().map(|_| Vec::new()).collect();
    }
    Ok(profile_arrow_columns(
        &schema.fields,
        columns,
        nrows,
        n_samples,
    ))
}

/// The Arrow IPC row-source for `render_sql_inline_flat` - the
/// seventeenth format to join the recursively-nested, JSON-bridge
/// tier, and the second (with Parquet) added after that tier's own
/// campaign was originally declared complete (Phase 26, MBOX).
/// Unlike Parquet's own row-oriented `decode_row_group_nested`, this
/// reader is column-oriented end to end (see `profile_arrow_ipc_
/// file`'s own doc comment) - there is no existing per-row decoder
/// in the production path to reuse directly, so this function
/// transposes each `RecordBatch`'s own already-decoded columns
/// (`decode_record_batch_columns`) back into one `JsonValue::Object`
/// per row, the identical transpose `decode_record_batch` (this
/// module's own `#[cfg(test)]`-only sibling, kept for the Streaming-
/// format test coverage) already does - just driven by the
/// `Seek`-based streaming reads (`resolve_dictionaries_streaming`/
/// `read_block_bytes`) `profile_arrow_ipc_file`'s own production
/// path already uses, rather than a whole-file-resident buffer.
/// Once transposed, each row is byte-for-byte the same `JsonValue::
/// Object` shape `json_emit_row_for_sql`/`json_inline_blocking_
/// column` already handle - always records mode (an Arrow IPC
/// schema's own top-level fields are always named, never a bare
/// scalar/array the way JSON's own dual-mode dispatch needs to
/// consider) - so zero changes were needed to any of the three
/// shared JSON-bridge functions, the same result Parquet's own
/// row-source just established for this tier's fourth structurally
/// distinct bridge mechanism, now confirmed for a fifth. A `List`/
/// `Map` column's own array-of-values (or array-of-`{"key","value"}`
/// pairs) reconstruction is exactly the `Vec<T>`/`Vec<struct>` shape
/// this tier's shared machinery already knows how to pool or, for
/// the latter, correctly reject via the same disclosed blocking-
/// column error every other array-of-objects column in this tier
/// already triggers. `sink.done` bounds real I/O by checking it
/// before reading each record batch's own bytes from disk, matching
/// `read_arrow_ipc_file_columns_streaming`'s own real-I/O-bounding
/// per-batch early stop.
pub(crate) fn stream_arrow_ipc_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    if arrow_ipc_is_stream(path)? {
        read_arrow_ipc_stream_batches(path, |_, cols, rows| {
            for i in 0..rows {
                if sink.done {
                    break;
                }
                let mut obj = json_support::Map::with_capacity(cols.len());
                for (name, col) in &cols {
                    obj.push_unique(name.clone(), col.get(i).cloned().unwrap_or(JsonValue::Null));
                }
                json_emit_row_for_sql(&JsonValue::Object(obj), columns, records_mode, sink)?;
            }
            Ok(!sink.done)
        })?;
        return Ok(());
    }
    let (mut file, footer) = open_and_read_footer(path)?;
    let dictionaries = resolve_dictionaries_streaming(&mut file, &footer)?;

    for block in &footer.record_batches {
        if sink.done {
            break;
        }
        let block_bytes = read_block_bytes(&mut file, block)?;
        let (header, body) =
            read_message_at(&block_bytes, 0, block.meta_data_length, block.body_length)?;
        let ArrowMessageHeader::RecordBatch(batch_meta) = header else {
            bail!(
                "Arrow IPC footer's own recordBatches list points at a non-RecordBatch \
                     message"
            );
        };
        let cols = decode_record_batch_columns(&footer.schema, &batch_meta, body, &dictionaries)?;
        let row_count = usize::try_from(batch_meta.length).unwrap_or(0);
        for i in 0..row_count {
            if sink.done {
                break;
            }
            let mut obj = json_support::Map::with_capacity(cols.len());
            for (name, col) in &cols {
                obj.push_unique(name.clone(), col.get(i).cloned().unwrap_or(JsonValue::Null));
            }
            json_emit_row_for_sql(&JsonValue::Object(obj), columns, records_mode, sink)?;
        }
    }
    Ok(())
}

/// Reads a complete Arrow IPC *Streaming* format byte sequence into
/// row objects - the same message types as the File format (Schema,
/// DictionaryBatch, RecordBatch), but with no leading/trailing
/// `ARROW1` magic and no trailing `Footer`/`Block` list at all:
/// messages are read sequentially from the very first byte until
/// either a genuine end-of-stream marker (a zero-length message, see
/// `parse_message`) or the input is exhausted. The very first message
/// is always the schema itself (there's no footer to read it from up
/// front the way the File format has). `#[cfg(test)]` because
/// `columns_from_arrow_ipc` only ever reads the File format
/// (`.arrow`/`.feather`) - this function exists purely for this
/// hand-roll's own completeness and test coverage of the Streaming
/// message-framing rules, not because the CLI reads a raw Arrow
/// stream file.
#[cfg(test)]
fn read_arrow_ipc_stream_rows(data: &[u8]) -> Result<Vec<JsonValue>> {
    let mut pos = 0usize;
    let mut schema: Option<ArrowSchema> = None;
    let mut dict_field_by_id: HashMap<i64, ArrowField> = HashMap::new();
    let mut dictionaries: HashMap<i64, Vec<JsonValue>> = HashMap::new();
    let mut rows = Vec::new();

    loop {
        if pos + 8 > data.len() {
            break;
        }
        let meta_len_field = i32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap());
        if meta_len_field == 0 {
            break;
        }
        let meta_len = meta_len_field as usize;
        // `Message::maybe_next` (`arrow-ipc`'s own streaming reader)
        // reads exactly `meta_len` bytes for the FlatBuffers message
        // itself - that length is already inclusive of whatever
        // padding the writer added, so the metadata block's own total
        // span is just the 8-byte marker+length prefix plus `meta_len`,
        // with no further rounding needed here.
        let total_meta_len = 8 + meta_len;
        let meta_buf = data
            .get(pos..pos + total_meta_len)
            .context("truncated Arrow IPC stream message metadata")?;
        let Some(message) = parse_message(meta_buf)? else {
            break;
        };
        let body_len = usize::try_from(message.body_length)
            .context("negative Arrow IPC message body length")?;
        let body_start = pos + total_meta_len;
        let body = data
            .get(body_start..body_start + body_len)
            .context("truncated Arrow IPC stream message body")?;
        pos = body_start + body_len;

        match message.header {
            ArrowMessageHeader::Schema => {
                // Re-parse the schema table directly - `parse_message`
                // deliberately doesn't decode a Schema message's own
                // body (Phase 1's `parse_schema` takes a `(buf, loc)`
                // pair, not a pre-extracted `ArrowSchema`), so the
                // schema table's location has to be re-found here.
                let fb_buf = &meta_buf[8..8 + meta_len];
                let root = fb_root(fb_buf)?;
                let header_loc = fb_get_ref(fb_buf, root, 2)?
                    .context("Arrow IPC stream Schema message missing its own header")?;
                let parsed = parse_schema(fb_buf, header_loc)?;
                let mut map = HashMap::new();
                for field in &parsed.fields {
                    collect_dictionary_fields(field, &mut map);
                }
                dict_field_by_id = map;
                schema = Some(parsed);
            }
            ArrowMessageHeader::DictionaryBatch(dict_meta) => {
                let value_field = dict_field_by_id.get(&dict_meta.id).with_context(|| {
                    format!(
                        "Arrow IPC stream DictionaryBatch id {} has no matching schema field",
                        dict_meta.id
                    )
                })?;
                let values =
                    decode_dictionary_batch(value_field, &dict_meta.data, body, &dictionaries)?;
                if dict_meta.is_delta {
                    dictionaries.entry(dict_meta.id).or_default().extend(values);
                } else {
                    dictionaries.insert(dict_meta.id, values);
                }
            }
            ArrowMessageHeader::RecordBatch(batch_meta) => {
                let schema = schema.as_ref().context(
                    "Arrow IPC stream has a RecordBatch message before its own Schema message",
                )?;
                rows.extend(decode_record_batch(
                    schema,
                    &batch_meta,
                    body,
                    &dictionaries,
                )?);
            }
            ArrowMessageHeader::None => {}
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_footer_of_a_real_arrow_ipc_file() {
        let file_data = std::fs::read("tests/fixtures/type_detection.arrow").unwrap();
        let footer = read_footer(&file_data).unwrap();
        let names: Vec<&str> = footer
            .schema
            .fields
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "id",
                "user_uuid",
                "contact_email",
                "ip_address",
                "signup_date"
            ]
        );
        assert!(matches!(
            footer.schema.fields[0].data_type,
            ArrowDataType::Int {
                bit_width: 64,
                is_signed: true
            }
        ));
        for f in &footer.schema.fields[1..] {
            assert!(matches!(f.data_type, ArrowDataType::Utf8), "{f:?}");
        }
        assert_eq!(footer.record_batches.len(), 1);
        assert!(footer.dictionaries.is_empty());
    }

    #[test]
    fn rejects_a_file_with_no_magic_number() {
        let file_data = std::fs::read("tests/fixtures/malformed_garbage.arrow").unwrap();
        let err = read_footer(&file_data)
            .expect_err("garbage bytes should not parse as an Arrow IPC file");
        let msg = format!("{err:?}");
        assert!(msg.contains("ARROW1") || msg.contains("magic"), "{msg}");
    }

    /// A struct, a list, a Decimal, and a timezone-aware Timestamp all
    /// in one real file (generated with `pyarrow`) - locks in every
    /// nested/nullable/parametric type this phase's own `parse_field`/
    /// `parse_data_type` supports, beyond `type_detection.arrow`'s own
    /// flat Int64/Utf8-only schema. Map/LargeList/LargeUtf8/
    /// LargeBinary were also verified by hand against a second real
    /// `pyarrow`-generated file during development (every field's
    /// name, nullability, and resolved `ArrowDataType` matched
    /// exactly, including Map's own nested `entries` struct with its
    /// `key`/`value` children) but aren't part of this committed
    /// fixture, since `type_detection.arrow`/this file together
    /// already lock in one representative case of every *shape* this
    /// phase's parsing logic branches on (a bare scalar type, a
    /// parametric scalar type, a single-child nested type, and a
    /// multi-child nested type) - Map/LargeList themselves are the
    /// same code paths as List/Struct with different tag numbers, not
    /// a genuinely different shape to lock in twice over.
    #[test]
    fn reads_the_schema_of_a_file_with_nested_and_parametric_types() {
        let file_data = std::fs::read("tests/fixtures/edge_arrow_nested_types.arrow").unwrap();
        let footer = read_footer(&file_data).unwrap();
        let f = &footer.schema.fields;
        assert_eq!(f.len(), 6);

        assert_eq!(f[0].name, "user_id");
        assert!(matches!(
            f[0].data_type,
            ArrowDataType::Int {
                bit_width: 64,
                is_signed: true
            }
        ));

        assert_eq!(f[1].name, "name");
        assert!(matches!(f[1].data_type, ArrowDataType::Utf8));

        assert_eq!(f[2].name, "scores");
        match &f[2].data_type {
            ArrowDataType::List { child } => {
                assert!(matches!(
                    child.data_type,
                    ArrowDataType::Int {
                        bit_width: 32,
                        is_signed: true
                    }
                ));
            }
            other => panic!("expected List, got {other:?}"),
        }

        assert_eq!(f[3].name, "address");
        match &f[3].data_type {
            ArrowDataType::Struct { children } => {
                assert_eq!(children.len(), 2);
                assert_eq!(children[0].name, "city");
                assert_eq!(children[1].name, "zip");
                assert!(matches!(children[0].data_type, ArrowDataType::Utf8));
            }
            other => panic!("expected Struct, got {other:?}"),
        }

        assert_eq!(f[4].name, "balance");
        assert!(matches!(
            f[4].data_type,
            ArrowDataType::Decimal {
                precision: 10,
                scale: 2,
                bit_width: 128
            }
        ));

        assert_eq!(f[5].name, "signup_ts");
        match &f[5].data_type {
            ArrowDataType::Timestamp { unit, timezone } => {
                assert_eq!(*unit, ArrowTimeUnit::Microsecond);
                assert_eq!(timezone.as_deref(), Some("UTC"));
            }
            other => panic!("expected Timestamp, got {other:?}"),
        }
    }

    /// Recursively compares this reader's own row objects against
    /// Arrow's own JSON writer output - the genuine, direct oracle for
    /// Arrow IPC (unlike Parquet's own nested-reconstruction phase,
    /// which had to route around a documented bug in the `record::Row`
    /// API, reading an Arrow IPC file through `arrow::ipc::reader::
    /// FileReader`/`StreamReader` *is* exactly what this reader is
    /// trying to replicate, so there's no equivalent detour needed
    /// here). Two tolerances carried over from the Parquet phase's own
    /// oracle comparator, both real, independently-rediscovered
    /// quirks of `arrow-json`'s own writer rather than anything
    /// specific to this reader: a null struct-field value (and, since
    /// this reader already renders Map as a genuine JSON object, a
    /// null map-entry value too) is dropped from the JSON object
    /// entirely instead of rendered as `null`, handled by unioning
    /// keys from both sides and defaulting an absent key to `Null`;
    /// and a timezone-aware timestamp string may carry a `Z`/`+00:00`
    /// suffix or trailing zero fractional digits this reader's own
    /// naive (always-UTC, no explicit offset) rendering doesn't add,
    /// handled the same prefix/suffix-trimming normalization already
    /// proven out there.
    fn arrow_json_values_match(mine: &JsonValue, oracle: &JsonValue) -> bool {
        match (mine, oracle) {
            (JsonValue::Object(m), JsonValue::Object(o)) => {
                let keys: HashSet<&String> = m.keys().chain(o.keys()).collect();
                keys.into_iter().all(|k| {
                    let mv = m.get(k).cloned().unwrap_or(JsonValue::Null);
                    let ov = o.get(k).cloned().unwrap_or(JsonValue::Null);
                    arrow_json_values_match(&mv, &ov)
                })
            }
            (JsonValue::Array(a), JsonValue::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| arrow_json_values_match(x, y))
            }
            (JsonValue::Number(a), JsonValue::Number(b)) if a != b => {
                match (a.as_f64(), b.as_f64()) {
                    (Some(fa), Some(fb)) => {
                        let scale = fa.abs().max(fb.abs()).max(1.0);
                        (fa - fb).abs() / scale <= 1e-9
                    }
                    _ => false,
                }
            }
            (JsonValue::String(a), JsonValue::String(b)) if a != b => {
                // A bare `HH:MM:SS[.fff]` time value (checked by
                // shape - digits at byte offsets 2/5 are `:` - not
                // just "contains a colon somewhere", so this can't
                // accidentally swallow a genuine mismatch in an
                // unrelated colon-containing string column, e.g. a
                // URL or a MAC address) additionally tolerates a
                // zero-fraction divergence, the same as the `T`-
                // containing full-timestamp case just below:
                // `arrow-cast`'s own `NaiveTime` Display drops a
                // `.000`/`.000000`/`.000000000` fraction entirely
                // when it's exactly zero, found via this session's
                // own `Time`-unit-default fix - midnight round-trips
                // as `"00:00:00"` on the oracle side, but this
                // reader's own `format_hms_frac` always pads to a
                // fixed width regardless of whether the fraction is
                // zero.
                let looks_like_bare_time = |s: &str| {
                    let b = s.as_bytes();
                    b.len() >= 8 && b[2] == b':' && b[5] == b':'
                };
                let both_timestamps =
                    a.contains('T') && a.contains(':') && b.contains('T') && b.contains(':');
                let both_bare_times = looks_like_bare_time(a) && looks_like_bare_time(b);
                (both_timestamps || both_bare_times) && {
                    let normalize = |s: &str| {
                        s.trim_start_matches('+')
                            .trim_end_matches('Z')
                            .trim_end_matches(['0', '.'])
                            .to_string()
                    };
                    normalize(a) == normalize(b)
                }
            }
            _ => mine == oracle,
        }
    }

    fn read_file_and_compare_to_oracle(path: &str) {
        let file_data = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mine = read_arrow_ipc_file_rows(&file_data).unwrap_or_else(|e| panic!("{path}: {e:?}"));

        let file = std::fs::File::open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let reader = arrow::ipc::reader::FileReader::try_new(file, None)
            .unwrap_or_else(|e| panic!("{path}: oracle open failed: {e}"));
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

        assert_eq!(mine.len(), oracle_rows.len(), "{path}: row count mismatch");
        for (i, (m, o)) in mine.iter().zip(&oracle_rows).enumerate() {
            assert!(
                arrow_json_values_match(m, o),
                "{path} row {i}: mine={m} oracle={o}"
            );
        }
    }

    #[test]
    fn decodes_the_flat_type_detection_file_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/type_detection.arrow");
    }

    #[test]
    fn decodes_nested_struct_list_decimal_and_timestamp_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_nested_types.arrow");
    }

    /// Generated with `pyarrow` (`Array.dictionary_encode()` + `pa.
    /// ipc.new_file`) - a genuine dictionary-encoded string column,
    /// exercising `ArrowArrayDecoder::decode_dictionary_field` and the
    /// `DictionaryBatch` resolution path end to end.
    #[test]
    fn decodes_a_dictionary_encoded_column_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_dictionary_encoded.arrow");
    }

    /// A dictionary-encoded column carrying real null values (as
    /// opposed to `edge_arrow_dictionary_encoded.arrow`'s all-present
    /// one) - exercises `decode_dictionary_field`'s own validity-
    /// bitmap check ahead of the index lookup, a genuinely distinct
    /// code path from a plain nullable primitive/string column.
    #[test]
    fn decodes_a_dictionary_encoded_column_with_nulls_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_dictionary_with_nulls.arrow");
    }

    /// Generated with `pyarrow` (`IpcWriteOptions(compression="lz4")`) -
    /// a real `LZ4_FRAME`-compressed `RecordBatch` body, exercising
    /// `lz4_frame_decompress` end to end (200 rows, large/repetitive
    /// enough that pyarrow's own writer reaches for genuine LZ4 frame
    /// blocks rather than skipping compression as not worth it).
    #[test]
    fn decodes_an_lz4_frame_compressed_batch_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_lz4_compressed.arrow");
    }

    /// A real, genuine bug this project's own small `edge_arrow_lz4_
    /// compressed.arrow` fixture (200 rows, one LZ4 block) never had
    /// any chance to catch: 10,000 rows is enough for `pyarrow`'s own
    /// writer to split the body into *multiple* LZ4 blocks, and the
    /// LZ4 Frame format's default "linked blocks" mode lets a later
    /// block's own matches reference up to 64KB of already-decoded
    /// bytes from an *earlier* block in the same frame - a real,
    /// common, spec-legal shape, not an edge case. Found via testing a
    /// realistically-sized synthetic file rather than reasoned about
    /// in advance: every real multi-block LZ4-compressed `.arrow`/
    /// `.feather` file (anything past a few thousand rows, since LZ4
    /// is `pyarrow`'s own *default* Feather V2 compression) failed
    /// outright with "LZ4 match offset out of bounds" before
    /// `lz4_frame_decompress` was fixed to decode every block into one
    /// persistent, frame-wide buffer instead of a fresh one per block.
    #[test]
    fn decodes_a_multi_block_lz4_frame_with_cross_block_back_references_matching_the_arrow_oracle()
    {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_lz4_multi_block.arrow");
    }

    /// Generated with `pyarrow` (`IpcWriteOptions(compression="zstd")`) -
    /// exercises the `CompressionType::ZSTD` branch of
    /// `decompress_ipc_buffer`, reusing this project's own already-
    /// verified `zstd_support::zstd_decompress`.
    #[test]
    fn decodes_a_zstd_compressed_batch_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_zstd_compressed.arrow");
    }

    fn read_stream_and_compare_to_oracle(path: &str) {
        let data = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mine = read_arrow_ipc_stream_rows(&data).unwrap_or_else(|e| panic!("{path}: {e:?}"));

        let reader = arrow::ipc::reader::StreamReader::try_new(&data[..], None)
            .unwrap_or_else(|e| panic!("{path}: oracle open failed: {e}"));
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

        assert_eq!(mine.len(), oracle_rows.len(), "{path}: row count mismatch");
        for (i, (m, o)) in mine.iter().zip(&oracle_rows).enumerate() {
            assert!(
                arrow_json_values_match(m, o),
                "{path} row {i}: mine={m} oracle={o}"
            );
        }
    }

    /// Generated with `pyarrow` (`pa.ipc.new_stream`) - the Streaming
    /// format's own entry point (`read_arrow_ipc_stream_rows`), which
    /// shares every message-parsing/decode function with the File
    /// format but has no magic/footer/`Block` list of its own to lean
    /// on, plus a dictionary-encoded column so the streaming path
    /// exercises `DictionaryBatch` resolution too.
    #[test]
    fn decodes_the_streaming_format_matching_the_arrow_oracle() {
        read_stream_and_compare_to_oracle("tests/fixtures/edge_arrow_stream.arrows");
    }

    /// Generated with `pyarrow` (`IpcWriteOptions(emit_dictionary_deltas=True)`,
    /// two `write_batch` calls sharing one column whose dictionary
    /// grows from 2 to 3 values between them) - a genuine `isDelta`
    /// `DictionaryBatch`, confirmed independently via `pyarrow`'s own
    /// read of this exact file before trusting it as a real (not just
    /// theoretical) delta batch. Exercises the
    /// `dictionaries.entry(id).or_default().extend(values)` append
    /// path in both `read_arrow_ipc_stream_rows` and (were a File-
    /// format producer to ever emit one) `read_arrow_ipc_file_rows`,
    /// rather than only ever hitting the replace path a non-delta
    /// batch takes.
    #[test]
    fn decodes_a_streaming_delta_dictionary_batch_matching_the_arrow_oracle() {
        read_stream_and_compare_to_oracle("tests/fixtures/edge_arrow_stream_delta_dict.arrows");
    }

    // --- Union/RunEndEncoded/Interval/Duration/*View - closing the
    // "disclosed gap" this reader used to have for all five, once the
    // audit found the live crate-based reader already supports every
    // one of them (see docs/history's own writeup). ---

    /// `chrono::TimeDelta::fmt`'s own significant-digit-stripping
    /// fraction loop, traced by hand against its source in
    /// `format_arrow_duration`'s own doc comment - these cases
    /// exercise every branch: whole seconds, a fraction that strips
    /// down to one digit, the exact zero case, and both boundary
    /// values where the real `chrono::TimeDelta` constructor would
    /// fail (`try_seconds`/`try_milliseconds`), which is when this
    /// reader's own `"<invalid>"` fallback (matching the oracle's own
    /// fallback string) should fire instead of a computed value.
    #[test]
    fn format_arrow_duration_matches_chronos_own_iso_8601_display() {
        assert_eq!(
            format_arrow_duration(5, ArrowTimeUnit::Second).as_deref(),
            Some("PT5S")
        );
        assert_eq!(
            format_arrow_duration(-3, ArrowTimeUnit::Second).as_deref(),
            Some("-PT3S")
        );
        assert_eq!(
            format_arrow_duration(0, ArrowTimeUnit::Second).as_deref(),
            Some("P0D")
        );
        assert_eq!(
            format_arrow_duration(1500, ArrowTimeUnit::Millisecond).as_deref(),
            Some("PT1.5S")
        );
        assert_eq!(
            format_arrow_duration(-2500, ArrowTimeUnit::Millisecond).as_deref(),
            Some("-PT2.5S")
        );
        assert_eq!(
            format_arrow_duration(-1, ArrowTimeUnit::Nanosecond).as_deref(),
            Some("-PT0.000000001S")
        );
        // `i64::MAX / 1000` is the exact inclusive boundary
        // `TimeDelta::try_seconds` accepts; one past it fails.
        assert!(format_arrow_duration(i64::MAX / 1000, ArrowTimeUnit::Second).is_some());
        assert!(format_arrow_duration(i64::MAX / 1000 + 1, ArrowTimeUnit::Second).is_none());
        assert!(format_arrow_duration(-(i64::MAX / 1000), ArrowTimeUnit::Second).is_some());
        assert!(format_arrow_duration(-(i64::MAX / 1000) - 1, ArrowTimeUnit::Second).is_none());
        // `TimeDelta::try_milliseconds` only ever rejects `i64::MIN`.
        assert!(format_arrow_duration(-i64::MAX, ArrowTimeUnit::Millisecond).is_some());
        assert!(format_arrow_duration(i64::MIN, ArrowTimeUnit::Millisecond).is_none());
    }

    /// This reader's own deliberately-chosen Interval rendering (a
    /// plain JSON object naming the real fields, not a replica of
    /// `arrow-cast`'s ad hoc "N years M mons" Display) - see
    /// `render_arrow_scalar`'s own Interval arm for why. Computed by
    /// hand from each unit's documented byte layout
    /// (`arrow-buffer`'s own `IntervalDayTime`/`IntervalMonthDayNano`,
    /// both `#[repr(C)]`), not run against any oracle.
    #[test]
    fn render_arrow_scalar_renders_every_interval_unit_as_a_structured_object() {
        let year_month_bytes = 5i32.to_le_bytes();
        assert_eq!(
            render_arrow_scalar(
                &year_month_bytes,
                &ArrowDataType::Interval {
                    unit: ArrowIntervalUnit::YearMonth
                }
            )
            .unwrap(),
            json!({ "months": 5 })
        );

        let mut day_time_bytes = Vec::new();
        day_time_bytes.extend_from_slice(&3i32.to_le_bytes());
        day_time_bytes.extend_from_slice(&(-250i32).to_le_bytes());
        assert_eq!(
            render_arrow_scalar(
                &day_time_bytes,
                &ArrowDataType::Interval {
                    unit: ArrowIntervalUnit::DayTime
                }
            )
            .unwrap(),
            json!({ "days": 3, "milliseconds": -250 })
        );

        let mut month_day_nano_bytes = Vec::new();
        month_day_nano_bytes.extend_from_slice(&1i32.to_le_bytes());
        month_day_nano_bytes.extend_from_slice(&2i32.to_le_bytes());
        month_day_nano_bytes.extend_from_slice(&3_000_000_000i64.to_le_bytes());
        assert_eq!(
            render_arrow_scalar(
                &month_day_nano_bytes,
                &ArrowDataType::Interval {
                    unit: ArrowIntervalUnit::MonthDayNano
                }
            )
            .unwrap(),
            json!({ "months": 1, "days": 2, "nanoseconds": 3_000_000_000i64 })
        );
    }

    /// Generated with `pyarrow` (`pa.time32('s'/'ms')`/`pa.time64('us'/
    /// 'ns')`) - found a real, pre-existing bug in this reader's own
    /// `Time` unit parsing (present since Phase 1, well before this
    /// session's Duration/Interval/Union/RunEndEncoded/View work):
    /// `gen/Schema.rs`'s own `Time::unit` accessor defaults to
    /// `TimeUnit::MILLISECOND`, not `SECOND` - the same real default
    /// mismatch this session's own `Duration` fix already found and
    /// fixed (see that arm's own doc comment) - so a Millisecond-unit
    /// `t32_ms` column, whose unit value equals the schema's own
    /// declared default, has its `unit` field omitted by every
    /// compliant FlatBuffers writer (not just `pyarrow`'s), and the
    /// old `fb_get_i16(..., 0)` fallback silently misread it as
    /// Second - a magnitude-1000 error on every value in that column.
    #[test]
    fn decodes_time_columns_at_every_unit_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_time_units.arrow");
    }

    /// Generated with `pyarrow` (`pa.duration('s'/'ms'/'us'/'ns')`) -
    /// signed, zero, and null values across all four units. Arrow's
    /// own JSON writer renders a Duration column through the exact
    /// `chrono::TimeDelta` ISO 8601 Display `format_arrow_duration`
    /// replicates (confirmed directly in `arrow-schema`'s
    /// `is_temporal`/`arrow-json`'s encoder dispatch - see
    /// `format_arrow_duration`'s own doc comment), so this is a real
    /// byte-exact oracle comparison, not a hardcoded expectation.
    #[test]
    fn decodes_duration_columns_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_duration.arrow");
    }

    /// Generated with `pyarrow` (`RunEndEncodedArray.from_arrays`) -
    /// three runs plus a null value mid-run, resolving to 10 logical
    /// rows from 4 physical (run_ends, values) pairs. `arrow-json`'s
    /// encoder does support `DataType::RunEndEncoded` directly
    /// (confirmed in its own `encoder.rs`), so this compares against
    /// the real oracle rather than a hardcoded expectation.
    #[test]
    fn decodes_run_end_encoded_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_run_end_encoded.arrow");
    }

    /// Generated with `pyarrow` (`pa.string_view()`/`pa.binary_view()`),
    /// a mix of short (inline, <= 12 bytes) and long (out-of-line,
    /// referencing a real trailing data buffer) values, including one
    /// long value repeated twice (proving two views can independently
    /// reference the same underlying data buffer), plus a null.
    /// Exercises `decode_view`'s own `variadicBufferCounts` side
    /// channel end to end, not just the view-struct layout in
    /// isolation.
    #[test]
    fn decodes_utf8_and_binary_view_columns_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_view_types.arrow");
    }

    /// Generated with `pyarrow` (`pa.list_view()`/`pa.large_list_view()`),
    /// a null entry and an empty (zero-size) entry alongside ordinary
    /// populated ones, exercising `decode_list_view`'s own independent
    /// (offset, size) pair per row rather than `List`'s
    /// N+1-cumulative-boundary convention.
    #[test]
    fn decodes_list_view_and_large_list_view_matching_the_arrow_oracle() {
        read_file_and_compare_to_oracle("tests/fixtures/edge_arrow_list_view.arrow");
    }

    /// Generated with `pyarrow` (`month_day_nano_interval()`) - the
    /// only Interval unit pyarrow's own Python API can construct
    /// (YearMonth/DayTime have no Python constructor at all, hence
    /// `render_arrow_scalar_renders_every_interval_unit_as_a_structured_object`'s
    /// direct, hand-computed coverage of those two). Compared against
    /// a hardcoded expectation, not the oracle - `arrow-json` has no
    /// Interval-specific encoder of its own (it falls through to
    /// `is_temporal()` -> `ArrayFormatter`'s ad hoc English-sentence
    /// Display, which this reader deliberately doesn't replicate; see
    /// `render_arrow_scalar`'s own Interval arm).
    #[test]
    fn decodes_a_month_day_nano_interval_file_against_a_hardcoded_expectation() {
        let file_data = std::fs::read("tests/fixtures/edge_arrow_interval.arrow")
            .unwrap_or_else(|e| panic!("tests/fixtures/edge_arrow_interval.arrow: {e}"));
        let rows = read_arrow_ipc_file_rows(&file_data).unwrap();
        assert_eq!(
            rows,
            vec![
                json!({ "mdn": { "months": 1, "days": 2, "nanoseconds": 3_000_000_000i64 } }),
                json!({ "mdn": { "months": -1, "days": -2, "nanoseconds": -3_000_000_000i64 } }),
                json!({ "mdn": { "months": 0, "days": 0, "nanoseconds": 0 } }),
                json!({ "mdn": null }),
            ]
        );
    }

    /// Generated with `pyarrow` (`UnionArray.from_dense`) - two
    /// children (`ints: Int32`, `floats: Float64`), including a null
    /// value in the child a given row's type-id actually resolves
    /// to. Independently confirmed correct against `pyarrow`'s own
    /// `to_pylist()` on this exact file before being trusted
    /// (`[1, 1.5, 2, None]`) - Union rows resolve to `ints[0]`,
    /// `floats[0]`, `ints[1]`, `floats[1]` via the dense mode's own
    /// per-row value-offset, not the row's own index. Compared
    /// against a hardcoded expectation, not the oracle - `arrow-json`
    /// has no `DataType::Union` encoder at all (see `decode_union`'s
    /// own doc comment).
    #[test]
    fn decodes_a_dense_union_against_a_hardcoded_expectation() {
        let file_data = std::fs::read("tests/fixtures/edge_arrow_union_dense.arrow")
            .unwrap_or_else(|e| panic!("tests/fixtures/edge_arrow_union_dense.arrow: {e}"));
        let rows = read_arrow_ipc_file_rows(&file_data).unwrap();
        assert_eq!(
            rows,
            vec![
                json!({ "u_dense": 1 }),
                json!({ "u_dense": 1.5 }),
                json!({ "u_dense": 2 }),
                json!({ "u_dense": null }),
            ]
        );
    }

    /// Generated with `pyarrow` (`UnionArray.from_sparse`) - unlike
    /// the Dense case, every child is the same length as the parent
    /// (padded with unused/null slots at rows the type-id doesn't
    /// select), so a Sparse row's value comes from `child[type_id][i]`
    /// directly, the same row index `i` rather than a separate
    /// offset. Independently confirmed against `pyarrow`'s own
    /// `to_pylist()` on this exact file (`[1, 2.5, 3, 4.5]`) before
    /// being trusted.
    #[test]
    fn decodes_a_sparse_union_against_a_hardcoded_expectation() {
        let file_data = std::fs::read("tests/fixtures/edge_arrow_union_sparse.arrow")
            .unwrap_or_else(|e| panic!("tests/fixtures/edge_arrow_union_sparse.arrow: {e}"));
        let rows = read_arrow_ipc_file_rows(&file_data).unwrap();
        assert_eq!(
            rows,
            vec![
                json!({ "u_sparse": 1 }),
                json!({ "u_sparse": 2.5 }),
                json!({ "u_sparse": 3 }),
                json!({ "u_sparse": 4.5 }),
            ]
        );
    }
}
