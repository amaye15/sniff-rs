//! `geotime-fixtures`: `tests/fixtures/edge_graph_geotime/`.
//!
//! Files about the same places and days: a route around the Louvre as GPX,
//! KML and GeoJSON and a table of GPS fixes (all in one 0.1-degree cell); two
//! photos by the Eiffel Tower (another cell) and one in Rome, taken on
//! 2024-06-01; a mailbox, a calendar and a PDF dated 2024-06-01..03; and a
//! file about nothing.
//!
//!   oracles geotime-fixtures generate OUT_DIR
//!   oracles geotime-fixtures compare COMMITTED_DIR [--bin target/release/sniff-rs]
//!
//! The old script used Pillow, pikepdf and Python's `mailbox`. This port
//! writes the text files as text (the GPX, KML, GeoJSON, CSV, calendar and
//! note come out byte for byte as before), the photos with the `image` crate
//! (JPEG) and `little_exif` (the GPS and date tags), the mailbox with
//! `mail-builder`, and the PDF with `lopdf`.
//!
//! `compare` generates into a scratch folder and checks:
//! - the text files equal the committed bytes;
//! - independent readers accept the files: `gpx` reads the route, `geojson`
//!   reads the GeoJSON, `kamadak-exif` reads the GPS position and the date
//!   of each photo (within 0.0001 degree of the table), `lopdf` reads the
//!   creation date of the PDF, `mail-parser` reads the dates of the mailbox;
//! - `sniff-rs graph --geo --timeline` gives the same `near` links for the
//!   generated folder and the committed folder.
//!
//! The committed files are not replaced.

use std::fmt::Write as _;
use std::path::Path;

use mail_builder::MessageBuilder;
use mail_builder::headers::raw::Raw;

/// The route: 12 points about 40 m apart.
fn route() -> Vec<(f64, f64)> {
    (0..12)
        .map(|i| {
            (
                48.8606 + 0.0004 * f64::from(i),
                2.3376 - 0.0005 * f64::from(i),
            )
        })
        .collect()
}

fn gpx() -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\"?>\n<gpx version=\"1.1\" creator=\"fixture\" \
         xmlns=\"http://www.topografix.com/GPX/1/1\"><trk><name>walk</name><trkseg>\n",
    );
    let points: Vec<String> = route()
        .iter()
        .map(|(la, lo)| format!("<trkpt lat=\"{la:.6}\" lon=\"{lo:.6}\"><ele>35</ele></trkpt>"))
        .collect();
    s.push_str(&points.join("\n"));
    s.push_str("\n</trkseg></trk></gpx>\n");
    s
}

fn kml() -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\"?>\n<kml xmlns=\"http://www.opengis.net/kml/2.2\"><Document>\
         <Placemark><name>walk</name><LineString><coordinates>\n",
    );
    let points: Vec<String> = route()
        .iter()
        .map(|(la, lo)| format!("{lo:.6},{la:.6},0"))
        .collect();
    s.push_str(&points.join("\n"));
    s.push_str("\n</coordinates></LineString></Placemark></Document></kml>\n");
    s
}

/// `json.dumps(doc, indent=1)`: one space for each level.
fn geojson() -> String {
    use serde::Serialize;
    let round6 = |x: f64| format!("{x:.6}").parse::<f64>().unwrap_or(x);
    let coordinates: Vec<serde_json::Value> = route()
        .iter()
        .map(|(la, lo)| serde_json::json!([round6(*lo), round6(*la)]))
        .collect();
    let doc = serde_json::json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "properties": {"name": "walk"},
            "geometry": {"type": "LineString", "coordinates": coordinates},
        }],
    });
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut out, formatter);
    doc.serialize(&mut ser).expect("a value serializes");
    let mut s = String::from_utf8(out).expect("JSON is UTF-8");
    s.push('\n');
    s
}

/// `csv.writer` ends each row with CR LF.
fn fixes_csv() -> String {
    let mut s = String::from("time,latitude,longitude,speed\r\n");
    for (i, (la, lo)) in route().iter().enumerate() {
        let _ = write!(
            s,
            "2024-06-02T10:{i:02}:00,{la:.5},{lo:.5},{}\r\n",
            4 + i % 3
        );
    }
    s
}

fn trip_ics() -> String {
    [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//fixture//EN",
        "BEGIN:VEVENT",
        "UID:1@fixture",
        "DTSTART;TZID=Europe/Paris:20240601T100000",
        "SUMMARY:Tower",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:2@fixture",
        "DTSTART;VALUE=DATE:20240603",
        "SUMMARY:Flight home",
        "END:VEVENT",
        "END:VCALENDAR",
        "",
    ]
    .join("\r\n")
}

const LONELY: &str = "A note about nothing in particular.\n";

