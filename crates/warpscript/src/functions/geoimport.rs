// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! The geometry functions: `GEO.WKT`, `GEO.WKB`, `GEO.JSON`, `GEO.GML`, `GEO.KML` (and their
//! `.UNIFORM` forms), which turn a geometry into a `GEOSHAPE`; `GEO.BUFFER`, which buffers a
//! geometry; and `->WKT`, `->WKB`, `->GEOJSON`, `->GML`, `->KML`, which turn a geometry, or a
//! `GEOSHAPE`, into a text.

use std::rc::Rc;

use geo::algorithm::bool_ops::unary_union;
use geo::algorithm::buffer::{Buffer, BufferStyle, LineCap, LineJoin};
use geo::algorithm::orient::{Direction, Orient};
use geo::{
    Coord as GeoCoord, Geometry as GeoGeometry, LineString, MultiPolygon as GeoMultiPolygon, Point,
    Polygon as GeoPolygon,
};
use indexmap::IndexMap;

use super::Entry;
use super::args::{fail, fail_with_cause};
use crate::error::fault::NumberFormatError;
use crate::error::geometry::GeometryError;
use crate::error::{Error, Result};
use crate::geoshape::GeoShape;
use crate::jts::cover::{Precision, cover_cells};
use crate::jts::geometry::Geometry;
use crate::jts::gml::{self, Dialect};
use crate::jts::outline::shape_to_geojson;
use crate::jts::{geojson, wkb, wkt};
use crate::stack::Stack;
use crate::value::Value;

/// The functions of this module.
pub const FUNCTIONS: &[(&str, Entry)] = &[
    (
        "GEO.WKT",
        Entry::Stack(|s| import(s, "GEO.WKT", Format::Wkt, false)),
    ),
    (
        "GEO.WKT.UNIFORM",
        Entry::Stack(|s| import(s, "GEO.WKT.UNIFORM", Format::Wkt, true)),
    ),
    (
        "GEO.WKB",
        Entry::Stack(|s| import(s, "GEO.WKB", Format::Wkb, false)),
    ),
    (
        "GEO.WKB.UNIFORM",
        Entry::Stack(|s| import(s, "GEO.WKB.UNIFORM", Format::Wkb, true)),
    ),
    (
        "GEO.JSON",
        Entry::Stack(|s| import(s, "GEO.JSON", Format::GeoJson, false)),
    ),
    (
        "GEO.JSON.UNIFORM",
        Entry::Stack(|s| import(s, "GEO.JSON.UNIFORM", Format::GeoJson, true)),
    ),
    (
        "GEO.GML",
        Entry::Stack(|s| import(s, "GEO.GML", Format::Gml, false)),
    ),
    (
        "GEO.GML.UNIFORM",
        Entry::Stack(|s| import(s, "GEO.GML.UNIFORM", Format::Gml, true)),
    ),
    (
        "GEO.KML",
        Entry::Stack(|s| import(s, "GEO.KML", Format::Kml, false)),
    ),
    (
        "GEO.KML.UNIFORM",
        Entry::Stack(|s| import(s, "GEO.KML.UNIFORM", Format::Kml, true)),
    ),
    ("->WKT", Entry::Stack(towkt)),
    ("->WKB", Entry::Stack(towkb)),
    ("->GEOJSON", Entry::Stack(togeojson)),
    ("->GML", Entry::Stack(togml)),
    ("->KML", Entry::Stack(tokml)),
    ("GEO.BUFFER", Entry::Stack(geobuffer)),
];

/// A format a `GeoImporter` reads.
#[derive(Clone, Copy)]
enum Format {
    Wkt,
    Wkb,
    GeoJson,
    Gml,
    Kml,
}

impl Format {
    fn key(self) -> &'static str {
        match self {
            Format::Wkb => "wkb",
            Format::Wkt => "wkt",
            Format::GeoJson => "geojson",
            Format::Gml => "gml",
            Format::Kml => "kml",
        }
    }

    fn write(self, geometry: &Geometry) -> Result<Value> {
        match self {
            Format::Wkb => Ok(Value::Bytes(Rc::from(wkb::write(geometry)?))),
            Format::Wkt => Ok(Value::from(wkt::write(geometry)?)),
            Format::GeoJson => Ok(Value::from(geojson::write(geometry)?)),
            Format::Gml => Ok(Value::from(gml::write(geometry, Dialect::Gml)?)),
            Format::Kml => Ok(Value::from(gml::write(geometry, Dialect::Kml)?)),
        }
    }
}

