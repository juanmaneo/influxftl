// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
//
// `asin`, `acos`, `atan`, `atan2`, `cbrt`, `cosh`, `expm1`, `hypot`, `ieee_remainder`,
// `log1p`, `sinh` and `tanh` follow the algorithms of fdlibm's e_asin.c, e_acos.c, s_atan.c,
// e_atan2.c, s_cbrt.c, e_cosh.c, e_exp.c, s_expm1.c, e_hypot.c, e_remainder.c, s_log1p.c,
// e_sinh.c and s_tanh.c:
//   Copyright (C) 1993 and 2004 by Sun Microsystems, Inc. All rights reserved.
//   Developed at SunSoft, a Sun Microsystems, Inc. business.
//   Permission to use, copy, modify, and distribute this software is freely granted,
//   provided that this notice is preserved.

//! The `java.lang.Math` semantics that differ from, or are missing in, Rust's `f64` / `i64`.
//!
//! WarpScript programs observe the exact Java results of these functions (rounding of ties,
//! the sign of zero, `NaN` propagation, overflow behaviour), so each one implements the
//! contract documented for the Java method rather than calling the nearest Rust method.

use crate::error::fault::ArithmeticError;
use crate::error::{Error, Result};

const EXP_BIT_MASK: u64 = 0x7FF0_0000_0000_0000;
const SIGNIFICAND_WIDTH: i32 = 53;
const EXP_BIAS: i32 = 1023;
/// `Double.MAX_EXPONENT`.
pub const MAX_EXPONENT: i32 = 1023;
/// `Double.MIN_EXPONENT`.
pub const MIN_EXPONENT: i32 = -1022;
/// `Double.MIN_VALUE`, the smallest positive subnormal.
pub const MIN_VALUE: f64 = f64::from_bits(1);

/// `Math.round(double)`: the closest `long` to `a`, ties rounding towards positive infinity;
/// `NaN` gives 0 and out of range values saturate.
pub fn round(a: f64) -> i64 {
    // `floor(a + 0.5)` without the rounding error of the addition: `a - floor(a)` is exact
    // by the Sterbenz lemma whenever `|a| >= 0.5` (and trivially when the floor is zero),
    // and for `-0.5 < a < 0` it rounds monotonically to a value that is still at least one
    // half, so the comparison always decides like the exact computation. The `as` conversion
    // saturates and maps `NaN` (for which the comparison is false) to 0, like the JVM's `d2l`.
    let floor = a.floor();
    if a - floor >= 0.5 {
        (floor + 1.0) as i64
    } else {
        floor as i64
    }
}

/// `Math.rint`: the closest integer-valued `double`, ties rounding to the even neighbour.
pub fn rint(a: f64) -> f64 {
    a.round_ties_even()
}

/// `Math.signum(double)`: `NaN` and the two zeros are returned as is.
pub fn signum(d: f64) -> f64 {
    if d == 0.0 || d.is_nan() {
        d
    } else {
        1.0_f64.copysign(d)
    }
}

/// `Math.abs(long)`: `Long.MIN_VALUE` is its own absolute value.
pub fn abs_long(l: i64) -> i64 {
    l.wrapping_abs()
}

/// `Math.max(double, double)`: `NaN` if either argument is `NaN`, `0.0` beats `-0.0`.
pub fn max(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && a.is_sign_negative() {
        return b;
    }
    if a >= b { a } else { b }
}

/// `Math.min(double, double)`: `NaN` if either argument is `NaN`, `-0.0` beats `0.0`.
pub fn min(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && b.is_sign_negative() {
        return b;
    }
    if a <= b { a } else { b }
}

/// `Math.pow`: like Rust's `powf` except that a `NaN` exponent always gives `NaN` and
/// `|x| == 1` raised to an infinite power is `NaN` (C99 returns `1.0` in both cases).
#[allow(clippy::float_cmp)]
pub fn pow(a: f64, b: f64) -> f64 {
    if b.is_nan() || (a.abs() == 1.0 && b.is_infinite()) {
        f64::NAN
    } else {
        a.powf(b)
    }
}

/// The `f64` nearest to `m × 2^e` (ties to even), `sticky` telling that `m` is the truncation
/// of a value with more non-zero bits below: the correct rounding Java applies when it
/// converts an exact binary value (`Double.parseDouble` of a hexadecimal literal,
/// `BigDecimal.doubleValue()`). Zero gives `0.0`, overflows give infinity.
pub fn binary_to_f64(m: u64, e: i64, sticky: bool) -> f64 {
    if m == 0 {
        return 0.0;
    }
    let leading = m.leading_zeros();
    let m = m << leading;
    // The value is `m * 2^e` with the top bit of `m` set: its unbiased exponent is `top`.
    let top = 63 + e - i64::from(leading);
    if top > 1023 {
        return f64::INFINITY;
    }
    // The bits of `m` below the 53 kept (fewer for a subnormal) are rounded off.
    let shift = 11 + (-1022 - top).max(0);
    if shift > 64 {
        // Below half the least subnormal.
        return 0.0;
    }
    let shift = shift as u32;
    let wide = u128::from(m);
    let mut kept = (wide >> shift) as u64;
    let rest = wide & ((1u128 << shift) - 1);
    let half = 1u128 << (shift - 1);
    if rest > half || rest == half && (sticky || kept & 1 == 1) {
        kept += 1;
    }
    // A normal value adds its biased exponent minus one to the mantissa and its implicit
    // bit, so that a rounding carry moves to the next exponent (up to infinity).
    let bits = if top >= -1022 {
        (((top + 1022) as u64) << 52) + kept
    } else {
        kept
    };
    f64::from_bits(bits)
}

/// `Math.getExponent(double)`: the unbiased exponent; `MAX_EXPONENT + 1` for `NaN` and the
/// infinities, `MIN_EXPONENT - 1` for zero and the subnormals.
pub fn get_exponent(d: f64) -> i32 {
    (((d.to_bits() & EXP_BIT_MASK) >> (SIGNIFICAND_WIDTH - 1)) as i32) - EXP_BIAS
}

