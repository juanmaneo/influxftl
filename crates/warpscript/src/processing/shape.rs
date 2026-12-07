// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! A shape (`PSHAPE`): the pieces read from an SVG document, each with the paint of the element it
//! came from, drawn at a place and, when given, scaled to a size.

use super::Graphics;
use super::draw::Outline;
use super::finite;
use super::geometry::Transform;
use super::path::Subpath;
use crate::error::Result;

/// A shape: its size in its own units, and its pieces in drawing order.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    /// The width of the shape, in its own units.
    pub width: f32,
    /// The height of the shape, in its own units.
    pub height: f32,
    /// The pieces, each drawn with its own paint.
    pub pieces: Vec<Piece>,
}

/// The fill paint of a shape piece.
#[derive(Clone, Debug, PartialEq)]
pub enum Fill {
    /// A solid ARGB colour.
    Solid(u32),
    /// A linear gradient sampled in the shape's coordinates.
    LinearGradient(LinearGradient),
    /// A radial gradient sampled in the shape's coordinates.
    RadialGradient(RadialGradient),
}

/// How a linear gradient extends beyond its endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpreadMethod {
    /// Use the nearest endpoint colour.
    Pad,
    /// Repeat the gradient from its first stop.
    Repeat,
    /// Repeat the gradient, alternating its direction.
    Reflect,
}

/// One colour stop in a linear gradient, with an offset from 0 to 1 and an ARGB colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    /// The position of the stop along the gradient.
    pub offset: f32,
    /// The stop colour in ARGB format.
    pub color: u32,
}

/// A linear gradient defined in the coordinate space of its shape.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearGradient {
    /// The start point.
    pub start: [f32; 2],
    /// The end point.
    pub end: [f32; 2],
    /// The ordered stops, whose offsets lie in 0 to 1.
    pub stops: Vec<GradientStop>,
    /// The rule used outside the first and last stop.
    pub spread: SpreadMethod,
}

impl LinearGradient {
    /// The colour at `point`, interpolated between its stops.
    pub(crate) fn sample(&self, point: [f32; 2]) -> Result<u32> {
        let delta_x = finite(self.end[0] - self.start[0])?;
        let delta_y = finite(self.end[1] - self.start[1])?;
        let length_squared = finite(delta_x * delta_x + delta_y * delta_y)?;
        let raw_position = if length_squared == 0.0 {
            1.0
        } else {
            let offset_x = finite(point[0] - self.start[0])?;
            let offset_y = finite(point[1] - self.start[1])?;
            let projection = finite(offset_x * delta_x + offset_y * delta_y)?;
            finite(projection / length_squared)?
        };
        sample_stops(&self.stops, self.spread, raw_position)
    }
}

/// A radial gradient in its gradient coordinate system, with an inverse transform into it.
#[derive(Clone, Debug, PartialEq)]
pub struct RadialGradient {
    /// The centre of the outer circle.
    pub center: [f32; 2],
    /// The centre of the focal circle.
    pub focus: [f32; 2],
    /// The radius of the outer circle.
    pub radius: f32,
    /// The radius of the focal circle.
    pub focal_radius: f32,
    /// The ordered stops, whose offsets lie in 0 to 1.
    pub stops: Vec<GradientStop>,
    /// The rule used outside the first and last stop.
    pub spread: SpreadMethod,
    pub(crate) inverse_transform: [f32; 6],
}

impl RadialGradient {
    /// The colour at a point in shape coordinates, if the point lies on an interpolated circle.
    pub(crate) fn sample(&self, point: [f32; 2]) -> Result<u32> {
        if self.stops.is_empty() {
            return Ok(0);
        }
        if self.stops.len() == 1 {
            return Ok(self.stops[0].color);
        }
        if self.radius == 0.0 {
            return Ok(self.stops[self.stops.len() - 1].color);
        }
        let [x_from_x, x_from_y, x_offset, y_from_x, y_from_y, y_offset] = self.inverse_transform;
        let sample_point = [
            finite(x_from_x * point[0] + x_from_y * point[1] + x_offset)?,
            finite(y_from_x * point[0] + y_from_y * point[1] + y_offset)?,
        ];
        let Some(parameter) = radial_parameter(
            sample_point,
            self.center,
            self.focus,
            self.radius,
            self.focal_radius,
        )?
        else {
            return Ok(0);
        };
        sample_stops(&self.stops, self.spread, parameter)
    }

