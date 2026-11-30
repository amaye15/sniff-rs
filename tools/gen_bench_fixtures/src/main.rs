//! Regenerates `benches/fixtures/comparison_data.*` for `benches/format_comparison.rs`.
//!
//! It writes the same 10,000 rows to five formats (CSV, JSON, Parquet,
//! SQLite, Excel), so the benchmark compares formats on equal data. This
//! tool replaces `benches/fixtures/generate.py`, which used pandas.
//!
//! The rows are the ones that script made. NumPy's legacy `RandomState`
//! seeded with 42 supplies the random columns, and this file reproduces it
//! (see `RandomState`). The committed CSV and JSON files are byte-for-byte
//! what this tool writes, and a unit test checks that.
//!
//!   gen_bench_fixtures [OUT_DIR]      (default: benches/fixtures)

use std::fmt::Write as _;
use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;

use arrow::array::{ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
use arrow::datatypes::{DataType, Field, Schema};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use rand_mt::Mt;

const ROWS: usize = 10_000;
const SEED: u32 = 42;
const COLUMNS: [&str; 7] = [
    "id",
    "name",
    "signup_date",
    "amount",
    "active",
    "user_uuid",
    "score",
];

/// NumPy's legacy `numpy.random.RandomState`: MT19937 seeded with
/// `init_genrand(seed)`. Only the three calls that `generate.py` made.
struct RandomState(Mt);

impl RandomState {
    fn new(seed: u32) -> Self {
        RandomState(Mt::new(seed))
    }

    /// `random_sample()`: a double in [0, 1) from two 32-bit draws.
    fn random_sample(&mut self) -> f64 {
        let a = u64::from(self.0.next_u32() >> 5);
        let b = u64::from(self.0.next_u32() >> 6);
        (a as f64 * 67_108_864.0 + b as f64) / 9_007_199_254_740_992.0
    }

    /// `uniform(low, high)`: `low + (high - low) * random_sample()`.
    fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.random_sample()
    }

    /// `randint(low, high)` for an int64 array: a masked draw that rejects
    /// values above the range (NumPy's `use_masked` path for legacy
    /// `RandomState`).
    fn randint(&mut self, low: i64, high: i64) -> i64 {
        let range = (high - low - 1) as u32;
        let mask = u32::MAX >> range.leading_zeros();
        loop {
            let value = self.0.next_u32() & mask;
            if value <= range {
                return low + i64::from(value);
            }
        }
    }
}

