// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public-API tests for SVG linear and radial gradients.

// Test failures use `expect` and `panic` as assertions, per the repository's Rust test policy.
#![allow(clippy::expect_used, clippy::panic)]

use warpscript::Error;
use warpscript::error::processing::ProcessingError;
use warpscript::processing::Graphics;
use warpscript::processing::image::channels;
use warpscript::processing::shape::{Fill, LinearGradient, Placement, RadialGradient, Shape};
use warpscript::processing::svg::{self, SvgError};

fn draw(document: &str, canvas: (usize, usize), target_size: Option<(f32, f32)>) -> Vec<u32> {
    let shape = svg::parse(document).expect("the SVG should parse");
    let mut graphics =
        Graphics::new(canvas.0, canvas.1, false).expect("the canvas should be created");
    graphics
        .draw_shape(
            &shape,
            Placement {
                x: 0.0,
                y: 0.0,
                size: target_size,
            },
        )
        .expect("the gradient shape should draw");
    graphics.image.pixels
}

fn linear_gradient(spread: &str) -> String {
    format!(
        r##"<svg width="8" height="1"><defs><linearGradient id="g" x2="25%" spreadMethod="{spread}"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs><rect width="8" height="1" fill="url(#g)"/></svg>"##
    )
}

fn radial_gradient(spread: &str) -> String {
    format!(
        r##"<svg width="8" height="1"><defs><radialGradient id="g" r="25%" spreadMethod="{spread}"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></radialGradient></defs><rect width="8" height="1" fill="url(#g)"/></svg>"##
    )
}

fn linear_fill(shape: &Shape) -> &LinearGradient {
    let Some(piece) = shape.pieces.first() else {
        panic!("the gradient rectangle should produce a piece");
    };
    let Some(Fill::LinearGradient(gradient)) = &piece.fill else {
        panic!("the rectangle should have a linear gradient fill");
    };
    gradient
}

fn radial_fill(shape: &Shape) -> &RadialGradient {
    let Some(piece) = shape.pieces.first() else {
        panic!("the gradient rectangle should produce a piece");
    };
    let Some(Fill::RadialGradient(gradient)) = &piece.fill else {
        panic!("the rectangle should have a radial gradient fill");
    };
    gradient
}

#[test]
fn object_bounding_box_gradient_is_sampled_per_pixel_and_inherited() {
    let pixels = draw(
        r#"<svg width="4" height="1"><defs><linearGradient id="g"><stop offset="0%" stop-color="red"/><stop offset="100%" stop-color="blue"/></linearGradient></defs><g fill="url(#g)"><rect width="4" height="1"/></g></svg>"#,
        (4, 1),
        None,
    );
    let first = channels(pixels[0]);
    let last = channels(pixels[3]);
    assert_eq!(first.0, 255, "the first pixel should be opaque");
    assert_eq!(last.0, 255, "the last pixel should be opaque");
    assert!(first.1 > first.3, "the first pixel should be red-dominant");
    assert!(last.3 > last.1, "the last pixel should be blue-dominant");
    assert!(first.1 > last.1, "red should decrease along the gradient");
    assert!(first.3 < last.3, "blue should increase along the gradient");
}

#[test]
fn gradient_transform_element_transform_and_view_box_share_shape_coordinates() {
    let shape = svg::parse(
        r#"<svg width="16" height="12" viewBox="0 0 8 6"><defs><linearGradient id="g" gradientTransform="translate(1 2)"><stop stop-color="black"/><stop offset="1" stop-color="white"/></linearGradient></defs><rect x="2" y="1" width="4" height="2" transform="translate(4 5)" fill="url(#g)"/></svg>"#,
    )
    .expect("the transformed gradient shape should parse");
    let gradient = linear_fill(&shape);
    assert_eq!(gradient.start, [20.0, 20.0]);
    assert_eq!(gradient.end, [28.0, 20.0]);
}