    /// Keep sampling aligned when an SVG `viewBox` maps the shape to the output dimensions.
    pub(crate) fn map_view_box(&mut self, scale: (f32, f32), origin: [f32; 2]) -> Result<()> {
        let [x_from_x, x_from_y, x_offset, y_from_x, y_from_y, y_offset] = self.inverse_transform;
        let inverse_x_scale = finite(1.0 / scale.0)?;
        let inverse_y_scale = finite(1.0 / scale.1)?;
        self.inverse_transform = [
            finite(x_from_x * inverse_x_scale)?,
            finite(x_from_y * inverse_y_scale)?,
            finite(
                x_offset
                    - x_from_x * origin[0] * inverse_x_scale
                    - x_from_y * origin[1] * inverse_y_scale,
            )?,
            finite(y_from_x * inverse_x_scale)?,
            finite(y_from_y * inverse_y_scale)?,
            finite(
                y_offset
                    - y_from_x * origin[0] * inverse_x_scale
                    - y_from_y * origin[1] * inverse_y_scale,
            )?,
        ];
        Ok(())
    }
}

/// A gradient reference used by the common rasterizer.
#[derive(Clone, Copy, Debug)]
pub(crate) enum GradientPaint<'a> {
    Linear(&'a LinearGradient),
    Radial(&'a RadialGradient),
}

impl GradientPaint<'_> {
    /// The colour at `point` for either supported gradient type.
    pub(crate) fn sample(self, point: [f32; 2]) -> Result<u32> {
        match self {
            GradientPaint::Linear(gradient) => gradient.sample(point),
            GradientPaint::Radial(gradient) => gradient.sample(point),
        }
    }
}

/// Find the circle-family parameter for `point`, whose interpolated circles run from focus to centre.
fn radial_parameter(
    point: [f32; 2],
    center: [f32; 2],
    focus: [f32; 2],
    radius: f32,
    focal_radius: f32,
) -> Result<Option<f32>> {
    let displacement = [finite(point[0] - focus[0])?, finite(point[1] - focus[1])?];
    let center_delta = [finite(center[0] - focus[0])?, finite(center[1] - focus[1])?];
    let radius_delta = finite(radius - focal_radius)?;
    let quadratic = finite(
        center_delta[0] * center_delta[0] + center_delta[1] * center_delta[1]
            - radius_delta * radius_delta,
    )?;
    let linear = finite(
        -2.0 * (displacement[0] * center_delta[0]
            + displacement[1] * center_delta[1]
            + focal_radius * radius_delta),
    )?;
    let constant = finite(
        displacement[0] * displacement[0] + displacement[1] * displacement[1]
            - focal_radius * focal_radius,
    )?;
    if constant <= 0.0 {
        return Ok(Some(0.0));
    }

    let roots = if quadratic == 0.0 {
        if linear == 0.0 {
            if constant == 0.0 {
                [Some(1.0), None]
            } else {
                [None, None]
            }
        } else {
            [Some(finite(-constant / linear)?), None]
        }
    } else {
        let discriminant = finite(linear * linear - 4.0 * quadratic * constant)?;
        if discriminant < 0.0 {
            [None, None]
        } else {
            let square_root = finite(discriminant.sqrt())?;
            [
                Some(finite((-linear + square_root) / (2.0 * quadratic))?),
                Some(finite((-linear - square_root) / (2.0 * quadratic))?),
            ]
        }
    };
    let mut parameter = None;
    for root in roots.into_iter().flatten() {
        let interpolated_radius = finite(focal_radius + root * radius_delta)?;
        if interpolated_radius > 0.0 && parameter.is_none_or(|current| root > current) {
            parameter = Some(root);
        }
    }
    Ok(parameter)
}