struct Row {
    id: i64,
    name: String,
    signup_date: String,
    amount: f64,
    active: bool,
    user_uuid: String,
    score: i64,
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `pd.date_range("2020-01-01", periods=n, freq="h")[i].strftime("%Y-%m-%d")`.
fn signup_date(hour: usize) -> String {
    const EPOCH_2020_01_01: i64 = 18_262;
    let (y, m, d) = civil_from_days(EPOCH_2020_01_01 + (hour / 24) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `str(uuid.UUID(int=i))`.
fn uuid_of(i: u64) -> String {
    let hex = format!("{i:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// The rows, drawing from the generator in the order `generate.py` did:
/// all the amounts, then all the flags, then all the scores.
fn make_rows(n: usize) -> Vec<Row> {
    let mut rng = RandomState::new(SEED);
    let amounts: Vec<f64> = (0..n)
        .map(|_| (rng.uniform(0.0, 10_000.0) * 100.0).round_ties_even() / 100.0)
        .collect();
    let active: Vec<bool> = (0..n).map(|_| rng.randint(0, 2) == 0).collect();
    let scores: Vec<i64> = (0..n).map(|_| rng.randint(0, 100)).collect();
    (0..n)
        .map(|i| Row {
            id: i as i64,
            name: format!("user_{i}"),
            signup_date: signup_date(i),
            amount: amounts[i],
            active: active[i],
            user_uuid: uuid_of(i as u64),
            score: scores[i],
        })
        .collect()
}

/// `df.to_csv(index=False)`: floats as Python `repr`, booleans as
/// `True`/`False`. Rust's `{:?}` for `f64` is the same shortest round-trip
/// text for these values.
fn csv_text(rows: &[Row]) -> String {
    let mut out = COLUMNS.join(",");
    out.push('\n');
    for r in rows {
        let flag = if r.active { "True" } else { "False" };
        let _ = writeln!(
            out,
            "{},{},{},{:?},{},{},{}",
            r.id, r.name, r.signup_date, r.amount, flag, r.user_uuid, r.score
        );
    }
    out
}

/// `df.to_json(orient="records")`: compact, no trailing newline.
fn json_text(rows: &[Row]) -> String {
    let mut out = String::from("[");
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"id\":{},\"name\":\"{}\",\"signup_date\":\"{}\",\"amount\":{:?},\"active\":{},\"user_uuid\":\"{}\",\"score\":{}}}",
            r.id, r.name, r.signup_date, r.amount, r.active, r.user_uuid, r.score
        );
    }
    out.push(']');
    out
}

fn write_parquet(rows: &[Row], path: &Path) -> Result<(), String> {
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, true),
        Field::new("name", DataType::Utf8, true),
        Field::new("signup_date", DataType::Utf8, true),
        Field::new("amount", DataType::Float64, true),
        Field::new("active", DataType::Boolean, true),
        Field::new("user_uuid", DataType::Utf8, true),
        Field::new("score", DataType::Int64, true),
    ]));
    let columns: Vec<ArrayRef> = vec![
        Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.id))),
        Arc::new(StringArray::from_iter_values(
            rows.iter().map(|r| r.name.as_str()),
        )),
        Arc::new(StringArray::from_iter_values(
            rows.iter().map(|r| r.signup_date.as_str()),
        )),
        Arc::new(Float64Array::from_iter_values(
            rows.iter().map(|r| r.amount),
        )),
        Arc::new(BooleanArray::from(
            rows.iter().map(|r| r.active).collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from_iter_values(
            rows.iter().map(|r| r.user_uuid.as_str()),
        )),
        Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.score))),
    ];
    let batch = RecordBatch::try_new(schema.clone(), columns).map_err(|e| e.to_string())?;
    // pyarrow's defaults: Snappy, dictionary encoding, one row group.
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut writer = ArrowWriter::try_new(file, schema, Some(props)).map_err(|e| e.to_string())?;
    writer.write(&batch).map_err(|e| e.to_string())?;
    writer.close().map_err(|e| e.to_string())?;
    Ok(())
}

