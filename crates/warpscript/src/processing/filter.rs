// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! The filters of `PImage.filter` (`Pfilter`): thresholding, grey levels, opacity, inversion,
//! posterizing, blur, erosion and dilation of the pixels of an image.
//!
//! `THRESHOLD`, `GRAY`, `OPAQUE`, `INVERT`, `POSTERIZE` and `BLUR` are Processing's formulas, bit
//! for bit (`BLUR` with the quirks of `PImage.blurARGB`), and `ERODE` and `DILATE` pick the darkest
//! or lightest of a pixel and its four neighbours by luminance, which is what the Processing
//! results show.

use super::finite;
use super::image::{Image, argb, channels};
use crate::error::processing::ProcessingError;
use crate::error::{Error, Result};

/// The kinds of filter, with the names a script spells them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `THRESHOLD`: black or white by the brightest channel, against a level (0.5 by default).
    Threshold,
    /// `GRAY`: the luminance of each pixel.
    Gray,
    /// `OPAQUE`: every pixel made opaque.
    Opaque,
    /// `INVERT`: each colour channel inverted.
    Invert,
    /// `POSTERIZE`: each channel reduced to a number of levels, which the script gives.
    Posterize,
    /// `BLUR`: a weighted average of the pixels around (parameter 1 by default).
    Blur,
    /// `ERODE`: each pixel becomes the darkest of itself and its neighbours.
    Erode,
    /// `DILATE`: each pixel becomes the lightest of itself and its neighbours.
    Dilate,
}

impl Kind {
    /// The name of the kind, as the script spells it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Threshold => "THRESHOLD",
            Kind::Gray => "GRAY",
            Kind::Opaque => "OPAQUE",
            Kind::Invert => "INVERT",
            Kind::Posterize => "POSTERIZE",
            Kind::Blur => "BLUR",
            Kind::Erode => "ERODE",
            Kind::Dilate => "DILATE",
        }
    }

    /// Whether the kind takes a parameter (`filter(kind, param)`). The others refuse one.
    fn takes_param(self) -> bool {
        matches!(self, Kind::Threshold | Kind::Posterize | Kind::Blur)
    }
}

/// The luminance of a pixel, in `0..=255`: `(77 red + 151 green + 28 blue) >> 8`.
fn luminance(colour: u32) -> u32 {
    let (_, red, green, blue) = channels(colour);
    (77 * u32::from(red) + 151 * u32::from(green) + 28 * u32::from(blue)) >> 8
}

/// `PImage.filter(kind)` when `param` is `None`, `filter(kind, param)` otherwise. A parameter
/// that is not finite was refused by the caller already, but is checked again where it is
/// multiplied.
pub fn apply(image: &mut Image, kind: Kind, param: Option<f32>) -> Result<()> {
    let param = param.map(finite).transpose()?;
    if param.is_some() && !kind.takes_param() {
        return Err(ProcessingError::FilterTakesNoParam { kind: kind.name() }.into());
    }
    match kind {
        Kind::Threshold => {
            let level = param.unwrap_or(0.5);
            let threshold = finite(level * 255.0)? as i32;
            threshold_pixels(image, threshold);
        }
        Kind::Gray => map_pixels(image, |colour| {
            let (alpha, _, _, _) = channels(colour);
            let lum = luminance(colour) as u8;
            argb(alpha, lum, lum, lum)
        }),
        Kind::Opaque => map_pixels(image, |colour| colour | 0xff00_0000),
        Kind::Invert => map_pixels(image, |colour| colour ^ 0x00ff_ffff),
        Kind::Posterize => {
            let Some(levels) = param else {
                return Err(ProcessingError::PosterizeNeedsLevels.into());
            };
            // `(int) levels`, as Processing casts the float.
            let levels = levels as i32;
            if !(2..=255).contains(&levels) {
                return Err(ProcessingError::PosterizeLevels.into());
            }
            map_pixels(image, |colour| posterize(colour, levels));
        }
        Kind::Blur => blur(image, param.unwrap_or(1.0))?,
        Kind::Erode => extremum(image, Extremum::Darkest),
        Kind::Dilate => extremum(image, Extremum::Lightest),
    }
    Ok(())
}

/// Every pixel replaced by `change(pixel)`.
fn map_pixels(image: &mut Image, change: impl Fn(u32) -> u32) {
    for pixel in &mut image.pixels {
        *pixel = change(*pixel);
    }
}

/// `THRESHOLD`: white where the brightest channel reaches the threshold, black elsewhere; the
/// alpha of each pixel is kept.
fn threshold_pixels(image: &mut Image, threshold: i32) {
    map_pixels(image, |colour| {
        let (alpha, red, green, blue) = channels(colour);
        let brightest = red.max(green).max(blue);
        let level = if i32::from(brightest) >= threshold {
            255
        } else {
            0
        };
        argb(alpha, level, level, level)
    });
}