#[derive(Clone, Copy)]
struct BufferConfig {
    distance: f64,
    segments: i32,
    cap: Cap,
    join: Join,
    mitre_limit: f64,
    single_sided: bool,
}

#[derive(Clone, Copy)]
enum Cap {
    Round,
    Square,
    Flat,
}

#[derive(Clone, Copy)]
enum Join {
    Round,
    Bevel,
    Mitre,
}

const DEFAULT_BUFFER_DISTANCE: f64 = 360.0 / (1852.0 * 360.0 * 60.0);

impl Format {
    /// How the type of the input is worded in the messages (`GeoWKB` has a leading space,
    /// which Warp 10 keeps).
    fn input_type(self) -> &'static str {
        match self {
            Format::Wkt => "a WKT STRING",
            Format::Wkb => " GeoWKB BYTES",
            Format::GeoJson => "a GeoJSON STRING",
            Format::Gml => "a GML STRING",
            Format::Kml => "a KML STRING",
        }
    }

    /// The geometry the input reads as (`None` when the reader returns `null`), `None` when the
    /// input is not of the type the format reads.
    fn read(self, input: &Value) -> Option<Result<Option<Geometry>>> {
        match (self, input) {
            (Format::Wkt, Value::String(text)) => Some(wkt::read(text)),
            (Format::Wkb, Value::Bytes(bytes)) => Some(wkb::read(bytes).map(Some)),
            (Format::GeoJson, Value::String(text)) => Some(geojson::read(text).map(Some)),
            (Format::Gml, Value::String(text)) => Some(gml::read(text, Dialect::Gml).map(Some)),
            (Format::Kml, Value::String(text)) => Some(gml::read(text, Dialect::Kml).map(Some)),
            _ => None,
        }
    }
}

/// `GeoImporter`: the shape that covers the geometry in the `STRING` or `BYTES` of the third
/// level of the stack, to the precision (a `DOUBLE` error percentage or an even `LONG`
/// resolution) of the second one, inside it only when the top is `true`.
fn import(stack: &mut Stack, name: &str, format: Format, uniform: bool) -> Result<()> {
    let inside = stack.pop()?;
    let precision = stack.pop()?;
    let input = stack.pop()?;
    let type_error = || {
        fail(
            name,
            &format!(
                "expects {}, a DOUBLE error percentage or a LONG resolution (even number between 2 and 30) and a BOOLEAN.",
                format.input_type()
            ),
        )
    };
    let (Some(read), Value::Boolean(inside)) = (format.read(&input), inside) else {
        return Err(type_error());
    };
    let precision = match precision {
        Value::Double(fraction) => Precision::ErrorFraction(fraction),
        Value::Long(resolution) if (2..=30).contains(&resolution) && resolution % 2 == 0 => {
            Precision::Resolution(resolution as u32)
        }
        Value::Long(_) => {
            return Err(fail(
                name,
                "expects the resolution to be an even number between 2 and 30",
            ));
        }
        _ => return Err(type_error()),
    };
    let geometry = read.map_err(|err| {
        fail_with_cause(
            name,
            &format!("expects valid {}.", format.input_type()),
            err,
        )
    })?;
    // `intValue()` of the limit: it wraps, and a negative limit allows no cell.
    let max_cells = (stack.limits.max_geocells as i32).max(0);
    // A reader that returns `null` gives the `NullPointerException` of the cover.
    let geometry = geometry.ok_or(Error::NullPointer)?;
    let Some(cells) = cover_cells(&geometry, precision, uniform, inside, max_cells as usize)?
    else {
        return Err(fail(
            name,
            &format!(
                "reached the maximum number of cells in a geographic shape (warpscript.maxgeocells={max_cells})."
            ),
        ));
    };
    stack.push(Value::GeoShape(Rc::new(GeoShape::from_cells(cells))));
    Ok(())
}