/// The normal double `2^n`, for `MIN_EXPONENT <= n <= MAX_EXPONENT`.
fn power_of_two(n: i32) -> f64 {
    f64::from_bits(((n + EXP_BIAS) as u64) << (SIGNIFICAND_WIDTH - 1))
}

/// `Math.ulp(double)`: the positive distance between `d` and the double of next larger
/// magnitude; `NaN` for `NaN`, infinity for an infinity, `Double.MIN_VALUE` for zero.
pub fn ulp(d: f64) -> f64 {
    let magnitude = d.abs();
    if !magnitude.is_finite() {
        return magnitude;
    }
    // Adjacent doubles subtract exactly. Above `Double.MAX_VALUE` there is no next double:
    // the ulp is then the distance to the previous one, which is the same.
    let next = magnitude.next_up();
    if next.is_infinite() {
        magnitude - magnitude.next_down()
    } else {
        next - magnitude
    }
}

/// `Math.nextAfter(double, double)`: the neighbour of `start` in the direction of `direction`;
/// `direction` itself when they are equal (so `-0.0` towards `0.0` gives `0.0`).
pub fn next_after(start: f64, direction: f64) -> f64 {
    match start.partial_cmp(&direction) {
        Some(std::cmp::Ordering::Less) => start.next_up(),
        Some(std::cmp::Ordering::Greater) => start.next_down(),
        Some(std::cmp::Ordering::Equal) => direction,
        None => start + direction,
    }
}

/// `Math.scalb(double, int)`: `d * 2^scale_factor` rounded as a single correctly rounded
/// multiplication (overflow gives an infinity, a subnormal result is rounded once).
pub fn scalb(d: f64, scale_factor: i32) -> f64 {
    // Multiplying by a power of two is exact as long as the result is normal, so the scaling
    // is done in steps that keep every intermediate result normal (or already zero or
    // infinite): only the final multiplication can round or overflow. Two steps are enough,
    // because `MIN_VALUE * 2^2046` and `MAX_VALUE * 2^-1938` are normal: whatever exponent
    // remains after them can only drive the result to infinity or to zero.
    const UP: f64 = f64::from_bits(((2 * EXP_BIAS) as u64) << (SIGNIFICAND_WIDTH - 1));
    const UP_EXPONENT: i32 = MAX_EXPONENT;
    // 2^-969: the largest magnitude times it stays normal, and so does a normal number down
    // to 2^-53, below which the result is zero anyway.
    const DOWN_EXPONENT: i32 = MIN_EXPONENT + SIGNIFICAND_WIDTH;
    const DOWN: f64 =
        f64::from_bits(((DOWN_EXPONENT + EXP_BIAS) as u64) << (SIGNIFICAND_WIDTH - 1));
    let mut d = d;
    let mut n = scale_factor;
    if n > MAX_EXPONENT {
        d *= UP;
        n -= UP_EXPONENT;
        if n > MAX_EXPONENT {
            d *= UP;
            n = (n - UP_EXPONENT).min(MAX_EXPONENT);
        }
    } else if n < MIN_EXPONENT {
        d *= DOWN;
        n -= DOWN_EXPONENT;
        if n < MIN_EXPONENT {
            d *= DOWN;
            n = (n - DOWN_EXPONENT).max(MIN_EXPONENT);
        }
    }
    d * power_of_two(n)
}

/// `StrictMath.cbrt` (fdlibm `cbrt`), with the same raw-bit results as OpenJDK 8 `Math` and
/// `StrictMath`. Signed zero and quiet NaN payloads are preserved.
#[allow(clippy::many_single_char_names)]
pub fn cbrt(input: f64) -> f64 {
    const SIGN_MASK: u64 = 0x8000_0000_0000_0000;
    const LOW_WORD_MASK: u64 = 0x0000_0000_ffff_ffff;
    const B1: u32 = 715_094_163;
    const B2: u32 = 696_219_795;
    const C: f64 = f64::from_bits(0x3fe1_5f15_f15f_15f1);
    const D: f64 = f64::from_bits(0xbfe6_91de_2532_c834);
    const E: f64 = f64::from_bits(0x3ff6_a0ea_0ea0_ea0f);
    const F: f64 = f64::from_bits(0x3ff9_b6db_6db6_db6e);
    const G: f64 = f64::from_bits(0x3fd6_db6d_b6db_6db7);

    let bits = input.to_bits();
    let sign = bits & SIGN_MASK;
    let absolute_bits = bits & !SIGN_MASK;
    let high_word = (absolute_bits >> 32) as u32;

    if high_word >= 0x7ff0_0000 {
        return input + input;
    }
    if absolute_bits == 0 {
        return input;
    }

    let x = f64::from_bits(absolute_bits);
    let mut t = if high_word < 0x0010_0000 {
        let scaled = f64::from_bits(0x4350_0000_0000_0000) * x;
        let scaled_bits = scaled.to_bits();
        let seed_high_word = (scaled_bits >> 32) as u32 / 3 + B2;
        f64::from_bits((u64::from(seed_high_word) << 32) | (scaled_bits & LOW_WORD_MASK))
    } else {
        let seed_high_word = high_word / 3 + B1;
        f64::from_bits(u64::from(seed_high_word) << 32)
    };

    let r = t * t / x;
    let s = C + r * t;
    t *= G + F / (s + E + D / s);

    let chopped_high_word = ((t.to_bits() >> 32) as u32) + 1;
    t = f64::from_bits(u64::from(chopped_high_word) << 32);
    let s = t * t;
    let r = x / s;
    let w = t + t;
    let r = (r - t) / (w + r);
    t += t * r;

    f64::from_bits(t.to_bits() | sign)
}