#[test]
fn user_space_percentages_and_shape_placement_keep_the_gradient_aligned() {
    let document = r#"<svg width="4" height="1"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0%" y1="50%" x2="100%" y2="50%"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="4" height="1" style="fill:url(#g)"/></svg>"#;
    let pixels = draw(document, (8, 1), Some((8.0, 1.0)));
    let first = channels(pixels[0]);
    let last = channels(pixels[7]);
    assert!(
        first.1 > first.3,
        "the placed shape should start red-dominant"
    );
    assert!(last.3 > last.1, "the placed shape should end blue-dominant");
}

#[test]
fn user_space_percentages_include_the_view_box_origin() {
    let pixels = draw(
        r#"<svg width="4" height="1" viewBox="10 20 4 1"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0%" y1="50%" x2="100%" y2="50%"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect x="10" y="20" width="4" height="1" fill="url(#g)"/></svg>"#,
        (4, 1),
        None,
    );
    let first = channels(pixels[0]);
    let last = channels(pixels[3]);
    assert!(
        first.1 > first.3,
        "the viewBox's left edge should start red-dominant"
    );
    assert!(
        last.3 > last.1,
        "the viewBox's right edge should end blue-dominant"
    );
}

#[test]
fn repeat_and_reflect_extend_linear_gradients_differently_from_pad() {
    let padded = draw(&linear_gradient("pad"), (8, 1), None);
    let repeated = draw(&linear_gradient("repeat"), (8, 1), None);
    let reflected = draw(&linear_gradient("reflect"), (8, 1), None);
    assert_eq!(channels(padded[7]).2, 0, "pad should keep the final stop");
    assert!(
        channels(repeated[3]).3 > channels(repeated[3]).1,
        "repeat should wrap back toward the blue stop at this sample"
    );
    assert!(
        channels(reflected[3]).1 > channels(reflected[3]).3,
        "reflect should reverse toward the red stop at this sample"
    );
}

#[test]
fn transparent_stops_composite_through_the_existing_blend_mode() {
    let shape = svg::parse(
        r#"<svg width="2" height="1"><defs><linearGradient id="g" x1="25%" x2="100%"><stop stop-color="red" stop-opacity="0"/><stop offset="1" stop-color="red"/></linearGradient></defs><rect width="2" height="1" fill="url(#g)"/></svg>"#,
    )
    .expect("the alpha gradient should parse");
    let mut graphics = Graphics::new(2, 1, false).expect("the canvas should be created");
    graphics.background(0xFFFF_FFFF);
    graphics
        .draw_shape(
            &shape,
            Placement {
                x: 0.0,
                y: 0.0,
                size: None,
            },
        )
        .expect("the alpha gradient should draw");
    assert_eq!(graphics.image.pixels[0], 0xFFFF_FFFF);
    assert_ne!(graphics.image.pixels[1], 0xFFFF_FFFF);
}

#[test]
fn linear_gradient_inherits_coordinates_units_transform_spread_and_stops() {
    let shape = svg::parse(
        r##"<svg width="10" height="10"><defs><linearGradient id="base" gradientUnits="userSpaceOnUse" x1="10%" y1="20%" x2="70%" y2="80%" gradientTransform="translate(2 3)" spreadMethod="reflect"><title>Template details</title><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient><linearGradient id="child" href="#base"/></defs><rect width="10" height="10" fill="url(#child)"/></svg>"##,
    )
    .expect("the template gradient should parse");
    let gradient = linear_fill(&shape);
    assert!((gradient.start[0] - 3.0).abs() < 0.001);
    assert!((gradient.start[1] - 5.0).abs() < 0.001);
    assert!((gradient.end[0] - 9.0).abs() < 0.001);
    assert!((gradient.end[1] - 11.0).abs() < 0.001);
    assert_eq!(
        gradient.spread,
        warpscript::processing::shape::SpreadMethod::Reflect
    );
    assert_eq!(gradient.stops.len(), 2);
    assert_eq!(channels(gradient.stops[0].color).1, 255);
    assert_eq!(channels(gradient.stops[1].color).3, 255);
}