/// The photos: name, latitude, longitude, time taken.
const PHOTOS: [(&str, f64, f64, &str); 3] = [
    ("eiffel_1.jpg", 48.8584, 2.2945, "2024:06:01 09:15:00"),
    ("eiffel_2.jpg", 48.8530, 2.2900, "2024:06:01 17:40:00"),
    ("rome.jpg", 41.9028, 12.4964, "2024:06:01 12:00:00"),
];

/// Degrees, minutes and seconds as three rationals (seconds in thousandths).
fn dms(v: f64) -> Vec<little_exif::rational::uR64> {
    let v = v.abs();
    let d = v.trunc();
    let m = ((v - d) * 60.0).trunc();
    let s = (v - d - m / 60.0) * 3600.0;
    let r = |n: f64, den: u32| little_exif::rational::uR64 {
        nominator: n as u32,
        denominator: den,
    };
    vec![r(d, 1), r(m, 1), r((s * 1000.0).round(), 1000)]
}

fn photo(lat: f64, lon: f64, when: &str) -> Result<Vec<u8>, String> {
    use little_exif::exif_tag::ExifTag;
    use little_exif::filetype::FileExtension;
    use little_exif::metadata::Metadata;
    let pixels: Vec<u8> = (0..32 * 24).flat_map(|_| [90u8, 120, 150]).collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 75)
        .encode(&pixels, 32, 24, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    let mut meta = Metadata::new();
    meta.set_tag(ExifTag::DateTimeOriginal(when.to_string()));
    meta.set_tag(ExifTag::GPSLatitudeRef(
        if lat >= 0.0 { "N" } else { "S" }.to_string(),
    ));
    meta.set_tag(ExifTag::GPSLatitude(dms(lat)));
    meta.set_tag(ExifTag::GPSLongitudeRef(
        if lon >= 0.0 { "E" } else { "W" }.to_string(),
    ));
    meta.set_tag(ExifTag::GPSLongitude(dms(lon)));
    meta.write_to_vec(&mut jpeg, FileExtension::JPEG)
        .map_err(|e| e.to_string())?;
    Ok(jpeg)
}

/// Three messages, dated as the old script dated them, with their offsets.
fn inbox_mbox() -> Result<String, String> {
    let dates = [
        "Sat, 01 Jun 2024 08:30:00 +0000",
        "Sat, 01 Jun 2024 23:10:00 -0500",
        "Sun, 02 Jun 2024 07:00:00 +0200",
    ];
    let mut out = String::new();
    for (i, d) in dates.iter().enumerate() {
        let raw = MessageBuilder::new()
            .from("a@example.org")
            .to("b@example.org")
            .subject("plans")
            .header("Date", Raw::new(d.to_string()))
            .message_id(format!("plans{i}@example.org"))
            .text_body("See you there.")
            .write_to_string()
            .map_err(|e| e.to_string())?;
        out.push_str("From MAILER-DAEMON Thu Jan  1 00:00:00 2026\n");
        out.push_str(&raw.replace("\r\n", "\n"));
        // A message ends in a line break, and a blank line comes before the
        // next separator.
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    Ok(out)
}

/// A one-page PDF with a creation date.
fn itinerary_pdf() -> Result<Vec<u8>, String> {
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
    let info_id = doc.add_object(dictionary! {
        "CreationDate" => Object::string_literal("D:20240602101500+02'00'"),
    });
    doc.trailer.set("Info", info_id);
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Every file of the folder: name and bytes.
fn files() -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut v: Vec<(String, Vec<u8>)> = vec![
        ("route.gpx".into(), gpx().into_bytes()),
        ("route.kml".into(), kml().into_bytes()),
        ("route.geojson".into(), geojson().into_bytes()),
        ("fixes.csv".into(), fixes_csv().into_bytes()),
    ];
    for (name, lat, lon, when) in PHOTOS {
        v.push((name.into(), photo(lat, lon, when)?));
    }
    v.push(("inbox.mbox".into(), inbox_mbox()?.into_bytes()));
    v.push(("trip.ics".into(), trip_ics().into_bytes()));
    v.push(("itinerary.pdf".into(), itinerary_pdf()?));
    v.push(("lonely.txt".into(), LONELY.as_bytes().to_vec()));
    Ok(v)
}

fn write_all(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, bytes) in files()? {
        let p = dir.join(&name);
        std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, out] if mode == "generate" => {
            write_all(Path::new(out))?;
            println!("wrote {} files to {out}", files()?.len());
            Ok(())
        }
        [mode, rest @ ..] if mode == "compare" => {
            let (bin, rest) = crate::sniff::take_bin(rest);
            let [committed] = &rest[..] else {
                return Err(
                    "usage: oracles geotime-fixtures compare COMMITTED_DIR [--bin PATH]".into(),
                );
            };
            compare(Path::new(committed), &bin)
        }
        _ => Err(
            "usage: oracles geotime-fixtures generate OUT_DIR | compare COMMITTED_DIR [--bin PATH]"
                .into(),
        ),
    }
}