/// Parse a `GEO.BUFFER` definition map. Numeric options use Java `Number` conversions.
fn buffer_config(entries: &IndexMap<Value, Value>) -> Result<BufferConfig> {
    fn parse_double(value: &Value) -> Result<f64> {
        let text = value.to_string();
        text.trim()
            .parse::<f64>()
            .map_err(|_| NumberFormatError::InvalidInput(text).into())
    }

    fn parse_int(value: &Value) -> Result<i32> {
        let text = value.to_string();
        text.parse::<i32>()
            .map_err(|_| NumberFormatError::InvalidInput(text).into())
    }

    let dist_key = Value::from("dist");
    let mdist_key = Value::from("mdist");
    let (distance, meters) = match entries.get(&dist_key) {
        Some(value) => (parse_double(value)?, false),
        None => match entries.get(&mdist_key) {
            Some(value) => (parse_double(value)?, true),
            None => (DEFAULT_BUFFER_DISTANCE, false),
        },
    };
    let distance = if meters {
        distance * DEFAULT_BUFFER_DISTANCE
    } else {
        distance
    };

    let segments = entries
        .get(&Value::from("segments"))
        .map(parse_int)
        .transpose()?
        .unwrap_or(8);

    let option = |key: &str, default: &'static str| {
        entries
            .get(&Value::from(key))
            .map_or_else(|| default.to_owned(), ToString::to_string)
            .to_ascii_uppercase()
    };
    let cap = match option("cap", "ROUND").as_str() {
        "SQUARE" => Cap::Square,
        "FLAT" => Cap::Flat,
        _ => Cap::Round,
    };
    let join = match option("join", "ROUND").as_str() {
        "BEVEL" => Join::Bevel,
        "MITRE" => Join::Mitre,
        _ => Join::Round,
    };
    let mitre_limit = entries
        .get(&Value::from("limit"))
        .map(parse_double)
        .transpose()?
        .unwrap_or(5.0);
    let single_sided = matches!(
        entries.get(&Value::from("singlesided")),
        Some(Value::Boolean(true))
    );

    Ok(BufferConfig {
        distance,
        segments,
        cap,
        join,
        mitre_limit,
        single_sided,
    })
}

/// Convert the local JTS-compatible model to the geometry type `geo` buffers.
fn to_geo_geometry(geometry: &Geometry) -> GeoGeometry<f64> {
    use crate::jts::geometry::{Coord, Polygon, Ring};

    fn coord(c: Coord) -> GeoCoord<f64> {
        GeoCoord { x: c.x, y: c.y }
    }
    fn line(coords: &[Coord]) -> LineString<f64> {
        LineString::new(coords.iter().copied().map(coord).collect())
    }
    fn ring(ring: &Ring) -> LineString<f64> {
        line(ring.coords())
    }
    fn polygon(polygon: &Polygon) -> GeoPolygon<f64> {
        GeoPolygon::new(
            ring(polygon.shell()),
            polygon.holes().iter().map(ring).collect(),
        )
    }

    match geometry {
        Geometry::Point(Some(c)) => GeoGeometry::Point(Point::new(c.x, c.y)),
        Geometry::Point(None) => GeoGeometry::Point(Point::new(f64::NAN, f64::NAN)),
        Geometry::LineString(linear) => GeoGeometry::LineString(line(linear.coords())),
        Geometry::LinearRing(linear) => GeoGeometry::LineString(ring(linear)),
        Geometry::Polygon(value) => GeoGeometry::Polygon(polygon(value)),
        Geometry::MultiPoint(points) => GeoGeometry::MultiPoint(geo::MultiPoint(
            points
                .iter()
                .map(|point| match point {
                    Some(c) => Point::new(c.x, c.y),
                    None => Point::new(f64::NAN, f64::NAN),
                })
                .collect(),
        )),
        Geometry::MultiLineString(lines) => GeoGeometry::MultiLineString(geo::MultiLineString(
            lines.iter().map(|value| line(value.coords())).collect(),
        )),
        Geometry::MultiPolygon(polygons) => {
            GeoGeometry::MultiPolygon(geo::MultiPolygon(polygons.iter().map(polygon).collect()))
        }
        Geometry::Collection(elements) => {
            GeoGeometry::GeometryCollection(elements.iter().map(to_geo_geometry).collect())
        }
    }
}