#[test]
fn linear_gradient_href_chains_apply_local_values_and_replace_inherited_transform() {
    let shape = svg::parse(
        r##"<svg width="10" height="10"><defs><linearGradient id="base" gradientUnits="userSpaceOnUse" x1="10%" x2="90%" gradientTransform="translate(10 10)" spreadMethod="reflect"><stop stop-color="red"/></linearGradient><linearGradient id="middle" xlink:href="#base" x2="60%" gradientTransform="translate(1 2)" spreadMethod="repeat"/><linearGradient id="other" gradientUnits="userSpaceOnUse" x1="80%"><stop stop-color="blue"/></linearGradient><linearGradient id="child" href="#middle" xlink:href="#other" x1="20%"/></defs><rect width="10" height="10" fill="url(#child)"/></svg>"##,
    )
    .expect("the gradient chain should parse");
    let gradient = linear_fill(&shape);
    assert!((gradient.start[0] - 3.0).abs() < 0.001);
    assert!((gradient.start[1] - 2.0).abs() < 0.001);
    assert!((gradient.end[0] - 7.0).abs() < 0.001);
    assert!((gradient.end[1] - 2.0).abs() < 0.001);
    assert_eq!(
        gradient.spread,
        warpscript::processing::shape::SpreadMethod::Repeat
    );
    assert_eq!(gradient.stops.len(), 1);
    assert_eq!(channels(gradient.stops[0].color).1, 255);
}

#[test]
fn local_gradient_stops_replace_templates_and_invalid_or_cyclic_links_fall_back_safely() {
    let overridden = svg::parse(
        r##"<svg width="8" height="1"><defs><linearGradient id="base"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient><linearGradient id="child" href="#base" x2="50%"><desc>Local stops replace template stops</desc><stop stop-color="lime"/></linearGradient></defs><rect width="8" height="1" fill="url(#child)"/></svg>"##,
    )
    .expect("the local-stop gradient should parse");
    let overridden_gradient = linear_fill(&overridden);
    assert_eq!(overridden_gradient.stops.len(), 1);
    assert_eq!(channels(overridden_gradient.stops[0].color).2, 255);
    assert!((overridden_gradient.end[0] - 4.0).abs() < 0.001);

    let cyclic = svg::parse(
        r##"<svg width="8" height="1"><defs><linearGradient id="first" href="#second" x1="25%"><stop stop-color="red"/></linearGradient><linearGradient id="second" href="#first" x2="75%" spreadMethod="reflect"/></defs><rect width="8" height="1" fill="url(#first)"/></svg>"##,
    )
    .expect("a cyclic template chain should terminate and preserve local values");
    let cyclic_gradient = linear_fill(&cyclic);
    assert!((cyclic_gradient.start[0] - 2.0).abs() < 0.001);
    assert!((cyclic_gradient.end[0] - 6.0).abs() < 0.001);
    assert_eq!(
        cyclic_gradient.spread,
        warpscript::processing::shape::SpreadMethod::Reflect
    );
    assert_eq!(cyclic_gradient.stops.len(), 1);

    let missing_template = svg::parse(
        r##"<svg width="8" height="1"><defs><linearGradient id="local" href="#missing" x1="25%"><stop stop-color="lime"/></linearGradient></defs><rect width="8" height="1" fill="url(#local)"/></svg>"##,
    )
    .expect("a missing template target should leave local values usable");
    let local_gradient = linear_fill(&missing_template);
    assert!((local_gradient.start[0] - 2.0).abs() < 0.001);
    assert_eq!(local_gradient.stops.len(), 1);
    assert_eq!(channels(local_gradient.stops[0].color).2, 255);

    let cross_type = svg::parse(
        r##"<svg width="8" height="1"><defs><radialGradient id="radial"/><linearGradient id="local" href="#radial" x1="25%"><stop stop-color="lime"/></linearGradient></defs><rect width="8" height="1" fill="url(#local)"/></svg>"##,
    )
    .expect("unsupported cross-type inheritance should leave local values usable");
    let cross_type_gradient = linear_fill(&cross_type);
    assert!((cross_type_gradient.start[0] - 2.0).abs() < 0.001);
    assert_eq!(cross_type_gradient.stops.len(), 1);
}

