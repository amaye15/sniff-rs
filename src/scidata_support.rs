
use super::*;

/// Rows per block: big enough to amortize a read, small enough to keep
/// memory flat for a wide table.
const BLOCK_ROWS: usize = 16 * 1024;

/// One table's worth of variables: an explicit table name (MATLAB and
/// HDF5 datasets), the shared dimensions (name and length), and the
/// indexes of the variables in it.
type DimGroup = (Option<String>, Vec<(String, u64)>, Vec<usize>);

/// A block of one variable's elements, in row-major order.
pub(crate) enum Cells {
    I64(Vec<i64>),
    U64(Vec<u64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    /// Strings (a char array's rows, an enum's labels); `None` is missing.
    Text(Vec<Option<String>>),
}

impl Cells {
    pub(crate) fn len(&self) -> usize {
        match self {
            Cells::I64(v) => v.len(),
            Cells::U64(v) => v.len(),
            Cells::F32(v) => v.len(),
            Cells::F64(v) => v.len(),
            Cells::Text(v) => v.len(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Attr {
    Text(String),
    Num(Vec<f64>),
}

pub(crate) type Reader = Box<dyn FnMut(u64, usize) -> Result<Cells>>;

pub(crate) struct Var {
    pub(crate) name: String,
    /// Dimension names and lengths, slowest first.
    pub(crate) dims: Vec<(String, u64)>,
    pub(crate) attrs: Vec<(String, Attr)>,
    /// What the file stores it as (`float32`, `int16`, `char`, ...).
    pub(crate) type_name: &'static str,
    /// Reads `count` elements from element `start`, row-major.
    pub(crate) read: Reader,
    /// An explicit table this variable belongs to (HDF5: a dataset's own
    /// name, shared by the members of a compound type); `None` groups by
    /// dimensions.
    pub(crate) table: Option<String>,
    /// The dimensions have no names of their own (plain HDF5): a table
    /// of one such dimension has no index column.
    pub(crate) anon: bool,
}

impl Var {
    fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }
    fn attr_text(&self, name: &str) -> Option<&str> {
        match self.attr(name) {
            Some(Attr::Text(s)) => Some(s.as_str()),
            _ => None,
        }
    }
    fn attr_num(&self, name: &str) -> Option<f64> {
        match self.attr(name) {
            Some(Attr::Num(v)) => v.first().copied(),
            _ => None,
        }
    }
    fn count(&self) -> Option<u64> {
        self.dims.iter().try_fold(1u64, |a, d| a.checked_mul(d.1))
    }
}

/// How a numeric variable's values are turned into cells.
#[derive(Clone, Default)]
struct Decode {
    /// Raw values that mean "missing".
    fills: Vec<f64>,
    scale: Option<f64>,
    offset: Option<f64>,
    time: Option<TimeAxis>,
}

/// A CF time axis: seconds since an origin.
#[derive(Clone)]
struct TimeAxis {
    /// Seconds per unit.
    unit_secs: f64,
    /// The origin, in seconds since the Unix epoch (or, for a fixed-length
    /// calendar, since year 0 of that calendar).
    origin: f64,
    digits: u32,
    /// Month lengths of a fixed-length calendar (`noleap`, `all_leap`,
    /// `360_day`); `None` is the Gregorian calendar.
    months: Option<[u32; 12]>,
}

const NOLEAP_MONTHS: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
const ALL_LEAP_MONTHS: [u32; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
const DAY360_MONTHS: [u32; 12] = [30; 12];

/// `days since 1970-01-01 00:00:00` and friends (the standard calendars,
/// and the fixed-length ones climate models use).
fn parse_time_units(units: &str, calendar: Option<&str>) -> Option<TimeAxis> {
    let months = match calendar.map(str::to_ascii_lowercase).as_deref() {
        None | Some("standard" | "gregorian" | "proleptic_gregorian") => None,
        Some("noleap" | "365_day") => Some(NOLEAP_MONTHS),
        Some("all_leap" | "366_day") => Some(ALL_LEAP_MONTHS),
        Some("360_day") => Some(DAY360_MONTHS),
        Some(_) => return None,
    };
    let lower = units.trim().to_ascii_lowercase();
    let (unit, origin) = lower.split_once(" since ")?;
    let unit_secs = match unit.trim() {
        "second" | "seconds" | "s" | "sec" | "secs" => 1.0,
        "minute" | "minutes" | "min" | "mins" => 60.0,
        "hour" | "hours" | "h" | "hr" | "hrs" => 3600.0,
        "day" | "days" | "d" => 86400.0,
        _ => return None,
    };
    let origin = origin.trim();
    // YYYY-MM-DD[ T]HH:MM[:SS[.f]][ ]['Z'|'UTC'|+hh[:mm]]
    let (date, rest) = match origin.find([' ', 't']) {
        Some(i) => (&origin[..i], origin[i + 1..].trim()),
        None => (origin, ""),
    };
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next().unwrap_or("1").parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut secs = 0.0f64;
    let mut tz = 0.0f64;
    if !rest.is_empty() {
        let (clock, zone) = match rest.find(['z', '+']) {
            Some(i) => (rest[..i].trim(), rest[i..].trim()),
            None => match rest.rfind('-') {
                Some(i) if i > 0 => (rest[..i].trim(), rest[i..].trim()),
                _ => (rest, ""),
            },
        };
        let mut cp = clock.split(':');
        let hh: f64 = cp.next().unwrap_or("0").parse().ok()?;
        let mm: f64 = cp.next().unwrap_or("0").parse().ok()?;
        let ss: f64 = cp.next().unwrap_or("0").parse().ok()?;
        secs = hh * 3600.0 + mm * 60.0 + ss;
        if !zone.is_empty() && !zone.starts_with('z') && zone != "utc" {
            let sign = if zone.starts_with('-') { -1.0 } else { 1.0 };
            let z = zone.trim_start_matches(['+', '-']);
            let (zh, zm) = match z.split_once(':') {
                Some((h, m)) => (h, m),
                None if z.len() == 4 => (&z[..2], &z[2..]),
                None => (z, "0"),
            };
            tz = sign * (zh.parse::<f64>().ok()? * 3600.0 + zm.parse::<f64>().ok()? * 60.0);
        }
    }
    let days = match months {
        None => days_from_civil(y, m, d),
        Some(ml) => {
            let year_len: u32 = ml.iter().sum();
            if d > ml[m as usize - 1] {
                return None;
            }
            let before: u32 = ml[..m as usize - 1].iter().sum();
            y * i64::from(year_len) + i64::from(before) + i64::from(d) - 1
        }
    };
    Some(TimeAxis {
        unit_secs,
        origin: days as f64 * 86400.0 + secs - tz,
        digits: 0,
        months,
    })
}

fn round_sig(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    format!("{x:.13e}").parse().unwrap_or(x)
}

/// A double exactly as stored (the shortest text that reads back the
/// same).
fn push_f64(out: &mut String, x: f64) {
    use std::fmt::Write;
    if x == 0.0 || (1e-5..1e15).contains(&x.abs()) {
        let _ = write!(out, "{x}");
    } else {
        let _ = write!(out, "{x:e}");
    }
}

/// A computed double with the arithmetic noise rounded off (14
/// significant digits): an unpacked value is `raw * scale + offset`, whose
/// last digits are floating-point residue.
fn push_f64_rounded(out: &mut String, x: f64) {
    push_f64(out, round_sig(x));
}

fn push_f32(out: &mut String, x: f32) {
    use std::fmt::Write;
    if x == 0.0 || (1e-5..1e15).contains(&x.abs()) {
        let _ = write!(out, "{x}");
    } else {
        let _ = write!(out, "{x:e}");
    }
}

fn time_text(t: &TimeAxis, value: f64, out: &mut String) -> bool {
    use std::fmt::Write;
    let secs = t.origin + value * t.unit_secs;
    if !secs.is_finite() {
        return false;
    }
    let mut whole = secs.floor();
    let mut micros = ((secs - whole) * 1e6).round() as i64;
    if micros >= 1_000_000 {
        whole += 1.0;
        micros -= 1_000_000;
    }
    if let Some(ml) = t.months {
        // A fixed-length calendar: count whole days and name them by
        // walking the month lengths.
        let whole = whole as i64;
        let year_len = i64::from(ml.iter().sum::<u32>());
        let (day, sod) = (whole.div_euclid(86_400), whole.rem_euclid(86_400) as u32);
        let (year, mut doy) = (day.div_euclid(year_len), day.rem_euclid(year_len) as u32);
        if !(1..=9999).contains(&year) {
            return false;
        }
        let mut month = 0usize;
        while doy >= ml[month] {
            doy -= ml[month];
            month += 1;
        }
        let Some(time) = EpochTime::from_seconds_since_midnight(sod, (micros * 1000) as u32) else {
            return false;
        };
        let clock = if t.digits == 0 {
            time.format_hms()
        } else {
            time.format_hms_frac(t.digits)
        };
        let _ = write!(out, "{year:04}-{:02}-{:02} {clock}", month + 1, doy + 1);
        return true;
    }
    match EpochDateTime::from_unix_seconds(whole as i64, (micros * 1000) as u32) {
        Some(dt) => {
            if t.digits == 0 {
                out.push_str(&dt.format_space());
            } else {
                let _ = write!(
                    out,
                    "{} {}",
                    dt.date.format_ymd(),
                    dt.time.format_hms_frac(t.digits)
                );
            }
            true
        }
        None => false,
    }
}

impl Decode {
    fn is_fill(&self, x: f64) -> bool {
        x.is_nan()
            || self
                .fills
                .iter()
                .any(|&f| f == x || (f.is_nan() && x.is_nan()))
    }

    /// One block of cells as text; `None` is missing.
    fn block(&self, cells: &Cells) -> Vec<Option<String>> {
        use std::fmt::Write;
        let mut out: Vec<Option<String>> = Vec::with_capacity(cells.len());
        let plain_float = self.scale.is_none() && self.offset.is_none() && self.time.is_none();
        let mut s = String::new();
        let emit = |out: &mut Vec<Option<String>>, ok: bool, s: &mut String| {
            out.push(ok.then(|| std::mem::take(s)));
            s.clear();
        };
        match cells {
            Cells::Text(v) => return v.clone(),
            Cells::I64(v) => {
                for &x in v {
                    s.clear();
                    let f = x as f64;
                    let ok = if self.fills.contains(&f) {
                        false
                    } else if plain_float {
                        let _ = write!(s, "{x}");
                        true
                    } else {
                        self.scaled(f, &mut s)
                    };
                    emit(&mut out, ok, &mut s);
                }
            }
            Cells::U64(v) => {
                for &x in v {
                    s.clear();
                    let f = x as f64;
                    let ok = if self.fills.contains(&f) {
                        false
                    } else if plain_float {
                        let _ = write!(s, "{x}");
                        true
                    } else {
                        self.scaled(f, &mut s)
                    };
                    emit(&mut out, ok, &mut s);
                }
            }
            Cells::F32(v) => {
                for &x in v {
                    s.clear();
                    let f = f64::from(x);
                    let ok = if self.is_fill(f) {
                        false
                    } else if plain_float {
                        push_f32(&mut s, x);
                        true
                    } else {
                        self.scaled(f, &mut s)
                    };
                    emit(&mut out, ok, &mut s);
                }
            }
            Cells::F64(v) => {
                for &x in v {
                    s.clear();
                    let ok = if self.is_fill(x) {
                        false
                    } else if plain_float {
                        push_f64(&mut s, x);
                        true
                    } else {
                        self.scaled(x, &mut s)
                    };
                    emit(&mut out, ok, &mut s);
                }
            }
        }
        out
    }

    fn scaled(&self, raw: f64, out: &mut String) -> bool {
        let value = raw * self.scale.unwrap_or(1.0) + self.offset.unwrap_or(0.0);
        match &self.time {
            Some(t) => time_text(t, value, out),
            None => {
                push_f64_rounded(out, value);
                true
            }
        }
    }
}

/// Builds the decoding rules a variable's attributes declare.
fn decode_for(var: &Var) -> (Decode, Vec<String>) {
    let mut d = Decode::default();
    let mut notes = Vec::new();
    for name in ["_FillValue", "missing_value"] {
        if let Some(Attr::Num(v)) = var.attr(name) {
            d.fills.extend(v.iter().copied());
            if let Some(first) = v.first() {
                notes.push(format!("{name} {first} reads as missing"));
            }
        }
    }
    d.scale = var.attr_num("scale_factor");
    d.offset = var.attr_num("add_offset");
    if d.scale.is_some() || d.offset.is_some() {
        notes.push(format!(
            "packed values unpacked with scale_factor {} and add_offset {}",
            d.scale.unwrap_or(1.0),
            d.offset.unwrap_or(0.0)
        ));
    }
    if let Some(units) = var.attr_text("units")
        && let Some(t) = parse_time_units(units, var.attr_text("calendar"))
    {
        notes.push(match var.attr_text("calendar") {
            Some(cal) if t.months.is_some() => {
                format!("decoded from CF time units {units:?} in the {cal} calendar")
            }
            _ => format!("decoded from CF time units {units:?} (UTC)"),
        });
        d.time = Some(t);
    } else if var
        .attr_text("units")
        .is_some_and(|u| u.contains(" since "))
        && let Some(cal) = var.attr_text("calendar")
    {
        notes.push(format!(
                "CF time with calendar {cal:?} isn't decoded (the standard, noleap, all_leap and 360_day calendars are)"
            ));
    }
    (d, notes)
}

/// The label for a variable: its own words.
fn description_of(var: &Var) -> (String, Vec<String>) {
    let mut notes = Vec::new();
    let long = ["long_name", "title", "description"]
        .into_iter()
        .find_map(|k| var.attr_text(k).filter(|s| !s.trim().is_empty()));
    let std_name = var.attr_text("standard_name");
    let description = match (long, std_name) {
        (Some(l), s) => {
            if let Some(s) = s {
                notes.push(format!("standard_name: {s}"));
            }
            l.trim().to_string()
        }
        (None, Some(s)) => s.to_string(),
        _ => String::new(),
    };
    if let Some(u) = var.attr_text("units").filter(|u| !u.trim().is_empty()) {
        notes.push(format!("units: {u}"));
    }
    (description, notes)
}

fn value_labels_of(var: &Var) -> Vec<(String, String)> {
    let (Some(Attr::Num(values)), Some(meanings)) =
        (var.attr("flag_values"), var.attr_text("flag_meanings"))
    else {
        return Vec::new();
    };
    values
        .iter()
        .zip(meanings.split_whitespace())
        .map(|(v, m)| {
            let mut s = String::new();
            push_f64(&mut s, *v);
            (s, m.replace('_', " "))
        })
        .collect()
}

/// One column of a table: a dimension's coordinate or a variable.
struct Column {
    name: String,
    description: String,
    notes: Vec<String>,
    value_labels: Vec<(String, String)>,
    current_type: &'static str,
    source: Source,
}

enum Source {
    /// Dimension `k` of the table; `labels` are its coordinates as text
    /// (empty: the index itself).
    Dim {
        k: usize,
        labels: Vec<Option<String>>,
    },
    /// A variable, by index.
    Var { index: usize, decode: Decode },
}

pub(crate) struct Table {
    pub(crate) name: String,
    dims: Vec<u64>,
    columns: Vec<Column>,
    nrows: u64,
}

/// Groups variables into tables and resolves their columns. Reads each
/// coordinate variable once (they're small), nothing else.
pub(crate) fn plan(vars: &mut [Var], stem: &str) -> Result<Vec<Table>> {
    // Coordinate variables: one dimension, named for it.
    let coord_of = |vars: &[Var], dim: &str| -> Option<usize> {
        vars.iter()
            .position(|v| v.name == dim && v.dims.len() == 1 && v.dims[0].0 == dim)
    };
    // Group by dimension signature, in file order.
    let mut groups: Vec<DimGroup> = Vec::new();
    for (i, v) in vars.iter().enumerate() {
        let is_coord = !v.anon && v.table.is_none() && v.dims.len() == 1 && v.dims[0].0 == v.name;
        if is_coord {
            continue;
        }
        match groups
            .iter_mut()
            .find(|(t, d, _)| *t == v.table && (v.table.is_some() || *d == v.dims))
        {
            Some((_, _, members)) => members.push(i),
            None => groups.push((v.table.clone(), v.dims.clone(), vec![i])),
        }
    }
    // A coordinate variable no data variable uses is data itself.
    for (i, v) in vars.iter().enumerate() {
        if !v.anon && v.table.is_none() && v.dims.len() == 1 && v.dims[0].0 == v.name {
            let used = groups
                .iter()
                .any(|(_, d, _)| d.iter().any(|(n, _)| *n == v.name));
            if !used {
                groups.push((None, v.dims.clone(), vec![i]));
            }
        }
    }
    let mut tables = Vec::new();
    for (explicit, dims, members) in &groups {
        // A coordinate-only group is the coordinate variable itself, so
        // its dimension column would repeat it.
        let coord_only = members.len() == 1
            && !vars[members[0]].anon
            && vars[members[0]].table.is_none()
            && vars[members[0]].dims.len() == 1
            && vars[members[0]].dims[0].0 == vars[members[0]].name;
        // Anonymous dimensions get an index column only when there are
        // several (an array of three axes); a lone one is just the rows.
        let anon_group = members.iter().all(|&m| vars[m].anon);
        let skip_dim_cols = coord_only || (anon_group && dims.len() < 2);
        let mut columns: Vec<Column> = Vec::new();
        if !skip_dim_cols {
            for (k, (dname, len)) in dims.iter().enumerate() {
                let found = if anon_group {
                    None
                } else {
                    coord_of(vars, dname)
                };
                let (labels, description, notes, ty) = match found {
                    Some(ci) => {
                        let (decode, mut notes) = decode_for(&vars[ci]);
                        let n = vars[ci].count().unwrap_or(0);
                        if n != *len {
                            (Vec::new(), String::new(), Vec::new(), "index")
                        } else {
                            // Prepass for the time axis's fraction width.
                            let mut decode = decode;
                            let cells = (vars[ci].read)(0, n as usize)
                                .with_context(|| format!("failed reading coordinate {dname:?}"))?;
                            fix_time_digits(&mut decode, &cells);
                            let (desc, more) = description_of(&vars[ci]);
                            notes.extend(more);
                            (decode.block(&cells), desc, notes, vars[ci].type_name)
                        }
                    }
                    None => (Vec::new(), String::new(), Vec::new(), "index"),
                };
                columns.push(Column {
                    name: dname.clone(),
                    description,
                    notes,
                    value_labels: Vec::new(),
                    current_type: ty,
                    source: Source::Dim { k, labels },
                });
            }
        }
        for &i in members {
            let v = &vars[i];
            let (mut decode, mut notes) = decode_for(v);
            let (description, more) = description_of(v);
            notes.extend(more);
            // The fraction width of a time axis is decided from the data
            // (first block), so a column has one date format throughout.
            if decode.time.is_some() {
                let n = v.count().unwrap_or(0).min(4096) as usize;
                let cells = (vars[i].read)(0, n)?;
                fix_time_digits(&mut decode, &cells);
            }
            let v = &vars[i];
            columns.push(Column {
                name: v.name.clone(),
                description,
                notes,
                value_labels: value_labels_of(v),
                current_type: v.type_name,
                source: Source::Var { index: i, decode },
            });
        }
        let lens: Vec<u64> = dims.iter().map(|d| d.1).collect();
        let nrows = lens
            .iter()
            .try_fold(1u64, |a, &l| a.checked_mul(l))
            .unwrap_or(0);
        let name = if let Some(t) = explicit {
            t.clone()
        } else if dims.is_empty() {
            "scalars".to_string()
        } else {
            dims.iter()
                .map(|d| d.0.as_str())
                .collect::<Vec<_>>()
                .join("_")
        };
        tables.push(Table {
            name,
            dims: lens,
            columns,
            nrows,
        });
    }
    if tables.len() == 1 {
        tables[0].name = stem.to_string();
    }
    Ok(tables)
}

/// Chooses a time column's fraction digits: none when every value in the
/// block lands on a whole second.
fn fix_time_digits(decode: &mut Decode, cells: &Cells) {
    let Some(t) = decode.time.as_mut() else {
        return;
    };
    let scale = decode.scale;
    let offset = decode.offset;
    let check = |x: f64| -> bool {
        let secs = t.origin + (x * scale.unwrap_or(1.0) + offset.unwrap_or(0.0)) * t.unit_secs;
        secs.is_finite() && ((secs - secs.floor()) * 1e6).round() % 1e6 != 0.0
    };
    let fractional = match cells {
        Cells::I64(v) => v.iter().any(|&x| check(x as f64)),
        Cells::U64(v) => v.iter().any(|&x| check(x as f64)),
        Cells::F32(v) => v.iter().any(|&x| check(f64::from(x))),
        Cells::F64(v) => v.iter().any(|&x| check(x)),
        Cells::Text(_) => false,
    };
    t.digits = if fractional { 6 } else { 0 };
}

impl Table {
    /// Calls `each` with consecutive blocks of rows (each row a `Vec`
    /// of cells), until `limit` rows or `each` returns `false`.
    pub(crate) fn for_each_block(
        &self,
        vars: &mut [Var],
        limit: Option<u64>,
        mut each: impl FnMut(Vec<Vec<Option<String>>>) -> Result<bool>,
    ) -> Result<()> {
        let total = limit.map_or(self.nrows, |l| l.min(self.nrows));
        // Row strides of each dimension (row-major).
        let mut strides = vec![1u64; self.dims.len()];
        for k in (0..self.dims.len().saturating_sub(1)).rev() {
            strides[k] = strides[k + 1] * self.dims[k + 1];
        }
        let mut start = 0u64;
        while start < total {
            let n = ((total - start) as usize).min(BLOCK_ROWS);
            // Each variable's block, decoded.
            let mut var_cols: Vec<Option<Vec<Option<String>>>> = Vec::new();
            for col in &self.columns {
                var_cols.push(match &col.source {
                    Source::Dim { .. } => None,
                    Source::Var { index, decode } => {
                        let cells = (vars[*index].read)(start, n).with_context(|| {
                            format!("failed reading variable {:?}", vars[*index].name)
                        })?;
                        Some(decode.block(&cells))
                    }
                });
            }
            let mut rows: Vec<Vec<Option<String>>> = Vec::with_capacity(n);
            for r in 0..n {
                let row_index = start + r as u64;
                let mut row = Vec::with_capacity(self.columns.len());
                for (c, col) in self.columns.iter().enumerate() {
                    row.push(match &col.source {
                        Source::Dim { k, labels } => {
                            let idx = (row_index / strides[*k]) % self.dims[*k].max(1);
                            if labels.is_empty() {
                                Some(idx.to_string())
                            } else {
                                labels.get(idx as usize).cloned().flatten()
                            }
                        }
                        Source::Var { .. } => var_cols[c]
                            .as_mut()
                            .and_then(|v| v.get_mut(r).and_then(Option::take)),
                    });
                }
                rows.push(row);
            }
            if !each(rows)? {
                break;
            }
            start += n as u64;
        }
        Ok(())
    }

    pub(crate) fn profile(
        &self,
        vars: &mut [Var],
        nrows: Option<usize>,
        n_samples: usize,
    ) -> Result<Vec<ColumnProfile>> {
        let mut states: Vec<ColumnAccumulatorState> = (0..self.columns.len())
            .map(|_| ColumnAccumulatorState::new())
            .collect();
        let mut total = 0usize;
        self.for_each_block(vars, nrows.map(|n| n as u64), |rows| {
            for row in rows {
                for (i, cell) in row.into_iter().enumerate() {
                    if let Some(s) = cell {
                        states[i].push(s, n_samples);
                    }
                }
                total += 1;
            }
            Ok(true)
        })?;
        Ok(self
            .columns
            .iter()
            .zip(states)
            .map(|(col, state)| {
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
            .collect())
    }

    pub(crate) fn emit(
        &self,
        vars: &mut [Var],
        nrows: Option<usize>,
        sink: &mut InlineRowSink<'_>,
    ) -> Result<()> {
        self.for_each_block(vars, nrows.map(|n| n as u64), |rows| {
            for row in rows {
                if sink.done {
                    return Ok(false);
                }
                sink.accept(row)?;
            }
            Ok(!sink.done)
        })
    }
}
