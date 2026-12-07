// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Drawing an outline on a graphics context. An [`Outline`] is what a drawing function produces,
//! in the coordinates of the script. [`Graphics::draw`] moves it to the device under the current
//! transform, then paints its fill with the fill colour and its stroke and points with the stroke
//! colour. Each layer is one coverage painted once, so that a part covered twice is blended once.

use super::Graphics;
use super::finite;
use super::path::{Coverage, Ring, Subpath, cover, disc, stroke_outline};
use super::shape::GradientPaint;
use crate::error::Result;

/// The geometry a drawing function produces, in the coordinates of the script.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outline {
    /// The rings that are filled; a fill closes each ring by itself.
    pub fill: Vec<Ring>,
    /// The subpaths that are stroked, open or closed as they say.
    pub stroke: Vec<Subpath>,
    /// The points drawn as dots of the stroke weight (`point`, `POINTS`).
    pub points: Vec<[f32; 2]>,
}

impl Outline {
    /// A closed shape: its ring is filled, and its outline stroked.
    pub fn closed(ring: Ring) -> Self {
        Outline {
            fill: vec![ring.clone()],
            stroke: vec![Subpath {
                points: ring,
                closed: true,
            }],
            points: Vec::new(),
        }
    }
}

impl Outline {
    /// An open curve: a fill closes it with a chord, and a stroke leaves it open.
    pub fn open(points: Vec<[f32; 2]>) -> Self {
        Outline {
            fill: vec![points.clone()],
            stroke: vec![Subpath {
                points,
                closed: false,
            }],
            points: Vec::new(),
        }
    }
}

/// A stroke coordinate moved onto the pixel grid, as Java2D's normalising stroke does: a stroke of
/// odd width is centred on a pixel centre, one of even width lies on a pixel edge. Halves round
/// up.
/// A finite coordinate, as [`Graphics::device`] gives it, moved to a pixel centre (`odd`) or to
/// an edge. The result stays finite: near the limit of an `f32` every value is an integer, so
/// adding a half rounds back to it.
fn snap(coordinate: f32, odd: bool) -> f32 {
    let nearest = (coordinate + 0.5).floor();
    if odd { nearest + 0.5 } else { nearest }
}

/// The pixel a point of a stroke weight of at most 1 lights: the one whose centre is nearest,
/// halves up, as a stroke of odd width is normalised onto the pixel grid.
/// The corners of the pixel whose centre is nearest to the finite point `(x, y)`; as for
/// [`snap`], the corners stay finite.
fn pixel_ring(x: f32, y: f32) -> Ring {
    let (x, y) = ((x + 0.5).floor(), (y + 0.5).floor());
    vec![[x, y], [x + 1.0, y], [x + 1.0, y + 1.0], [x, y + 1.0]]
}

impl Graphics {
    /// Draw `outline` with the transform, style and clip of this context.
    pub fn draw(&mut self, outline: &Outline) -> Result<()> {
        self.draw_with_gradient(outline, None)
    }

