
use super::*;

/// Guards `geometry_to_wkt`'s own recursion (only `GeometryCollection`
/// can nest) - in practice always well under this, since the
/// underlying JSON parse already caps total document nesting at 128
/// levels (`json_support::Parser::MAX_DEPTH`), so a `GeometryCollection`
/// this deep could never have parsed as JSON in the first place. Kept
/// as its own explicit, cheap guard anyway - the same "defense in
/// depth, not just relying on an upstream cap" discipline this
/// project already applies to some of its own nested nested-format
/// readers.
const MAX_GEOMETRY_DEPTH: u32 = 64;

fn format_coord(c: f64) -> String {
    // Same "no meaningless trailing .0" convention this project's
    // own float rendering already uses everywhere else.
    if c.fract() == 0.0 && c.abs() < 1e15 {
        format!("{c:.0}")
    } else {
        c.to_string()
    }
}

fn position_from_json(v: &JsonValue) -> Result<Vec<f64>> {
    v.as_array()
        .context("expected a GeoJSON position (an array of numbers)")?
        .iter()
        .map(|c| c.as_f64().context("a GeoJSON coordinate must be numeric"))
        .collect()
}

fn format_position(p: &[f64]) -> String {
    p.iter()
        .map(|c| format_coord(*c))
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_positions(ps: &[Vec<f64>]) -> String {
    ps.iter()
        .map(|p| format_position(p))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_rings(rings: &[Vec<Vec<f64>>]) -> String {
    rings
        .iter()
        .map(|r| format!("({})", format_positions(r)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn coordinates_array<'a>(v: &'a JsonValue, geometry_type: &str) -> Result<&'a Vec<JsonValue>> {
    v.get("coordinates")
        .and_then(JsonValue::as_array)
        .with_context(|| {
            format!("a GeoJSON {geometry_type} is missing its own \"coordinates\" array")
        })
}

/// Renders one GeoJSON geometry object (`{"type": "...", "coordinates":
/// [...]}`, or `{"type": "GeometryCollection", "geometries": [...]}`)
/// as WKT text - built directly off the raw parsed JSON shape rather
/// than needing a second, GeoJSON-specific value type, since every
/// geometry's own JSON shape already carries everything this needs.
/// Coordinate order is passed through unchanged (GeoJSON's own
/// `[longitude, latitude]` order is already WKT's own `(x y)` order -
/// no reordering is ever needed). `GeometryCollection` is rendered
/// too; `is_wkt_geometry` reads the recursive collection grammar, so
/// the text is typed `WKT Geometry` like any other geometry.
fn geometry_to_wkt(v: &JsonValue, depth: u32) -> Result<String> {
    if depth > MAX_GEOMETRY_DEPTH {
        bail!("GeoJSON geometry nested past {MAX_GEOMETRY_DEPTH} levels");
    }
    let ty = v
        .get("type")
        .and_then(JsonValue::as_str)
        .context("a GeoJSON geometry is missing its own \"type\"")?;
    match ty {
        "Point" => {
            let coords = v
                .get("coordinates")
                .context("a GeoJSON Point is missing its own \"coordinates\"")?;
            Ok(format!(
                "POINT({})",
                format_position(&position_from_json(coords)?)
            ))
        }
        "MultiPoint" => {
            let positions: Vec<Vec<f64>> = coordinates_array(v, "MultiPoint")?
                .iter()
                .map(position_from_json)
                .collect::<Result<_>>()?;
            Ok(format!("MULTIPOINT({})", format_positions(&positions)))
        }
        "LineString" => {
            let positions: Vec<Vec<f64>> = coordinates_array(v, "LineString")?
                .iter()
                .map(position_from_json)
                .collect::<Result<_>>()?;
            Ok(format!("LINESTRING({})", format_positions(&positions)))
        }
        "MultiLineString" => {
            let lines: Vec<String> = coordinates_array(v, "MultiLineString")?
                .iter()
                .map(|l| {
                    let positions: Vec<Vec<f64>> = l
                        .as_array()
                        .context("a MultiLineString element must be a LineString coordinate array")?
                        .iter()
                        .map(position_from_json)
                        .collect::<Result<_>>()?;
                    Ok(format!("({})", format_positions(&positions)))
                })
                .collect::<Result<_>>()?;
            Ok(format!("MULTILINESTRING({})", lines.join(", ")))
        }
        "Polygon" => {
            let rings: Vec<Vec<Vec<f64>>> = coordinates_array(v, "Polygon")?
                .iter()
                .map(|r| {
                    r.as_array()
                        .context("a Polygon ring must be an array of positions")?
                        .iter()
                        .map(position_from_json)
                        .collect::<Result<_>>()
                })
                .collect::<Result<_>>()?;
            Ok(format!("POLYGON({})", format_rings(&rings)))
        }
        "MultiPolygon" => {
            let polys: Vec<String> = coordinates_array(v, "MultiPolygon")?
                .iter()
                .map(|p| {
                    let rings: Vec<Vec<Vec<f64>>> = p
                        .as_array()
                        .context("a MultiPolygon element must be a Polygon coordinate array")?
                        .iter()
                        .map(|r| {
                            r.as_array()
                                .context("a Polygon ring must be an array of positions")?
                                .iter()
                                .map(position_from_json)
                                .collect::<Result<_>>()
                        })
                        .collect::<Result<_>>()?;
                    Ok(format!("({})", format_rings(&rings)))
                })
                .collect::<Result<_>>()?;
            Ok(format!("MULTIPOLYGON({})", polys.join(", ")))
        }
        "GeometryCollection" => {
            let geoms = v
                .get("geometries")
                .and_then(JsonValue::as_array)
                .context("a GeometryCollection is missing its own \"geometries\" array")?;
            let parts: Vec<String> = geoms
                .iter()
                .map(|g| geometry_to_wkt(g, depth + 1))
                .collect::<Result<_>>()?;
            Ok(format!("GEOMETRYCOLLECTION({})", parts.join(", ")))
        }
        other => bail!("unrecognized GeoJSON geometry type \"{other}\" (RFC 7946 §3.1)"),
    }
}

/// One Feature's own `properties` become the record's columns; its
/// `geometry` becomes a `geometry` column of WKT text (or genuinely
/// missing, for a Feature whose `geometry` is JSON `null` - a real,
/// spec-legal "unlocated feature" per RFC 7946 §3.2); its optional
/// `id` becomes an `id` column, kept as whatever JSON type it already
/// is (a string or a number, per spec) rather than coerced.
fn feature_to_record(feature: JsonValue) -> Result<json_support::Map> {
    let JsonValue::Object(obj) = feature else {
        bail!("a GeoJSON Feature must be a JSON object (RFC 7946 §3.2)");
    };
    let mut properties = None;
    let mut geometry = None;
    let mut id = None;
    for (k, v) in obj.into_iter() {
        match k.as_str() {
            "properties" => properties = Some(v),
            "geometry" => geometry = Some(v),
            "id" => id = Some(v),
            _ => {} // bbox and any other Feature-level field aren't surfaced
        }
    }
    let mut map = match properties {
        Some(JsonValue::Object(m)) => m,
        None | Some(JsonValue::Null) => json_support::Map::new(),
        Some(_) => bail!("a GeoJSON Feature's \"properties\" must be an object or null"),
    };
    if let Some(geom) = geometry {
        let rendered = match geom {
            JsonValue::Null => JsonValue::Null,
            other => JsonValue::from(geometry_to_wkt(&other, 0)?),
        };
        map.insert("geometry".to_string(), rendered);
    }
    if let Some(id) = id {
        map.insert("id".to_string(), id);
    }
    Ok(map)
}

/// Streams straight off a `BufReader` via `json_support::stream_
/// nested_array`, trying the `FeatureCollection` shape first (the
/// one genuinely large-file case in practice - a real GIS export can
/// hold many thousands of features) without ever materializing the
/// whole document: peak memory is the bounded read window plus one
/// feature's own span/tree/accumulator, never the whole file. If
/// `"features"` genuinely isn't present (a well-formed document, but
/// a bare `Feature` or bare `Geometry` at the top level instead -
/// both legal per RFC 7946 §3, and both inherently single-record
/// documents with nothing to stream regardless), this falls back to
/// a whole-document read the same way TOML/a single YAML document
/// already do for their own single-document shapes - a second,
/// disclosed pass over the file, not a zero-cost fallback, but one
/// that only real, non-`FeatureCollection` documents ever pay.
pub(crate) fn columns_from_geojson(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    let mut seen = 0usize;
    let found = json_support::stream_nested_array(reader, &["features"], |v| {
        if nrows.is_none_or(|n| seen < n) {
            let record = feature_to_record(v)
                .map_err(|e| json_support::ParseError::custom(format!("{e:?}")))?;
            profiler.push(&JsonValue::from(record));
        }
        seen += 1;
        Ok(())
    })
    .map_err(|e| anyhow!("{e}"))
    .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    if found {
        return Ok(profiler.finish());
    }

    let text = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    let value = json_support::from_str(&text)
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    let JsonValue::Object(root) = value else {
        bail!(
            "{path:?} doesn't look like a GeoJSON document - expected a top-level JSON object (RFC 7946 §3)"
        );
    };
    let ty = root
        .get("type")
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .with_context(|| {
            format!("{path:?} is missing its own top-level \"type\" field (RFC 7946 §3)")
        })?;
    match ty.as_str() {
        // Reached only if "features" truly isn't present at all - a
        // genuinely malformed FeatureCollection (the well-formed
        // case already streamed and returned above).
        "FeatureCollection" => bail!(
            "{path:?}'s FeatureCollection is missing its own \"features\" array (RFC 7946 §3.3)"
        ),
        "Feature" => {
            let record = feature_to_record(JsonValue::Object(root))
                .with_context(|| format!("{path:?} isn't a well-formed GeoJSON Feature"))?;
            Ok(profile_json_records(&[record], n_samples))
        }
        // Every other legal top-level "type" is a bare Geometry
        // (Point/LineString/Polygon/MultiPoint/MultiLineString/
        // MultiPolygon/GeometryCollection, RFC 7946 §3.1) - no
        // properties to extract, just the one geometry itself,
        // profiled the same "no field names, but still a genuine
        // single column" way a top-level scalar/array is elsewhere
        // in this project.
        _ => {
            let wkt = geometry_to_wkt(&JsonValue::Object(root), 0)
                .with_context(|| format!("{path:?} isn't a well-formed GeoJSON document"))?;
            let value = JsonValue::from(wkt);
            Ok(profile_json_path(
                "geometry".to_string(),
                1,
                vec![&value],
                n_samples,
            ))
        }
    }
}

/// The GeoJSON row-source for `render_sql_inline_flat` (Phase 23,
/// the twelfth format in the recursively-nested, JSON-bridge tier) -
/// a mechanical mirror of `columns_from_geojson`'s own three-shape
/// dispatch just above, with one genuine wrinkle none of this tier's
/// prior formats had: a bare top-level `Geometry` document profiles
/// as a single column literally named `"geometry"`, not `"value"` -
/// so it can't be routed through `json_emit_row_for_sql`'s own
/// `"value"`/`"value.*"` convention the way every other format's
/// single-column fallback already is. That one case is handled by
/// calling `sink.accept` directly with the rendered WKT text (there's
/// exactly one column, so there's no path-walking or records-mode
/// question to resolve at all); the `FeatureCollection`/bare
/// `Feature` shapes both already produce genuine records (`feature_
/// to_record` already renders `geometry` to WKT text and folds in
/// `properties`/`id`, matching the profiling pass exactly), so those
/// two go through `json_emit_row_for_sql` normally.
pub(crate) fn stream_geojson_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut first_err: Option<Error> = None;
    let found = json_support::stream_nested_array(reader, &["features"], |v| {
        if first_err.is_none() {
            match feature_to_record(v) {
                Ok(record) => {
                    if let Err(e) =
                        json_emit_row_for_sql(&JsonValue::from(record), columns, records_mode, sink)
                    {
                        first_err = Some(e);
                    }
                }
                Err(e) => {
                    return Err(json_support::ParseError::custom(format!("{e:?}")));
                }
            }
        }
        Ok(())
    })
    .map_err(|e| anyhow!("{e}"))
    .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    if let Some(e) = first_err {
        return Err(e);
    }
    if found {
        return Ok(());
    }

    let text = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    let value = json_support::from_str(&text)
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("failed to parse {path:?} as JSON"))?;
    let JsonValue::Object(root) = value else {
        bail!(
            "{path:?} doesn't look like a GeoJSON document - expected a top-level JSON object (RFC 7946 §3)"
        );
    };
    let ty = root
        .get("type")
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .with_context(|| {
            format!("{path:?} is missing its own top-level \"type\" field (RFC 7946 §3)")
        })?;
    match ty.as_str() {
        "FeatureCollection" => bail!(
            "{path:?}'s FeatureCollection is missing its own \"features\" array (RFC 7946 §3.3)"
        ),
        "Feature" => {
            let record = feature_to_record(JsonValue::Object(root))
                .with_context(|| format!("{path:?} isn't a well-formed GeoJSON Feature"))?;
            json_emit_row_for_sql(&JsonValue::from(record), columns, records_mode, sink)
        }
        _ => {
            let wkt = geometry_to_wkt(&JsonValue::Object(root), 0)
                .with_context(|| format!("{path:?} isn't a well-formed GeoJSON document"))?;
            sink.accept(vec![Some(wkt)])
        }
    }
}