fn has_lineal_component(geometry: &Geometry) -> bool {
    match geometry {
        Geometry::LineString(_) | Geometry::LinearRing(_) | Geometry::MultiLineString(_) => true,
        Geometry::Collection(elements) => elements.iter().any(has_lineal_component),
        _ => false,
    }
}

fn buffer_piece(first: GeoCoord<f64>, mut following: Vec<GeoCoord<f64>>) -> GeoPolygon<f64> {
    let mut coordinates = Vec::with_capacity(following.len().saturating_add(2));
    coordinates.push(first);
    coordinates.append(&mut following);
    coordinates.push(first);
    GeoPolygon::new(LineString::new(coordinates), Vec::new())
}

fn offset_point(point: GeoCoord<f64>, direction: GeoCoord<f64>, distance: f64) -> GeoCoord<f64> {
    GeoCoord {
        x: point.x - direction.y * distance,
        y: point.y + direction.x * distance,
    }
}

fn single_sided_join_piece(
    vertex: GeoCoord<f64>,
    incoming: GeoCoord<f64>,
    outgoing: GeoCoord<f64>,
    config: BufferConfig,
    segments: i32,
) -> Option<GeoPolygon<f64>> {
    let turn = incoming.x * outgoing.y - incoming.y * outgoing.x;
    let outside = (turn > 0.0 && config.distance < 0.0) || (turn < 0.0 && config.distance > 0.0);
    if !outside {
        return None;
    }

    let start = offset_point(vertex, incoming, config.distance);
    let end = offset_point(vertex, outgoing, config.distance);
    match config.join {
        Join::Bevel => Some(buffer_piece(vertex, vec![start, end])),
        Join::Round => {
            let dot = incoming.x * outgoing.x + incoming.y * outgoing.y;
            let sweep_angle = turn.atan2(dot);
            // The sweep is at most pi and `segments` is an i32, so the ceiling fits in u32.
            let step_count = (((sweep_angle.abs() / std::f64::consts::FRAC_PI_2)
                * f64::from(segments.max(1)))
            .ceil() as u32)
                .max(1);
            let start_angle = (start.y - vertex.y).atan2(start.x - vertex.x);
            let mut coordinates = Vec::new();
            coordinates.push(start);
            for step in 1..step_count {
                let fraction = f64::from(step) / f64::from(step_count);
                let sample_angle = start_angle + sweep_angle * fraction;
                let radius = config.distance.abs();
                coordinates.push(GeoCoord {
                    x: vertex.x + radius * sample_angle.cos(),
                    y: vertex.y + radius * sample_angle.sin(),
                });
            }
            coordinates.push(end);
            Some(buffer_piece(vertex, coordinates))
        }
        Join::Mitre => {
            let side = config.distance.signum();
            let first_normal = GeoCoord {
                x: -incoming.y * side,
                y: incoming.x * side,
            };
            let second_normal = GeoCoord {
                x: -outgoing.y * side,
                y: outgoing.x * side,
            };
            let bisector_sum = GeoCoord {
                x: first_normal.x + second_normal.x,
                y: first_normal.y + second_normal.y,
            };
            let bisector_length = bisector_sum.x.hypot(bisector_sum.y);
            let unit_bisector = GeoCoord {
                x: bisector_sum.x / bisector_length,
                y: bisector_sum.y / bisector_length,
            };
            let first_alignment = incoming.x * unit_bisector.x + incoming.y * unit_bisector.y;
            let second_alignment = outgoing.x * unit_bisector.x + outgoing.y * unit_bisector.y;
            let mitre_ratio = 1.0 / first_alignment.abs();
            if mitre_ratio > config.mitre_limit {
                let clip_distance = config.mitre_limit * config.distance.abs();
                let start_projection =
                    (start.x - vertex.x) * unit_bisector.x + (start.y - vertex.y) * unit_bisector.y;
                let end_projection =
                    (end.x - vertex.x) * unit_bisector.x + (end.y - vertex.y) * unit_bisector.y;
                let start_clip_distance = (clip_distance - start_projection) / first_alignment;
                let end_clip_distance = (clip_distance - end_projection) / second_alignment;
                let start_clip = GeoCoord {
                    x: start.x + incoming.x * start_clip_distance,
                    y: start.y + incoming.y * start_clip_distance,
                };
                let end_clip = GeoCoord {
                    x: end.x + outgoing.x * end_clip_distance,
                    y: end.y + outgoing.y * end_clip_distance,
                };
                Some(buffer_piece(vertex, vec![start, start_clip, end_clip, end]))
            } else {
                let mitre_distance = config.distance.abs() * mitre_ratio;
                let mitre = GeoCoord {
                    x: vertex.x + unit_bisector.x * mitre_distance,
                    y: vertex.y + unit_bisector.y * mitre_distance,
                };
                Some(buffer_piece(vertex, vec![start, mitre, end]))
            }
        }
    }
}

