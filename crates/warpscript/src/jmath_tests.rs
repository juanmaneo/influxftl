// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

#![allow(clippy::float_cmp)]

//! Reference values below were produced with OpenJDK (`java.lang.StrictMath` and `java.lang.Math`).

use crate::jmath::*;

/// Compare doubles bit for bit (so that `0.0` and `-0.0` differ and `NaN` equals `NaN`).
#[track_caller]
fn assert_bits(actual: f64, expected: f64) {
    assert!(
        actual.to_bits() == expected.to_bits(),
        "expected {expected:?} ({:#x}), got {actual:?} ({:#x})",
        expected.to_bits(),
        actual.to_bits()
    );
}

#[test]
fn cbrt_matches_openjdk_math_and_strict_math_bit_for_bit() {
    // These CBRT vectors were generated with OpenJDK 8 Math.cbrt and StrictMath.cbrt.
    let cases = [
        (0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x2990_0000_0000_0000),
        (0x0000_0000_0000_0002, 0x2994_28a2_f98d_728b),
        (0x000f_ffff_ffff_ffff, 0x2aa4_28a2_f98d_728b),
        (0x0010_0000_0000_0000, 0x2aa4_28a2_f98d_728b),
        (0x3fe0_0000_0000_0000, 0x3fe9_65fe_a53d_6e3d),
        (0xbfe0_0000_0000_0000, 0xbfe9_65fe_a53d_6e3d),
        (0x3ff0_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (0xbff0_0000_0000_0000, 0xbff0_0000_0000_0000),
        (0x4000_0000_0000_0000, 0x3ff4_28a2_f98d_728b),
        (0xc000_0000_0000_0000, 0xbff4_28a2_f98d_728b),
        (0x4008_0000_0000_0000, 0x3ff7_1374_4912_3ef6),
        (0xc008_0000_0000_0000, 0xbff7_1374_4912_3ef6),
        (0x4020_0000_0000_0000, 0x4000_0000_0000_0000),
        (0xc020_0000_0000_0000, 0xc000_0000_0000_0000),
        (0x3fd5_5555_5555_5555, 0x3fe6_3003_fbb4_c375),
        (0xbfd5_5555_5555_5555, 0xbfe6_3003_fbb4_c375),
        (0x3ff0_0000_0000_0001, 0x3ff0_0000_0000_0000),
        (0xbff0_0000_0000_0001, 0xbff0_0000_0000_0000),
        (0x4340_0000_0000_0000, 0x4109_65fe_a53d_6e3d),
        (0xc340_0000_0000_0000, 0xc109_65fe_a53d_6e3d),
        (0x7fef_ffff_ffff_ffff, 0x5544_28a2_f98d_728b),
        (0xffef_ffff_ffff_ffff, 0xd544_28a2_f98d_728b),
        (0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xfff0_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
        (0xfff8_0000_0000_5678, 0xfff8_0000_0000_5678),
    ];
    for (input, expected) in cases {
        assert_bits(cbrt(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn round_matches_java() {
    assert_eq!(round(0.5), 1);
    assert_eq!(round(-0.5), 0);
    assert_eq!(round(1.5), 2);
    assert_eq!(round(2.5), 3);
    assert_eq!(round(-2.5), -2);
    assert_eq!(round(-1.499_999_999_999_999_8), -1);
    // The classic `floor(x + 0.5)` bug: Java rounds this to 0, not 1.
    assert_eq!(round(0.499_999_999_999_999_94), 0);
    assert_eq!(round(4_503_599_627_370_495.5), 4_503_599_627_370_496);
    assert_eq!(round(-4_503_599_627_370_495.5), -4_503_599_627_370_495);
    assert_eq!(round(4_503_599_627_370_497.0), 4_503_599_627_370_497);
    assert_eq!(round(1e300), i64::MAX);
    assert_eq!(round(-1e300), i64::MIN);
    assert_eq!(round(f64::INFINITY), i64::MAX);
    assert_eq!(round(f64::NEG_INFINITY), i64::MIN);
    assert_eq!(round(f64::NAN), 0);
    assert_eq!(round(1e-320), 0);
    assert_eq!(round(-0.0), 0);
    // `-0.5 < a < 0` is the only range where `a - floor(a)` rounds: still 0.
    assert_eq!(round(-0.499_999_999_999_999_94), 0);
    assert_eq!(round(-0.1), 0);
    assert_eq!(round(-f64::MIN_POSITIVE), 0);
    assert_eq!(round(-1.0), -1);
    assert_eq!(round(-0.999_999_999_999_999_9), -1);
    assert_eq!(round(-9.007_199_254_740_993e15), -9_007_199_254_740_992);
    assert_eq!(round(9.223_372_036_854_776e18), i64::MAX);
    assert_eq!(round(-9.223_372_036_854_776e18), i64::MIN);
}

#[test]
fn rint_rounds_ties_to_even() {
    assert_bits(rint(2.5), 2.0);
    assert_bits(rint(3.5), 4.0);
    assert_bits(rint(-2.5), -2.0);
    assert_bits(rint(-0.4), -0.0);
}

#[test]
fn signum_keeps_zeros_and_nan() {
    assert_bits(signum(5.0), 1.0);
    assert_bits(signum(-3.0), -1.0);
    assert_bits(signum(0.0), 0.0);
    assert_bits(signum(-0.0), -0.0);
    assert_bits(signum(f64::NAN), f64::NAN);
    assert_bits(signum(f64::NEG_INFINITY), -1.0);
}

#[test]
fn abs_long_wraps_at_min() {
    assert_eq!(abs_long(-5), 5);
    assert_eq!(abs_long(5), 5);
    assert_eq!(abs_long(i64::MIN), i64::MIN);
}

#[test]
fn max_and_min_follow_java() {
    assert_bits(max(1.0, 2.0), 2.0);
    assert_bits(max(2.0, 1.0), 2.0);
    assert_bits(max(f64::NAN, 1.0), f64::NAN);
    assert_bits(max(1.0, f64::NAN), f64::NAN);
    assert_bits(max(-0.0, 0.0), 0.0);
    assert_bits(max(0.0, -0.0), 0.0);
    assert_bits(min(1.0, 2.0), 1.0);
    assert_bits(min(2.0, 1.0), 1.0);
    assert_bits(min(f64::NAN, 1.0), f64::NAN);
    assert_bits(min(1.0, f64::NAN), f64::NAN);
    assert_bits(min(0.0, -0.0), -0.0);
    assert_bits(min(-0.0, 0.0), -0.0);
}

#[test]
fn pow_special_cases() {
    assert_bits(pow(2.0, 10.0), 1024.0);
    assert_bits(pow(f64::NAN, 0.0), 1.0);
    assert_bits(pow(1.0, f64::NAN), f64::NAN);
    assert_bits(pow(1.0, f64::INFINITY), f64::NAN);
    assert_bits(pow(-1.0, f64::NEG_INFINITY), f64::NAN);
    assert_bits(pow(2.0, f64::INFINITY), f64::INFINITY);
}

#[test]
fn get_exponent_matches_java() {
    assert_eq!(get_exponent(1.0), 0);
    assert_eq!(get_exponent(8.0), 3);
    assert_eq!(get_exponent(0.1), -4);
    assert_eq!(get_exponent(0.0), -1023);
    assert_eq!(get_exponent(1e-310), -1023);
    assert_eq!(get_exponent(f64::NAN), 1024);
    assert_eq!(get_exponent(f64::INFINITY), 1024);
}

#[test]
fn ulp_matches_java() {
    assert_bits(ulp(1.0), 2.220_446_049_250_313e-16);
    assert_bits(ulp(-3.0), 4.440_892_098_500_626e-16);
    assert_bits(ulp(1e-300), 1.657_809_2e-316);
    assert_bits(ulp(f64::MAX), 1.995_840_309_534_72e292);
    assert_bits(ulp(f64::MIN_POSITIVE), MIN_VALUE);
    assert_bits(ulp(1e-310), MIN_VALUE);
    assert_bits(ulp(0.0), MIN_VALUE);
    assert_bits(ulp(f64::NAN), f64::NAN);
    assert_bits(ulp(f64::NEG_INFINITY), f64::INFINITY);
}

#[test]
fn next_after_matches_java() {
    assert_bits(next_after(1.0, 2.0), 1.000_000_000_000_000_2);
    assert_bits(next_after(1.0, 0.0), 0.999_999_999_999_999_9);
    assert_bits(next_after(-0.0, 0.0), 0.0);
    assert_bits(next_after(0.0, -0.0), -0.0);
    assert_bits(next_after(0.0, -1.0), -MIN_VALUE);
    assert_bits(next_after(f64::NAN, 1.0), f64::NAN);
    assert_bits(next_after(1.0, f64::NAN), f64::NAN);
}

#[test]
fn scalb_matches_java() {
    assert_bits(scalb(1.0, 3), 8.0);
    assert_bits(scalb(0.1, 3), 0.8);
    assert_bits(scalb(1.0, -600), 2.409_919_865_102_884e-181);
    assert_bits(scalb(1.0, 1023), 8.988_465_674_311_58e307);
    assert_bits(scalb(1.5, 1024), f64::INFINITY);
    assert_bits(scalb(1.0, 5000), f64::INFINITY);
    assert_bits(scalb(1.0, -5000), 0.0);
    assert_bits(scalb(1.0, -1074), MIN_VALUE);
    assert_bits(scalb(1.0, -1075), 0.0);
    // Single rounding: 3 * 2^-1075 = 1.5 * MIN_VALUE rounds to even (2 * MIN_VALUE)…
    assert_bits(scalb(3.0, -1075), 9.9e-324);
    // …and 0.75 * MIN_VALUE rounds up to MIN_VALUE.
    assert_bits(scalb(3.0, -1076), MIN_VALUE);
    assert_bits(scalb(f64::MAX, -2098), MIN_VALUE);
    assert_bits(scalb(MIN_VALUE, 2000), 5.672_519_334_708_34e278);
    assert_bits(scalb(MIN_VALUE, 2500), f64::INFINITY);
    assert_bits(scalb(-0.0, 2500), -0.0);
    assert_bits(scalb(-1.0, -2500), -0.0);
    assert_bits(scalb(f64::MAX, -2099), 0.0);
    assert_bits(scalb(f64::NAN, 10), f64::NAN);
    assert_bits(scalb(f64::NEG_INFINITY, -10), f64::NEG_INFINITY);
    assert_bits(scalb(1.0, i32::MAX), f64::INFINITY);
    assert_bits(scalb(1.0, i32::MIN), 0.0);
    assert_bits(scalb(0.75, -1023), f64::from_bits(0x0006_0000_0000_0000));
    assert_bits(scalb(1.0, -1023), f64::from_bits(0x0008_0000_0000_0000));
    assert_bits(scalb(1.5, 1023), f64::from_bits(0x7FE8_0000_0000_0000));
}

#[test]
fn asin_matches_openjdk_strict_math_bit_for_bit() {
    let cases = [
        (0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
        (0x000f_ffff_ffff_ffff, 0x000f_ffff_ffff_ffff),
        (0x0010_0000_0000_0000, 0x0010_0000_0000_0000),
        (0x3e3f_ffff_ffff_ffff, 0x3e3f_ffff_ffff_ffff),
        (0x3e40_0000_0000_0000, 0x3e40_0000_0000_0000),
        (0x3e40_0000_0000_0001, 0x3e40_0000_0000_0001),
        (0x3fdf_ffff_ffff_ffff, 0x3fe0_c152_382d_7365),
        (0x3fe0_0000_0000_0000, 0x3fe0_c152_382d_7366),
        (0x3fe0_0000_0000_0001, 0x3fe0_c152_382d_7367),
        (0x3fef_3332_ffff_ffff, 0x3ff5_8c2a_e9ab_49e8),
        (0x3fef_3333_0000_0000, 0x3ff5_8c2a_e9ab_49ea),
        (0x3fef_3333_0000_0001, 0x3ff5_8c2a_e9ab_49ec),
        (0x3fef_ffff_0000_0000, 0x3ff9_1dfb_5441_826e),
        (0x3fe6_6666_6666_6666, 0x3fe8_d00e_692a_fd95),
        (0x3fec_cccc_cccc_cccd, 0x3ff1_ea93_705f_a172),
        (0x3fef_ffff_ffff_fffe, 0x3ff9_21fb_4e9c_057f),
        (0x3fef_ffff_ffff_ffff, 0x3ff9_21fb_5044_2d18),
        (0x3ff0_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
        (0x3ff0_0000_0000_0001, 0xfff8_0000_0000_0000),
        (0xbfe0_0000_0000_0000, 0xbfe0_c152_382d_7366),
        (0xbfef_ffff_ffff_ffff, 0xbff9_21fb_5044_2d18),
        (0xbff0_0000_0000_0000, 0xbff9_21fb_5444_2d18),
        (0x7ff0_0000_0000_0000, 0xfff8_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xfff8_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
    ];
    for (input, expected) in cases {
        assert_bits(asin(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn atan_matches_openjdk_strict_math_bit_for_bit() {
    let cases = [
        (0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
        (0x3e1f_ffff_ffff_ffff, 0x3e1f_ffff_ffff_ffff),
        (0x3e20_0000_0000_0000, 0x3e20_0000_0000_0000),
        (0x3e20_0000_0000_0001, 0x3e20_0000_0000_0001),
        (0xbe20_0000_0000_0000, 0xbe20_0000_0000_0000),
        (0x3fdb_ffff_ffff_ffff, 0x3fda_64ee_c3cc_23fc),
        (0x3fdc_0000_0000_0000, 0x3fda_64ee_c3cc_23fd),
        (0x3fdc_0000_0000_0001, 0x3fda_64ee_c3cc_23fe),
        (0xbfdc_0000_0000_0000, 0xbfda_64ee_c3cc_23fd),
        (0x3fe5_ffff_ffff_ffff, 0x3fe3_45f0_1cce_37ba),
        (0x3fe6_0000_0000_0000, 0x3fe3_45f0_1cce_37bb),
        (0x3fe6_0000_0000_0001, 0x3fe3_45f0_1cce_37bc),
        (0x3ff2_ffff_ffff_ffff, 0x3feb_de70_ed43_9fe6),
        (0x3ff3_0000_0000_0000, 0x3feb_de70_ed43_9fe7),
        (0x3ff3_0000_0000_0001, 0x3feb_de70_ed43_9fe8),
        (0x4003_7fff_ffff_ffff, 0x3ff2_e757_2883_3a54),
        (0x4003_8000_0000_0000, 0x3ff2_e757_2883_3a54),
        (0x4003_8000_0000_0001, 0x3ff2_e757_2883_3a54),
        (0x3fe0_0000_0000_0000, 0x3fdd_ac67_0561_bb4f),
        (0xbfe0_0000_0000_0000, 0xbfdd_ac67_0561_bb4f),
        (0x3ff0_0000_0000_0000, 0x3fe9_21fb_5444_2d18),
        (0xbff0_0000_0000_0000, 0xbfe9_21fb_5444_2d18),
        (0x3ff8_0000_0000_0000, 0x3fef_730b_d281_f69b),
        (0xbff8_0000_0000_0000, 0xbfef_730b_d281_f69b),
        (0x4008_0000_0000_0000, 0x3ff3_fc17_6b7a_8560),
        (0xc008_0000_0000_0000, 0xbff3_fc17_6b7a_8560),
        (0x440f_ffff_ffff_ffff, 0x3ff9_21fb_5444_2d18),
        (0x4410_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
        (0x4410_0000_0000_0001, 0x3ff9_21fb_5444_2d18),
        (0xc410_0000_0000_0000, 0xbff9_21fb_5444_2d18),
        (0x7fef_ffff_ffff_ffff, 0x3ff9_21fb_5444_2d18),
        (0xffef_ffff_ffff_ffff, 0xbff9_21fb_5444_2d18),
        (0x7ff0_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
        (0xfff0_0000_0000_0000, 0xbff9_21fb_5444_2d18),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
        (0xfff8_0000_0000_1234, 0xfff8_0000_0000_1234),
    ];
    for (input, expected) in cases {
        assert_bits(atan(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn acos_matches_openjdk_strict_math_bit_for_bit() {
    let cases = [
        (0x0000_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
        (0x8000_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
        (0x0000_0000_0000_0001, 0x3ff9_21fb_5444_2d18),
        (0x000f_ffff_ffff_ffff, 0x3ff9_21fb_5444_2d18),
        (0x0010_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
        (0x3c5f_ffff_ffff_ffff, 0x3ff9_21fb_5444_2d18),
        (0x3c60_0000_0000_0000, 0x3ff9_21fb_5444_2d18),
        (0x3c60_0000_0000_0001, 0x3ff9_21fb_5444_2d18),
        (0x3fdf_ffff_ffff_ffff, 0x3ff0_c152_382d_7366),
        (0x3fe0_0000_0000_0000, 0x3ff0_c152_382d_7366),
        (0x3fe0_0000_0000_0001, 0x3ff0_c152_382d_7365),
        (0xbfdf_ffff_ffff_ffff, 0x4000_c152_382d_7365),
        (0xbfe0_0000_0000_0000, 0x4000_c152_382d_7366),
        (0xbfe0_0000_0000_0001, 0x4000_c152_382d_7366),
        (0x3fe8_0000_0000_0000, 0x3fe7_20a3_92c1_d955),
        (0xbfe8_0000_0000_0000, 0x4003_59d2_6f93_b6c3),
        (0x3fec_cccc_cccc_cccd, 0x3fdc_dd9f_8f92_2e98),
        (0x3fef_3333_3333_3333, 0x3fcc_ae7f_bb1b_499a),
        (0x3fef_ffff_ffff_fffe, 0x3e56_a09e_667f_3bcd),
        (0x3fef_ffff_ffff_ffff, 0x3e50_0000_0000_0000),
        (0x3ff0_0000_0000_0000, 0x0000_0000_0000_0000),
        (0xbff0_0000_0000_0000, 0x4009_21fb_5444_2d18),
        (0x3ff0_0000_0000_0001, 0xfff8_0000_0000_0000),
        (0xbff0_0000_0000_0001, 0xfff8_0000_0000_0000),
        (0x7ff0_0000_0000_0000, 0xfff8_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xfff8_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
        (0xfff8_0000_0000_1234, 0xfff8_0000_0000_1234),
    ];
    for (input, expected) in cases {
        assert_bits(acos(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn atan2_matches_openjdk_strict_math_bit_for_bit() {
    // These ATAN2 vectors were generated with OpenJDK 8 StrictMath.atan2.
    let cases = [
        (
            0x0000_0000_0000_0000,
            0x0000_0000_0000_0000,
            0x0000_0000_0000_0000,
        ),
        (
            0x8000_0000_0000_0000,
            0x0000_0000_0000_0000,
            0x8000_0000_0000_0000,
        ),
        (
            0x0000_0000_0000_0000,
            0x8000_0000_0000_0000,
            0x4009_21fb_5444_2d18,
        ),
        (
            0x8000_0000_0000_0000,
            0x8000_0000_0000_0000,
            0xc009_21fb_5444_2d18,
        ),
        (
            0x0000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x0000_0000_0000_0000,
        ),
        (
            0x8000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x8000_0000_0000_0000,
        ),
        (
            0x0000_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0x4009_21fb_5444_2d18,
        ),
        (
            0x8000_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0xc009_21fb_5444_2d18,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x0000_0000_0000_0000,
            0x3ff9_21fb_5444_2d18,
        ),
        (
            0xbff0_0000_0000_0000,
            0x0000_0000_0000_0000,
            0xbff9_21fb_5444_2d18,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x8000_0000_0000_0000,
            0x3ff9_21fb_5444_2d18,
        ),
        (
            0xbff0_0000_0000_0000,
            0x8000_0000_0000_0000,
            0xbff9_21fb_5444_2d18,
        ),
        (
            0x7ff0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0x3fe9_21fb_5444_2d18,
        ),
        (
            0xfff0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0xbfe9_21fb_5444_2d18,
        ),
        (
            0x7ff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0x4002_d97c_7f33_21d2,
        ),
        (
            0xfff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0xc002_d97c_7f33_21d2,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0x0000_0000_0000_0000,
        ),
        (
            0xbff0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0x8000_0000_0000_0000,
        ),
        (
            0x3ff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0x4009_21fb_5444_2d18,
        ),
        (
            0xbff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0xc009_21fb_5444_2d18,
        ),
        (
            0x7ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff9_21fb_5444_2d18,
        ),
        (
            0xfff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0xbff9_21fb_5444_2d18,
        ),
        (
            0x7ff0_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0x3ff9_21fb_5444_2d18,
        ),
        (
            0xfff0_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0xbff9_21fb_5444_2d18,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3fe9_21fb_5444_2d18,
        ),
        (
            0xbff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0xbfe9_21fb_5444_2d18,
        ),
        (
            0x3ff0_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0x4002_d97c_7f33_21d2,
        ),
        (
            0xbff0_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0xc002_d97c_7f33_21d2,
        ),
        (
            0x4000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff1_b6e1_92eb_be44,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x3fdd_ac67_0561_bb4f,
        ),
        (
            0xc000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0xbff1_b6e1_92eb_be44,
        ),
        (
            0x3ff0_0000_0000_0000,
            0xc000_0000_0000_0000,
            0x4005_6c6e_7397_f5ae,
        ),
        (
            0x3fe0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3fdd_ac67_0561_bb4f,
        ),
        (
            0xbfe0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0xbfdd_ac67_0561_bb4f,
        ),
        (
            0x43d0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff9_21fb_5444_2d18,
        ),
        (
            0x43c0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff9_21fb_5444_2d18,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x43d0_0000_0000_0000,
            0x3c10_0000_0000_0000,
        ),
        (
            0x3ff0_0000_0000_0000,
            0xc3d0_0000_0000_0000,
            0x4009_21fb_5444_2d18,
        ),
        (
            0x0000_0000_0000_0001,
            0x7fef_ffff_ffff_ffff,
            0x0000_0000_0000_0000,
        ),
        (
            0x7fef_ffff_ffff_ffff,
            0x0000_0000_0000_0001,
            0x3ff9_21fb_5444_2d18,
        ),
        (
            0x0000_0000_0000_0001,
            0x0000_0000_0000_0002,
            0x3fdd_ac67_0561_bb4f,
        ),
        (
            0x0000_0000_0000_0002,
            0x0000_0000_0000_0001,
            0x3ff1_b6e1_92eb_be44,
        ),
        (
            0x7ff8_0000_0000_1234,
            0x3ff0_0000_0000_0000,
            0x7ff8_0000_0000_1234,
        ),
        (
            0x3ff0_0000_0000_0000,
            0xfff8_0000_0000_1234,
            0xfff8_0000_0000_1234,
        ),
        (
            0x7ff8_0000_0000_1234,
            0xfff8_0000_0000_5678,
            0xfff8_0000_0000_5678,
        ),
    ];
    for (y, x, expected) in cases {
        assert_bits(
            atan2(f64::from_bits(y), f64::from_bits(x)),
            f64::from_bits(expected),
        );
    }
}

#[test]
fn cosh_matches_openjdk_strict_math_bit_for_bit() {
    // These COSH vectors were generated with OpenJDK 8 StrictMath.cosh.
    let cases = [
        (0x0000_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x3ff0_0000_0000_0000),
        (0x3c80_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (0x3fe0_0000_0000_0000, 0x3ff2_0ac1_862a_e8d0),
        (0x3fd6_2e42_fefa_39ef, 0x3ff0_f876_ccdf_6cd9),
        (0x3fd6_2e42_fefa_39f0, 0x3ff0_f876_ccdf_6cda),
        (0x3ff0_0000_0000_0000, 0x3ff8_b075_51d9_f551),
        (0xbff0_0000_0000_0000, 0x3ff8_b075_51d9_f551),
        (0x4000_0000_0000_0000, 0x400e_18fa_0df2_d9bc),
        (0x4035_ffff_ffff_ffff, 0x41da_b5ad_b9c4_35e5),
        (0x4036_0000_0000_0000, 0x41da_b5ad_b9c4_3600),
        (0x4036_0000_0000_0001, 0x41da_b5ad_b9c4_361a),
        (0x4086_2e42_fefa_39ef, 0x7fdf_ffff_ffff_ff2a),
        (0x4086_33ce_8fb9_f87d, 0x7fef_ffff_ffff_fd3b),
        (0x4086_33ce_8fb9_f87e, 0x7ff0_0000_0000_0000),
        (0xc086_33ce_8fb9_f87e, 0x7ff0_0000_0000_0000),
        (0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
    ];
    for (input, expected) in cases {
        assert_bits(cosh(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn expm1_matches_openjdk_strict_math_bit_for_bit() {
    // These EXPM1 vectors were generated with OpenJDK StrictMath.expm1.
    let cases = [
        (0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
        (0x8000_0000_0000_0001, 0x8000_0000_0000_0001),
        (0x3c8f_ffff_ffff_ffff, 0x3c8f_ffff_ffff_ffff),
        (0x3c90_0000_0000_0000, 0x3c90_0000_0000_0000),
        (0x3c90_0000_0000_0001, 0x3c90_0000_0000_0001),
        (0x3fd9_9999_9999_999a, 0x3fdf_7a0e_4bee_ff80),
        (0xbfd9_9999_9999_999a, 0xbfd5_1979_f31b_1e25),
        (0x3fd6_2e42_fefa_39ef, 0x3fda_8279_99fc_ef32),
        (0xbfd6_2e42_fefa_39ef, 0xbfd2_bec3_3301_8867),
        (0x3fd0_0000_0000_0000, 0x3fd2_2d78_f0fa_061a),
        (0xbfd0_0000_0000_0000, 0xbfcc_5041_854d_f7d4),
        (0x3fe0_0000_0000_0000, 0x3fe4_c253_1c3c_0d38),
        (0xbfe0_0000_0000_0000, 0xbfd9_2e9a_0720_d3ec),
        (0x3ff0_0000_0000_0000, 0x3ffb_7e15_1628_aed2),
        (0xbff0_0000_0000_0000, 0xbfe4_3a54_e4e9_8864),
        (0x3ff0_a2b2_ffff_ffff, 0x3ffd_413e_ee38_ac54),
        (0x3ff0_a2b3_0000_0000, 0x3ffd_413e_ee38_ac56),
        (0x4034_0000_0000_0000, 0x41bc_eb08_8a68_e804),
        (0xc034_0000_0000_0000, 0xbfef_ffff_fee4_b79b),
        (0x404c_0000_0000_0000, 0x44fb_aed1_6a6e_0da7),
        (0xc04c_0000_0000_0000, 0xbff0_0000_0000_0000),
        (0x404c_8000_0000_0000, 0x4512_cffd_febd_e1a1),
        (0xc04c_8000_0000_0000, 0xbff0_0000_0000_0000),
        (0x4086_2e42_fefa_39ee, 0x7fef_ffff_ffff_fb2a),
        (0x4086_2e42_fefa_39ef, 0x7fef_ffff_ffff_ff2a),
        (0x4086_2e42_fefa_39f0, 0x7ff0_0000_0000_0000),
        (0xc087_4910_d52d_304f, 0xbff0_0000_0000_0000),
        (0xc087_4910_d52d_3050, 0xbff0_0000_0000_0000),
        (0xc087_4910_d52d_3051, 0xbff0_0000_0000_0000),
        (0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xbff0_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
        (0xfff8_0000_0000_5678, 0xfff8_0000_0000_5678),
    ];
    for (input, expected) in cases {
        assert_bits(expm1(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn log1p_matches_openjdk_math_bit_for_bit() {
    // These LOG1P vectors were generated with OpenJDK 8 Math.log1p and StrictMath.log1p.
    let cases = [
        (0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
        (0x8000_0000_0000_0001, 0x8000_0000_0000_0001),
        (0x3c8f_ffff_ffff_ffff, 0x3c8f_ffff_ffff_ffff),
        (0x3c90_0000_0000_0000, 0x3c90_0000_0000_0000),
        (0x3c90_0000_0000_0001, 0x3c90_0000_0000_0001),
        (0x3e1f_ffff_ffff_ffff, 0x3e1f_ffff_ff7f_ffff),
        (0x3e20_0000_0000_0000, 0x3e1f_ffff_ff80_0000),
        (0x3e20_0000_0000_0001, 0x3e1f_ffff_ff80_0002),
        (0x3fda_8279_ffff_ffff, 0x3fd6_2e43_471c_5d9d),
        (0x3fda_827a_0000_0000, 0x3fd6_2e43_471c_5d9e),
        (0x3fda_827a_0000_0001, 0x3fd6_2e43_471c_5d9f),
        (0xbfd2_bec2_ffff_ffff, 0xbfd6_2e42_b6d8_163f),
        (0xbfd2_bec3_0000_0000, 0xbfd6_2e42_b6d8_1640),
        (0xbfd2_bec3_0000_0001, 0xbfd6_2e42_b6d8_1642),
        (0x3fd0_0000_0000_0000, 0x3fcc_8ff7_c79a_9a22),
        (0xbfd0_0000_0000_0000, 0xbfd2_6962_1134_db92),
        (0x3ff0_0000_0000_0000, 0x3fe6_2e42_fefa_39ef),
        (0xbfef_ffff_ffff_ffff, 0xc042_5e4f_7b27_37fa),
        (0xbff0_0000_0000_0000, 0xfff0_0000_0000_0000),
        (0xbff0_0000_0000_0001, 0xfff8_0000_0000_0000),
        (0x433f_ffff_ffff_ffff, 0x4042_5e4f_7b27_37fa),
        (0x4340_0000_0000_0000, 0x4042_5e4f_7b27_37fa),
        (0x4340_0000_0000_0001, 0x4042_5e4f_7b27_37fa),
        (0x7fef_ffff_ffff_ffff, 0x4086_2e42_fefa_39ef),
        (0xffef_ffff_ffff_ffff, 0xfff8_0000_0000_0000),
        (0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xfff8_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
        (0xfff8_0000_0000_5678, 0xfff8_0000_0000_5678),
    ];
    for (input, expected) in cases {
        assert_bits(log1p(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn sinh_matches_openjdk_strict_math_bit_for_bit() {
    // These SINH vectors were generated with OpenJDK 8 StrictMath.sinh.
    let cases = [
        (0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
        (0x8000_0000_0000_0001, 0x8000_0000_0000_0001),
        (0x000f_ffff_ffff_ffff, 0x000f_ffff_ffff_ffff),
        (0x800f_ffff_ffff_ffff, 0x800f_ffff_ffff_ffff),
        (0x3e2f_ffff_ffff_ffff, 0x3e2f_ffff_ffff_ffff),
        (0x3e30_0000_0000_0000, 0x3e30_0000_0000_0000),
        (0x3e30_0000_0000_0001, 0x3e30_0000_0000_0001),
        (0x3fd0_0000_0000_0000, 0x3fd0_2acc_d9d0_8102),
        (0xbfd0_0000_0000_0000, 0xbfd0_2acc_d9d0_8102),
        (0x3fef_ffff_ffff_ffff, 0x3ff2_cd9f_c44e_b982),
        (0x3ff0_0000_0000_0000, 0x3ff2_cd9f_c44e_b982),
        (0xbff0_0000_0000_0000, 0xbff2_cd9f_c44e_b982),
        (0x4000_0000_0000_0000, 0x400d_03cf_63b6_e1a0),
        (0xc000_0000_0000_0000, 0xc00d_03cf_63b6_e1a0),
        (0x4035_ffff_ffff_ffff, 0x41da_b5ad_b9c4_35e5),
        (0x4036_0000_0000_0000, 0x41da_b5ad_b9c4_3600),
        (0xc036_0000_0000_0000, 0xc1da_b5ad_b9c4_3600),
        (0x4036_0000_0000_0001, 0x41da_b5ad_b9c4_361a),
        (0x4086_2e42_fefa_39ee, 0x7fdf_ffff_ffff_fb2a),
        (0x4086_2e42_fefa_39ef, 0x7fdf_ffff_ffff_ff2a),
        (0x4086_2e42_fefa_39f0, 0x7fe0_0000_0000_0196),
        (0xc086_2e42_fefa_39ef, 0xffdf_ffff_ffff_ff2a),
        (0x4086_33ce_8fb9_f87d, 0x7fef_ffff_ffff_fd3b),
        (0xc086_33ce_8fb9_f87d, 0xffef_ffff_ffff_fd3b),
        (0x4086_33ce_8fb9_f87e, 0x7ff0_0000_0000_0000),
        (0xc086_33ce_8fb9_f87e, 0xfff0_0000_0000_0000),
        (0x4086_33ce_8fb9_f87f, 0x7ff0_0000_0000_0000),
        (0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xfff0_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
        (0xfff8_0000_0000_5678, 0xfff8_0000_0000_5678),
    ];
    for (input, expected) in cases {
        assert_bits(sinh(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn tanh_matches_openjdk_strict_math_bit_for_bit() {
    // These TANH vectors were generated with OpenJDK 8 StrictMath.tanh.
    let cases = [
        (0x0000_0000_0000_0000, 0x0000_0000_0000_0000),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
        (0x0000_0000_0000_0001, 0x0000_0000_0000_0001),
        (0x8000_0000_0000_0001, 0x8000_0000_0000_0001),
        (0x3c6f_ffff_ffff_ffff, 0x3c6f_ffff_ffff_ffff),
        (0x3c70_0000_0000_0000, 0x3c70_0000_0000_0000),
        (0x3c7f_ffff_ffff_ffff, 0x3c7f_ffff_ffff_ffff),
        (0x3c80_0000_0000_0000, 0x3c80_0000_0000_0000),
        (0x3c80_0000_0000_0001, 0x3c80_0000_0000_0001),
        (0x3fd0_0000_0000_0000, 0x3fcf_597e_a69a_1c86),
        (0xbfd0_0000_0000_0000, 0xbfcf_597e_a69a_1c86),
        (0x3fef_ffff_ffff_ffff, 0x3fe8_5efa_b514_f394),
        (0x3ff0_0000_0000_0000, 0x3fe8_5efa_b514_f394),
        (0x3ff0_0000_0000_0001, 0x3fe8_5efa_b514_f395),
        (0x4035_ffff_ffff_ffff, 0x3ff0_0000_0000_0000),
        (0x4036_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (0x4036_0000_0000_0001, 0x3ff0_0000_0000_0000),
        (0x404e_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (0x7ff0_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xbff0_0000_0000_0000),
        (0x7ff8_0000_0000_1234, 0x7ff8_0000_0000_1234),
        (0xfff8_0000_0000_5678, 0xfff8_0000_0000_5678),
    ];
    for (input, expected) in cases {
        assert_bits(tanh(f64::from_bits(input)), f64::from_bits(expected));
    }
}

#[test]
fn hypot_matches_openjdk_strict_math_bit_for_bit() {
    // These HYPOT vectors were generated with OpenJDK 8 StrictMath.hypot.
    let cases = [
        (
            0x0000_0000_0000_0000,
            0x0000_0000_0000_0000,
            0x0000_0000_0000_0000,
        ),
        (
            0x8000_0000_0000_0000,
            0x0000_0000_0000_0000,
            0x0000_0000_0000_0000,
        ),
        (
            0x0000_0000_0000_0000,
            0x8000_0000_0000_0000,
            0x0000_0000_0000_0000,
        ),
        (
            0x8000_0000_0000_0000,
            0x8000_0000_0000_0000,
            0x0000_0000_0000_0000,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x3ff6_a09e_667f_3bcd,
        ),
        (
            0x4008_0000_0000_0000,
            0x4010_0000_0000_0000,
            0x4014_0000_0000_0000,
        ),
        (
            0xc008_0000_0000_0000,
            0x4010_0000_0000_0000,
            0x4014_0000_0000_0000,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x4001_e377_9b97_f4a8,
        ),
        (
            0x3fd0_0000_0000_0000,
            0x3fe0_0000_0000_0000,
            0x3fe1_e377_9b97_f4a8,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x43d0_0000_0000_0000,
            0x43d0_0000_0000_0000,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x43c0_0000_0000_0000,
            0x43c0_0000_0000_0000,
        ),
        (
            0x0000_0000_0000_0001,
            0x7fef_ffff_ffff_ffff,
            0x7fef_ffff_ffff_ffff,
        ),
        (
            0x7fef_ffff_ffff_ffff,
            0x7fef_ffff_ffff_ffff,
            0x7ff0_0000_0000_0000,
        ),
        (
            0x7fef_ffff_ffff_ffff,
            0x0000_0000_0000_0001,
            0x7fef_ffff_ffff_ffff,
        ),
        (
            0x0010_0000_0000_0000,
            0x0010_0000_0000_0000,
            0x0016_a09e_667f_3bcd,
        ),
        (
            0x0000_0000_0000_0001,
            0x0000_0000_0000_0001,
            0x0000_0000_0000_0001,
        ),
        (
            0x0000_0000_0000_0001,
            0x0000_0000_0000_0002,
            0x0000_0000_0000_0002,
        ),
        (
            0x000f_ffff_ffff_ffff,
            0x000f_ffff_ffff_ffff,
            0x0016_a09e_667f_3bcb,
        ),
        (
            0x7fd0_0000_0000_0000,
            0x7fd0_0000_0000_0000,
            0x7fd6_a09e_667f_3bcd,
        ),
        (
            0x7e70_0000_0000_0000,
            0x7e70_0000_0000_0000,
            0x7e76_a09e_667f_3bcd,
        ),
        (
            0x20b0_0000_0000_0000,
            0x20b0_0000_0000_0000,
            0x20b6_a09e_667f_3bcd,
        ),
        (
            0x0000_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
        ),
        (
            0x7ff0_0000_0000_0000,
            0x7ff8_0000_0000_1234,
            0x7ff0_0000_0000_0000,
        ),
        (
            0x7ff8_0000_0000_1234,
            0x3ff0_0000_0000_0000,
            0x7ff8_0000_0000_1234,
        ),
        (
            0x7ff8_0000_0000_1234,
            0x7ff8_0000_0000_5678,
            0x7ff8_0000_0000_1234,
        ),
        (
            0x7ff0_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
        ),
        (
            0x7ff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
        ),
        (
            0x3ff0_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0x3ff6_a09e_667f_3bcd,
        ),
        (
            0x7fef_ffff_ffff_ffff,
            0x7fdf_ffff_ffff_ffff,
            0x7ff0_0000_0000_0000,
        ),
        (
            0x5f30_0000_0000_0000,
            0x5f30_0000_0000_0000,
            0x5f36_a09e_667f_3bcd,
        ),
        (
            0x5f30_0000_0000_0001,
            0x5f30_0000_0000_0001,
            0x5f36_a09e_667f_3bce,
        ),
        (
            0x20af_ffff_ffff_ffff,
            0x20af_ffff_ffff_ffff,
            0x20b6_a09e_667f_3bcc,
        ),
        (
            0x20b0_0000_0000_0001,
            0x20b0_0000_0000_0001,
            0x20b6_a09e_667f_3bce,
        ),
        (
            0x3ff0_0000_0000_0000,
            0x4008_0000_0000_0000,
            0x4009_4c58_3ada_5b53,
        ),
    ];
    for (x, y, expected) in cases {
        assert_bits(
            hypot(f64::from_bits(x), f64::from_bits(y)),
            f64::from_bits(expected),
        );
    }
}

#[test]
fn ieee_remainder_matches_java() {
    assert_bits(ieee_remainder(5.0, 3.0), -1.0);
    assert_bits(ieee_remainder(7.0, 2.0), -1.0);
    assert_bits(ieee_remainder(5.0, 2.0), 1.0);
    assert_bits(ieee_remainder(-5.0, 3.0), 1.0);
    assert_bits(ieee_remainder(-2.5, 1.0), -0.5);
    assert_bits(ieee_remainder(0.3, 0.1), -2.775_557_561_562_891_4e-17);
    // A zero result keeps the sign of the dividend.
    assert_bits(ieee_remainder(6.0, 3.0), 0.0);
    assert_bits(ieee_remainder(-6.0, 3.0), -0.0);
    assert_bits(ieee_remainder(-3.0, 3.0), -0.0);
    // Huge divisors skip the fmod reduction, tiny ones avoid halving.
    assert_bits(ieee_remainder(1.0, 1e308), 1.0);
    assert_bits(ieee_remainder(-1e308, 3.0), 1.0);
    assert_bits(ieee_remainder(1e308, 1e-308), 3.498_445_546_245_627e-309);
    assert_bits(ieee_remainder(6.0 * MIN_VALUE, 4.0 * MIN_VALUE), -9.9e-324);
    assert_bits(ieee_remainder(5.0 * MIN_VALUE, 4.0 * MIN_VALUE), MIN_VALUE);
    assert_bits(ieee_remainder(1.0, f64::INFINITY), 1.0);
    assert_bits(ieee_remainder(1.0, 0.0), f64::NAN);
    assert_bits(ieee_remainder(f64::INFINITY, 1.0), f64::NAN);
    assert_bits(ieee_remainder(f64::NAN, 1.0), f64::NAN);
    assert_bits(ieee_remainder(1.0, f64::NAN), f64::NAN);
}

#[test]
fn floor_div_and_mod() {
    assert_eq!(floor_div(7, 2).expect("floor_div should succeed"), 3);
    assert_eq!(floor_div(-7, 2).expect("floor_div should succeed"), -4);
    assert_eq!(floor_div(7, -2).expect("floor_div should succeed"), -4);
    assert_eq!(floor_div(-7, -2).expect("floor_div should succeed"), 3);
    assert_eq!(floor_div(6, 3).expect("floor_div should succeed"), 2);
    assert_eq!(floor_div(-6, 3).expect("floor_div should succeed"), -2);
    assert_eq!(
        floor_div(i64::MIN, -1).expect("floor_div should succeed"),
        i64::MIN
    );
    assert_eq!(
        floor_div(1, 0)
            .expect_err("floor_div should fail")
            .message(),
        "/ by zero"
    );
    assert_eq!(floor_mod(7, 2).expect("floor_mod should succeed"), 1);
    assert_eq!(floor_mod(-7, 2).expect("floor_mod should succeed"), 1);
    assert_eq!(floor_mod(7, -2).expect("floor_mod should succeed"), -1);
    assert_eq!(floor_mod(-7, -2).expect("floor_mod should succeed"), -1);
    assert_eq!(floor_mod(6, 3).expect("floor_mod should succeed"), 0);
    assert_eq!(floor_mod(-6, 3).expect("floor_mod should succeed"), 0);
    assert_eq!(
        floor_mod(i64::MIN, -1).expect("floor_mod should succeed"),
        0
    );
    assert_eq!(
        floor_mod(1, 0)
            .expect_err("floor_mod should fail")
            .message(),
        "/ by zero"
    );
}

#[test]
fn exact_arithmetic_detects_overflow() {
    assert_eq!(add_exact(1, 2).expect("add_exact should succeed"), 3);
    assert_eq!(
        add_exact(i64::MAX, 1)
            .expect_err("add_exact should fail")
            .message(),
        "long overflow"
    );
    assert_eq!(
        subtract_exact(1, 2).expect("subtract_exact should succeed"),
        -1
    );
    assert_eq!(
        subtract_exact(i64::MIN, 1)
            .expect_err("subtract_exact should fail")
            .message(),
        "long overflow"
    );
    assert_eq!(
        multiply_exact(3, 4).expect("multiply_exact should succeed"),
        12
    );
    assert_eq!(
        multiply_exact(i64::MAX, 2)
            .expect_err("multiply_exact should fail")
            .message(),
        "long overflow"
    );
    assert_eq!(
        increment_exact(1).expect("increment_exact should succeed"),
        2
    );
    assert_eq!(
        increment_exact(i64::MAX)
            .expect_err("increment_exact should fail")
            .message(),
        "long overflow"
    );
    assert_eq!(
        decrement_exact(1).expect("decrement_exact should succeed"),
        0
    );
    assert_eq!(
        decrement_exact(i64::MIN)
            .expect_err("decrement_exact should fail")
            .message(),
        "long overflow"
    );
    assert_eq!(negate_exact(1).expect("negate_exact should succeed"), -1);
    assert_eq!(
        negate_exact(i64::MIN)
            .expect_err("negate_exact should fail")
            .message(),
        "long overflow"
    );
    assert_eq!(to_int_exact(-5).expect("to_int_exact should succeed"), -5);
    assert_eq!(
        to_int_exact(i64::from(i32::MAX)).expect("to_int_exact should succeed"),
        i64::from(i32::MAX)
    );
    assert_eq!(
        to_int_exact(i64::from(i32::MAX) + 1)
            .expect_err("to_int_exact should fail")
            .message(),
        "integer overflow"
    );
}