/// The table `pandas.DataFrame.to_sql("data", ...)` makes: one `data`
/// table, INTEGER for ints and bools, REAL for floats, TEXT for strings.
fn write_sqlite(rows: &[Row], path: &Path) -> Result<(), String> {
    let _ = fs::remove_file(path);
    let mut con = rusqlite::Connection::open(path).map_err(|e| e.to_string())?;
    con.execute_batch(
        "CREATE TABLE IF NOT EXISTS \"data\" (\n\"id\" INTEGER,\n  \"name\" TEXT,\n  \"signup_date\" TEXT,\n  \"amount\" REAL,\n  \"active\" INTEGER,\n  \"user_uuid\" TEXT,\n  \"score\" INTEGER\n);",
    )
    .map_err(|e| e.to_string())?;
    let tx = con.transaction().map_err(|e| e.to_string())?;
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO \"data\" (\"id\", \"name\", \"signup_date\", \"amount\", \"active\", \"user_uuid\", \"score\") VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .map_err(|e| e.to_string())?;
        for r in rows {
            insert
                .execute(rusqlite::params![
                    r.id,
                    r.name,
                    r.signup_date,
                    r.amount,
                    i64::from(r.active),
                    r.user_uuid,
                    r.score
                ])
                .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    con.close().map_err(|(_, e)| e.to_string())
}

fn write_xlsx(rows: &[Row], path: &Path) -> Result<(), String> {
    let e = |e: rust_xlsxwriter::XlsxError| e.to_string();
    let mut workbook = rust_xlsxwriter::Workbook::new();
    let sheet = workbook.add_worksheet();
    for (c, name) in COLUMNS.iter().enumerate() {
        sheet.write_string(0, c as u16, *name).map_err(e)?;
    }
    for (i, r) in rows.iter().enumerate() {
        let row = i as u32 + 1;
        sheet.write_number(row, 0, r.id as f64).map_err(e)?;
        sheet.write_string(row, 1, &r.name).map_err(e)?;
        sheet.write_string(row, 2, &r.signup_date).map_err(e)?;
        sheet.write_number(row, 3, r.amount).map_err(e)?;
        sheet.write_boolean(row, 4, r.active).map_err(e)?;
        sheet.write_string(row, 5, &r.user_uuid).map_err(e)?;
        sheet.write_number(row, 6, r.score as f64).map_err(e)?;
    }
    workbook.save(path).map_err(e)
}

fn run(out_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    let rows = make_rows(ROWS);
    let put = |name: &str, text: String| {
        let path = out_dir.join(name);
        fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    };
    put("comparison_data.csv", csv_text(&rows))?;
    put("comparison_data.json", json_text(&rows))?;
    write_parquet(&rows, &out_dir.join("comparison_data.parquet"))?;
    write_sqlite(&rows, &out_dir.join("comparison_data.sqlite"))?;
    write_xlsx(&rows, &out_dir.join("comparison_data.xlsx"))?;
    println!("wrote comparison_data.{{csv,json,parquet,sqlite,xlsx}}");
    Ok(())
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out_dir = match args.as_slice() {
        [] => "benches/fixtures",
        [dir] => dir.as_str(),
        _ => {
            eprintln!("usage: gen_bench_fixtures [OUT_DIR]");
            return std::process::ExitCode::from(2);
        }
    };
    match run(Path::new(out_dir)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gen_bench_fixtures: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Known values of `numpy.random.seed(42)` followed by `rand()`.
    #[test]
    fn random_sample_matches_numpy_seed_42() {
        let mut rng = RandomState::new(42);
        let got: Vec<f64> = (0..5).map(|_| rng.random_sample()).collect();
        assert_eq!(
            got,
            [
                0.3745401188473625,
                0.9507143064099162,
                0.7319939418114051,
                0.5986584841970366,
                0.15601864044243652
            ]
        );
    }

    /// Known values of `numpy.random.seed(42)` then `randint(0, 100, 10)`.
    #[test]
    fn randint_matches_numpy_seed_42() {
        let mut rng = RandomState::new(42);
        let got: Vec<i64> = (0..10).map(|_| rng.randint(0, 100)).collect();
        assert_eq!(got, [51, 92, 14, 71, 60, 20, 82, 86, 74, 74]);
    }

    #[test]
    fn dates_and_uuids_follow_the_pandas_and_python_text() {
        assert_eq!(signup_date(0), "2020-01-01");
        assert_eq!(signup_date(23), "2020-01-01");
        assert_eq!(signup_date(24), "2020-01-02");
        assert_eq!(signup_date(59 * 24), "2020-02-29");
        assert_eq!(signup_date(60 * 24), "2020-03-01");
        assert_eq!(signup_date(9_999), "2021-02-20");
        assert_eq!(uuid_of(0), "00000000-0000-0000-0000-000000000000");
        assert_eq!(uuid_of(9_999), "00000000-0000-0000-0000-00000000270f");
    }

    /// The committed files are what pandas wrote. This tool must write the
    /// same bytes, so a change to the data shows up here.
    #[test]
    fn csv_and_json_match_the_committed_fixtures() {
        let rows = make_rows(ROWS);
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benches/fixtures");
        let csv = fs::read_to_string(dir.join("comparison_data.csv")).unwrap();
        assert!(
            csv_text(&rows) == csv,
            "CSV differs from the committed file"
        );
        let json = fs::read_to_string(dir.join("comparison_data.json")).unwrap();
        assert!(
            json_text(&rows) == json,
            "JSON differs from the committed file"
        );
    }
}