/// `StrictMath.asin` (fdlibm `__ieee754_asin`), with the same raw-bit results as OpenJDK 27.
/// NaN is returned unchanged; out-of-domain inputs produce Java's negative quiet NaN.
pub fn asin(input: f64) -> f64 {
    const ONE: f64 = f64::from_bits(0x3ff0_0000_0000_0000);
    const PIO2_HI: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
    const PIO2_LO: f64 = f64::from_bits(0x3c91_a626_3314_5c07);
    const PIO4_HI: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);
    const P_S0: f64 = f64::from_bits(0x3fc5_5555_5555_5555);
    const P_S1: f64 = f64::from_bits(0xbfd4_d612_03eb_6f7d);
    const P_S2: f64 = f64::from_bits(0x3fc9_c155_0e88_4455);
    const P_S3: f64 = f64::from_bits(0xbfa4_8228_b568_8f3b);
    const P_S4: f64 = f64::from_bits(0x3f49_efe0_7501_b288);
    const P_S5: f64 = f64::from_bits(0x3f02_3de1_0dfd_f709);
    const Q_S1: f64 = f64::from_bits(0xc003_3a27_1c8a_2d4b);
    const Q_S2: f64 = f64::from_bits(0x4000_2ae5_9c59_8ac8);
    const Q_S3: f64 = f64::from_bits(0xbfe6_066c_1b8d_0159);
    const Q_S4: f64 = f64::from_bits(0x3fb3_b8c5_b12e_9282);

    if input.is_nan() {
        return input;
    }
    let bits = input.to_bits();
    let magnitude = bits & 0x7fff_ffff_ffff_ffff;
    if magnitude >= 0x3ff0_0000_0000_0000 {
        return if magnitude == 0x3ff0_0000_0000_0000 {
            input * PIO2_HI + input * PIO2_LO
        } else {
            f64::from_bits(0xfff8_0000_0000_0000)
        };
    }

    if magnitude < 0x3fe0_0000_0000_0000 {
        if magnitude < 0x3e40_0000_0000_0000 {
            return input;
        }
        let square = input * input;
        let numerator = square
            * (P_S0
                + square
                    * (P_S1 + square * (P_S2 + square * (P_S3 + square * (P_S4 + square * P_S5)))));
        let denominator = ONE + square * (Q_S1 + square * (Q_S2 + square * (Q_S3 + square * Q_S4)));
        return input + input * (numerator / denominator);
    }

    let remainder = ONE - input.abs();
    let half_remainder = remainder * 0.5;
    let numerator = half_remainder
        * (P_S0
            + half_remainder
                * (P_S1
                    + half_remainder
                        * (P_S2
                            + half_remainder
                                * (P_S3 + half_remainder * (P_S4 + half_remainder * P_S5)))));
    let denominator = ONE
        + half_remainder
            * (Q_S1 + half_remainder * (Q_S2 + half_remainder * (Q_S3 + half_remainder * Q_S4)));
    let square_root = half_remainder.sqrt();
    let result = if magnitude >= 0x3fef_3333_0000_0000 {
        let ratio = numerator / denominator;
        PIO2_HI - (2.0 * (square_root + square_root * ratio) - PIO2_LO)
    } else {
        let truncated_square_root = f64::from_bits(square_root.to_bits() & 0xffff_ffff_0000_0000);
        let correction = (half_remainder - truncated_square_root * truncated_square_root)
            / (square_root + truncated_square_root);
        let ratio = numerator / denominator;
        let numerator_correction = 2.0 * square_root * ratio - (PIO2_LO - 2.0 * correction);
        let denominator_correction = PIO4_HI - 2.0 * truncated_square_root;
        PIO4_HI - (numerator_correction - denominator_correction)
    };
    if input.is_sign_negative() {
        -result
    } else {
        result
    }
}

/// `StrictMath.acos` (fdlibm `__ieee754_acos`), with the same raw-bit results as OpenJDK 27.
/// NaN is returned unchanged; out-of-domain inputs produce Java's negative quiet NaN.
pub fn acos(input: f64) -> f64 {
    const ONE: f64 = f64::from_bits(0x3ff0_0000_0000_0000);
    const PI: f64 = f64::from_bits(0x4009_21fb_5444_2d18);
    const PIO2_HI: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
    const PIO2_LO: f64 = f64::from_bits(0x3c91_a626_3314_5c07);
    const P_S0: f64 = f64::from_bits(0x3fc5_5555_5555_5555);
    const P_S1: f64 = f64::from_bits(0xbfd4_d612_03eb_6f7d);
    const P_S2: f64 = f64::from_bits(0x3fc9_c155_0e88_4455);
    const P_S3: f64 = f64::from_bits(0xbfa4_8228_b568_8f3b);
    const P_S4: f64 = f64::from_bits(0x3f49_efe0_7501_b288);
    const P_S5: f64 = f64::from_bits(0x3f02_3de1_0dfd_f709);
    const Q_S1: f64 = f64::from_bits(0xc003_3a27_1c8a_2d4b);
    const Q_S2: f64 = f64::from_bits(0x4000_2ae5_9c59_8ac8);
    const Q_S3: f64 = f64::from_bits(0xbfe6_066c_1b8d_0159);
    const Q_S4: f64 = f64::from_bits(0x3fb3_b8c5_b12e_9282);

    if input.is_nan() {
        return input;
    }
    let magnitude = input.to_bits() & 0x7fff_ffff_ffff_ffff;
    if magnitude >= 0x3ff0_0000_0000_0000 {
        return if magnitude == 0x3ff0_0000_0000_0000 {
            if input.is_sign_negative() {
                PI + 2.0 * PIO2_LO
            } else {
                0.0
            }
        } else {
            f64::from_bits(0xfff8_0000_0000_0000)
        };
    }

    if magnitude < 0x3fe0_0000_0000_0000 {
        if magnitude <= 0x3c60_0000_0000_0000 {
            return PIO2_HI + PIO2_LO;
        }
        let square = input * input;
        let numerator = square
            * (P_S0
                + square
                    * (P_S1 + square * (P_S2 + square * (P_S3 + square * (P_S4 + square * P_S5)))));
        let denominator = ONE + square * (Q_S1 + square * (Q_S2 + square * (Q_S3 + square * Q_S4)));
        let ratio = numerator / denominator;
        return PIO2_HI - (input - (PIO2_LO - input * ratio));
    }

    if input.is_sign_negative() {
        // Preserve fdlibm's operation order; in this branch the sum stays within [0, 0.5].
        #[allow(clippy::manual_midpoint)]
        let half_remainder = (ONE + input) * 0.5;
        let numerator = half_remainder
            * (P_S0
                + half_remainder
                    * (P_S1
                        + half_remainder
                            * (P_S2
                                + half_remainder
                                    * (P_S3 + half_remainder * (P_S4 + half_remainder * P_S5)))));
        let denominator = ONE
            + half_remainder
                * (Q_S1
                    + half_remainder * (Q_S2 + half_remainder * (Q_S3 + half_remainder * Q_S4)));
        let square_root = half_remainder.sqrt();
        let ratio = numerator / denominator;
        let correction = ratio * square_root - PIO2_LO;
        PI - 2.0 * (square_root + correction)
    } else {
        let half_remainder = (ONE - input) * 0.5;
        let square_root = half_remainder.sqrt();
        let truncated_square_root = f64::from_bits(square_root.to_bits() & 0xffff_ffff_0000_0000);
        let correction = (half_remainder - truncated_square_root * truncated_square_root)
            / (square_root + truncated_square_root);
        let numerator = half_remainder
            * (P_S0
                + half_remainder
                    * (P_S1
                        + half_remainder
                            * (P_S2
                                + half_remainder
                                    * (P_S3 + half_remainder * (P_S4 + half_remainder * P_S5)))));
        let denominator = ONE
            + half_remainder
                * (Q_S1
                    + half_remainder * (Q_S2 + half_remainder * (Q_S3 + half_remainder * Q_S4)));
        let ratio = numerator / denominator;
        let square_root_correction = ratio * square_root + correction;
        2.0 * (truncated_square_root + square_root_correction)
    }
}