/// `POSTERIZE`: each channel `c` becomes `((c * levels) >> 8) * 255 / (levels - 1)`.
fn posterize(colour: u32, levels: i32) -> u32 {
    let (alpha, red, green, blue) = channels(colour);
    let step = |channel: u8| {
        let level = (i32::from(channel) * levels) >> 8;
        (level * 255 / (levels - 1)) as u8
    };
    argb(alpha, step(red), step(green), step(blue))
}

/// Processing's largest blur radius.
const MAX_BLUR_RADIUS: i32 = 248;

/// `PImage.blurARGB`, including its edge clipping and arithmetic errors.
///
/// The kernel has `2 * (radius + 1)` taps because Java reads `1 + radius << 1` as
/// `(1 + radius) << 1`. Near the top, the vertical pass starts reading at one row and stops at
/// another limit, so it clips asymmetrically. The horizontal averages stay signed: they may wrap,
/// and the vertical pass then fails to look them up in its table of 256 products.
fn blur(image: &mut Image, param: f32) -> Result<()> {
    // Processing casts `(param * 3.5f)` to int before clamping the radius.
    let radius = ((param * 3.5_f32) as i32).clamp(1, MAX_BLUR_RADIUS) as usize;
    let kernel: Vec<i32> = (0..2 * (radius + 1))
        .map(|tap| {
            let triangle = radius.saturating_sub(tap.abs_diff(radius));
            // The clamped radius is at most 248, so this square fits in i32.
            (triangle * triangle) as i32
        })
        .collect();
    let (width, height) = (image.width, image.height);
    if width == 0 || height == 0 {
        return Ok(());
    }

    let mut rows = Vec::with_capacity(image.pixels.len());
    for source_row in image.pixels.chunks_exact(width) {
        for column in 0..width {
            let taps = kernel[radius.saturating_sub(column)..].iter().copied().zip(
                source_row[column.saturating_sub(radius)..]
                    .iter()
                    .map(|colour| channels_i32(*colour)),
            );
            rows.push(weighted_mean(taps)?);
        }
    }

    for row in 0..height {
        let tap_limit = height.saturating_sub(row.abs_diff(radius));
        for column in 0..width {
            let taps = kernel[radius.saturating_sub(row)..]
                .iter()
                .copied()
                .zip(
                    (row.saturating_sub(radius)..height)
                        .map(|source_row| rows[source_row * width + column]),
                )
                .take(tap_limit);
            image.pixels[row * width + column] = pack_channels(weighted_mean(taps)?);
        }
    }
    Ok(())
}

/// The weighted mean of ARGB channels. Processing indexes its multiplication table with each
/// vertical source channel, including zero-weight taps, so channels outside `0..=255` fail.
fn weighted_mean(taps: impl Iterator<Item = (i32, [i32; 4])>) -> Result<[i32; 4]> {
    let mut sums = [0_i32; 4];
    let mut total_weight = 0_i32;
    for (weight, channels) in taps {
        for (sum, channel) in sums.iter_mut().zip(channels) {
            if !(0..=255).contains(&channel) {
                return Err(Error::index_out_of_bounds(i64::from(channel), 256));
            }
            *sum = sum.wrapping_add(weight * channel);
        }
        total_weight = total_weight.wrapping_add(weight);
    }
    let mut means = [0_i32; 4];
    for (mean, sum) in means.iter_mut().zip(sums) {
        *mean = sum
            .checked_div(total_weight)
            .ok_or_else(Error::division_by_zero)?;
    }
    Ok(means)
}

/// Pack signed ARGB channel values with the same shifts and OR as Processing.
fn pack_channels([alpha, red, green, blue]: [i32; 4]) -> u32 {
    ((alpha << 24) | (red << 16) | (green << 8) | blue) as u32
}

/// The four channels of a pixel as integers, alpha first.
fn channels_i32(colour: u32) -> [i32; 4] {
    let (alpha, red, green, blue) = channels(colour);
    [alpha, red, green, blue].map(i32::from)
}

/// Which pixel of a neighbourhood an erosion or a dilation keeps.
#[derive(Clone, Copy)]
enum Extremum {
    Darkest,
    Lightest,
}

/// `ERODE` or `DILATE`: each pixel becomes the neighbour (itself and its four neighbours inside
/// the image) with the least or the most luminance. The original pixels are read throughout, and
/// the pixel itself wins a tie.
fn extremum(image: &mut Image, pick: Extremum) {
    const NEIGHBOURS: [(i64, i64); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
    let source = image.clone();
    for row in 0..source.height {
        for column in 0..source.width {
            let (x, y) = (column as i64, row as i64);
            let mut chosen = source.pixels[row * source.width + column];
            let mut chosen_luminance = luminance(chosen);
            for (dx, dy) in NEIGHBOURS {
                let Some(colour) = source.pixel(x + dx, y + dy) else {
                    continue;
                };
                let lum = luminance(colour);
                let better = match pick {
                    Extremum::Darkest => lum < chosen_luminance,
                    Extremum::Lightest => lum > chosen_luminance,
                };
                if better {
                    chosen = colour;
                    chosen_luminance = lum;
                }
            }
            image.pixels[row * source.width + column] = chosen;
        }
    }
}

#[cfg(test)]
#[path = "filter_tests.rs"]
mod filter_tests;