#[test]
fn malformed_linear_gradient_attributes_are_typed_errors() {
    let error = svg::parse(
        r#"<svg width="1" height="1"><defs><linearGradient id="g" spreadMethod="clamp"/></defs><rect width="1" height="1" fill="url(#g)"/></svg>"#,
    )
    .expect_err("an unsupported spread method should be refused");
    assert!(matches!(
        error,
        Error::Processing(ProcessingError::Svg(SvgError::Malformed {
            attribute: "spreadMethod",
            ..
        }))
    ));
}

#[test]
fn missing_gradient_references_remain_typed_errors() {
    let missing = svg::parse(
        r#"<svg width="1" height="1"><rect width="1" height="1" fill="url(#missing)"/></svg>"#,
    )
    .expect_err("a missing gradient should be refused");
    assert!(matches!(
        missing,
        Error::Processing(ProcessingError::Svg(SvgError::MissingGradient { .. }))
    ));
}

#[test]
fn object_bounding_box_radial_gradient_uses_svg_defaults_and_samples_per_pixel() {
    let document = r#"<svg width="8" height="8"><defs><radialGradient id="g"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient></defs><rect width="8" height="8" fill="url(#g)"/></svg>"#;
    let shape = svg::parse(document).expect("the default radial gradient should parse");
    let gradient = radial_fill(&shape);
    assert_eq!(gradient.center, [0.5, 0.5]);
    assert_eq!(gradient.focus, [0.5, 0.5]);
    assert_eq!(gradient.radius, 0.5);
    assert_eq!(gradient.focal_radius, 0.0);

    let pixels = draw(document, (8, 8), None);
    let center = channels(pixels[4 * 8 + 4]);
    let edge = channels(pixels[4 * 8]);
    assert!(center.1 > center.3, "the centre should be red-dominant");
    assert!(edge.3 > edge.1, "the outer edge should be blue-dominant");
}

#[test]
fn user_space_radial_percentages_use_the_viewport_diagonal_and_inherit_across_types() {
    let shape = svg::parse(
        r##"<svg width="8" height="4"><defs><radialGradient id="base" gradientUnits="userSpaceOnUse" cx="25%" cy="50%" r="40%" fx="10%" fy="50%" fr="5%" spreadMethod="reflect"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient><linearGradient id="bridge" href="#base"/><radialGradient id="child" href="#bridge" cx="75%"/></defs><rect width="8" height="4" fill="url(#child)"/></svg>"##,
    )
    .expect("radial geometry and common attributes should resolve through templates");
    let gradient = radial_fill(&shape);
    let radius_scale = 40.0_f32.sqrt();
    assert_eq!(gradient.center, [6.0, 2.0]);
    assert_eq!(gradient.focus, [0.8, 2.0]);
    assert!((gradient.radius - radius_scale * 0.4).abs() < 0.001);
    assert!((gradient.focal_radius - radius_scale * 0.05).abs() < 0.001);
    assert_eq!(
        gradient.spread,
        warpscript::processing::shape::SpreadMethod::Reflect
    );
    assert_eq!(gradient.stops.len(), 2);
}

#[test]
fn radial_repeat_and_reflect_apply_to_samples_beyond_the_outer_circle() {
    let padded = draw(&radial_gradient("pad"), (8, 1), None);
    let repeated = draw(&radial_gradient("repeat"), (8, 1), None);
    let reflected = draw(&radial_gradient("reflect"), (8, 1), None);
    assert_eq!(channels(padded[7]).2, 0, "pad should keep the last stop");
    assert!(
        channels(repeated[7]).3 > channels(repeated[7]).1,
        "repeat should wrap the outer radial sample"
    );
    assert!(
        channels(reflected[7]).1 > channels(reflected[7]).3,
        "reflect should reverse the outer radial sample"
    );
}

