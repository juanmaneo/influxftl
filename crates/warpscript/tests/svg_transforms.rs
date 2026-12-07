// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public-API tests for affine transforms in SVG shape documents.

use warpscript::Error;
use warpscript::error::processing::ProcessingError;
use warpscript::processing::shape::Shape;
use warpscript::processing::svg::{self, SvgError};

fn rect_document(transform: &str) -> String {
    format!(
        r#"<svg width="8" height="8"><rect x="1" y="0" width="2" height="1" transform="{transform}"/></svg>"#
    )
}

fn bounds(shape: &Shape) -> Option<([f32; 2], [f32; 2])> {
    let piece = shape.pieces.first()?;
    let ring = piece.outline.fill.first()?;
    Some(ring.iter().fold(
        ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]),
        |(low, high), point| {
            (
                [low[0].min(point[0]), low[1].min(point[1])],
                [high[0].max(point[0]), high[1].max(point[1])],
            )
        },
    ))
}

fn assert_bounds(shape: &Shape, expected_low: [f32; 2], expected_high: [f32; 2]) {
    let actual_bounds = bounds(shape);
    assert!(
        actual_bounds.is_some(),
        "the rectangle should have a filled ring"
    );
    let Some((low, high)) = actual_bounds else {
        return;
    };
    for (actual, expected) in low.into_iter().zip(expected_low) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "minimum coordinate should be {expected}, not {actual}"
        );
    }
    for (actual, expected) in high.into_iter().zip(expected_high) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "maximum coordinate should be {expected}, not {actual}"
        );
    }
}

#[test]
fn affine_transform_functions_change_all_rectangle_coordinates() {
    let cases = [
        ("matrix(2 0 0 3 4 5)", [6.0, 5.0], [10.0, 8.0]),
        ("translate(3,4)", [4.0, 4.0], [6.0, 5.0]),
        ("scale(2)", [2.0, 0.0], [6.0, 2.0]),
        ("rotate(90)", [-1.0, 1.0], [0.0, 3.0]),
        ("rotate(90 2 1)", [2.0, 0.0], [3.0, 2.0]),
        ("skewX(45)", [1.0, 0.0], [4.0, 1.0]),
        ("skewY(45)", [1.0, 1.0], [3.0, 4.0]),
    ];
    for (transform, expected_low, expected_high) in cases {
        let document = rect_document(transform);
        let shape = svg::parse(&document).expect("the transform should be supported");
        assert_bounds(&shape, expected_low, expected_high);
    }
}

#[test]
fn transform_lists_and_nested_groups_compose_parent_before_child() {
    let listed = svg::parse(&rect_document("translate(10 0) scale(2)"))
        .expect("the transform list should be supported");
    assert_bounds(&listed, [12.0, 0.0], [16.0, 2.0]);

    let nested = svg::parse(
        r#"<svg width="8" height="8"><g transform="translate(10 0)"><rect x="1" y="0" width="2" height="1" transform="scale(2)"/></g></svg>"#,
    )
    .expect("the group and rectangle transforms should be supported");
    assert_bounds(&nested, [12.0, 0.0], [16.0, 2.0]);
}

#[test]
fn stroke_width_follows_nested_and_view_box_scales() {
    let shape = svg::parse(
        r#"<svg width="6" height="6" viewBox="0 0 2 2"><g transform="scale(2)"><rect x="0" y="0" width="1" height="1" stroke="black" stroke-width="2"/></g></svg>"#,
    )
    .expect("the transformed stroked rectangle should be supported");
    let piece = shape.pieces.first();
    assert!(piece.is_some(), "the rectangle should produce one piece");
    if let Some(piece) = piece {
        assert!(
            (piece.stroke_weight - 12.0).abs() < 1e-4,
            "stroke weight should scale to 12, not {}",
            piece.stroke_weight
        );
    }
}

#[test]
fn malformed_transform_lists_are_refused() {
    for transform in [
        "matrix(1, 0, 0, 1, 0)",
        "translate(1,,2)",
        "rotate(90, 0)",
        "warp(1)",
        "translate(1",
        "translate(1),,scale(2)",
    ] {
        let document = rect_document(transform);
        let result = svg::parse(&document);
        assert!(
            matches!(
                &result,
                Err(Error::Processing(ProcessingError::Svg(
                    SvgError::Malformed {
                        attribute: "transform",
                        ..
                    }
                )))
            ),
            "malformed transform {transform:?} should be refused: {result:?}"
        );
    }
}

#[test]
fn transform_matrix_overflow_is_refused() {
    let error = svg::parse(&rect_document("scale(3e38) scale(3e38)"))
        .expect_err("a transform matrix that overflows should be refused");
    assert!(
        matches!(error, Error::NotFinite(_)),
        "matrix overflow should be a non-finite value error, not {error:?}"
    );
}
