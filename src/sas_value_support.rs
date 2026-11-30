use super::*;

// --- Format-name-driven logical type, for date/datetime/time columns ---
// Ported directly from the reference crate's own `layout.rs` - see
// that file's extensive comment for why membership must be *exact*
// (a substring test like `contains("MON")` swept up real user-defined
// format names on real government survey files) and grouped by the
// *scale of the stored value* rather than by what the format prints
// (`DTDATE` prints a date but stores a datetime).

static DATE_FORMATS: &[&str] = &[
    "B8601DA", "DATE", "DAY", "DDMMYY", "DDMMYYB", "DDMMYYC", "DDMMYYD", "DDMMYYN", "DDMMYYP",
    "DDMMYYS", "DOWNAME", "E8601DA", "IS8601DA", "JULDAY", "JULIAN", "MINGUO", "MMDDYY", "MMDDYYB",
    "MMDDYYC", "MMDDYYD", "MMDDYYN", "MMDDYYP", "MMDDYYS", "MMYY", "MMYYC", "MMYYD", "MMYYN",
    "MMYYP", "MMYYS", "MONNAME", "MONTH", "MONYY", "NENGO", "PDJULG", "PDJULI", "QTR", "QTRR",
    "WEEKDATE", "WEEKDATX", "WEEKDAY", "WEEKU", "WEEKV", "WEEKW", "WORDDATE", "WORDDATX", "YEAR",
    "YYMM", "YYMMC", "YYMMD", "YYMMDD", "YYMMDDB", "YYMMDDC", "YYMMDDD", "YYMMDDN", "YYMMDDP",
    "YYMMDDS", "YYMMN", "YYMMP", "YYMMS", "YYMON", "YYQ", "YYQC", "YYQD", "YYQN", "YYQP", "YYQR",
    "YYQRC", "YYQRD", "YYQRN", "YYQRP", "YYQRS", "YYQS",
];
static DATETIME_FORMATS: &[&str] = &[
    "B8601DN", "B8601DT", "B8601DZ", "DATEAMPM", "DATETIME", "DTDATE", "DTMONYY", "DTWKDATX",
    "DTYEAR", "DTYYQC", "E8601DN", "E8601DT", "E8601DZ", "IS8601DT", "IS8601DZ", "MDYAMPM",
];
static TIME_FORMATS: &[&str] = &[
    "B8601LZ", "B8601TM", "B8601TZ", "E8601LZ", "E8601TM", "E8601TZ", "HHMM", "HOUR", "IS8601TM",
    "IS8601TZ", "MMSS", "TIME", "TIMEAMPM",
];

/// What a SAS numeric variable holds, from its format name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NumericKind {
    Float,
    Date,
    DateTime,
    Time,
}

/// Classifies a bare format name (`DATE`, `mmddyy`, `E8601DA`): the
/// name is trimmed, upper-cased and stripped of its dots, then looked
/// up exactly - never by substring or after dropping digits, since a
/// user-defined format (`MONTH2`) must not read as a date.
pub(crate) fn classify_format_name(name: &str) -> NumericKind {
    let cleaned = name.trim().trim_matches('.').to_ascii_uppercase();
    let cleaned = cleaned.as_str();
    if DATETIME_FORMATS.contains(&cleaned) {
        NumericKind::DateTime
    } else if DATE_FORMATS.contains(&cleaned) {
        NumericKind::Date
    } else if TIME_FORMATS.contains(&cleaned) {
        NumericKind::Time
    } else {
        NumericKind::Float
    }
}

/// The name part of a format *as written in code* (`MMDDYY10.`,
/// `DATE9.`, `COMMA12.2`): everything before the width and decimals.
/// A trailing digit run is the width here, because this form is only
/// ever a full format specification, never a bare name.
#[cfg(feature = "xport")]
pub(crate) fn format_spec_name(spec: &str) -> &str {
    spec.trim()
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
}

#[cfg(feature = "xport")]
pub(crate) fn kind_label(kind: NumericKind) -> &'static str {
    match kind {
        NumericKind::Float => "f64",
        NumericKind::Date => "Date",
        NumericKind::DateTime => "Timestamp",
        NumericKind::Time => "Time",
    }
}

/// Days/seconds between the SAS epoch (1960-01-01) and the Unix epoch
/// (1970-01-01) - verified independently against Python's own
/// `datetime` module (`date(1970,1,1) - date(1960,1,1)` = 3653 days)
/// before trusting it, the same discipline this project's other
/// epoch-conversion constants already get. SAS's own epoch is
/// *earlier* than Unix's, so a SAS day/second count converts to Unix
/// terms by *subtracting* this offset, not adding it.
const SAS_TO_UNIX_DAYS: i64 = 3653;
const SAS_TO_UNIX_SECONDS: i64 = 3653 * 86_400;

/// A SAS date/datetime/time value only converts to a real date if
/// it's a whole number within the target integer's range - ported
/// directly from the reference crate's own `try_i64_from_f64`
/// (`scan/numeric.rs`), since `SasDate`/`SasTime` store their offset
/// as `i32` and `SasDateTime` as `i64`. A value that fails this check
/// (a genuinely fractional value, or one too extreme to represent)
/// falls back to rendering as a plain number instead of a date - the
/// reference crate does the same, confirmed by an oracle mismatch on
/// a real fixture (`dates_null.sas7bdat`'s `datetimecol`, whose
/// out-of-range test value renders as `"253717747199.999"`, not a
/// formatted datetime) caught before this fallback was added.
fn try_i64_from_f64(number: f64) -> Option<i64> {
    const I64_MIN_F64: f64 = i64::MIN as f64;
    const I64_MAX_F64: f64 = i64::MAX as f64;
    if !number.is_finite() || !(I64_MIN_F64..=I64_MAX_F64).contains(&number) {
        return None;
    }
    let value = number as i64;
    if (value as f64 - number).abs() < f64::EPSILON {
        Some(value)
    } else {
        None
    }
}

fn try_i32_from_f64(number: f64) -> Option<i32> {
    i32::try_from(try_i64_from_f64(number)?).ok()
}

/// Renders a numeric cell: a plain number, or - when the format says
/// date/datetime/time and the value is a whole number in range - an
/// ISO string; anything else falls back to the number itself.
pub(crate) fn render_numeric(kind: NumericKind, v: f64) -> String {
    let rendered = match kind {
        NumericKind::Float => None,
        NumericKind::Date => try_i32_from_f64(v).and_then(|days| {
            EpochDate::from_days(i64::from(days) - SAS_TO_UNIX_DAYS).map(|d| d.format_ymd())
        }),
        NumericKind::DateTime => try_i64_from_f64(v)
            .and_then(|secs| secs.checked_sub(SAS_TO_UNIX_SECONDS))
            .and_then(|secs| EpochDateTime::from_unix_seconds(secs, 0).map(|dt| dt.format_space())),
        NumericKind::Time => try_i32_from_f64(v).and_then(|secs| {
            u32::try_from(secs)
                .ok()
                .and_then(|s| EpochTime::from_seconds_since_midnight(s, 0))
                .map(|t| t.format_hms())
        }),
    };
    rendered.unwrap_or_else(|| v.to_string())
}