/// `StrictMath.atan` (fdlibm `atan`), with the same raw-bit results as OpenJDK 27.
/// NaNs and signed zero are returned unchanged.
pub fn atan(input: f64) -> f64 {
    const ONE: f64 = f64::from_bits(0x3ff0_0000_0000_0000);
    const ATAN_HI: [f64; 4] = [
        f64::from_bits(0x3fdd_ac67_0561_bb4f),
        f64::from_bits(0x3fe9_21fb_5444_2d18),
        f64::from_bits(0x3fef_730b_d281_f69b),
        f64::from_bits(0x3ff9_21fb_5444_2d18),
    ];
    const ATAN_LO: [f64; 4] = [
        f64::from_bits(0x3c7a_2b7f_222f_65e2),
        f64::from_bits(0x3c81_a626_3314_5c07),
        f64::from_bits(0x3c70_0788_7af0_cbbd),
        f64::from_bits(0x3c91_a626_3314_5c07),
    ];
    const AT: [f64; 11] = [
        f64::from_bits(0x3fd5_5555_5555_550d),
        f64::from_bits(0xbfc9_9999_9998_ebc4),
        f64::from_bits(0x3fc2_4924_9200_83ff),
        f64::from_bits(0xbfbc_71c6_fe23_1671),
        f64::from_bits(0x3fb7_45cd_c54c_206e),
        f64::from_bits(0xbfb3_b0f2_af74_9a6d),
        f64::from_bits(0x3fb1_0d66_a0d0_3d51),
        f64::from_bits(0xbfad_de2d_52de_fd9a),
        f64::from_bits(0x3fa9_7b4b_2476_0deb),
        f64::from_bits(0xbfa2_b444_2c6a_6c2f),
        f64::from_bits(0x3f90_ad3a_e322_da11),
    ];

    if input.is_nan() {
        return input;
    }

    let bits = input.to_bits();
    let magnitude = bits & 0x7fff_ffff_ffff_ffff;
    if magnitude >= 0x4410_0000_0000_0000 {
        let half_pi = ATAN_HI[3] + ATAN_LO[3];
        return if input.is_sign_negative() {
            -half_pi
        } else {
            half_pi
        };
    }

    let (x, reconstruction) = if magnitude < 0x3fdc_0000_0000_0000 {
        if magnitude < 0x3e20_0000_0000_0000 {
            return input;
        }
        (input, None)
    } else {
        let positive = input.abs();
        let (reduced, index) = if magnitude < 0x3ff3_0000_0000_0000 {
            if magnitude < 0x3fe6_0000_0000_0000 {
                ((2.0 * positive - ONE) / (2.0 + positive), 0)
            } else {
                ((positive - ONE) / (positive + ONE), 1)
            }
        } else if magnitude < 0x4003_8000_0000_0000 {
            ((positive - 1.5) / (ONE + 1.5 * positive), 2)
        } else {
            (-1.0 / positive, 3)
        };
        (reduced, Some((ATAN_HI[index], ATAN_LO[index])))
    };

    let square = x * x;
    let fourth_power = square * square;
    let odd = square
        * (AT[0]
            + fourth_power
                * (AT[2]
                    + fourth_power
                        * (AT[4]
                            + fourth_power
                                * (AT[6] + fourth_power * (AT[8] + fourth_power * AT[10])))));
    let even = fourth_power
        * (AT[1]
            + fourth_power
                * (AT[3] + fourth_power * (AT[5] + fourth_power * (AT[7] + fourth_power * AT[9]))));
    let polynomial = odd + even;

    match reconstruction {
        None => x - x * polynomial,
        Some((atan_hi, atan_lo)) => {
            let result = atan_hi - ((x * polynomial - atan_lo) - x);
            if input.is_sign_negative() {
                -result
            } else {
                result
            }
        }
    }
}

