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
        use super::image::{argb, channels};

        if self.stops.is_empty() {
            return Ok(0);
        }
        if self.stops.len() == 1 {
            return Ok(self.stops[0].color);
        }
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
        let spread_position = match self.spread {
            SpreadMethod::Pad => raw_position.clamp(0.0, 1.0),
            SpreadMethod::Repeat => raw_position.rem_euclid(1.0),
            SpreadMethod::Reflect => {
                let phase = raw_position.rem_euclid(2.0);
                if phase <= 1.0 { phase } else { 2.0 - phase }
            }
        };
        let right = self
            .stops
            .partition_point(|stop| stop.offset <= spread_position);
        if right == 0 {
            return Ok(self.stops[0].color);
        }
        if right == self.stops.len() {
            return Ok(self.stops[self.stops.len() - 1].color);
        }
        let left_stop = self.stops[right - 1];
        let right_stop = self.stops[right];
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
        let has_gradient = shape
            .pieces
            .iter()
            .any(|piece| matches!(&piece.fill, Some(Fill::LinearGradient(_))));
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
                Some(Fill::LinearGradient(_)) | None => None,
            };
            self.style.stroke = piece.stroke;
            self.style.stroke_weight = piece.stroke_weight;
            let outline = map_outline(&piece.outline, scale, origin)?;
            match (&piece.fill, device_to_shape) {
                (Some(Fill::LinearGradient(gradient)), Some(inverse)) => {
                    self.draw_with_gradient(&outline, Some((gradient, inverse)))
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
