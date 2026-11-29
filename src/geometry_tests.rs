
use super::geometry_support::*;

/// `tests/fixtures/geometry_vectors.tsv`: `kind<TAB>value<TAB>0|1`.
///
/// The verdicts come from GEOS (shapely): a WKT counts when GEOS parses
/// it, a WKB or GeoPackage blob when GEOS reads it and writes back the
/// same bytes. They cover generated geometries in every form (both byte
/// orders, EWKB and ISO flavors, Z, empty, collections, `SRID=`, and
/// `\x`/`0x` prefixes) and single-edit tampers of them. The six
/// `gpkg_real` lines are blobs GDAL wrote into a GeoPackage.
#[test]
fn verdicts_match_geos_and_gdal() {
    let vectors = include_str!("../tests/fixtures/geometry_vectors.tsv");
    let mut bad = Vec::new();
    let mut n = 0;
    let mut positives = 0;
    for line in vectors.lines() {
        let mut p = line.splitn(3, '\t');
        let (Some(kind), Some(value), Some(expected)) = (p.next(), p.next(), p.next()) else {
            panic!("malformed vector {line:?}");
        };
        let got = match kind {
            "wkt" => is_wkt(value),
            "wkb" => is_wkb_hex(value),
            "gpkg" | "gpkg_real" => is_gpkg_hex(value),
            other => panic!("unknown kind {other}"),
        };
        n += 1;
        positives += usize::from(expected == "1");
        if got != (expected == "1") {
            bad.push(format!("{kind} expected {expected}: {value}"));
        }
    }
    assert!(
        n > 8000 && positives > 5000 && n - positives > 2000,
        "{n} {positives}"
    );
    assert!(
        bad.is_empty(),
        "{} of {n} differ, e.g.\n{}",
        bad.len(),
        bad.iter().take(25).cloned().collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn hostile_input_never_panics() {
    for s in [
        "",
        "SRID=",
        "SRID=\u{e9};POINT(1 2)",
        "POINT(\u{e9})",
        "\\x",
        "0x",
        "\\x0101",
        "01070000000500000001",
        &"(".repeat(500),
        &format!("GEOMETRYCOLLECTION({}", "GEOMETRYCOLLECTION(".repeat(50)),
        &format!("0107000000{}", "ffffffff".repeat(30)),
        &"01".repeat(300),
        "4750000000000000",
        "\u{1F4A5}\u{1F4A5}\u{1F4A5}\u{1F4A5}\u{1F4A5}",
    ] {
        let _ = is_wkt(s);
        let _ = is_wkb_hex(s);
        let _ = is_gpkg_hex(s);
    }
}