/// `StrictMath.atan2` (fdlibm `__ieee754_atan2`), with the same raw-bit results as OpenJDK.
/// NaNs are propagated by addition, preserving the platform's IEEE NaN payload behavior.
pub fn atan2(y: f64, x: f64) -> f64 {
    const ONE_BITS: u64 = 0x3ff0_0000_0000_0000;
    const INFINITY_BITS: u64 = 0x7ff0_0000_0000_0000;
    const ZERO: f64 = 0.0;
    const TINY: f64 = 1.0e-300;
    const PI: f64 = f64::from_bits(0x4009_21fb_5444_2d18);
    const PI_LO: f64 = f64::from_bits(0x3ca1_a626_3314_5c07);
    const PI_OVER_2: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
    const PI_OVER_4: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);

    if x.is_nan() || y.is_nan() {
        return x + y;
    }
    if x.to_bits() == ONE_BITS {
        return atan(y);
    }

    let x_bits = x.to_bits();
    let y_bits = y.to_bits();
    let x_magnitude = x_bits & 0x7fff_ffff_ffff_ffff;
    let y_magnitude = y_bits & 0x7fff_ffff_ffff_ffff;
    let quadrant = ((y_bits >> 63) | ((x_bits >> 62) & 0x2)) as u8;

    if y_magnitude == 0 {
        return match quadrant {
            0 | 1 => y,
            2 => PI + TINY,
            _ => -PI - TINY,
        };
    }
    if x_magnitude == 0 {
        return if y.is_sign_negative() {
            -PI_OVER_2 - TINY
        } else {
            PI_OVER_2 + TINY
        };
    }

    if x_magnitude == INFINITY_BITS {
        if y_magnitude == INFINITY_BITS {
            return match quadrant {
                0 => PI_OVER_4 + TINY,
                1 => -PI_OVER_4 - TINY,
                2 => 3.0 * PI_OVER_4 + TINY,
                _ => -3.0 * PI_OVER_4 - TINY,
            };
        }
        return match quadrant {
            0 => ZERO,
            1 => -ZERO,
            2 => PI + TINY,
            _ => -PI - TINY,
        };
    }
    if y_magnitude == INFINITY_BITS {
        return if y.is_sign_negative() {
            -PI_OVER_2 - TINY
        } else {
            PI_OVER_2 + TINY
        };
    }

    let x_exponent = ((x_bits >> 52) & 0x7ff) as i32;
    let y_exponent = ((y_bits >> 52) & 0x7ff) as i32;
    let exponent_difference = y_exponent - x_exponent;
    let angle = if exponent_difference > 60 {
        PI_OVER_2 + 0.5 * PI_LO
    } else if x.is_sign_negative() && exponent_difference < -60 {
        ZERO
    } else {
        atan((y / x).abs())
    };

    match quadrant {
        0 => angle,
        1 => -angle,
        2 => PI - (angle - PI_LO),
        _ => (angle - PI_LO) - PI,
    }
}

/// fdlibm `__ieee754_exp`, used by `COSH` and `SINH` to match `StrictMath` across hosts.
fn fdlibm_exp(mut x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const HUGE: f64 = 1.0e300;
    const TWO_M1000: f64 = f64::from_bits(0x0170_0000_0000_0000);
    const OVERFLOW_THRESHOLD: f64 = f64::from_bits(0x4086_2e42_fefa_39ef);
    const UNDERFLOW_THRESHOLD: f64 = f64::from_bits(0xc087_4910_d52d_3051);
    const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
    const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
    const INV_LN2: f64 = f64::from_bits(0x3ff7_1547_652b_82fe);
    const P1: f64 = f64::from_bits(0x3fc5_5555_5555_553e);
    const P2: f64 = f64::from_bits(0xbf66_c16c_16be_bd93);
    const P3: f64 = f64::from_bits(0x3f11_566a_af25_de2c);
    const P4: f64 = f64::from_bits(0xbebb_bd41_c5d2_6bf1);
    const P5: f64 = f64::from_bits(0x3e66_3769_72be_a4d0);

    let bits = x.to_bits();
    let high_word = ((bits >> 32) & 0x7fff_ffff) as u32;
    let sign = (bits >> 63) as u32;

    if high_word >= 0x4086_2e42 {
        if high_word >= 0x7ff0_0000 {
            if high_word & 0x000f_ffff != 0 || bits as u32 != 0 {
                return x + x;
            }
            return if sign == 0 { x } else { 0.0 };
        }
        if x > OVERFLOW_THRESHOLD {
            return HUGE * HUGE;
        }
        if x < UNDERFLOW_THRESHOLD {
            return TWO_M1000 * TWO_M1000;
        }
    }

    let (k, hi, lo);
    if high_word > 0x3fd6_2e42 {
        if high_word < 0x3ff0_a2b2 {
            if sign == 0 {
                hi = x - LN2_HI;
                lo = LN2_LO;
                k = 1;
            } else {
                hi = x + LN2_HI;
                lo = -LN2_LO;
                k = -1;
            }
        } else {
            k = (INV_LN2 * x + if sign == 0 { 0.5 } else { -0.5 }) as i32;
            let t = f64::from(k);
            hi = x - t * LN2_HI;
            lo = t * LN2_LO;
        }
        x = hi - lo;
    } else if high_word < 0x3e30_0000 {
        return ONE + x;
    } else {
        k = 0;
        hi = 0.0;
        lo = 0.0;
    }

    let square = x * x;
    let correction =
        x - square * (P1 + square * (P2 + square * (P3 + square * (P4 + square * P5))));
    let mut y = if k == 0 {
        return ONE - ((x * correction) / (correction - 2.0) - x);
    } else {
        ONE - (lo - (x * correction) / (2.0 - correction) - hi)
    };

    let y_high = (y.to_bits() >> 32) as u32;
    let exponent_adjustment = if k >= -1021 { k } else { k + 1000 };
    y = with_high_word(
        y,
        y_high.wrapping_add((exponent_adjustment as u32) << 20) as i32,
    );
    if k < -1021 { y * TWO_M1000 } else { y }
}

