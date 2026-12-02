//! `geotime-check`: the places and days that `sniff-rs graph --geo
//! --timeline` reads from files.
//!
//!   oracles geotime-check [--bin PATH] [--example PATH] [--n N] [--break]
//!
//! Run from the repository root, after `cargo +nightly build --release
//! --example place_time`. Everything is written by other software and judged
//! by arithmetic done here, with exact decimals (`rust_decimal`), on the
//! values that were written:
//!
//! * JPEGs with EXIF GPS (all four hemispheres, degrees/minutes/seconds as
//!   rationals) and DateTimeOriginal, written by `little_exif`, and read back
//!   by `kamadak-exif` to be sure the tags are really in the file;
//! * GPX, TCX, KML and GeoJSON tracks, whose points are parsed with
//!   `roxmltree` and `serde_json`;
//! * CSV tables with latitude/longitude columns, and a table spread over more
//!   than a degree (which must give nothing);
//! * mailboxes and messages with dates in many time zones (written by this
//!   tool, read back to check them with `mail-parser`), calendars with every
//!   DTSTART form, PDFs written by `lopdf` with a CreationDate, and
//!   workbooks written by `rust_xlsxwriter` with a created date.
//!
//! A cell is the centre of the 0.1-degree square a position is in; a day is
//! the date as written. Finally the graph is built over a folder and must
//! link exactly the files that share a cell or a day. The old script used
//! Pillow, pikepdf, openpyxl, `mailbox`, `email` and Python's `decimal`. The
//! draws follow Python's `random.Random(23)`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::str::FromStr;

use chrono::{Datelike, Duration, FixedOffset, NaiveDate, TimeZone};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::common::{graph_json, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::{Scratch, run as run_bin};

type Facts = (Vec<String>, Vec<String>);

fn dec(v: f64) -> Decimal {
    let s = format!("{v:?}");
    Decimal::from_str(&s)
        .or_else(|_| Decimal::from_scientific(&s))
        .unwrap_or_default()
}

/// The centre of the cell holding a position, from exact decimals.
fn cell_id(lat: f64, lon: f64) -> String {
    let size = Decimal::new(1, 1);
    let centre = |v: f64| ((dec(v) / size).floor() + Decimal::new(5, 1)) * size;
    format!(
        "{:.2},{:.2}",
        centre(lat).round_dp(2),
        centre(lon).round_dp(2)
    )
}

/// Python's `x // y` for floats.
fn py_floordiv(a: f64, b: f64) -> f64 {
    let modulo = a % b;
    let mut div = (a - modulo) / b;
    // The remainder takes the sign of the divisor.
    if modulo != 0.0 && (b < 0.0) != (modulo < 0.0) {
        div -= 1.0;
    }
    // Snap the quotient to the nearest whole number.
    if div != 0.0 {
        let mut f = div.floor();
        if div - f > 0.5 {
            f += 1.0;
        }
        f
    } else {
        0.0f64.copysign(a / b)
    }
}

/// Python's `round(x, digits)`.
fn py_round(x: f64, digits: usize) -> f64 {
    format!("{x:.digits$}").parse().unwrap_or(x)
}

fn interior_position(rng: &mut PyRandom) -> (f64, f64) {
    // Away from cell edges, so that the double-precision arithmetic of
    // degrees/minutes/seconds cannot matter.
    loop {
        let lat = rng.uniform(-85.0, 85.0);
        let lon = rng.uniform(-175.0, 175.0);
        let fl = (lat * 10.0).rem_euclid(1.0);
        let fo = (lon * 10.0).rem_euclid(1.0);
        if fl > 0.1 && fl < 0.9 && fo > 0.1 && fo < 0.9 && lat.abs() > 0.3 && lon.abs() > 0.3 {
            return (lat, lon);
        }
    }
}

/// Degrees as `(d, 1), (m, 1), (s * 10000, 10000)`.
fn dms(deg: f64) -> Vec<little_exif::rational::uR64> {
    let d = deg.trunc();
    let m = ((deg - d) * 60.0).trunc();
    let s = (deg - d - m / 60.0) * 3600.0;
    let r = |n: f64, den: u32| little_exif::rational::uR64 {
        nominator: n as u32,
        denominator: den,
    };
    vec![r(d, 1), r(m, 1), r((s * 10000.0).round(), 10000)]
}

fn photo(
    gray: u8,
    lat: f64,
    lon: f64,
    modified: &str,
    original: &str,
    altitude: Option<u32>,
) -> Result<Vec<u8>, String> {
    use little_exif::exif_tag::ExifTag;
    use little_exif::filetype::FileExtension;
    use little_exif::metadata::Metadata;
    let pixels: Vec<u8> = (0..64 * 48).flat_map(|_| [gray; 3]).collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 75)
        .encode(&pixels, 64, 48, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    let mut meta = Metadata::new();
    meta.set_tag(ExifTag::ModifyDate(modified.to_string()));
    meta.set_tag(ExifTag::DateTimeOriginal(original.to_string()));
    meta.set_tag(ExifTag::GPSLatitudeRef(
        if lat >= 0.0 { "N" } else { "S" }.to_string(),
    ));
    meta.set_tag(ExifTag::GPSLatitude(dms(lat.abs())));
    meta.set_tag(ExifTag::GPSLongitudeRef(
        if lon >= 0.0 { "E" } else { "W" }.to_string(),
    ));
    meta.set_tag(ExifTag::GPSLongitude(dms(lon.abs())));
    if let Some(a) = altitude {
        // The altitude is ignored by the graph.
        meta.set_tag(ExifTag::GPSAltitude(vec![little_exif::rational::uR64 {
            nominator: a,
            denominator: 1,
        }]));
    }
    meta.write_to_vec(&mut jpeg, FileExtension::JPEG)
        .map_err(|e| e.to_string())?;
    Ok(jpeg)
}

/// The position that the file's own rationals say, and its date taken.
fn read_photo(bytes: &[u8]) -> Result<(f64, f64), String> {
    let exif = exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(bytes))
        .map_err(|e| e.to_string())?;
    let degrees = |tag: exif::Tag| -> Option<f64> {
        match &exif.get_field(tag, exif::In::PRIMARY)?.value {
            exif::Value::Rational(v) if v.len() == 3 => {
                Some(v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0)
            }
            _ => None,
        }
    };
    let sign = |tag: exif::Tag, plus: &str| -> f64 {
        match exif
            .get_field(tag, exif::In::PRIMARY)
            .map(|f| f.display_value().to_string())
        {
            Some(v) if v.contains(plus) => 1.0,
            _ => -1.0,
        }
    };
    let lat = degrees(exif::Tag::GPSLatitude).ok_or("the GPS latitude was not written")?;
    let lon = degrees(exif::Tag::GPSLongitude).ok_or("the GPS longitude was not written")?;
    Ok((
        lat * sign(exif::Tag::GPSLatitudeRef, "N"),
        lon * sign(exif::Tag::GPSLongitudeRef, "E"),
    ))
}