/// Apply spread and interpolate the stops for either gradient geometry.
fn sample_stops(stops: &[GradientStop], spread: SpreadMethod, raw_position: f32) -> Result<u32> {
    use super::image::{argb, channels};

    if stops.is_empty() {
        return Ok(0);
    }
    if stops.len() == 1 {
        return Ok(stops[0].color);
    }
    let spread_position = match spread {
        SpreadMethod::Pad => raw_position.clamp(0.0, 1.0),
        SpreadMethod::Repeat => raw_position.rem_euclid(1.0),
        SpreadMethod::Reflect => {
            let phase = raw_position.rem_euclid(2.0);
            if phase <= 1.0 { phase } else { 2.0 - phase }
        }
    };
    let right = stops.partition_point(|stop| stop.offset <= spread_position);
    if right == 0 {
        return Ok(stops[0].color);
    }
    if right == stops.len() {
        return Ok(stops[stops.len() - 1].color);
    }
    let left_stop = stops[right - 1];
    let right_stop = stops[right];
    let span = right_stop.offset - left_stop.offset;
    if span == 0.0 {
        return Ok(right_stop.color);
    }
    let fraction = finite((spread_position - left_stop.offset) / span)?;
    let (left_alpha, left_red, left_green, left_blue) = channels(left_stop.color);
    let (right_alpha, right_red, right_green, right_blue) = channels(right_stop.color);
    let alpha = interpolate(left_alpha, right_alpha, fraction);
    let red = interpolate_premultiplied(
        left_red,
        left_alpha,
        right_red,
        right_alpha,
        fraction,
        alpha,
    );
    let green = interpolate_premultiplied(
        left_green,
        left_alpha,
        right_green,
        right_alpha,
        fraction,
        alpha,
    );
    let blue = interpolate_premultiplied(
        left_blue,
        left_alpha,
        right_blue,
        right_alpha,
        fraction,
        alpha,
    );
    Ok(argb(alpha, red, green, blue))
}

/// Interpolate an 8-bit channel by `fraction`, rounding to the nearest channel value.
fn interpolate(start: u8, end: u8, fraction: f32) -> u8 {
    // The interpolation remains between two channel bytes, so this float-to-byte cast is bounded.
    (f32::from(start) + (f32::from(end) - f32::from(start)) * fraction).round() as u8
}

/// Interpolate a colour channel in premultiplied-alpha space, then unpremultiply it.
fn interpolate_premultiplied(
    start_channel: u8,
    start_alpha: u8,
    end_channel: u8,
    end_alpha: u8,
    fraction: f32,
    alpha: u8,
) -> u8 {
    if alpha == 0 {
        return 0;
    }
    let start_premultiplied = f32::from(start_channel) * f32::from(start_alpha) / 255.0;
    let end_premultiplied = f32::from(end_channel) * f32::from(end_alpha) / 255.0;
    // The channel is explicitly clamped to its byte range before this conversion.
    (interpolate_float(start_premultiplied, end_premultiplied, fraction) * 255.0 / f32::from(alpha))
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Interpolate two channel values that may already include alpha premultiplication.
fn interpolate_float(start: f32, end: f32, fraction: f32) -> f32 {
    start + (end - start) * fraction
}

/// A part of a shape, with the paint of the element it was read from. `None` is no fill or stroke.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// The geometry, in the units of the shape.
    pub outline: Outline,
    /// The fill paint, if the element is filled.
    pub fill: Option<Fill>,
    /// The stroke colour (ARGB), if the element is stroked.
    pub stroke: Option<u32>,
    /// The stroke weight of the element.
    pub stroke_weight: f32,
}

