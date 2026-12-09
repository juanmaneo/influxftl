// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::stack::Stack;
use crate::tests::{assert_fails, top};
use crate::value::Value;

#[test]
fn reads_and_writes_each_supported_geometry_format() {
    let Value::String(wkt) = top("{ 'wkt' 'POINT (0 0)' 'dist' 1.0 } GEO.BUFFER") else {
        panic!("wkt input must produce a string");
    };
    assert!(wkt.starts_with("POLYGON ("));

    let Value::String(geojson) =
        top(r#"{ 'geojson' '{"type":"Point","coordinates":[0,0]}' 'dist' 1.0 } GEO.BUFFER"#)
    else {
        panic!("geojson input must produce a string");
    };
    assert!(geojson.contains("\"type\":\"Polygon\""));

    let Value::String(gml) = top(
        "{ 'gml' '<gml:Point><gml:coordinates>0,0</gml:coordinates></gml:Point>' 'dist' 1.0 } GEO.BUFFER",
    ) else {
        panic!("gml input must produce a string");
    };
    assert!(gml.contains("Polygon"));

    let Value::String(kml) =
        top("{ 'kml' '<Point><coordinates>0,0</coordinates></Point>' 'dist' 1.0 } GEO.BUFFER")
    else {
        panic!("kml input must produce a string");
    };
    assert!(kml.contains("Polygon"));

    let Value::Bytes(wkb) =
        top("'POINT (0 0)' ->WKB 'input' STORE { 'wkb' $input 'dist' 1.0 } GEO.BUFFER")
    else {
        panic!("wkb input must produce bytes");
    };
    assert!(!wkb.is_empty());
}

#[test]
fn applies_default_distance_and_buffer_styles() {
    let default = top("{ 'wkt' 'POINT (0 0)' } GEO.BUFFER");
    let one_meter = top("{ 'wkt' 'POINT (0 0)' 'mdist' 1.0 } GEO.BUFFER");
    let two_meters = top("{ 'wkt' 'POINT (0 0)' 'mdist' 2.0 } GEO.BUFFER");
    assert_eq!(default, one_meter);
    assert_ne!(default, two_meters);
    assert_eq!(
        top("{ 'wkt' 'POINT (0 0)' 'dist' 1.0 'mdist' 2.0 } GEO.BUFFER"),
        top("{ 'wkt' 'POINT (0 0)' 'dist' 1.0 } GEO.BUFFER")
    );

    let round = top("{ 'wkt' 'LINESTRING (0 0, 4 0)' 'dist' 1.0 } GEO.BUFFER");
    let square = top(
        "{ 'wkt' 'LINESTRING (0 0, 4 0)' 'dist' 1.0 'cap' 'SQUARE' 'join' 'BEVEL' 'segments' 4 } GEO.BUFFER",
    );
    let flat = top(
        "{ 'wkt' 'LINESTRING (0 0, 4 0)' 'dist' 1.0 'cap' 'FLAT' 'join' 'MITRE' 'limit' 2.0 } GEO.BUFFER",
    );
    assert_ne!(round, square);
    assert_ne!(square, flat);

    let zero_distance = top("{ 'wkt' 'POINT (0 0)' 'dist' 0 } GEO.BUFFER");
    let negative_distance = top("{ 'wkt' 'POINT (0 0)' 'dist' -1 } GEO.BUFFER");
    assert_eq!(zero_distance, Value::from("POLYGON EMPTY"));
    assert_eq!(negative_distance, Value::from("POLYGON EMPTY"));

    let zero_segments = top("{ 'wkt' 'POINT (0 0)' 'segments' 0 } GEO.BUFFER");
    let negative_segments = top("{ 'wkt' 'POINT (0 0)' 'segments' -2 } GEO.BUFFER");
    assert_eq!(zero_segments, top("{ 'wkt' 'POINT (0 0)' } GEO.BUFFER"));
    assert_eq!(negative_segments, zero_segments);
}

#[test]
fn stores_a_deferred_buffer_configuration_on_the_stack() {
    let mut stack = Stack::new();
    stack
        .exec_checked("{ 'mdist' 10 'segments' 4 'cap' 'SQUARE' 'join' 'BEVEL' } GEO.BUFFER")
        .unwrap();
    assert_eq!(stack.depth(), 0);
    let Some(Value::Map(config)) = stack.attribute("geo.buffer") else {
        panic!("deferred configuration should be stored on the stack");
    };
    let config = config.borrow();
    assert_eq!(config.get(&Value::from("segments")), Some(&Value::Long(4)));
    assert_eq!(
        config.get(&Value::from("cap")),
        Some(&Value::from("SQUARE"))
    );
    let Some(Value::Double(distance)) = config.get(&Value::from("dist")) else {
        panic!("normalized distance should be stored");
    };
    assert!((*distance - 10.0 / (1852.0 * 60.0)).abs() < 1e-15);
}

#[test]
fn matches_oracle_option_parsing_and_geometry_types() {
    assert_fails(
        "1 GEO.BUFFER",
        "GEO.BUFFER expects a buffer definition map.",
    );
    assert_fails("{ 'dist' 'far' } GEO.BUFFER", "For input string: \"far\"");
    assert_fails(
        "{ 'segments' 'many' } GEO.BUFFER",
        "For input string: \"many\"",
    );
    assert_fails(
        "{ 'wkt' 'POINT (0 0)' 'wkb' 'bad' } GEO.BUFFER",
        "only one of 'wkb', 'wkt', 'geojson', 'gml' or 'kml' can be specified.",
    );
    assert_fails(
        "{ 'wkt' 1 } GEO.BUFFER",
        "GEO.BUFFER expects WKT to be of type STRING.",
    );
    assert_fails(
        "{ 'wkt' 'not a geometry' } GEO.BUFFER",
        "GEO.BUFFER expects a valid WKT STRING.",
    );

    let mut stack = Stack::new();
    stack
        .exec_checked(
            "{ 'segments' 0 'cap' 'BEVEL' 'join' 'SQUARE' 'limit' 0 'singlesided' 1 } GEO.BUFFER",
        )
        .unwrap();
    assert_eq!(stack.depth(), 0);

    let Value::String(empty) = top("{ 'wkt' 'POINT EMPTY' } GEO.BUFFER") else {
        panic!("empty point buffer must produce WKT");
    };
    assert_eq!(empty.as_ref(), "POLYGON EMPTY");

    let Value::String(point) = top("{ 'wkt' 'POINT (0 0)' 'singlesided' true } GEO.BUFFER") else {
        panic!("single-sided option on a point must produce a buffer");
    };
    assert!(point.starts_with("POLYGON ("));

    assert!(matches!(
        top("{ 'wkt' 'LINESTRING (0 0, 1 0)' 'singlesided' true } GEO.BUFFER"),
        Value::String(text) if text.starts_with("POLYGON (")
    ));
}