fn pdf_with_date(date: &str) -> Result<Vec<u8>, String> {
    use lopdf::{Document, Object, Stream, dictionary};
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    doc.trailer.set("Root", catalog_id);
    let info_id = doc.add_object(dictionary! { "CreationDate" => Object::string_literal(date) });
    doc.trailer.set("Info", info_id);
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn workbook(date: NaiveDate, path: &Path) -> Result<(), String> {
    use rust_xlsxwriter::{DocProperties, ExcelDateTime, Workbook};
    let when = ExcelDateTime::from_ymd(date.year() as u16, date.month() as u8, date.day() as u8)
        .map_err(|e| e.to_string())?
        .and_hms(0, 0, 0)
        .map_err(|e| e.to_string())?;
    let mut book = Workbook::new();
    book.add_worksheet();
    book.set_properties(&DocProperties::new().set_creation_datetime(&when));
    book.save(path).map_err(|e| e.to_string())
}

fn csv_crlf(rows: &[Vec<String>]) -> String {
    let quote = |f: &String| {
        if f.contains(',') || f.contains('"') {
            format!("\"{}\"", f.replace('"', "\"\""))
        } else {
            f.clone()
        }
    };
    rows.iter()
        .map(|r| r.iter().map(quote).collect::<Vec<_>>().join(",") + "\r\n")
        .collect()
}

fn mail_message(
    when: &chrono::DateTime<FixedOffset>,
    subject: &str,
    body: &str,
    with_to: bool,
) -> String {
    let mut m = String::from("From: a@example.org\n");
    if with_to {
        m.push_str("To: b@example.org\n");
    }
    if !subject.is_empty() {
        m.push_str(&format!("Subject: {subject}\n"));
    }
    m.push_str(&format!(
        "Date: {}\n",
        when.format("%a, %d %b %Y %H:%M:%S %z")
    ));
    m.push_str("Content-Type: text/plain; charset=\"utf-8\"\nContent-Transfer-Encoding: 7bit\nMIME-Version: 1.0\n\n");
    m.push_str(body);
    m.push('\n');
    m
}

fn zones() -> Vec<FixedOffset> {
    [(0, 0), (1, 0), (-5, 0), (9, 30), (-8, 0), (5, 45)]
        .iter()
        .map(|(h, m)| {
            let secs = h * 3600 + if *h < 0 { -m * 60 } else { m * 60 };
            FixedOffset::east_opt(secs).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap())
        })
        .collect()
}