/// Where a shape is drawn: its origin in the script, and the size it is scaled to, if one is given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The horizontal coordinate of the origin.
    pub x: f32,
    /// The vertical coordinate of the origin.
    pub y: f32,
    /// The width and height the shape is scaled to, or `None` for its own size.
    pub size: Option<(f32, f32)>,
}

/// The factors that take a coordinate of the shape to a coordinate of the script.
pub(super) type Scale = (f32, f32);

impl Shape {
    /// The factors that scale the shape to `size`; without a size, the shape keeps its own.
    fn scale(&self, size: Option<(f32, f32)>) -> Result<Scale> {
        match size {
            None => Ok((1.0, 1.0)),
            Some((width, height)) => {
                Ok((finite(width / self.width)?, finite(height / self.height)?))
            }
        }
    }
}

/// A point of the shape moved to the script: scaled, then moved by the origin.
fn map_point(
    [x, y]: [f32; 2],
    (scale_x, scale_y): Scale,
    [origin_x, origin_y]: [f32; 2],
) -> Result<[f32; 2]> {
    Ok([
        finite(origin_x + x * scale_x)?,
        finite(origin_y + y * scale_y)?,
    ])
}

/// An outline of the shape moved to the script, point by point.
pub(super) fn map_outline(outline: &Outline, scale: Scale, origin: [f32; 2]) -> Result<Outline> {
    let map = |points: &[[f32; 2]]| -> Result<Vec<[f32; 2]>> {
        points
            .iter()
            .map(|&p| map_point(p, scale, origin))
            .collect()
    };
    let fill = outline
        .fill
        .iter()
        .map(|ring| map(ring))
        .collect::<Result<Vec<_>>>()?;
    let stroke = outline
        .stroke
        .iter()
        .map(|subpath| {
            Ok(Subpath {
                points: map(&subpath.points)?,
                closed: subpath.closed,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Outline {
        fill,
        stroke,
        points: map(&outline.points)?,
    })
}

impl Graphics {
    /// Draw `shape` at `placement`, each piece with its own paint; the paint of the context is
    /// restored afterwards (`shape`).
    pub fn draw_shape(&mut self, shape: &Shape, placement: Placement) -> Result<()> {
        let scale = shape.scale(placement.size)?;
        let origin = [placement.x, placement.y];
        let has_gradient = shape.pieces.iter().any(|piece| {
            matches!(
                &piece.fill,
                Some(Fill::LinearGradient(_) | Fill::RadialGradient(_))
            )
        });
        let device_to_shape = if has_gradient {
            let shape_to_script = Transform::translate(origin[0], origin[1], 0.0)
                .then(&Transform::scale(scale.0, scale.1, 1.0))?;
            let shape_to_device = self.transform.then(&shape_to_script)?;
            shape_to_device.inverse_plane()?
        } else {
            None
        };
        let saved = (self.style.fill, self.style.stroke, self.style.stroke_weight);
        let drawn = shape.pieces.iter().try_for_each(|piece| -> Result<()> {
            self.style.fill = match &piece.fill {
                Some(Fill::Solid(colour)) => Some(*colour),
                Some(Fill::LinearGradient(_) | Fill::RadialGradient(_)) | None => None,
            };
            self.style.stroke = piece.stroke;
            self.style.stroke_weight = piece.stroke_weight;
            let outline = map_outline(&piece.outline, scale, origin)?;
            let gradient = match &piece.fill {
                Some(Fill::LinearGradient(gradient)) => Some(GradientPaint::Linear(gradient)),
                Some(Fill::RadialGradient(gradient)) => Some(GradientPaint::Radial(gradient)),
                Some(Fill::Solid(_)) | None => None,
            };
            match (gradient, device_to_shape) {
                (Some(gradient_paint), Some(inverse)) => {
                    self.draw_with_gradient(&outline, Some((gradient_paint, inverse)))
                }
                _ => self.draw(&outline),
            }
        });
        (self.style.fill, self.style.stroke, self.style.stroke_weight) = saved;
        drawn
    }
}

#[cfg(test)]
#[path = "shape_tests.rs"]
mod shape_tests;
