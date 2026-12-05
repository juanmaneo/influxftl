// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Tests of the image filters on images of a few pixels. The names and the parameter rules are
//! the ones `Pfilter` takes. Blur values are checked against Warp 10; erosion and dilation values
//! are worked out by hand from the rules the doc comments of `filter.rs` give.

use super::{Kind, apply, weighted_mean};
use crate::error::Error;
use crate::processing::image::{Image, argb};

/// An opaque grey pixel, whose luminance is `level` itself.
fn grey(level: u8) -> u32 {
    argb(255, level, level, level)
}

#[test]
fn each_kind_has_the_name_a_script_spells() {
    for (kind, name) in [
        (Kind::Threshold, "THRESHOLD"),
        (Kind::Gray, "GRAY"),
        (Kind::Opaque, "OPAQUE"),
        (Kind::Invert, "INVERT"),
        (Kind::Posterize, "POSTERIZE"),
        (Kind::Blur, "BLUR"),
        (Kind::Erode, "ERODE"),
        (Kind::Dilate, "DILATE"),
    ] {
        assert_eq!(kind.name(), name);
    }
}

#[test]
fn a_kind_that_takes_no_parameter_refuses_one() {
    for kind in [
        Kind::Gray,
        Kind::Opaque,
        Kind::Invert,
        Kind::Erode,
        Kind::Dilate,
    ] {
        let mut image = Image::from_pixels(1, 1, vec![grey(128)]);
        let err = apply(&mut image, kind, Some(1.0)).expect_err("a parameter is refused");
        let name = kind.name();
        assert_eq!(
            err.to_string(),
            format!("Use filter({name}) instead of filter({name}, param)")
        );
    }
}

#[test]
fn a_parameter_that_is_not_finite_is_refused() {
    for param in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut image = Image::from_pixels(1, 1, vec![grey(128)]);
        let err = apply(&mut image, Kind::Blur, Some(param)).expect_err("not finite");
        assert!(
            matches!(err, Error::NotFinite(_)),
            "unexpected error: {err}"
        );
    }
}

#[test]
fn a_threshold_whose_level_overflows_is_refused() {
    let mut image = Image::from_pixels(1, 1, vec![grey(128)]);
    let err = apply(&mut image, Kind::Threshold, Some(1e37)).expect_err("level * 255 overflows");
    assert!(
        matches!(err, Error::NotFinite(_)),
        "unexpected error: {err}"
    );
}

#[test]
fn threshold_keeps_alpha_and_compares_the_brightest_channel() {
    let mut image = Image::from_pixels(
        3,
        1,
        vec![
            argb(17, 127, 0, 0),
            argb(23, 0, 128, 0),
            argb(31, 0, 0, 126),
        ],
    );
    apply(&mut image, Kind::Threshold, Some(0.5)).expect("threshold");
    assert_eq!(
        image.pixels,
        vec![
            argb(17, 255, 255, 255),
            argb(23, 255, 255, 255),
            argb(31, 0, 0, 0)
        ]
    );
}

#[test]
fn gray_opaque_and_invert_keep_or_change_only_the_documented_channels() {
    let source = argb(17, 255, 0, 0);

    let mut gray = Image::from_pixels(1, 1, vec![source]);
    apply(&mut gray, Kind::Gray, None).expect("gray");
    assert_eq!(gray.pixels, vec![argb(17, 76, 76, 76)]);

    let mut opaque = Image::from_pixels(1, 1, vec![source]);
    apply(&mut opaque, Kind::Opaque, None).expect("opaque");
    assert_eq!(opaque.pixels, vec![argb(255, 255, 0, 0)]);

    let mut inverted = Image::from_pixels(1, 1, vec![source]);
    apply(&mut inverted, Kind::Invert, None).expect("invert");
    assert_eq!(inverted.pixels, vec![argb(17, 0, 255, 255)]);
}

#[test]
fn posterize_uses_the_requested_number_of_levels_and_requires_two_to_255() {
    let mut image = Image::from_pixels(4, 1, vec![grey(63), grey(64), grey(128), grey(192)]);
    apply(&mut image, Kind::Posterize, Some(4.0)).expect("four levels");
    assert_eq!(image.pixels, vec![grey(0), grey(85), grey(170), grey(255)]);

    let mut image = Image::from_pixels(1, 1, vec![grey(128)]);
    assert_eq!(
        apply(&mut image, Kind::Posterize, None)
            .expect_err("posterize requires an explicit level count")
            .to_string(),
        "Use filter(POSTERIZE, int levels) instead of filter(POSTERIZE)"
    );
    for param in [1.9, 256.0] {
        let mut image = Image::from_pixels(1, 1, vec![grey(128)]);
        assert_eq!(
            apply(&mut image, Kind::Posterize, Some(param))
                .expect_err("posterize requires a level count in range")
                .to_string(),
            "Levels must be between 2 and 255 for filter(POSTERIZE, levels)"
        );
    }
}

#[test]
fn blur_without_a_parameter_and_parameter_one_match_the_processing_kernel() {
    let expected = vec![
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        185_273_099,
        606_348_324,
        1_364_283_729,
        774_778_414,
        84_215_045,
        269_488_144,
        606_348_324,
        336_860_180,
    ];
    for param in [None, Some(1.0)] {
        let mut pixels = vec![0; 16];
        pixels[10] = u32::MAX;
        let mut image = Image::from_pixels(4, 4, pixels);
        apply(&mut image, Kind::Blur, param).expect("Processing blur should succeed");
        assert_eq!(image.pixels, expected, "parameter {param:?}");
    }
}

