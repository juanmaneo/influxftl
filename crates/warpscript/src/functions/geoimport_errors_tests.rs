// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! The `<` texts that `->WKB` reads as GML or KML, and the failures Warp 10 reports for them:
//! a root that is not a geometry is a `NullPointerException`, and truncated XML is a SAX error.
//! The more detailed cases are in `geoimport_gml_tests`.

use crate::error::compat::exception_class;
use crate::stack::Stack;
use crate::tests::{assert_fails, fail, top};
use crate::value::Value;

#[test]
fn kml_root_that_is_not_a_geometry_is_a_null_pointer() {
    let error = fail("'<kml/>' ->WKB");
    assert_eq!(
        exception_class(error.root_cause()),
        "java.lang.NullPointerException"
    );
}

#[test]
fn truncated_xml_is_a_sax_parse_error() {
    let error = fail("'<' ->WKB");
    assert_eq!(
        exception_class(error.root_cause()),
        "org.xml.sax.SAXParseException"
    );
}

#[test]
fn geo_buffer_accepts_empty_and_collection_geometries() {
    assert_eq!(
        top("{ 'wkt' 'POINT EMPTY' } GEO.BUFFER"),
        Value::from("POLYGON EMPTY")
    );
    assert!(
        matches!(
            top("{ 'wkt' 'GEOMETRYCOLLECTION (POINT (0 0), LINESTRING (2 0, 3 0))' 'dist' 1 } GEO.BUFFER"),
            Value::String(text) if text.starts_with("MULTIPOLYGON (")
        ),
        "buffering a collection with separated point and line components should return multiple polygons"
    );
}

#[test]
fn geo_buffer_reads_each_non_wkt_geometry_variant() {
    assert!(
        matches!(
            top("{ 'wkt' 'MULTIPOINT ((0 0), (10 10))' 'dist' 1 } GEO.BUFFER"),
            Value::String(text) if text.starts_with("MULTIPOLYGON (")
        ),
        "buffering a multipoint should produce multiple polygons"
    );
    assert!(
        matches!(
            top("{ 'wkt' 'MULTILINESTRING ((0 0, 1 0), (10 10, 11 10))' 'dist' 1 } GEO.BUFFER"),
            Value::String(text) if text.starts_with("MULTIPOLYGON (")
        ),
        "buffering a multilinestring should produce multiple polygons"
    );
    assert!(
        matches!(
            top("{ 'wkt' 'MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)), ((10 10, 11 10, 11 11, 10 10)))' 'dist' 1 } GEO.BUFFER"),
            Value::String(text) if text.starts_with("MULTIPOLYGON (")
        ),
        "buffering a multipolygon should preserve multiple polygon components"
    );
}

#[test]
fn geo_buffer_buffers_a_polygon() {
    assert!(
        matches!(top("{ 'wkt' 'POLYGON ((0 0, 2 0, 2 2, 0 0))' 'dist' 1 } GEO.BUFFER"), Value::String(text) if text.starts_with("POLYGON (")),
        "buffering a polygon should produce a polygon"
    );
}

#[test]
fn geo_buffer_buffers_single_sided_collection_with_line() {
    assert!(
        matches!(
            top("{ 'wkt' 'GEOMETRYCOLLECTION (POINT (0 0), LINESTRING (2 0, 3 0))' 'singlesided' true } GEO.BUFFER"),
            Value::String(text) if text.starts_with("MULTIPOLYGON (")
        ),
        "a mixed collection should buffer both its point and its line"
    );
}

#[test]
fn geo_buffer_parses_deferred_flat_and_mitre_options() {
    let mut stack = Stack::new();
    stack
        .exec_checked("{ 'cap' 'FLAT' 'join' 'MITRE' 'limit' 2 } GEO.BUFFER")
        .expect("valid deferred buffer options should be accepted");
    let Some(Value::Map(config)) = stack.attribute("geo.buffer") else {
        panic!("deferred buffer options should be stored on the stack");
    };
    let config = config.borrow();
    assert_eq!(
        config.get(&Value::from("cap")),
        Some(&Value::from("FLAT")),
        "the deferred cap should preserve FLAT"
    );
    assert_eq!(
        config.get(&Value::from("join")),
        Some(&Value::from("MITRE")),
        "the deferred join should preserve MITRE"
    );
}

#[test]
fn geo_buffer_rejects_wrong_input_types_for_each_format() {
    assert_fails("{ 'wkb' 1 } GEO.BUFFER", "expects WKB to be of type BYTES.");
    assert_fails(
        "{ 'geojson' 1 } GEO.BUFFER",
        "expects GeoJSON to be of type STRING.",
    );
    assert_fails(
        "{ 'gml' 1 } GEO.BUFFER",
        "expects GML to be of type STRING.",
    );
    assert_fails(
        "{ 'kml' 1 } GEO.BUFFER",
        "expects KML to be of type STRING.",
    );
}

#[test]
fn geo_buffer_applies_flat_caps_to_lines() {
    // The oracle emits the same rectangle with the ring starting at the other endpoint.
    assert_eq!(
        top(
            "{ 'wkt' 'LINESTRING (0 0, 2 0)' 'dist' 1 'cap' 'FLAT' 'join' 'BEVEL' 'segments' 2 } GEO.BUFFER"
        ),
        Value::from("POLYGON ((0 1, 0 -1, 2 -1, 2 1, 0 1))"),
    );
}