/// `StrictMath.expm1` (fdlibm `expm1`), used directly and by the hyperbolic functions.
// Keep fdlibm's compact symbols to make arithmetic review against `s_expm1.c` direct.
#[allow(clippy::many_single_char_names)]
pub fn expm1(x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const HUGE: f64 = 1.0e300;
    const TINY: f64 = 1.0e-300;
    const OVERFLOW_THRESHOLD: f64 = f64::from_bits(0x4086_2e42_fefa_39ef);
    const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
    const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
    const INV_LN2: f64 = f64::from_bits(0x3ff7_1547_652b_82fe);
    const Q1: f64 = f64::from_bits(0xbfa1_1111_1111_10f4);
    const Q2: f64 = f64::from_bits(0x3f5a_01a0_19fe_5585);
    const Q3: f64 = f64::from_bits(0xbf14_ce19_9eaa_dbb7);
    const Q4: f64 = f64::from_bits(0x3ed0_cfca_86e6_5239);
    const Q5: f64 = f64::from_bits(0xbe8a_fdb7_6e09_c32d);

    let bits = x.to_bits();
    let high_word = (bits >> 32) as u32;
    let sign = high_word & 0x8000_0000;
    let absolute_high_word = high_word & 0x7fff_ffff;

    if absolute_high_word >= 0x4043_687a {
        if absolute_high_word >= 0x4086_2e42 {
            if absolute_high_word >= 0x7ff0_0000 {
                if absolute_high_word & 0x000f_ffff != 0 || bits as u32 != 0 {
                    return x + x;
                }
                return if sign == 0 { x } else { -1.0 };
            }
            if x > OVERFLOW_THRESHOLD {
                return HUGE * HUGE;
            }
        }
        if sign != 0 && x + TINY < 0.0 {
            return TINY - ONE;
        }
    }

    let (k, c, reduced_x);
    if absolute_high_word > 0x3fd6_2e42 {
        let hi;
        let lo;
        if absolute_high_word < 0x3ff0_a2b2 {
            if sign == 0 {
                hi = x - LN2_HI;
                lo = LN2_LO;
                k = 1;
            } else {
                hi = x + LN2_HI;
                lo = -LN2_LO;
                k = -1;
            }
        } else {
            k = (INV_LN2 * x + if sign == 0 { 0.5 } else { -0.5 }) as i32;
            let t = f64::from(k);
            hi = x - t * LN2_HI;
            lo = t * LN2_LO;
        }
        reduced_x = hi - lo;
        c = (hi - reduced_x) - lo;
    } else if absolute_high_word < 0x3c90_0000 {
        let rounded = HUGE + x;
        return x - (rounded - (HUGE + x));
    } else {
        k = 0;
        c = 0.0;
        reduced_x = x;
    }

    let half_x = 0.5 * reduced_x;
    let half_square = reduced_x * half_x;
    let polynomial = ONE
        + half_square
            * (Q1
                + half_square * (Q2 + half_square * (Q3 + half_square * (Q4 + half_square * Q5))));
    let t = 3.0 - polynomial * half_x;
    let mut e = half_square * ((polynomial - t) / (6.0 - reduced_x * t));
    if k == 0 {
        return reduced_x - (reduced_x * e - half_square);
    }

    e = reduced_x * (e - c) - c;
    e -= half_square;
    if k == -1 {
        return 0.5 * (reduced_x - e) - 0.5;
    }
    if k == 1 {
        return if reduced_x < -0.25 {
            -2.0 * (e - (reduced_x + 0.5))
        } else {
            ONE + 2.0 * (reduced_x - e)
        };
    }

    let result;
    if k <= -2 || k > 56 {
        let y = ONE - (e - reduced_x);
        result = with_high_word(
            y,
            ((y.to_bits() >> 32) as u32).wrapping_add((k as u32) << 20) as i32,
        );
        return result - ONE;
    }

    let t = if k < 20 {
        with_high_word(ONE, 0x3ff0_0000 - (0x0020_0000 >> k))
    } else {
        with_high_word(ONE, (0x3ff - k) << 20)
    };
    let y = if k < 20 {
        t - (e - reduced_x)
    } else {
        reduced_x - (e + t) + ONE
    };
    with_high_word(
        y,
        ((y.to_bits() >> 32) as u32).wrapping_add((k as u32) << 20) as i32,
    )
}

/// `StrictMath.log1p` (fdlibm `log1p`), accurate for inputs near zero and at the domain boundary.
#[allow(clippy::float_cmp, clippy::many_single_char_names)]
pub fn log1p(x: f64) -> f64 {
    const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
    const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
    const TWO_54: f64 = f64::from_bits(0x4350_0000_0000_0000);
    const LP1: f64 = f64::from_bits(0x3fe5_5555_5555_5593);
    const LP2: f64 = f64::from_bits(0x3fd9_9999_9997_fa04);
    const LP3: f64 = f64::from_bits(0x3fd2_4924_9422_9359);
    const LP4: f64 = f64::from_bits(0x3fcc_71c5_1d8e_78af);
    const LP5: f64 = f64::from_bits(0x3fc7_4664_96cb_03de);
    const LP6: f64 = f64::from_bits(0x3fc3_9a09_d078_c69f);
    const LP7: f64 = f64::from_bits(0x3fc2_f112_df3e_5244);

    if x.is_nan() {
        return x + x;
    }

    let high_word = (x.to_bits() >> 32) as u32 as i32;
    let absolute_high_word = (high_word as u32) & 0x7fff_ffff;
    let mut k = 1;
    let mut f = 0.0;
    let mut c = 0.0;
    let mut hu = 0_u32;

    if high_word < 0x3fda_827a {
        if absolute_high_word >= 0x3ff0_0000 {
            return if x == -1.0 {
                f64::NEG_INFINITY
            } else {
                f64::from_bits(0xfff8_0000_0000_0000)
            };
        }
        if absolute_high_word < 0x3e20_0000 {
            if TWO_54 + x > 0.0 && absolute_high_word < 0x3c90_0000 {
                return x;
            }
            return x - x * x * 0.5;
        }
        if high_word > 0 || high_word <= 0xbfd2_bec3_u32 as i32 {
            k = 0;
            f = x;
            hu = 1;
        }
    }
    if high_word >= 0x7ff0_0000 {
        return x + x;
    }

    if k != 0 {
        let mut u;
        if high_word < 0x4340_0000 {
            u = 1.0 + x;
            hu = (u.to_bits() >> 32) as u32;
            k = (hu >> 20) as i32 - 1023;
            c = if k > 0 { 1.0 - (u - x) } else { x - (u - 1.0) };
            c /= u;
        } else {
            u = x;
            hu = (u.to_bits() >> 32) as u32;
            k = (hu >> 20) as i32 - 1023;
        }
        hu &= 0x000f_ffff;
        if hu < 0x0006_a09e {
            u = with_high_word(u, (hu | 0x3ff0_0000) as i32);
        } else {
            k += 1;
            u = with_high_word(u, (hu | 0x3fe0_0000) as i32);
            hu = (0x0010_0000 - hu) >> 2;
        }
        f = u - 1.0;
    }

    let half_square = 0.5 * f * f;
    if hu == 0 {
        if f == 0.0 {
            if k == 0 {
                return 0.0;
            }
            let k = f64::from(k);
            c += k * LN2_LO;
            return k * LN2_HI + c;
        }
        let remainder = half_square * (1.0 - 0.666_666_666_666_666_6 * f);
        if k == 0 {
            return f - remainder;
        }
        let k = f64::from(k);
        return k * LN2_HI - ((remainder - (k * LN2_LO + c)) - f);
    }

    let s = f / (2.0 + f);
    let z = s * s;
    let remainder = z * (LP1 + z * (LP2 + z * (LP3 + z * (LP4 + z * (LP5 + z * (LP6 + z * LP7))))));
    if k == 0 {
        f - (half_square - s * (half_square + remainder))
    } else {
        let k = f64::from(k);
        k * LN2_HI - ((half_square - (s * (half_square + remainder) + (k * LN2_LO + c))) - f)
    }
}