#[test]
fn blur_scales_fractional_parameters_before_building_its_kernel() {
    let mut pixels = vec![0; 8];
    pixels[3] = 0x80ff_feff;
    let mut image = Image::from_pixels(2, 4, pixels);
    apply(&mut image, Kind::Blur, Some(0.75)).expect("Processing blur should succeed");
    assert_eq!(
        image.pixels,
        vec![
            84_544_010,
            338_176_040,
            270_672_162,
            1_149_798_280,
            67_635_208,
            287_449_378,
            0,
            0,
        ]
    );
}

#[test]
fn blur_with_a_small_fractional_parameter_matches_processing() {
    let mut pixels = vec![0; 8];
    pixels[0] = u32::MAX;
    let mut image = Image::from_pixels(2, 4, pixels);
    apply(&mut image, Kind::Blur, Some(0.5)).expect("Processing blur should succeed");
    assert_eq!(image.pixels, vec![u32::MAX, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn blur_propagates_processing_division_by_zero_for_small_images() {
    for (side, param) in [
        (1, 1.0),
        (1, 1.5),
        (2, 1.5),
        (2, 2.0),
        (4, 2.0),
        (4, 3.0),
        (4, 4.0),
    ] {
        let pixel_count = side * side;
        let mut image = Image::from_pixels(side, side, vec![u32::MAX; pixel_count]);
        let err = apply(&mut image, Kind::Blur, Some(param))
            .expect_err("Processing blur should preserve its division-by-zero failure");
        assert_eq!(err.to_string(), "/ by zero", "{side}x{side}, {param}");
    }
}

#[test]
fn blur_leaves_an_image_without_pixels_alone() {
    for (width, height) in [(0, 3), (3, 0), (0, 0)] {
        let mut image = Image::from_pixels(width, height, Vec::new());
        apply(&mut image, Kind::Blur, None).expect("an empty image blurs to itself");
        assert!(image.pixels.is_empty(), "{width}x{height}");
    }
}

#[test]
fn erode_keeps_the_darkest_of_a_pixel_and_its_neighbours() {
    // The luminance of a grey pixel is its level, so the row is 200, 100 and 50.
    let mut row = Image::from_pixels(3, 1, vec![grey(200), grey(100), grey(50)]);
    apply(&mut row, Kind::Erode, None).expect("erode");
    assert_eq!(row.pixels, vec![grey(100), grey(50), grey(50)]);
}

#[test]
fn dilate_keeps_the_lightest_of_a_pixel_and_its_neighbours() {
    let mut row = Image::from_pixels(3, 1, vec![grey(200), grey(100), grey(50)]);
    apply(&mut row, Kind::Dilate, None).expect("dilate");
    assert_eq!(row.pixels, vec![grey(200), grey(200), grey(100)]);
}

#[test]
fn erode_takes_the_neighbours_above_and_below_but_not_the_diagonal_ones() {
    // A dark pixel at the top middle of a 3 by 3 image. The original pixels are read throughout,
    // so the pixel below the dark one is not darkened again.
    let mut image = Image::from_pixels(
        3,
        3,
        vec![
            grey(200),
            grey(50),
            grey(200),
            grey(200),
            grey(200),
            grey(200),
            grey(200),
            grey(200),
            grey(200),
        ],
    );
    apply(&mut image, Kind::Erode, None).expect("erode");
    assert_eq!(
        image.pixels,
        vec![
            grey(50),
            grey(50),
            grey(50),
            grey(200),
            grey(50),
            grey(200),
            grey(200),
            grey(200),
            grey(200),
        ]
    );
}

#[test]
fn dilate_takes_the_neighbours_above_and_below_but_not_the_diagonal_ones() {
    // A light pixel in the middle of a 3 by 3 image.
    let mut image = Image::from_pixels(
        3,
        3,
        vec![
            grey(50),
            grey(50),
            grey(50),
            grey(50),
            grey(250),
            grey(50),
            grey(50),
            grey(50),
            grey(50),
        ],
    );
    apply(&mut image, Kind::Dilate, None).expect("dilate");
    assert_eq!(
        image.pixels,
        vec![
            grey(50),
            grey(250),
            grey(50),
            grey(250),
            grey(250),
            grey(250),
            grey(50),
            grey(250),
            grey(50),
        ]
    );
}

#[test]
fn a_channel_outside_a_byte_is_an_out_of_range_index() {
    let err = weighted_mean(std::iter::once((1, [256, 0, 0, 0])))
        .expect_err("a channel above 255 indexes past the table");
    assert_eq!(err.to_string(), "Index 256 out of bounds for length 256");
}

#[test]
fn a_pixel_wins_a_tie_with_its_neighbour() {
    // Black and a blue of 1 both have luminance 0, so neither is darker or lighter than the other.
    let (black, blue) = (argb(255, 0, 0, 0), argb(255, 0, 0, 1));
    for kind in [Kind::Erode, Kind::Dilate] {
        let mut row = Image::from_pixels(2, 1, vec![black, blue]);
        apply(&mut row, kind, None).expect("the filter");
        assert_eq!(row.pixels, vec![black, blue], "{}", kind.name());
    }
}
