// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public compatibility tests for `GEO.BUFFER`'s single-sided line behavior.

use std::error::Error;
use std::io;

use warpscript::jts::geometry::{Envelope, Geometry, Polygon};
use warpscript::jts::wkt;
use warpscript::{Stack, Value};

fn buffered(script: &str) -> Result<Geometry, Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked(script)?;
    let Value::String(text) = stack.pop()? else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "GEO.BUFFER should return WKT for WKT input",
        )
        .into());
    };
    wkt::read(&text)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "GEO.BUFFER should return a geometry",
        )
        .into()
    })
}

fn polygons(geometry: &Geometry) -> Vec<&Polygon> {
    match geometry {
        Geometry::Polygon(polygon) => vec![polygon],
        Geometry::MultiPolygon(multi_polygons) => multi_polygons.iter().collect(),
        _ => Vec::new(),
    }
}

fn polygon_envelopes(geometry: &Geometry) -> Vec<Envelope> {
    polygons(geometry)
        .into_iter()
        .filter_map(|polygon| Envelope::of(polygon.shell().coords()))
        .collect()
}

fn has_envelope(geometry: &Geometry, expected: Envelope) -> bool {
    polygon_envelopes(geometry).iter().any(|actual| {
        (actual.min_x - expected.min_x).abs() < 1e-8
            && (actual.max_x - expected.max_x).abs() < 1e-8
            && (actual.min_y - expected.min_y).abs() < 1e-8
            && (actual.max_y - expected.max_y).abs() < 1e-8
    })
}

fn has_shell_coordinate(geometry: &Geometry, x: f64, y: f64) -> bool {
    polygons(geometry).into_iter().any(|polygon| {
        polygon
            .shell()
            .coords()
            .iter()
            .any(|coordinate| (coordinate.x - x).abs() < 1e-7 && (coordinate.y - y).abs() < 1e-7)
    })
}

fn assert_bounds(geometry: &Geometry, expected: Envelope) -> Result<(), Box<dyn Error>> {
    let actual = geometry.envelope().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "buffered geometry has no envelope",
        )
    })?;
    assert!(
        (actual.min_x - expected.min_x).abs() < 1e-8,
        "min_x: {actual:?}"
    );
    assert!(
        (actual.max_x - expected.max_x).abs() < 1e-8,
        "max_x: {actual:?}"
    );
    assert!(
        (actual.min_y - expected.min_y).abs() < 1e-8,
        "min_y: {actual:?}"
    );
    assert!(
        (actual.max_y - expected.max_y).abs() < 1e-8,
        "max_y: {actual:?}"
    );
    Ok(())
}

#[test]
fn signed_distance_and_direction_choose_the_buffered_side_with_flat_ends()
-> Result<(), Box<dyn Error>> {
    let forward_left = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0)' 'dist' 1 'cap' 'ROUND' 'singlesided' true } GEO.BUFFER",
    )?;
    let forward_right = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0)' 'dist' -1 'cap' 'SQUARE' 'singlesided' true } GEO.BUFFER",
    )?;
    let reverse_left =
        buffered("{ 'wkt' 'LINESTRING (2 0, 0 0)' 'dist' 1 'singlesided' true } GEO.BUFFER")?;

    assert_bounds(
        &forward_left,
        Envelope {
            min_x: 0.0,
            max_x: 2.0,
            min_y: 0.0,
            max_y: 1.0,
        },
    )?;
    assert_bounds(
        &forward_right,
        Envelope {
            min_x: 0.0,
            max_x: 2.0,
            min_y: -1.0,
            max_y: 0.0,
        },
    )?;
    assert_bounds(
        &reverse_left,
        Envelope {
            min_x: 0.0,
            max_x: 2.0,
            min_y: -1.0,
            max_y: 0.0,
        },
    )?;
    assert_eq!(
        forward_left,
        buffered(
            "{ 'wkt' 'LINESTRING (0 0, 2 0)' 'dist' 1 'cap' 'SQUARE' 'singlesided' true } GEO.BUFFER"
        )?,
        "single-sided buffers have flat ends regardless of cap style"
    );

    let zero_distance =
        buffered("{ 'wkt' 'LINESTRING (0 0, 2 0)' 'dist' 0 'singlesided' true } GEO.BUFFER")?;
    assert!(zero_distance.is_empty());
    Ok(())
}

#[test]
fn outside_turns_use_bevel_round_mitre_and_clipped_mitre_joins() -> Result<(), Box<dyn Error>> {
    let bevel = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 -2)' 'dist' 1 'join' 'BEVEL' 'singlesided' true } GEO.BUFFER",
    )?;
    let round = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 -2)' 'dist' 1 'join' 'ROUND' 'segments' 2 'singlesided' true } GEO.BUFFER",
    )?;
    let mitre = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 -2)' 'dist' 1 'join' 'MITRE' 'limit' 2 'singlesided' true } GEO.BUFFER",
    )?;
    let clipped_mitre = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 -2)' 'dist' 1 'join' 'MITRE' 'limit' 1 'singlesided' true } GEO.BUFFER",
    )?;

    assert!(has_shell_coordinate(&bevel, 3.0, 0.0));
    assert!(!has_shell_coordinate(&bevel, 3.0, 1.0));
    assert!(has_shell_coordinate(
        &round,
        2.0 + std::f64::consts::FRAC_1_SQRT_2,
        std::f64::consts::FRAC_1_SQRT_2
    ));
    assert!(has_shell_coordinate(&mitre, 3.0, 1.0));
    let clipped_offset = std::f64::consts::SQRT_2 - 1.0;
    assert!(has_shell_coordinate(
        &clipped_mitre,
        2.0 + clipped_offset,
        1.0
    ));
    assert!(has_shell_coordinate(&clipped_mitre, 3.0, clipped_offset));
    Ok(())
}