    /// Draw `outline` with the current stroke and either its current solid fill or `gradient`.
    pub(super) fn draw_with_gradient(
        &mut self,
        outline: &Outline,
        paint: Option<(GradientPaint<'_>, [f32; 6])>,
    ) -> Result<()> {
        if let Some((gradient, inverse)) = paint {
            if !outline.fill.is_empty() {
                let rings = outline
                    .fill
                    .iter()
                    .map(|ring| {
                        ring.iter()
                            .map(|&point| self.device(point))
                            .collect::<Result<Ring>>()
                    })
                    .collect::<Result<Vec<Ring>>>()?;
                let coverage = cover(&rings, self.image.width, self.image.height)?;
                self.paint_gradient(&coverage, gradient, inverse)?;
            }
        } else if let Some(fill_colour) = self.style.fill
            && !outline.fill.is_empty()
        {
            let rings = outline
                .fill
                .iter()
                .map(|ring| {
                    ring.iter()
                        .map(|&point| self.device(point))
                        .collect::<Result<Ring>>()
                })
                .collect::<Result<Vec<Ring>>>()?;
            let coverage = cover(&rings, self.image.width, self.image.height)?;
            self.paint(&coverage, fill_colour);
        }
        if let Some(stroke_colour) = self.style.stroke
            && (!outline.stroke.is_empty() || !outline.points.is_empty())
        {
            let rings = self.stroke_rings(outline)?;
            let coverage = cover(&rings, self.image.width, self.image.height)?;
            self.paint(&coverage, stroke_colour);
        }
        Ok(())
    }

    /// A point of the script moved to the device by the transform.
    fn device(&self, [x, y]: [f32; 2]) -> Result<[f32; 2]> {
        let [dx, dy, _] = self.transform.apply(x, y, 0.0)?;
        Ok([dx, dy])
    }

    /// The rings whose union is the stroke of `outline`, and the dots of its points, in the
    /// device. A weight of at most 1 draws a pixel for each point; a heavier weight draws a disc.
    /// The stroke of a weight of 0 is the thinnest line, one pixel wide.
    fn stroke_rings(&self, outline: &Outline) -> Result<Vec<Ring>> {
        let weight = self.style.stroke_weight;
        let odd = weight <= 0.0 || (weight.round() % 2.0) >= 1.0;
        let half = if weight <= 0.0 {
            0.5
        } else {
            finite(weight * self.transform.plane_scale()? / 2.0)?
        };
        let mut subpaths = Vec::with_capacity(outline.stroke.len());
        for subpath in &outline.stroke {
            let points = subpath
                .points
                .iter()
                .map(|&p| -> Result<[f32; 2]> {
                    let [x, y] = self.device(p)?;
                    Ok([snap(x, odd), snap(y, odd)])
                })
                .collect::<Result<Vec<_>>>()?;
            subpaths.push(Subpath {
                points,
                closed: subpath.closed,
            });
        }
        let mut rings = stroke_outline(&subpaths, half, self.style.cap, self.style.join)?;
        for &p in &outline.points {
            let [x, y] = self.device(p)?;
            rings.push(if weight <= 1.0 {
                pixel_ring(x, y)
            } else {
                disc([x, y], half)?
            });
        }
        Ok(rings)
    }

    /// Paint `gradient` over each covered pixel, mapping device coordinates back to the shape.
    fn paint_gradient(
        &mut self,
        coverage: &Coverage,
        gradient: GradientPaint<'_>,
        inverse: [f32; 6],
    ) -> Result<()> {
        let (blend, clip, columns) = (self.style.blend, self.clip, self.image.width);
        let [x_from_x, x_from_y, x_offset, y_from_x, y_from_y, y_offset] = inverse;
        for (column, row) in coverage.pixels() {
            if clip.is_none_or(|clip| clip.contains(column as i64, row as i64)) {
                // Raster pixel indices are intentionally converted to the f32 coordinate space.
                let device_x = column as f32 + 0.5;
                let device_y = row as f32 + 0.5;
                let shape_x = super::finite(x_from_x * device_x + x_from_y * device_y + x_offset)?;
                let shape_y = super::finite(y_from_x * device_x + y_from_y * device_y + y_offset)?;
                let colour = gradient.sample([shape_x, shape_y])?;
                let index = row * columns + column;
                self.image.pixels[index] = blend.mix(self.image.pixels[index], colour);
            }
        }
        Ok(())
    }

    /// Paint `colour` over each covered pixel that is inside the clip, blended with what is there.
    fn paint(&mut self, coverage: &Coverage, colour: u32) {
        let (blend, clip, columns) = (self.style.blend, self.clip, self.image.width);
        for (x, y) in coverage.pixels() {
            if clip.is_none_or(|clip| clip.contains(x as i64, y as i64)) {
                let index = y * columns + x;
                self.image.pixels[index] = blend.mix(self.image.pixels[index], colour);
            }
        }
    }
}

#[cfg(test)]
#[path = "draw_tests.rs"]
mod draw_tests;