/// `StrictMath.tanh` (fdlibm `tanh`), using the local fdlibm `expm1` helper.
pub fn tanh(x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const TINY: f64 = 1.0e-300;

    let bits = x.to_bits();
    let signed_high_word = (bits >> 32) as i32;
    let absolute_high_word = (signed_high_word as u32) & 0x7fff_ffff;

    if absolute_high_word >= 0x7ff0_0000 {
        return if signed_high_word >= 0 {
            ONE / x + ONE
        } else {
            ONE / x - ONE
        };
    }

    let result = if absolute_high_word < 0x4036_0000 {
        if absolute_high_word < 0x3c80_0000 {
            return x * (ONE + x);
        }

        let absolute = x.abs();
        if absolute_high_word >= 0x3ff0_0000 {
            let exponential_minus_one = expm1(2.0 * absolute);
            ONE - 2.0 / (exponential_minus_one + 2.0)
        } else {
            let exponential_minus_one = expm1(-2.0 * absolute);
            -exponential_minus_one / (exponential_minus_one + 2.0)
        }
    } else {
        ONE - TINY
    };

    if signed_high_word >= 0 {
        result
    } else {
        -result
    }
}

/// `StrictMath.sinh` (fdlibm `__ieee754_sinh`), preserving signed zero and OpenJDK raw-bit results.
pub fn sinh(x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const SHUGE: f64 = 1.0e307;

    let bits = x.to_bits();
    let signed_high_word = (bits >> 32) as i32;
    let absolute_high_word = (signed_high_word as u32) & 0x7fff_ffff;

    if absolute_high_word >= 0x7ff0_0000 {
        return x + x;
    }

    let half = if signed_high_word < 0 { -0.5 } else { 0.5 };
    if absolute_high_word < 0x4036_0000 {
        if absolute_high_word < 0x3e30_0000 && SHUGE + x > ONE {
            return x;
        }

        let exponential_minus_one = expm1(x.abs());
        if absolute_high_word < 0x3ff0_0000 {
            return half
                * (2.0 * exponential_minus_one
                    - exponential_minus_one * exponential_minus_one
                        / (exponential_minus_one + ONE));
        }
        return half
            * (exponential_minus_one + exponential_minus_one / (exponential_minus_one + ONE));
    }

    if absolute_high_word < 0x4086_2e42 {
        return half * fdlibm_exp(x.abs());
    }

    let low_word = bits as u32;
    if absolute_high_word < 0x4086_33ce
        || absolute_high_word == 0x4086_33ce && low_word <= 0x8fb9_f87d
    {
        let exponential = fdlibm_exp(0.5 * x.abs());
        return (half * exponential) * exponential;
    }

    x * SHUGE
}

/// `StrictMath.cosh` (fdlibm `__ieee754_cosh`).
pub fn cosh(x: f64) -> f64 {
    let bits = x.to_bits();
    let high_word = ((bits >> 32) & 0x7fff_ffff) as u32;

    if high_word >= 0x7ff0_0000 {
        return x * x;
    }

    let absolute = x.abs();
    if high_word < 0x3fd6_2e43 {
        let difference = expm1(absolute);
        let sum = 1.0 + difference;
        if high_word < 0x3c80_0000 {
            return sum;
        }
        return 1.0 + (difference * difference) / (sum + sum);
    }

    if high_word < 0x4036_0000 {
        let exponential = fdlibm_exp(absolute);
        return 0.5 * exponential + 0.5 / exponential;
    }

    if high_word < 0x4086_2e42 {
        return 0.5 * fdlibm_exp(absolute);
    }

    let low_word = bits as u32;
    if high_word < 0x4086_33ce || high_word == 0x4086_33ce && low_word <= 0x8fb9_f87d {
        let exponential = fdlibm_exp(0.5 * absolute);
        let half_exponential = 0.5 * exponential;
        return half_exponential * exponential;
    }

    1.0e300 * 1.0e300
}

/// Return the high word of `value` replaced by `high_word`, preserving its low word.
fn with_high_word(value: f64, high_word: i32) -> f64 {
    f64::from_bits((value.to_bits() & 0x0000_0000_ffff_ffff) | ((high_word as u64) << 32))
}