#[test]
fn multilines_keep_member_directions_and_closed_lines_wrap_the_join() -> Result<(), Box<dyn Error>>
{
    let multiline = buffered(
        "{ 'wkt' 'MULTILINESTRING ((0 0, 2 0), (10 0, 10 2))' 'dist' 1 'singlesided' true } GEO.BUFFER",
    )?;
    let envelopes = polygon_envelopes(&multiline);
    assert_eq!(envelopes.len(), 2);
    assert!(has_envelope(
        &multiline,
        Envelope {
            min_x: 0.0,
            max_x: 2.0,
            min_y: 0.0,
            max_y: 1.0,
        }
    ));
    assert!(has_envelope(
        &multiline,
        Envelope {
            min_x: 9.0,
            max_x: 10.0,
            min_y: 0.0,
            max_y: 2.0,
        }
    ));

    let closed = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 2, 0 2, 0 0)' 'dist' -0.5 'join' 'MITRE' 'singlesided' true } GEO.BUFFER",
    )?;
    assert_bounds(
        &closed,
        Envelope {
            min_x: -0.5,
            max_x: 2.5,
            min_y: -0.5,
            max_y: 2.5,
        },
    )?;
    let closed_polygons = polygons(&closed);
    let [polygon] = closed_polygons.as_slice() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the closed line's outside buffer should be one polygon",
        )
        .into());
    };
    assert_eq!(polygon.holes().len(), 1);

    let closed_inside = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 2, 0 2, 0 0)' 'dist' 0.5 'join' 'MITRE' 'singlesided' true } GEO.BUFFER",
    )?;
    assert_bounds(
        &closed_inside,
        Envelope {
            min_x: 0.0,
            max_x: 2.0,
            min_y: 0.0,
            max_y: 2.0,
        },
    )?;
    let closed_inside_polygons = polygons(&closed_inside);
    let [inside_polygon] = closed_inside_polygons.as_slice() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the closed line's inside buffer should be one polygon",
        )
        .into());
    };
    assert_eq!(inside_polygon.holes().len(), 1);
    Ok(())
}

#[test]
fn mixed_collections_buffer_lineal_and_non_lineal_members_separately() -> Result<(), Box<dyn Error>>
{
    let mixed = buffered(
        "{ 'wkt' 'GEOMETRYCOLLECTION (POINT (10 0), LINESTRING (0 0, 2 0))' 'dist' 1 'singlesided' true } GEO.BUFFER",
    )?;
    assert_eq!(polygon_envelopes(&mixed).len(), 2);
    assert!(has_envelope(
        &mixed,
        Envelope {
            min_x: 0.0,
            max_x: 2.0,
            min_y: 0.0,
            max_y: 1.0,
        }
    ));
    assert!(has_envelope(
        &mixed,
        Envelope {
            min_x: 9.0,
            max_x: 11.0,
            min_y: -1.0,
            max_y: 1.0,
        }
    ));

    let point_with_option =
        buffered("{ 'wkt' 'POINT (10 0)' 'dist' 1 'singlesided' true } GEO.BUFFER")?;
    let point_without_option = buffered("{ 'wkt' 'POINT (10 0)' 'dist' 1 } GEO.BUFFER")?;
    assert_eq!(point_with_option, point_without_option);
    Ok(())
}

#[test]
fn inside_turns_and_repeated_coordinates_are_handled() -> Result<(), Box<dyn Error>> {
    let inside_turn = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 2)' 'dist' 1 'join' 'MITRE' 'singlesided' true } GEO.BUFFER",
    )?;
    assert_bounds(
        &inside_turn,
        Envelope {
            min_x: 0.0,
            max_x: 2.0,
            min_y: 0.0,
            max_y: 2.0,
        },
    )?;

    let repeated_vertices = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 0 0, 2 0, 2 0, 4 0)' 'dist' 1 'singlesided' true } GEO.BUFFER",
    )?;
    let normalized_line =
        buffered("{ 'wkt' 'LINESTRING (0 0, 2 0, 4 0)' 'dist' 1 'singlesided' true } GEO.BUFFER")?;
    assert_eq!(repeated_vertices, normalized_line);

    let degenerate =
        buffered("{ 'wkt' 'LINESTRING (0 0, 0 0)' 'dist' 1 'singlesided' true } GEO.BUFFER")?;
    assert!(degenerate.is_empty());
    Ok(())
}

#[test]
fn linear_ring_is_buffered_as_a_directed_line() -> Result<(), Box<dyn Error>> {
    let ring = buffered(
        "{ 'wkt' 'LINEARRING (0 0, 2 0, 2 -2, 0 0)' 'dist' 1 'singlesided' true } GEO.BUFFER",
    )?;
    let line = buffered(
        "{ 'wkt' 'LINESTRING (0 0, 2 0, 2 -2, 0 0)' 'dist' 1 'singlesided' true } GEO.BUFFER",
    )?;
    assert_eq!(ring, line);
    Ok(())
}