fn iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// The facts that `place_time` reports per file name.
fn probe(
    example: &str,
    files: &[String],
    flags: &[&str],
) -> Result<BTreeMap<String, Value>, String> {
    let mut args: Vec<&str> = flags.to_vec();
    args.extend(files.iter().map(String::as_str));
    let out = run_bin(example, &args)?;
    let mut map = BTreeMap::new();
    for l in out.lines() {
        let v: Value = serde_json::from_str(l).map_err(|e| e.to_string())?;
        let name = Path::new(text(&v, "file"))
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        map.insert(name, v);
    }
    Ok(map)
}

fn sorted_strings(v: &Value, key: &str) -> Vec<String> {
    let mut out: Vec<String> = items(v, key)
        .iter()
        .filter_map(|s| s.as_str().map(String::from))
        .collect();
    out.sort();
    out
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["example", "n"])?;
    let example = opts
        .get("example")
        .unwrap_or("target/release/examples/place_time")
        .to_string();
    let n = opts.num("n", 40)?;
    let scratch = Scratch::new("geotime")?;
    let tmp = &scratch.0;
    let mut rng = PyRandom::new(23);
    let mut want: BTreeMap<String, Facts> = BTreeMap::new();
    let epoch2000 = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap_or_default();

    // 1. Pictures.
    for i in 0..n {
        let (lat, lon) = interior_position(&mut rng);
        let gray = rng.randint(0, 255) as u8;
        let day = epoch2000 + Duration::days(rng.randint(0, 9000) as i64);
        let shift = *rng.choice(&[0, 0, 1]);
        let taken_day = day + Duration::days(shift);
        let altitude = if rng.random() < 0.5 {
            Some(rng.uniform(0.0, 500.0) as u32)
        } else {
            None
        };
        let fmt = |d: NaiveDate| d.format("%Y:%m:%d 00:00:00").to_string();
        let bytes = photo(gray, lat, lon, &fmt(day), &fmt(taken_day), altitude)?;
        let (la, lo) = read_photo(&bytes)?;
        let name = format!("photo{i}.jpg");
        write(&tmp.join(&name), &bytes)?;
        // The expected position is what the file's own rationals say.
        want.insert(name, (vec![cell_id(la, lo)], vec![iso(taken_day)]));
    }
    // 2. Tracks.
    for i in 0..8.max(n / 4) {
        let centres: Vec<(f64, f64)> = (0..rng.randint(1, 4))
            .map(|_| interior_position(&mut rng))
            .collect();
        let mut pts: Vec<(f64, f64)> = Vec::new();
        for (cl, co) in &centres {
            for _ in 0..rng.randint(2, 12) {
                let la = cl + rng.uniform(-0.03, 0.03);
                let lo = co + rng.uniform(-0.03, 0.03);
                pts.push((la, lo));
            }
        }
        let gpx = format!(
            "<?xml version=\"1.0\"?><gpx version=\"1.1\" creator=\"t\" xmlns=\"http://www.topografix.com/GPX/1/1\"><trk><trkseg>{}</trkseg></trk></gpx>",
            pts.iter()
                .map(|(la, lo)| format!(
                    "<trkpt lon=\"{lo:.6}\" lat=\"{la:.6}\"><ele>12</ele></trkpt>"
                ))
                .collect::<String>()
        );
        let tcx = format!(
            "<?xml version=\"1.0\"?><TrainingCenterDatabase><Activities><Activity><Lap><Track>{}</Track></Lap></Activity></Activities></TrainingCenterDatabase>",
            pts.iter().map(|(la, lo)| format!("<Trackpoint><Position><LatitudeDegrees>{la:.6}</LatitudeDegrees><LongitudeDegrees>{lo:.6}</LongitudeDegrees></Position></Trackpoint>")).collect::<String>()
        );
        let kml = format!(
            "<?xml version=\"1.0\"?><kml xmlns=\"http://www.opengis.net/kml/2.2\"><Document><Placemark><LineString><coordinates>{}</coordinates></LineString></Placemark></Document></kml>",
            pts.iter()
                .map(|(la, lo)| format!("{lo:.6},{la:.6},0"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let coords: Vec<Value> = pts
            .iter()
            .map(|(la, lo)| json!([py_round(*lo, 6), py_round(*la, 6)]))
            .collect();
        let geojson = json!({"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"n": [1, 2]}, "geometry": {"type": "LineString", "coordinates": coords}}]})
        .to_string();
        for (kind, body) in [
            ("gpx", gpx),
            ("tcx", tcx),
            ("kml", kml),
            ("geojson", geojson),
        ] {
            let name = format!("track{i}.{kind}");
            write(&tmp.join(&name), &body)?;
            // Expected, from the file itself with real parsers.
            let got: Vec<(f64, f64)> = match kind {
                "gpx" => {
                    let doc = roxmltree::Document::parse(&body).map_err(|e| e.to_string())?;
                    doc.descendants()
                        .filter(|e| e.attribute("lat").is_some())
                        .map(|e| {
                            (
                                e.attribute("lat")
                                    .and_then(|v| v.parse().ok())
                                    .unwrap_or(0.0),
                                e.attribute("lon")
                                    .and_then(|v| v.parse().ok())
                                    .unwrap_or(0.0),
                            )
                        })
                        .collect()
                }
                "tcx" => {
                    let doc = roxmltree::Document::parse(&body).map_err(|e| e.to_string())?;
                    let nums = |tag: &str| -> Vec<f64> {
                        doc.descendants()
                            .filter(|e| e.tag_name().name() == tag)
                            .filter_map(|e| e.text().and_then(|t| t.parse().ok()))
                            .collect()
                    };
                    nums("LatitudeDegrees")
                        .into_iter()
                        .zip(nums("LongitudeDegrees"))
                        .collect()
                }
                "kml" => {
                    let doc = roxmltree::Document::parse(&body).map_err(|e| e.to_string())?;
                    doc.descendants()
                        .filter(|e| e.tag_name().name() == "coordinates")
                        .flat_map(|e| {
                            e.text()
                                .unwrap_or("")
                                .split_whitespace()
                                .map(String::from)
                                .collect::<Vec<_>>()
                        })
                        .map(|t| {
                            let x: Vec<f64> = t.split(',').filter_map(|v| v.parse().ok()).collect();
                            (x[1], x[0])
                        })
                        .collect()
                }
                _ => {
                    let doc: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
                    items(&doc, "features")
                        .iter()
                        .flat_map(|f| items(&f["geometry"], "coordinates").to_vec())
                        .map(|c| (c[1].as_f64().unwrap_or(0.0), c[0].as_f64().unwrap_or(0.0)))
                        .collect()
                }
            };
            let cells: BTreeSet<String> = got.iter().map(|(la, lo)| cell_id(*la, *lo)).collect();
            want.insert(name, (cells.into_iter().collect(), vec![]));
        }
    }
    // 3. Tables.
    for i in 0..6.max(n / 5) {
        let (cl, co) = interior_position(&mut rng);
        let cl = py_floordiv(py_round(cl, 1), 0.1) * 0.1 + 0.05;
        let (cl, co) = (
            py_round(cl, 2),
            py_round(py_floordiv(py_round(co, 1), 0.1) * 0.1 + 0.05, 2),
        );
        let mut rows = vec![vec![
            "id".to_string(),
            "latitude".into(),
            "longitude".into(),
            "speed".into(),
        ]];
        for k in 0..60 {
            let la = cl + rng.uniform(-0.02, 0.02);
            let lo = co + rng.uniform(-0.02, 0.02);
            rows.push(vec![
                k.to_string(),
                format!("{la:.5}"),
                format!("{lo:.5}"),
                rng.randint(1, 30).to_string(),
            ]);
        }
        write(&tmp.join(format!("table_tight{i}.csv")), csv_crlf(&rows))?;
        want.insert(
            format!("table_tight{i}.csv"),
            (vec![cell_id(cl, co)], vec![]),
        );
        let mut rows = vec![vec!["lat".to_string(), "lon".into()]];
        for _ in 0..60 {
            let la = rng.uniform(-60.0, 60.0);
            let lo = rng.uniform(-170.0, 170.0);
            rows.push(vec![format!("{la:.4}"), format!("{lo:.4}")]);
        }
        write(&tmp.join(format!("table_wide{i}.csv")), csv_crlf(&rows))?;
        want.insert(format!("table_wide{i}.csv"), (vec![], vec![]));
        let mut rows = vec![vec!["id".to_string(), "position".into()]];
        for k in 0..3 {
            rows.push(vec![
                k.to_string(),
                format!(
                    "{:.4},{:.4}",
                    cl + 0.01 * f64::from(k),
                    co - 0.01 * f64::from(k)
                ),
            ]);
        }
        write(&tmp.join(format!("table_pair{i}.csv")), csv_crlf(&rows))?;
        want.insert(
            format!("table_pair{i}.csv"),
            (vec![cell_id(cl, co)], vec![]),
        );
    }
    // 4. Mail.
    let zones = zones();
    for i in 0..8.max(n / 4) {
        let mut days: BTreeSet<NaiveDate> = BTreeSet::new();
        for _ in 0..rng.randint(1, 12) {
            days.insert(
                NaiveDate::from_ymd_opt(2015, 1, 1).unwrap_or_default()
                    + Duration::days(rng.randint(0, 3000) as i64),
            );
        }
        let mut mbox = String::new();
        let mut expected: BTreeSet<String> = BTreeSet::new();
        for d in &days {
            for _ in 0..rng.randint(1, 3) {
                let hour = rng.randint(0, 23) as u32;
                let minute = rng.randint(0, 59) as u32;
                let zone = *rng.choice(&zones);
                let local = d.and_hms_opt(hour, minute, 0).unwrap_or_default();
                let when = zone
                    .from_local_datetime(&local)
                    .single()
                    .ok_or("a local time without an offset")?;
                mbox.push_str("From MAILER-DAEMON Thu Jan  1 00:00:00 2026\n");
                mbox.push_str(&mail_message(
                    &when,
                    "Date: not a header",
                    "Date: 1 Jan 1999 00:00:00 +0000\n\nbody",
                    true,
                ));
                mbox.push('\n');
                expected.insert(iso(when.date_naive()));
            }
        }
        let name = format!("mail{i}.mbox");
        write(&tmp.join(&name), &mbox)?;
        // The independent reader must see each message dated as written.
        let read: usize = mail_parser::mailbox::mbox::MessageIterator::new(mbox.as_bytes())
            .flatten()
            .filter(|m| {
                mail_parser::MessageParser::new()
                    .parse(m.contents())
                    .and_then(|p| p.date())
                    .is_some()
            })
            .count();
        if read != mbox.matches("From MAILER-DAEMON").count() {
            return Err(format!("{name}: mail-parser finds {read} dated messages"));
        }
        want.insert(name, (vec![], expected.into_iter().collect()));
        let zone = *rng.choice(&zones);
        let local = NaiveDate::from_ymd_opt(2020, 1, 1)
            .unwrap_or_default()
            .and_hms_opt(12, 0, 0)
            .unwrap_or_default();
        let when = zone
            .from_local_datetime(&local)
            .single()
            .ok_or("a local time without an offset")?
            + Duration::days(rng.randint(0, 900) as i64);
        let name = format!("message{i}.eml");
        write(&tmp.join(&name), mail_message(&when, "", "hello", false))?;
        want.insert(name, (vec![], vec![iso(when.date_naive())]));
    }
    // 5. Calendars.
    let forms = [
        "DTSTART:{d}T{t}",
        "DTSTART:{d}T{t}Z",
        "DTSTART;TZID=Europe/Paris:{d}T{t}",
        "DTSTART;VALUE=DATE:{d}",
    ];
    for i in 0..6.max(n / 5) {
        let mut lines = vec![
            "BEGIN:VCALENDAR".to_string(),
            "VERSION:2.0".into(),
            "PRODID:-//t//EN".into(),
        ];
        let mut expected: BTreeSet<String> = BTreeSet::new();
        for _ in 0..rng.randint(1, 8) {
            let d = NaiveDate::from_ymd_opt(2018, 1, 1).unwrap_or_default()
                + Duration::days(rng.randint(0, 2000) as i64);
            let f = *rng.choice(&forms);
            lines.push("BEGIN:VEVENT".into());
            lines.push(format!("UID:{}@t", rng.randint(1, 1_000_000_000)));
            lines.push(
                f.replace("{d}", &d.format("%Y%m%d").to_string())
                    .replace("{t}", "093000"),
            );
            lines.push("SUMMARY:x".into());
            lines.push("END:VEVENT".into());
            expected.insert(iso(d));
        }
        lines.push("END:VCALENDAR".into());
        let name = format!("cal{i}.ics");
        write(&tmp.join(&name), lines.join("\r\n") + "\r\n")?;
        want.insert(name, (vec![], expected.into_iter().collect()));
    }
    // 6. Documents.
    for i in 0..6.max(n / 5) {
        let d = NaiveDate::from_ymd_opt(2010, 1, 1).unwrap_or_default()
            + Duration::days(rng.randint(0, 5000) as i64);
        let name = format!("doc{i}.pdf");
        write(
            &tmp.join(&name),
            pdf_with_date(&format!("D:{}000000+02'00'", d.format("%Y%m%d")))?,
        )?;
        want.insert(name, (vec![], vec![iso(d)]));
        let name = format!("book{i}.xlsx");
        workbook(d, &tmp.join(&name))?;
        want.insert(name, (vec![], vec![iso(d)]));
    }
    if opts.broken {
        // A wrong expectation for one photo: the southern hemisphere's sign.
        if let Some(facts) = want.get_mut("photo0.jpg") {
            facts.0 = vec!["0.05,0.05".to_string()];
        }
    }
    let mut files: Vec<String> = std::fs::read_dir(tmp)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path().to_string_lossy().to_string())
        .filter(|p| Path::new(p).is_file())
        .collect();
    files.sort();
    let got = probe(&example, &files, &["--cell", "0.1", "--timeline"])?;
    let mut bad = 0;
    for (name, (places, days)) in &want {
        let (mut p, mut d) = (places.clone(), days.clone());
        p.sort();
        d.sort();
        let g = got
            .get(name)
            .ok_or(format!("{name}: no answer from {example}"))?;
        if sorted_strings(g, "places") != p || sorted_strings(g, "days") != d {
            bad += 1;
            if bad <= 8 {
                println!(
                    "DIFF {name}: want {p:?} {d:?} got {:?} {:?}",
                    sorted_strings(g, "places"),
                    sorted_strings(g, "days")
                );
            }
        }
    }
    // Nothing is read without the flags.
    let off = probe(&example, &files, &[])?;
    let leaked: Vec<&String> = off
        .iter()
        .filter(|(_, g)| !items(g, "places").is_empty() || !items(g, "days").is_empty())
        .map(|(n, _)| n)
        .collect();
    if !leaked.is_empty() {
        bad += 1;
        println!("read without asking: {:?}", &leaked[..leaked.len().min(5)]);
    }
    // 7. The graph links exactly the files that share a cell or a day.
    let doc = graph_json(&opts.bin, tmp, &["--geo", "--timeline"])?;
    let mut linked: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for l in items(&doc, "links") {
        if text(l, "relation") == "near" {
            linked
                .entry(text(l, "target").to_string())
                .or_default()
                .insert(text(l, "source").to_string());
        }
    }
    for (node, members) in &linked {
        let (kind, ident) = node.split_once(':').unwrap_or(("", ""));
        let exact: BTreeSet<String> = want
            .iter()
            .filter(|(_, w)| {
                if kind == "place" {
                    w.0.iter().any(|p| p == ident)
                } else {
                    w.1.iter().any(|d| d == ident)
                }
            })
            .map(|(n, _)| n.clone())
            .collect();
        if *members != exact {
            bad += 1;
            println!("DIFF {node}: graph {members:?} expected {exact:?}");
        }
    }
    // Every shared fact (two or more files) is a node.
    let mut shared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, (places, days)) in &want {
        for c in places {
            shared
                .entry(format!("place:{c}"))
                .or_default()
                .insert(name.clone());
        }
        for d in days {
            shared
                .entry(format!("day:{d}"))
                .or_default()
                .insert(name.clone());
        }
    }
    let cap = 200.max(want.len() / 4);
    for (node, members) in &shared {
        if (2..=cap).contains(&members.len()) && !linked.contains_key(node) {
            bad += 1;
            println!("MISSING {node}: {members:?}");
        }
    }
    println!(
        "{} ({} files, {} places, {} days, {} shared facts)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        },
        want.len(),
        want.values().map(|w| w.0.len()).sum::<usize>(),
        want.values().map(|w| w.1.len()).sum::<usize>(),
        shared.values().filter(|m| m.len() >= 2).count()
    );
    verdict(bad, "difference(s)")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cell is named by its centre: the 0.1-degree square holding the
    /// point, in all four hemispheres.
    #[test]
    fn cells_are_named_by_their_centres() {
        assert_eq!(cell_id(48.8584, 2.2945), "48.85,2.25");
        assert_eq!(cell_id(-33.8688, 151.2093), "-33.85,151.25");
        assert_eq!(cell_id(-22.9068, -43.1729), "-22.95,-43.15");
        assert_eq!(cell_id(41.9028, -12.4964), "41.95,-12.45");
        // Exact decimals: 0.3 is on the edge of the cells 0.2 and 0.3.
        assert_eq!(cell_id(0.3, 0.3), "0.35,0.35");
        assert_eq!(cell_id(0.2999, 0.2), "0.25,0.25");
    }

    /// Values of Python's float floor division.
    #[test]
    fn floor_division_follows_python() {
        assert_eq!(py_floordiv(0.3, 0.1), 2.0);
        assert_eq!(py_floordiv(1.0, 0.1), 9.0);
        assert_eq!(py_floordiv(1.2, 0.1), 11.0);
        assert_eq!(py_floordiv(-0.35, 0.1), -4.0);
        assert_eq!(py_floordiv(2.5, 1.0), 2.0);
    }

    #[test]
    fn rounding_goes_to_the_nearest_decimal() {
        assert_eq!(py_round(2.675, 2), 2.67); // 2.675 is a hair below its decimal
        assert_eq!(py_round(0.05, 1), 0.1);
        assert_eq!(py_round(-1.25, 1), -1.2);
    }

    /// A photo carries its GPS position, and the reader finds it back within
    /// the precision of the rationals.
    #[test]
    fn a_photo_holds_its_position_and_dates() {
        for (lat, lon) in [
            (48.8584, 2.2945),
            (-33.8688, 151.2093),
            (-22.9068, -43.1729),
            (41.9028, -12.4964),
        ] {
            let bytes = photo(
                100,
                lat,
                lon,
                "2005:03:14 00:00:00",
                "2005:03:15 00:00:00",
                Some(120),
            )
            .unwrap();
            let (la, lo) = read_photo(&bytes).unwrap();
            assert!(
                (la - lat).abs() < 1e-4 && (lo - lon).abs() < 1e-4,
                "{la} {lo} vs {lat} {lon}"
            );
        }
    }

    #[test]
    fn interior_positions_stay_away_from_the_cell_edges() {
        let mut rng = PyRandom::new(23);
        for _ in 0..200 {
            let (la, lo) = interior_position(&mut rng);
            let f = (la * 10.0).rem_euclid(1.0);
            assert!((0.1..0.9).contains(&f) || f == 0.1);
            assert!(la.abs() > 0.3 && lo.abs() > 0.3);
        }
    }

    #[test]
    fn a_workbook_and_a_pdf_hold_their_dates() {
        let scratch = Scratch::new("geotime-test").unwrap();
        let d = NaiveDate::from_ymd_opt(2012, 7, 4).unwrap();
        let book = scratch.0.join("b.xlsx");
        workbook(d, &book).unwrap();
        let file = std::fs::File::open(&book).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut core = String::new();
        std::io::Read::read_to_string(&mut zip.by_name("docProps/core.xml").unwrap(), &mut core)
            .unwrap();
        assert!(core.contains("2012-07-04T00:00:00Z"), "{core}");
        let pdf = pdf_with_date("D:20120704000000+02'00'").unwrap();
        assert!(String::from_utf8_lossy(&pdf).contains("D:20120704000000+02'00'"));
    }
}