fn single_sided_line_pieces(
    coordinates: &[GeoCoord<f64>],
    config: BufferConfig,
    segments: i32,
) -> Vec<GeoPolygon<f64>> {
    if coordinates.len() < 2 || config.distance == 0.0 {
        return Vec::new();
    }

    let mut points = Vec::with_capacity(coordinates.len());
    for point in coordinates {
        if points.last() != Some(point) {
            points.push(*point);
        }
    }
    if points.len() < 2 {
        return Vec::new();
    }

    let edge_count = points.len() - 1;
    let closed = points
        .first()
        .zip(points.last())
        .is_some_and(|(first, last)| first == last);
    let vertex_count = if closed { edge_count } else { points.len() };
    let mut directions = Vec::with_capacity(edge_count);
    for (start, end) in points.iter().zip(points.iter().skip(1)) {
        let dx = end.x - start.x;
        let dy = end.y - start.y;
        let length = dx.hypot(dy);
        directions.push(GeoCoord {
            x: dx / length,
            y: dy / length,
        });
    }

    let mut pieces = Vec::new();
    for ((start, end), direction) in points
        .iter()
        .zip(points.iter().skip(1))
        .zip(directions.iter().copied())
    {
        let offset_start = offset_point(*start, direction, config.distance);
        let offset_end = offset_point(*end, direction, config.distance);
        pieces.push(buffer_piece(*start, vec![offset_start, offset_end, *end]));
    }

    if closed {
        for ((vertex, incoming), outgoing) in points
            .iter()
            .take(vertex_count)
            .zip(directions.iter().cycle().skip(vertex_count - 1))
            .zip(directions.iter().cycle())
        {
            if let Some(piece) =
                single_sided_join_piece(*vertex, *incoming, *outgoing, config, segments)
            {
                pieces.push(piece);
            }
        }
    } else {
        for ((vertex, incoming), outgoing) in points
            .iter()
            .skip(1)
            .zip(directions.iter())
            .zip(directions.iter().skip(1))
        {
            if let Some(piece) =
                single_sided_join_piece(*vertex, *incoming, *outgoing, config, segments)
            {
                pieces.push(piece);
            }
        }
    }
    pieces
}

fn collect_single_sided_buffer_pieces(
    geometry: &Geometry,
    config: BufferConfig,
    segments: i32,
    style: &BufferStyle<f64>,
    pieces: &mut Vec<GeoPolygon<f64>>,
) {
    match geometry {
        Geometry::Collection(elements) => {
            for element in elements {
                collect_single_sided_buffer_pieces(element, config, segments, style, pieces);
            }
        }
        _ => match to_geo_geometry(geometry) {
            GeoGeometry::LineString(line) => {
                pieces.extend(single_sided_line_pieces(&line.0, config, segments));
            }
            GeoGeometry::MultiLineString(lines) => {
                for line in lines {
                    pieces.extend(single_sided_line_pieces(&line.0, config, segments));
                }
            }
            other => pieces.extend(other.buffer_with_style(style.clone()).0),
        },
    }
}

fn single_sided_buffer(
    geometry: &Geometry,
    config: BufferConfig,
    segments: i32,
    style: &BufferStyle<f64>,
) -> GeoMultiPolygon<f64> {
    let mut pieces = Vec::new();
    collect_single_sided_buffer_pieces(geometry, config, segments, style, &mut pieces);
    let oriented_pieces: Vec<_> = pieces
        .into_iter()
        .map(|polygon| polygon.orient(Direction::Default))
        .collect();
    unary_union(&oriented_pieces)
}