/// `StrictMath.hypot` (fdlibm `__ieee754_hypot`), preserving OpenJDK raw-bit results.
pub fn hypot(x: f64, y: f64) -> f64 {
    let x_bits = x.to_bits() & 0x7fff_ffff_ffff_ffff;
    let y_bits = y.to_bits() & 0x7fff_ffff_ffff_ffff;
    let x_high = (x_bits >> 32) as i32;
    let y_high = (y_bits >> 32) as i32;
    let (mut a, mut b, mut ha, mut hb) = if y_high > x_high {
        (
            f64::from_bits(y_bits),
            f64::from_bits(x_bits),
            y_high,
            x_high,
        )
    } else {
        (
            f64::from_bits(x_bits),
            f64::from_bits(y_bits),
            x_high,
            y_high,
        )
    };

    if ha - hb > 0x03c0_0000 {
        return a + b;
    }

    let mut scale_exponent = 0;
    if ha > 0x5f30_0000 {
        if ha >= 0x7ff0_0000 {
            let mut result = a + b;
            if ha == 0x7ff0_0000 && a.to_bits() as u32 == 0 {
                result = a;
            }
            if hb == 0x7ff0_0000 && b.to_bits() as u32 == 0 {
                result = b;
            }
            return result;
        }

        ha -= 0x2580_0000;
        hb -= 0x2580_0000;
        scale_exponent += 600;
        a = with_high_word(a, ha);
        b = with_high_word(b, hb);
    }

    if hb < 0x20b0_0000 {
        if hb <= 0x000f_ffff {
            if hb == 0 && b.to_bits() as u32 == 0 {
                return a;
            }
            let scale = f64::from_bits(0x7fd0_0000_0000_0000);
            b *= scale;
            a *= scale;
            scale_exponent -= 1022;
        } else {
            ha += 0x2580_0000;
            hb += 0x2580_0000;
            scale_exponent -= 600;
            a = with_high_word(a, ha);
            b = with_high_word(b, hb);
        }
    }

    let difference = a - b;
    let result = if difference > b {
        let high = with_high_word(0.0, ha);
        let low = a - high;
        (high * high - (b * -b - low * (a + high))).sqrt()
    } else {
        a += a;
        let y_high = with_high_word(0.0, hb);
        let y_low = b - y_high;
        let high = with_high_word(0.0, ha + 0x0010_0000);
        let low = a - high;
        (high * y_high - (difference * -difference - (high * y_low + low * b))).sqrt()
    };

    if scale_exponent == 0 {
        result
    } else {
        let scale = f64::from_bits(((scale_exponent + 1023) as u64) << 52);
        scale * result
    }
}

/// `Math.IEEEremainder` (fdlibm `__ieee754_remainder`): `x - n * p` where `n` is the integer
/// closest to `x / p`, ties to even; the result keeps the sign of `x`, and a zero result keeps
/// it too.
#[allow(clippy::float_cmp)]
pub fn ieee_remainder(x: f64, p: f64) -> f64 {
    if p == 0.0 || x.is_infinite() || x.is_nan() || p.is_nan() {
        return f64::NAN;
    }
    if x.abs() == p.abs() {
        return 0.0 * x;
    }
    let negative = x.is_sign_negative();
    let mut x = x;
    // |p| < 2^1023 so that 2p is finite: reduce x into [0, 2p) first.
    if p.abs() < f64::from_bits(0x7FE0_0000_0000_0000) {
        x %= p + p;
    }
    let mut x = x.abs();
    let p = p.abs();
    // Below 2^-1021 the half of p would lose precision; compare doubled x instead.
    if p < f64::from_bits(0x0020_0000_0000_0000) {
        if x + x > p {
            x -= p;
            if x + x >= p {
                x -= p;
            }
        }
    } else {
        let p_half = 0.5 * p;
        if x > p_half {
            x -= p;
            if x >= p_half {
                x -= p;
            }
        }
    }
    let x = if x == 0.0 { 0.0 } else { x };
    if negative { -x } else { x }
}

/// `Math.floorDiv(long, long)`: division rounding towards negative infinity.
pub fn floor_div(x: i64, y: i64) -> Result<i64> {
    if y == 0 {
        return Err(Error::division_by_zero());
    }
    let q = x.wrapping_div(y);
    // Different signs and a non-zero remainder: round down.
    if (x ^ y) < 0 && q.wrapping_mul(y) != x {
        Ok(q.wrapping_sub(1))
    } else {
        Ok(q)
    }
}

/// `Math.floorMod(long, long)`: the remainder of [`floor_div`], which has the sign of `y`.
pub fn floor_mod(x: i64, y: i64) -> Result<i64> {
    if y == 0 {
        return Err(Error::division_by_zero());
    }
    let m = x.wrapping_rem(y);
    if (m ^ y) < 0 && m != 0 {
        Ok(m.wrapping_add(y))
    } else {
        Ok(m)
    }
}

/// `Math.addExact(long, long)`.
pub fn add_exact(x: i64, y: i64) -> Result<i64> {
    x.checked_add(y)
        .ok_or_else(|| ArithmeticError::LongOverflow.into())
}

/// `Math.subtractExact(long, long)`.
pub fn subtract_exact(x: i64, y: i64) -> Result<i64> {
    x.checked_sub(y)
        .ok_or_else(|| ArithmeticError::LongOverflow.into())
}

/// `Math.multiplyExact(long, long)`.
pub fn multiply_exact(x: i64, y: i64) -> Result<i64> {
    x.checked_mul(y)
        .ok_or_else(|| ArithmeticError::LongOverflow.into())
}

/// `Math.incrementExact(long)`.
pub fn increment_exact(x: i64) -> Result<i64> {
    x.checked_add(1)
        .ok_or_else(|| ArithmeticError::LongOverflow.into())
}

/// `Math.decrementExact(long)`.
pub fn decrement_exact(x: i64) -> Result<i64> {
    x.checked_sub(1)
        .ok_or_else(|| ArithmeticError::LongOverflow.into())
}

/// `Math.negateExact(long)`.
pub fn negate_exact(x: i64) -> Result<i64> {
    x.checked_neg()
        .ok_or_else(|| ArithmeticError::LongOverflow.into())
}

/// `Math.toIntExact(long)`: the value when it fits in 32 bits.
pub fn to_int_exact(x: i64) -> Result<i64> {
    i32::try_from(x)
        .map(i64::from)
        .map_err(|_| ArithmeticError::IntegerOverflow.into())
}