/// Independent readers on the generated folder. Returns the failures.
fn check_with_readers(dir: &Path) -> Result<Vec<String>, String> {
    let mut bad = Vec::new();
    let read = |n: &str| std::fs::read(dir.join(n)).map_err(|e| format!("{n}: {e}"));
    // GPX.
    let g = gpx::read(std::io::Cursor::new(read("route.gpx")?)).map_err(|e| e.to_string())?;
    let points: usize = g
        .tracks
        .iter()
        .flat_map(|t| &t.segments)
        .map(|s| s.points.len())
        .sum();
    if points != 12 {
        bad.push(format!("gpx reads {points} points, not 12"));
    }
    // GeoJSON.
    let text = String::from_utf8(read("route.geojson")?).map_err(|e| e.to_string())?;
    match text.parse::<geojson::GeoJson>() {
        Ok(geojson::GeoJson::FeatureCollection(fc)) if fc.features.len() == 1 => {}
        other => bad.push(format!("geojson reads {other:?}")),
    }
    // The photos.
    for (name, lat, lon, when) in PHOTOS {
        let data = read(name)?;
        let exif = exif::Reader::new()
            .read_from_container(&mut std::io::Cursor::new(&data))
            .map_err(|e| format!("{name}: {e}"))?;
        let degrees = |tag: exif::Tag| -> Option<f64> {
            match &exif.get_field(tag, exif::In::PRIMARY)?.value {
                exif::Value::Rational(v) if v.len() == 3 => {
                    Some(v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0)
                }
                _ => None,
            }
        };
        let (got_lat, got_lon) = (
            degrees(exif::Tag::GPSLatitude),
            degrees(exif::Tag::GPSLongitude),
        );
        let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 0.0001);
        if !close(got_lat, lat) || !close(got_lon, lon) {
            bad.push(format!(
                "exif reads {got_lat:?} {got_lon:?} from {name}, not {lat} {lon}"
            ));
        }
        let taken = exif
            .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
            .map(|f| f.display_value().to_string());
        // kamadak-exif prints the date as `2024-06-01 09:15:00`.
        let want = format!("{} {}", when[..10].replace(':', "-"), &when[11..]);
        if taken.as_deref() != Some(want.as_str()) {
            bad.push(format!("exif reads {taken:?} from {name}, not {want}"));
        }
    }
    // The mailbox.
    let mbox = read("inbox.mbox")?;
    let mut days = Vec::new();
    for m in mail_parser::mailbox::mbox::MessageIterator::new(&mbox[..]).flatten() {
        if let Some(p) = mail_parser::MessageParser::new().parse(m.contents())
            && let Some(d) = p.date()
        {
            days.push(format!("{:04}-{:02}-{:02}", d.year, d.month, d.day));
        }
    }
    if days != ["2024-06-01", "2024-06-01", "2024-06-02"] {
        bad.push(format!("mail-parser reads the days {days:?}"));
    }
    // The PDF.
    let pdf = lopdf::Document::load_mem(&read("itinerary.pdf")?).map_err(|e| e.to_string())?;
    let date = pdf
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|o| o.as_reference().ok())
        .and_then(|id| pdf.get_dictionary(id).ok())
        .and_then(|d| d.get(b"CreationDate").ok())
        .and_then(|o| o.as_str().ok())
        .map(|b| String::from_utf8_lossy(b).to_string());
    if date.as_deref() != Some("D:20240602101500+02'00'") || pdf.get_pages().len() != 1 {
        bad.push(format!("lopdf reads the creation date {date:?}"));
    }
    Ok(bad)
}

fn compare(committed: &Path, bin: &str) -> Result<(), String> {
    let scratch = crate::sniff::Scratch::new("geotime")?;
    write_all(&scratch.0)?;
    let mut bad = 0;
    for name in [
        "route.gpx",
        "route.kml",
        "route.geojson",
        "fixes.csv",
        "trip.ics",
        "lonely.txt",
    ] {
        let same =
            std::fs::read(committed.join(name)).ok() == std::fs::read(scratch.0.join(name)).ok();
        println!("{name}: byte-identical to the committed file: {same}");
        if !same {
            bad += 1;
        }
    }
    let failures = check_with_readers(&scratch.0)?;
    println!(
        "independent readers (gpx, geojson, kamadak-exif, mail-parser, lopdf): {} problems",
        failures.len()
    );
    for f in &failures {
        println!("  {f}");
    }
    bad += failures.len();
    let flags = ["--geo", "--timeline"];
    let links = |d: &Path| crate::sniff::graph_links(bin, d, &flags, &["near"], true);
    if !crate::sniff::report_sets(
        "graph --geo --timeline (near links, with evidence)",
        &links(committed)?,
        &links(&scratch.0)?,
    ) {
        bad += 1;
    }
    if bad > 0 {
        return Err(format!("{bad} checks differ"));
    }
    Ok(())
}