/// `GEO.BUFFER`: buffer the input geometry or save a buffer configuration on the stack.
fn geobuffer(stack: &mut Stack) -> Result<()> {
    const NAME: &str = "GEO.BUFFER";
    let Value::Map(definition) = stack.pop()? else {
        return Err(fail(NAME, "expects a buffer definition map."));
    };
    let entries = definition.borrow();
    let config = buffer_config(&entries)?;
    let input_formats = [
        Format::Wkb,
        Format::Wkt,
        Format::GeoJson,
        Format::Gml,
        Format::Kml,
    ];
    let specified: Vec<_> = input_formats
        .into_iter()
        .filter_map(|format| {
            entries
                .get(&Value::from(format.key()))
                .map(|value| (format, value))
        })
        .collect();
    let [(format, value)] = specified.as_slice() else {
        if specified.is_empty() {
            let stored = Value::map(IndexMap::from([
                (Value::from("dist"), Value::Double(config.distance)),
                (
                    Value::from("segments"),
                    Value::Long(i64::from(config.segments)),
                ),
                (
                    Value::from("cap"),
                    Value::from(match config.cap {
                        Cap::Round => "ROUND",
                        Cap::Square => "SQUARE",
                        Cap::Flat => "FLAT",
                    }),
                ),
                (
                    Value::from("join"),
                    Value::from(match config.join {
                        Join::Round => "ROUND",
                        Join::Bevel => "BEVEL",
                        Join::Mitre => "MITRE",
                    }),
                ),
                (Value::from("limit"), Value::Double(config.mitre_limit)),
                (
                    Value::from("singlesided"),
                    Value::Boolean(config.single_sided),
                ),
            ]));
            stack.set_attribute("geo.buffer", Some(stored));
            return Ok(());
        }
        return Err(fail(
            NAME,
            "only one of 'wkb', 'wkt', 'geojson', 'gml' or 'kml' can be specified.",
        ));
    };

    let Some(read) = format.read(value) else {
        let expected = match format {
            Format::Wkb => "expects WKB to be of type BYTES.",
            Format::Wkt => "expects WKT to be of type STRING.",
            Format::GeoJson => "expects GeoJSON to be of type STRING.",
            Format::Gml => "expects GML to be of type STRING.",
            Format::Kml => "expects KML to be of type STRING.",
        };
        return Err(fail(NAME, expected));
    };
    let error_context = match format {
        Format::Wkb => "expects valid WKB BYTES.",
        Format::Wkt => "expects a valid WKT STRING.",
        Format::GeoJson => "expects a valid GeoJSON STRING.",
        Format::Gml => "expects a valid GML STRING.",
        Format::Kml => "expects a valid KML STRING.",
    };
    let geometry = read.map_err(|error| fail_with_cause(NAME, error_context, error))?;
    let geometry = geometry.ok_or(Error::NullPointer)?;
    if geometry.is_empty() {
        use crate::jts::geometry::{Polygon, Ring};
        let empty = Geometry::Polygon(Polygon::with_shell(Ring::closed(Vec::new()), Vec::new()));
        stack.push(format.write(&empty)?);
        return Ok(());
    }
    // JTS treats non-positive quadrant segment counts as its default (8).
    let segments = if config.segments <= 0 {
        8
    } else {
        config.segments
    };
    let angle = std::f64::consts::PI / (2.0 * f64::from(segments));
    let cap = match config.cap {
        Cap::Round => LineCap::Round(angle),
        Cap::Square => LineCap::Square,
        Cap::Flat => LineCap::Butt,
    };
    let join = match config.join {
        Join::Round => LineJoin::Round(angle),
        Join::Bevel => LineJoin::Bevel,
        Join::Mitre => LineJoin::Miter(config.mitre_limit),
    };
    let style = BufferStyle::new(config.distance)
        .line_cap(cap)
        .line_join(join);
    let buffered = if config.single_sided && has_lineal_component(&geometry) {
        single_sided_buffer(&geometry, config, segments, &style)
    } else {
        to_geo_geometry(&geometry).buffer_with_style(style)
    };
    let polygons: Vec<_> = buffered
        .0
        .into_iter()
        .map(|polygon| {
            use crate::jts::geometry::{Coord, Polygon, Ring};
            let convert_ring = |line: LineString<f64>| {
                Ring::closed(
                    line.0
                        .into_iter()
                        .map(|c| Coord {
                            x: c.x,
                            y: c.y,
                            z: None,
                        })
                        .collect(),
                )
            };
            Polygon::with_shell(
                convert_ring(polygon.exterior().clone()),
                polygon
                    .interiors()
                    .iter()
                    .cloned()
                    .map(convert_ring)
                    .collect(),
            )
        })
        .collect();
    let output = match polygons.as_slice() {
        [] => {
            use crate::jts::geometry::{Polygon, Ring};
            Geometry::Polygon(Polygon::with_shell(Ring::closed(Vec::new()), Vec::new()))
        }
        [polygon] => Geometry::Polygon(polygon.clone()),
        _ => Geometry::MultiPolygon(polygons),
    };
    stack.push(format.write(&output)?);
    Ok(())
}