#[test]
fn offset_focus_and_focal_radius_set_the_first_stop_region() {
    let with_focal_radius = r#"<svg width="8" height="4"><defs><radialGradient id="g" gradientUnits="userSpaceOnUse" cx="6" cy="2" r="4" fx="2" fy="2" fr="1"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient></defs><rect width="8" height="4" fill="url(#g)"/></svg>"#;
    let without_focal_radius = r#"<svg width="8" height="4"><defs><radialGradient id="g" gradientUnits="userSpaceOnUse" cx="6" cy="2" r="4" fx="2" fy="2"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient></defs><rect width="8" height="4" fill="url(#g)"/></svg>"#;
    let shape = svg::parse(with_focal_radius).expect("the focal-circle gradient should parse");
    let gradient = radial_fill(&shape);
    assert_eq!(gradient.center, [6.0, 2.0]);
    assert_eq!(gradient.focus, [2.0, 2.0]);
    assert_eq!(gradient.focal_radius, 1.0);

    let with_focal_pixels = draw(with_focal_radius, (8, 4), None);
    let without_focal_pixels = draw(without_focal_radius, (8, 4), None);
    let inside_focal_circle = 2 * 8 + 2;
    assert_eq!(
        with_focal_pixels[inside_focal_circle], 0xFFFF_0000,
        "samples inside the focal circle should use the first stop"
    );
    assert_ne!(
        without_focal_pixels[inside_focal_circle], with_focal_pixels[inside_focal_circle],
        "a zero-radius focus should not create the focal-circle plateau"
    );
}

#[test]
fn radial_gradient_transform_and_view_box_preserve_sample_alignment() {
    let transformed_gradient = r#"<svg width="8" height="8"><defs><radialGradient id="g" gradientTransform="translate(0.25 0)"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient></defs><rect width="8" height="8" fill="url(#g)"/></svg>"#;
    let translated_geometry = r#"<svg width="8" height="8"><defs><radialGradient id="g" cx="75%"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient></defs><rect width="8" height="8" fill="url(#g)"/></svg>"#;
    assert_eq!(
        draw(transformed_gradient, (8, 8), None),
        draw(translated_geometry, (8, 8), None),
        "gradientTransform should move the radial field in object-bounding-box space"
    );

    let view_box = r#"<svg width="8" height="8" viewBox="0 0 4 4"><defs><radialGradient id="g" gradientUnits="userSpaceOnUse" cx="2" cy="2" r="2"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient></defs><rect width="4" height="4" fill="url(#g)"/></svg>"#;
    let direct_space = r#"<svg width="8" height="8"><defs><radialGradient id="g" gradientUnits="userSpaceOnUse" cx="4" cy="4" r="4"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></radialGradient></defs><rect width="8" height="8" fill="url(#g)"/></svg>"#;
    assert_eq!(
        draw(view_box, (8, 8), None),
        draw(direct_space, (8, 8), None),
        "viewBox scaling should map the radial field and its geometry together"
    );
}

#[test]
fn radial_gradient_rejects_negative_radii_and_singular_transforms_with_typed_errors() {
    let negative_radius = svg::parse(
        r#"<svg width="1" height="1"><defs><radialGradient id="g" r="-1"/></defs><rect width="1" height="1" fill="url(#g)"/></svg>"#,
    )
    .expect_err("a negative outer radius should be refused");
    assert!(matches!(
        negative_radius,
        Error::Processing(ProcessingError::Svg(SvgError::Malformed {
            attribute: "r",
            ..
        }))
    ));

    let singular_transform = svg::parse(
        r#"<svg width="1" height="1"><defs><radialGradient id="g" gradientTransform="scale(0)"/></defs><rect width="1" height="1" fill="url(#g)"/></svg>"#,
    )
    .expect_err("a singular radial transform should be refused");
    assert!(matches!(
        singular_transform,
        Error::Processing(ProcessingError::Svg(SvgError::Malformed {
            attribute: "fill",
            ..
        }))
    ));
}