/// `TOGEOJSON.toGeometry`: the geometry in a `BYTES` (WKB) or a `STRING` (GeoJSON, GML, KML or
/// WKT, told by the first characters), `None` when the reader returns `null`.
///
/// # Errors
///
/// [`GeometryError::UnknownFormat`] for any other value.
fn to_geometry(object: &Value) -> Result<Option<Geometry>> {
    match object {
        Value::Bytes(bytes) => wkb::read(bytes).map(Some),
        Value::String(text) => {
            // `String.trim`: every character up to the space.
            let text = text.trim_matches(|c| c <= ' ');
            if text.starts_with('{') {
                geojson::read(text).map(Some)
            } else if text.starts_with("<gml") {
                gml::read(text, Dialect::Gml).map(Some)
            } else if text.starts_with('<') {
                gml::read(text, Dialect::Kml).map(Some)
            } else {
                wkt::read(text)
            }
        }
        _ => Err(GeometryError::UnknownFormat.into()),
    }
}

/// Read an object as a geometry and write it, the failures worded as Warp 10 does: `expected`
/// for a value that is not a geometry text, `was given invalid input.` for the others.
fn write_object(
    stack: &mut Stack,
    name: &str,
    expected: &str,
    object: &Value,
    write: fn(Option<Geometry>) -> Result<Value>,
) -> Result<()> {
    let written = to_geometry(object).and_then(write);
    match written {
        Ok(value) => {
            stack.push(value);
            Ok(())
        }
        Err(err @ Error::Geometry(GeometryError::UnknownFormat)) => {
            Err(fail_with_cause(name, expected, err))
        }
        Err(err) => Err(fail_with_cause(name, "was given invalid input.", err)),
    }
}

/// What `->WKT` and `->WKB` do: a `GEOSHAPE`, or a `BOOLEAN` and a `GEOSHAPE`, is made a
/// GeoJSON first (as `->GEOJSON` does), then the object on top is read and written.
fn export(
    stack: &mut Stack,
    name: &str,
    expected: &str,
    write: fn(Option<Geometry>) -> Result<Value>,
) -> Result<()> {
    let mut object = stack.pop()?;
    if matches!(object, Value::GeoShape(_) | Value::Boolean(_)) {
        object = Value::from(shape_to_text(stack, name, object)?);
    }
    write_object(stack, name, expected, &object, write)
}

/// `TOGEOJSON` on a `GEOSHAPE`, or on a `BOOLEAN` (every cell) and the `GEOSHAPE` under it:
/// `top` is the value popped, the shape is under it when it is a `BOOLEAN`.
fn shape_to_text(stack: &mut Stack, name: &str, top: Value) -> Result<String> {
    let (all_cells, shape) = match top {
        Value::Boolean(flag) => (flag, stack.pop()?),
        shape => (false, shape),
    };
    let Value::GeoShape(shape) = shape else {
        return Err(fail(
            name,
            "operates on a GEOSHAPE when first given a BOOLEAN.",
        ));
    };
    shape_to_geojson(shape.cells(), all_cells)
}

/// `->WKT`: the WKT of a `GEOSHAPE` or of a geometry.
fn towkt(stack: &mut Stack) -> Result<()> {
    export(
        stack,
        "->WKT",
        "expects a GEOSHAPE, a GeoJSON STRING, a GML STRING, a KML STRING or WKB BYTES.",
        |geometry| {
            Ok(Value::from(wkt::write(
                &geometry.ok_or(Error::NullPointer)?,
            )?))
        },
    )
}

/// `->WKB`: the WKB of a `GEOSHAPE` or of a geometry.
fn towkb(stack: &mut Stack) -> Result<()> {
    export(
        stack,
        "->WKB",
        "expects a GEOSHAPE, a WKT STRING, a GML STRING, a KML STRING or a GeoJSON STRING.",
        |geometry| {
            let geometry = geometry.ok_or(GeometryError::UnknownGeometryType)?;
            Ok(Value::Bytes(Rc::from(wkb::write(&geometry)?)))
        },
    )
}

/// `->GML`: the GML of a `GEOSHAPE` or of a geometry.
fn togml(stack: &mut Stack) -> Result<()> {
    export(
        stack,
        "->GML",
        "expects a GEOSHAPE, a WKT STRING, a GeoJSON STRING, a KML STRING or a GeoJSON STRING.",
        |geometry| {
            Ok(Value::from(gml::write(
                &geometry.ok_or(Error::NullPointer)?,
                Dialect::Gml,
            )?))
        },
    )
}

/// `->KML`: the KML of a `GEOSHAPE` or of a geometry.
fn tokml(stack: &mut Stack) -> Result<()> {
    export(
        stack,
        "->KML",
        "expects a GEOSHAPE, a WKT STRING, a GeoJSON STRING, a KML STRING or a GeoJSON STRING.",
        |geometry| {
            Ok(Value::from(gml::write(
                &geometry.ok_or(Error::NullPointer)?,
                Dialect::Kml,
            )?))
        },
    )
}

/// `->GEOJSON`: the GeoJSON of a `GEOSHAPE` or of a geometry.
fn togeojson(stack: &mut Stack) -> Result<()> {
    const NAME: &str = "->GEOJSON";
    let object = stack.pop()?;
    if matches!(object, Value::GeoShape(_) | Value::Boolean(_)) {
        let json = shape_to_text(stack, NAME, object)?;
        stack.push(Value::from(json));
        return Ok(());
    }
    write_object(
        stack,
        NAME,
        "expects a GEOSHAPE, a WKT STRING, a GML STRING, a KML STRING or WKB BYTES.",
        &object,
        |geometry| {
            Ok(Value::from(geojson::write(
                &geometry.ok_or(Error::NullPointer)?,
            )?))
        },
    )
}

#[cfg(test)]
mod geometry_conversion_tests {
    use super::to_geo_geometry;
    use crate::jts::geometry::{Coord, Geometry, Ring};

    #[test]
    fn empty_and_optional_geometries_convert_to_nan_points_or_empty_lines() {
        let empty_point = to_geo_geometry(&Geometry::Point(None));
        assert!(matches!(
            empty_point,
            geo::Geometry::Point(point) if point.0.x.is_nan() && point.0.y.is_nan()
        ));

        let empty_ring = to_geo_geometry(&Geometry::LinearRing(Ring::closed(Vec::new())));
        assert!(matches!(empty_ring, geo::Geometry::LineString(line) if line.0.is_empty()));

        let empty_member = to_geo_geometry(&Geometry::MultiPoint(vec![None]));
        assert!(matches!(
            empty_member,
            geo::Geometry::MultiPoint(points)
                if points.0.len() == 1 && points.0[0].0.x.is_nan() && points.0[0].0.y.is_nan()
        ));

        let coordinate = Coord::new(1.0, 2.0, None).expect("finite coordinate");
        assert!(matches!(
            to_geo_geometry(&Geometry::Point(Some(coordinate))),
            geo::Geometry::Point(point)
                if (point.0.x - 1.0).abs() < f64::EPSILON
                    && (point.0.y - 2.0).abs() < f64::EPSILON
        ));
    }
}
