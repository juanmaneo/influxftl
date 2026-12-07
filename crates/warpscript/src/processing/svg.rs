// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! SVG, read as `loadShape` reads a shape file: the `svg` root, its groups, the basic shapes
//! (`rect`, `circle`, `ellipse`, `line`, `polyline`, `polygon`) and paths. Each piece gets its
//! `fill`, `stroke` and `stroke-width` from presentation attributes or inline `style` declarations,
//! inherited from the groups around it, with SVG's defaults: a black fill and no stroke.
//!
//! SVG affine transforms are applied through groups. Linear and radial gradients are sampled per
//! pixel (see `DIVERGENCES.md`).

use std::collections::HashMap;

use super::curve::bezier_steps;
use super::draw::Outline;
use super::finite;
use super::geometry::Transform;
use super::path::Subpath;
use super::primitive;
use super::recording::two_thirds_toward;
use super::shape::{
    Fill, GradientStop, LinearGradient, Piece, RadialGradient, Shape, SpreadMethod, map_outline,
};
use crate::error::processing::ProcessingError;
use crate::error::{Error, Result};

/// The steps each cubic curve of a path is drawn in.
const CURVE_STEPS: usize = 20;

/// A failure to read an SVG document. The text is the part of the document that could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SvgError {
    /// The XML is not well formed.
    #[error("malformed XML: {reason}")]
    Xml {
        /// What is wrong with the XML.
        reason: &'static str,
    },
    /// The root element is not `svg`.
    #[error("the root element is <{found}>, not <svg>")]
    NotSvg {
        /// The name of the root element.
        found: String,
    },
    /// An element lacks an attribute it needs.
    #[error("missing attribute {attribute}")]
    Missing {
        /// The attribute that is missing.
        attribute: &'static str,
    },
    /// An attribute that is not a number.
    #[error("{attribute} is not a number: {text:?}")]
    Number {
        /// The attribute read.
        attribute: &'static str,
        /// The text read.
        text: String,
        /// Why the text is not a number.
        #[source]
        cause: std::num::ParseFloatError,
    },
    /// A fill references an SVG gradient that is not defined in the document.
    #[error("SVG gradient {id:?} does not exist")]
    MissingGradient {
        /// The referenced gradient identifier.
        id: String,
    },
    /// A colour that is neither `none`, a named SVG colour nor a hexadecimal colour.
    #[error("{attribute} is not a colour: {text:?}")]
    Colour {
        /// The attribute read.
        attribute: &'static str,
        /// The text read.
        text: String,
    },
    /// An attribute whose value does not follow its syntax.
    #[error("malformed {attribute}: {reason}")]
    Malformed {
        /// The attribute read.
        attribute: &'static str,
        /// What is wrong with its value.
        reason: &'static str,
    },
    /// A path command that is not read.
    #[error("the path command {command} is not supported")]
    PathCommand {
        /// The command, as the path spells it.
        command: char,
    },
}

/// Read an SVG document into a shape.
pub fn parse(text: &str) -> Result<Shape> {
    let root = document(text)?;
    if root.name != "svg" {
        return Err(failure(SvgError::NotSvg { found: root.name }));
    }
    let (width, height, view) = size(&root)?;
    let gradient_viewport = match view {
        Some([min_x, min_y, view_width, view_height]) => [min_x, min_y, view_width, view_height],
        None => [0.0, 0.0, width, height],
    };
    let gradients = gradient_definitions(&root)?;
    let mut pieces = Vec::new();
    collect(
        &root,
        Presentation::default(),
        Transform::identity(),
        &gradients,
        gradient_viewport,
        &mut pieces,
    )?;
    if let Some([min_x, min_y, view_width, view_height]) = view {
        let scale = (finite(width / view_width)?, finite(height / view_height)?);
        let origin = [finite(-min_x * scale.0)?, finite(-min_y * scale.1)?];
        let view_transform = Transform::scale(scale.0, scale.1, 1.0);
        for piece in &mut pieces {
            piece.outline = map_outline(&piece.outline, scale, origin)?;
            match &mut piece.fill {
                Some(Fill::LinearGradient(gradient)) => {
                    gradient.start = map_view_point(gradient.start, scale, origin)?;
                    gradient.end = map_view_point(gradient.end, scale, origin)?;
                }
                Some(Fill::RadialGradient(gradient)) => gradient.map_view_box(scale, origin)?,
                Some(Fill::Solid(_)) | None => {}
            }
            if piece.stroke.is_some() {
                piece.stroke_weight = finite(piece.stroke_weight * view_transform.plane_scale()?)?;
            }
        }
    }
    Ok(Shape {
        width,
        height,
        pieces,
    })
}

/// A failure of the SVG reader, as a Processing failure.
fn failure(error: SvgError) -> Error {
    ProcessingError::Svg(error).into()
}

/// A failure of the XML syntax.
fn xml(reason: &'static str) -> Error {
    failure(SvgError::Xml { reason })
}

/// An element of the document: its name, its attributes in order, and its children.
#[derive(Debug)]
struct Element {
    name: String,
    attributes: Vec<(String, String)>,
    children: Vec<Element>,
}

impl Element {
    /// The value of the attribute `name`, if the element has it.
    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Parse the elements of the document. Comments, processing instructions and the document type
/// are skipped; text is only allowed inside the root element.
fn document(text: &str) -> Result<Element> {
    let mut rest = text;
    let mut open: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<?") {
            rest = after_marker(after, "?>")?;
        } else if let Some(after) = rest.strip_prefix("<!--") {
            rest = after_marker(after, "-->")?;
        } else if rest.starts_with("<!") {
            rest = after_marker(rest, ">")?;
        } else if let Some(after) = rest.strip_prefix("</") {
            let (name, after) = name(after)?;
            let after = after
                .trim_start()
                .strip_prefix('>')
                .ok_or_else(|| xml("an end tag not closed by '>'"))?;
            let element = open
                .pop()
                .ok_or_else(|| xml("an end tag with no start tag"))?;
            if element.name != name {
                return Err(xml("an end tag that does not match its start tag"));
            }
            attach(&mut open, &mut root, element)?;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('<') {
            let (name, after) = name(after)?;
            let (attributes, after, empty) = attributes(after)?;
            let element = Element {
                name: name.to_owned(),
                attributes,
                children: Vec::new(),
            };
            if empty {
                attach(&mut open, &mut root, element)?;
            } else {
                open.push(element);
            }
            rest = after;
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let (content, after) = rest.split_at(end);
            if open.is_empty() && !content.trim().is_empty() {
                return Err(xml("content outside the root element"));
            }
            rest = after;
        }
    }
    if !open.is_empty() {
        return Err(xml("an element that is not closed"));
    }
    root.ok_or_else(|| xml("no root element"))
}

/// The text after the first `marker`, which closes the construct that `text` starts in.
fn after_marker<'a>(text: &'a str, marker: &str) -> Result<&'a str> {
    text.split_once(marker)
        .map(|(_, after)| after)
        .ok_or_else(|| xml("a construct that is not closed"))
}

/// A name: the text up to a space, `=`, `/` or `>`. An empty name is an error.
fn name(text: &str) -> Result<(&str, &str)> {
    let end = text
        .find(|c: char| c.is_whitespace() || matches!(c, '=' | '/' | '>'))
        .unwrap_or(text.len());
    let (name, after) = text.split_at(end);
    if name.is_empty() {
        return Err(xml("a name expected"));
    }
    Ok((name, after))
}

/// The attributes of an element: name and value, in the order of the document.
type Attributes = Vec<(String, String)>;

/// The attributes of a start tag, up to its end. The flag tells whether the tag is empty
/// (`<name/>`), and the text after the tag is returned.
fn attributes(text: &str) -> Result<(Attributes, &str, bool)> {
    let mut attributes = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("/>") {
            return Ok((attributes, after, true));
        }
        if let Some(after) = rest.strip_prefix('>') {
            return Ok((attributes, after, false));
        }
        let (key, after) = name(rest)?;
        let after = after
            .trim_start()
            .strip_prefix('=')
            .ok_or_else(|| xml("an attribute with no value"))?
            .trim_start();
        let quote = ['"', '\''].into_iter().find(|&q| after.starts_with(q));
        let quote = quote.ok_or_else(|| xml("an attribute value that is not quoted"))?;
        let (_, body) = after.split_at(quote.len_utf8());
        let (value, after) = body
            .split_once(quote)
            .ok_or_else(|| xml("an attribute value that is not closed"))?;
        attributes.push((key.to_owned(), value.to_owned()));
        rest = after;
    }
}

/// Add a finished element to its parent, or make it the root when no element is open.
fn attach(open: &mut [Element], root: &mut Option<Element>, element: Element) -> Result<()> {
    if let Some(parent) = open.last_mut() {
        parent.children.push(element);
    } else if root.is_none() {
        *root = Some(element);
    } else {
        return Err(xml("content after the root element"));
    }
    Ok(())
}

/// The width and height of the document, with its `viewBox` if it has one. Both come from the
/// `width` and `height` attributes; when one is missing, from the `viewBox`; when there is no
/// `viewBox` either, the shape is 1 by 1, as Processing reads it. The `viewBox` is returned as
/// its four numbers, which map the content onto the size.
fn size(root: &Element) -> Result<(f32, f32, Option<[f32; 4]>)> {
    let view = match root.attribute("viewBox") {
        Some(text) => match numbers("viewBox", text)?.as_slice() {
            &[min_x, min_y, width, height] => Some([min_x, min_y, width, height]),
            _ => {
                return Err(failure(SvgError::Malformed {
                    attribute: "viewBox",
                    reason: "four numbers are needed",
                }));
            }
        },
        None => None,
    };
    let attribute = |name: &'static str| {
        root.attribute(name)
            .map(|text| length(name, text))
            .transpose()
    };
    let (width, height) = match (attribute("width")?, attribute("height")?, view) {
        (Some(width), Some(height), _) | (_, _, Some([_, _, width, height])) => (width, height),
        _ => (1.0, 1.0),
    };
    Ok((width, height, view))
}

/// A number of a document, which must be finite.
fn number(attribute: &'static str, text: &str) -> Result<f32> {
    let value = text.trim().parse::<f32>().map_err(|cause| {
        failure(SvgError::Number {
            attribute,
            text: text.to_owned(),
            cause,
        })
    })?;
    finite(value)
}

/// A length, which is a number of user units with an optional `px`.
fn length(attribute: &'static str, text: &str) -> Result<f32> {
    let trimmed = text.trim();
    number(attribute, trimmed.strip_suffix("px").unwrap_or(trimmed))
}

/// The numbers of a list separated by spaces or commas.
fn numbers(attribute: &'static str, text: &str) -> Result<Vec<f32>> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(|part| number(attribute, part))
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct GradientCoordinate {
    value: f32,
    percentage: bool,
}

#[derive(Clone, Copy, Debug)]
enum GradientUnits {
    ObjectBoundingBox,
    UserSpaceOnUse,
}

#[derive(Clone, Debug)]
struct GradientAttributes {
    units: Option<GradientUnits>,
    transform: Option<Transform>,
    stops: Option<Vec<GradientStop>>,
    spread: Option<SpreadMethod>,
    href: Option<String>,
}

#[derive(Clone, Debug)]
struct LinearGradientDefinition {
    attributes: GradientAttributes,
    x1: Option<GradientCoordinate>,
    y1: Option<GradientCoordinate>,
    x2: Option<GradientCoordinate>,
    y2: Option<GradientCoordinate>,
}

#[derive(Clone, Debug)]
struct RadialGradientDefinition {
    attributes: GradientAttributes,
    cx: Option<GradientCoordinate>,
    cy: Option<GradientCoordinate>,
    radius: Option<GradientCoordinate>,
    fx: Option<GradientCoordinate>,
    fy: Option<GradientCoordinate>,
    focal_radius: Option<GradientCoordinate>,
}

#[derive(Clone, Debug)]
struct ResolvedGradientAttributes {
    units: GradientUnits,
    transform: Transform,
    stops: Vec<GradientStop>,
    spread: SpreadMethod,
}

#[derive(Clone, Debug)]
struct ResolvedLinearGradientDefinition {
    attributes: ResolvedGradientAttributes,
    x1: GradientCoordinate,
    y1: GradientCoordinate,
    x2: GradientCoordinate,
    y2: GradientCoordinate,
}

#[derive(Clone, Debug)]
struct ResolvedRadialGradientDefinition {
    attributes: ResolvedGradientAttributes,
    cx: GradientCoordinate,
    cy: GradientCoordinate,
    radius: GradientCoordinate,
    fx: Option<GradientCoordinate>,
    fy: Option<GradientCoordinate>,
    focal_radius: GradientCoordinate,
}

#[derive(Clone, Copy, Debug)]
struct LinearGradientGeometry {
    x1: GradientCoordinate,
    y1: GradientCoordinate,
    x2: GradientCoordinate,
    y2: GradientCoordinate,
}

#[derive(Clone, Copy, Debug)]
struct RadialGradientGeometry {
    cx: GradientCoordinate,
    cy: GradientCoordinate,
    radius: GradientCoordinate,
    fx: Option<GradientCoordinate>,
    fy: Option<GradientCoordinate>,
    focal_radius: GradientCoordinate,
}

#[derive(Clone, Debug)]
enum ResolvedGradientDefinition {
    Linear(ResolvedLinearGradientDefinition),
    Radial(ResolvedRadialGradientDefinition),
}

#[derive(Clone, Debug)]
enum GradientDefinition {
    Linear(LinearGradientDefinition),
    Radial(RadialGradientDefinition),
}

/// The gradient definitions indexed by their SVG `id` attributes.
fn gradient_definitions(root: &Element) -> Result<HashMap<String, GradientDefinition>> {
    let mut definitions = HashMap::new();
    collect_gradient_definitions(root, &mut definitions)?;
    Ok(definitions)
}

/// Read gradient elements anywhere in the document tree.
fn collect_gradient_definitions(
    element: &Element,
    definitions: &mut HashMap<String, GradientDefinition>,
) -> Result<()> {
    if let Some(id) = element.attribute("id") {
        let definition = match element.name.as_str() {
            "linearGradient" => Some(GradientDefinition::Linear(linear_gradient_definition(
                element,
            )?)),
            "radialGradient" => Some(GradientDefinition::Radial(radial_gradient_definition(
                element,
            )?)),
            _ => None,
        };
        if let Some(definition) = definition {
            definitions.entry(id.to_owned()).or_insert(definition);
        }
    }
    for child in &element.children {
        collect_gradient_definitions(child, definitions)?;
    }
    Ok(())
}

/// The local linear-gradient attributes and stops, retaining omissions for template inheritance.
fn linear_gradient_definition(element: &Element) -> Result<LinearGradientDefinition> {
    Ok(LinearGradientDefinition {
        attributes: gradient_attributes(element)?,
        x1: gradient_coordinate(element, "x1")?,
        y1: gradient_coordinate(element, "y1")?,
        x2: gradient_coordinate(element, "x2")?,
        y2: gradient_coordinate(element, "y2")?,
    })
}

/// The local radial-gradient attributes and stops, retaining omissions for template inheritance.
fn radial_gradient_definition(element: &Element) -> Result<RadialGradientDefinition> {
    Ok(RadialGradientDefinition {
        attributes: gradient_attributes(element)?,
        cx: gradient_coordinate(element, "cx")?,
        cy: gradient_coordinate(element, "cy")?,
        radius: nonnegative_gradient_coordinate(element, "r")?,
        fx: gradient_coordinate(element, "fx")?,
        fy: gradient_coordinate(element, "fy")?,
        focal_radius: nonnegative_gradient_coordinate(element, "fr")?,
    })
}

/// Shared attributes of either gradient type, preserving omissions for template inheritance.
fn gradient_attributes(element: &Element) -> Result<GradientAttributes> {
    let units = match element.attribute("gradientUnits") {
        Some("objectBoundingBox") => Some(GradientUnits::ObjectBoundingBox),
        Some("userSpaceOnUse") => Some(GradientUnits::UserSpaceOnUse),
        Some(_) => {
            return Err(failure(SvgError::Malformed {
                attribute: "gradientUnits",
                reason: "the gradient units are not supported",
            }));
        }
        None => None,
    };
    let transform = element
        .attribute("gradientTransform")
        .map(parse_transform_list)
        .transpose()?;
    let spread = match element.attribute("spreadMethod") {
        Some("pad") => Some(SpreadMethod::Pad),
        Some("repeat") => Some(SpreadMethod::Repeat),
        Some("reflect") => Some(SpreadMethod::Reflect),
        Some(_) => {
            return Err(failure(SvgError::Malformed {
                attribute: "spreadMethod",
                reason: "the spread method is not supported",
            }));
        }
        None => None,
    };
    Ok(GradientAttributes {
        units,
        transform,
        stops: gradient_stops(element)?,
        spread,
        href: element
            .attribute("href")
            .or_else(|| element.attribute("xlink:href"))
            .map(str::to_owned),
    })
}

/// Read a radial radius and reject negative SVG length values.
fn nonnegative_gradient_coordinate(
    element: &Element,
    attribute: &'static str,
) -> Result<Option<GradientCoordinate>> {
    let coordinate = gradient_coordinate(element, attribute)?;
    if coordinate.is_some_and(|value| value.value < 0.0) {
        return Err(failure(SvgError::Malformed {
            attribute,
            reason: "a radial-gradient radius cannot be negative",
        }));
    }
    Ok(coordinate)
}

/// Read one optional coordinate, preserving whether it was written as a percentage.
fn gradient_coordinate(
    element: &Element,
    attribute: &'static str,
) -> Result<Option<GradientCoordinate>> {
    match element.attribute(attribute) {
        Some(text) => {
            let trimmed = text.trim();
            if let Some(percent) = trimmed.strip_suffix('%') {
                Ok(Some(GradientCoordinate {
                    value: finite(number(attribute, percent)? / 100.0)?,
                    percentage: true,
                }))
            } else {
                let value = trimmed.strip_suffix("px").unwrap_or(trimmed);
                Ok(Some(GradientCoordinate {
                    value: number(attribute, value)?,
                    percentage: false,
                }))
            }
        }
        None => Ok(None),
    }
}

/// Read and order local color stops, if the gradient has any stop children.
fn gradient_stops(element: &Element) -> Result<Option<Vec<GradientStop>>> {
    if !element.children.iter().any(|child| child.name == "stop") {
        return Ok(None);
    }
    let mut stops = Vec::new();
    let mut previous_offset = 0.0_f32;
    for child in &element.children {
        if child.name != "stop" {
            continue;
        }
        let offset = match child.attribute("offset") {
            Some(text) => gradient_fraction("offset", text)?,
            None => 0.0,
        };
        let mut color_text = child.attribute("stop-color").unwrap_or("black");
        let mut opacity_text = child.attribute("stop-opacity").unwrap_or("1");
        if let Some(style) = child.attribute("style") {
            for declaration in style
                .split(';')
                .map(str::trim)
                .filter(|part| !part.is_empty())
            {
                let (property_text, value_text) = declaration.split_once(':').ok_or_else(|| {
                    failure(SvgError::Malformed {
                        attribute: "style",
                        reason: "a declaration has no colon",
                    })
                })?;
                let property = property_text.trim();
                let value = value_text.trim();
                if property.eq_ignore_ascii_case("stop-color") {
                    color_text = value;
                } else if property.eq_ignore_ascii_case("stop-opacity") {
                    opacity_text = value;
                }
            }
        }
        let base_color = colour("stop-color", color_text)?.unwrap_or(0);
        let opacity = gradient_fraction("stop-opacity", opacity_text)?.clamp(0.0, 1.0);
        let (base_alpha, red, green, blue) = super::image::channels(base_color);
        // SVG opacity is a unit interval; rounding to an alpha byte is the required quantization.
        let stop_alpha = (f32::from(base_alpha) * opacity).round() as u8;
        stops.push(GradientStop {
            offset: offset.clamp(previous_offset, 1.0),
            color: super::image::argb(stop_alpha, red, green, blue),
        });
        previous_offset = offset.clamp(previous_offset, 1.0);
    }
    Ok(Some(stops))
}

/// A fraction expressed as a number or percentage.
fn gradient_fraction(attribute: &'static str, text: &str) -> Result<f32> {
    let trimmed = text.trim();
    match trimmed.strip_suffix('%') {
        Some(percent) => finite(number(attribute, percent)? / 100.0),
        None => number(attribute, trimmed),
    }
}

/// A list of SVG transforms, composed in their written order.
fn parse_transform_list(text: &str) -> Result<Transform> {
    let mut remaining = text.trim_start();
    let mut combined = Transform::identity();
    while !remaining.is_empty() {
        if remaining.starts_with(',') {
            return Err(malformed_transform("a transform function is missing"));
        }
        let name_length = remaining
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        if name_length == 0 {
            return Err(malformed_transform("a transform function is expected"));
        }
        let function_name = &remaining[..name_length];
        let after_name = remaining[name_length..].trim_start();
        let arguments = after_name.strip_prefix('(').ok_or_else(|| {
            malformed_transform("a transform function has no opening parenthesis")
        })?;
        let close = arguments.find(')').ok_or_else(|| {
            malformed_transform("a transform function has no closing parenthesis")
        })?;
        let argument_values = transform_numbers(&arguments[..close])?;
        let operation = transform_operation(function_name, &argument_values)?;
        combined = combined.then(&operation)?;
        remaining = arguments[close + 1..].trim_start();
        if remaining.starts_with(',') {
            remaining = remaining[1..].trim_start();
            if remaining.is_empty() || remaining.starts_with(',') {
                return Err(malformed_transform("a transform function is missing"));
            }
        }
    }
    Ok(combined)
}

/// The numbers of one SVG transform function.
fn transform_numbers(text: &str) -> Result<Vec<f32>> {
    let mut remaining = text.trim_start();
    let mut values = Vec::new();
    while !remaining.is_empty() {
        let length = number_length(remaining);
        if length == 0 {
            return Err(malformed_transform("a transform argument is not a number"));
        }
        let number_text = &remaining[..length];
        values.push(number("transform", number_text)?);
        remaining = &remaining[length..];
        let trimmed = remaining.trim_start();
        remaining = trimmed;
        if remaining.starts_with(',') {
            remaining = remaining[1..].trim_start();
            if remaining.is_empty() || remaining.starts_with(',') {
                return Err(malformed_transform("a transform argument is missing"));
            }
        }
    }
    if values.is_empty() {
        return Err(malformed_transform("a transform argument is missing"));
    }
    Ok(values)
}

/// A transform matrix built from the arguments of an SVG transform function.
fn transform_operation(name: &str, arguments: &[f32]) -> Result<Transform> {
    match name {
        "matrix" => match arguments {
            [
                x_from_x,
                y_from_x,
                x_from_y,
                y_from_y,
                translate_x,
                translate_y,
            ] => Ok(Transform::from_2d_matrix([
                *x_from_x,
                *y_from_x,
                *x_from_y,
                *y_from_y,
                *translate_x,
                *translate_y,
            ])),
            _ => Err(malformed_transform("matrix needs six numbers")),
        },
        "translate" => match arguments {
            [x] => Ok(Transform::translate(*x, 0.0, 0.0)),
            [x, y] => Ok(Transform::translate(*x, *y, 0.0)),
            _ => Err(malformed_transform("translate needs one or two numbers")),
        },
        "scale" => match arguments {
            [factor] => Ok(Transform::scale(*factor, *factor, 1.0)),
            [x, y] => Ok(Transform::scale(*x, *y, 1.0)),
            _ => Err(malformed_transform("scale needs one or two numbers")),
        },
        "rotate" => match arguments {
            [degrees] => rotation(*degrees, None),
            [degrees, pivot_x, pivot_y] => rotation(*degrees, Some([*pivot_x, *pivot_y])),
            _ => Err(malformed_transform("rotate needs one or three numbers")),
        },
        "skewX" => match arguments {
            [degrees] => Transform::shear_x(finite(degrees.to_radians())?),
            _ => Err(malformed_transform("skewX needs one number")),
        },
        "skewY" => match arguments {
            [degrees] => Transform::shear_y(finite(degrees.to_radians())?),
            _ => Err(malformed_transform("skewY needs one number")),
        },
        _ => Err(malformed_transform(
            "the transform function is not supported",
        )),
    }
}

/// A rotation in degrees, about the origin or `pivot`.
fn rotation(degrees: f32, pivot: Option<[f32; 2]>) -> Result<Transform> {
    let angle = finite(degrees.to_radians())?;
    let rotation = Transform::rotate_z(angle);
    match pivot {
        Some([x, y]) => Transform::translate(x, y, 0.0)
            .then(&rotation)?
            .then(&Transform::translate(-x, -y, 0.0)),
        None => Ok(rotation),
    }
}

/// A malformed transform declaration.
fn malformed_transform(reason: &'static str) -> Error {
    failure(SvgError::Malformed {
        attribute: "transform",
        reason,
    })
}

/// A required length of an element.
fn required(element: &Element, attribute: &'static str) -> Result<f32> {
    let text = element
        .attribute(attribute)
        .ok_or_else(|| failure(SvgError::Missing { attribute }))?;
    length(attribute, text)
}

/// A length of an element, `0` when it is not given.
fn optional(element: &Element, attribute: &'static str) -> Result<f32> {
    match element.attribute(attribute) {
        Some(text) => length(attribute, text),
        None => Ok(0.0),
    }
}

/// A colour: `none` is no paint; named SVG colours and hexadecimal `#rgb` or `#rrggbb` are
/// opaque. `transparent` is fully transparent. The result is ARGB.
fn colour(attribute: &'static str, text: &str) -> Result<Option<u32>> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if trimmed.eq_ignore_ascii_case("transparent") {
        return Ok(Some(0));
    }
    let rgb = hex_colour(trimmed)
        .or_else(|| super::svg_colors::rgb(trimmed))
        .ok_or_else(|| {
            failure(SvgError::Colour {
                attribute,
                text: trimmed.to_owned(),
            })
        })?;
    Ok(Some(0xFF00_0000 | rgb))
}

/// The RGB value of a hexadecimal colour, `#rgb` or `#rrggbb`.
fn hex_colour(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('#')?;
    let nibbles = digits
        .chars()
        .map(|c| c.to_digit(16))
        .collect::<Option<Vec<u32>>>()?;
    match nibbles[..] {
        [r, g, b] => Some(((r * 0x11) << 16) | ((g * 0x11) << 8) | (b * 0x11)),
        [r1, r2, g1, g2, b1, b2] => {
            Some(((r1 * 16 + r2) << 16) | ((g1 * 16 + g2) << 8) | (b1 * 16 + b2))
        }
        _ => None,
    }
}

#[derive(Clone, Debug)]
enum FillSource {
    Solid(u32),
    Gradient(String),
}

/// The paint an element inherits from its groups, or sets itself.
#[derive(Clone, Debug)]
struct Presentation {
    fill: Option<FillSource>,
    stroke: Option<u32>,
    stroke_weight: f32,
}

impl Default for Presentation {
    fn default() -> Self {
        Presentation {
            fill: Some(FillSource::Solid(0xFF00_0000)),
            stroke: None,
            stroke_weight: 1.0,
        }
    }
}

/// Read a fill colour or a local gradient reference.
fn fill_source(attribute: &'static str, text: &str) -> Result<Option<FillSource>> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if let Some(id) = gradient_reference(trimmed) {
        return Ok(Some(FillSource::Gradient(id.to_owned())));
    }
    Ok(colour(attribute, trimmed)?.map(FillSource::Solid))
}

/// The identifier inside a local SVG paint reference such as `url(#gradient)`.
fn gradient_reference(text: &str) -> Option<&str> {
    let content = text.strip_prefix("url(")?.strip_suffix(')')?.trim();
    let unquoted = content.trim_matches(['\'', '"']);
    let id = unquoted.strip_prefix('#')?;
    (!id.is_empty() && !id.chars().any(char::is_whitespace)).then_some(id)
}

/// The paint of an element: presentation attributes first, then inline declarations, over what it
/// inherits.
fn presentation(element: &Element, inherited: Presentation) -> Result<Presentation> {
    let mut paint = inherited;
    if let Some(text) = element.attribute("fill") {
        paint.fill = fill_source("fill", text)?;
    }
    if let Some(text) = element.attribute("stroke") {
        paint.stroke = colour("stroke", text)?;
    }
    if let Some(text) = element.attribute("stroke-width") {
        paint.stroke_weight = length("stroke-width", text)?;
    }
    if let Some(style) = element.attribute("style") {
        inline_style(style, &mut paint)?;
    }
    Ok(paint)
}

/// Apply the paint declarations in an element's inline style.
fn inline_style(style: &str, paint: &mut Presentation) -> Result<()> {
    for declaration in style
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let (property_text, value_text) = declaration.split_once(':').ok_or_else(|| {
            failure(SvgError::Malformed {
                attribute: "style",
                reason: "a declaration has no colon",
            })
        })?;
        let property = property_text.trim();
        let value = value_text.trim();
        if property.eq_ignore_ascii_case("fill") {
            paint.fill = inline_fill(value);
        } else if property.eq_ignore_ascii_case("stroke") {
            paint.stroke = inline_colour(value);
        } else if property.eq_ignore_ascii_case("stroke-width") {
            paint.stroke_weight = inline_stroke_width(value);
        }
    }
    Ok(())
}

/// A style fill; unsupported colours become opaque black as in Warp 10's SVG reader.
fn inline_fill(text: &str) -> Option<FillSource> {
    if let Some(id) = gradient_reference(text.trim()) {
        return Some(FillSource::Gradient(id.to_owned()));
    }
    inline_colour(text).map(FillSource::Solid)
}

/// A style colour; unsupported values become opaque black as in Warp 10's SVG reader.
fn inline_colour(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("transparent") {
        return Some(0);
    }
    let rgb = hex_colour(trimmed)
        .or_else(|| super::svg_colors::rgb(trimmed))
        .unwrap_or(0);
    Some(0xFF00_0000 | rgb)
}

/// Read a style width; invalid values disable the stroke, as Warp 10's SVG reader does.
fn inline_stroke_width(text: &str) -> f32 {
    let trimmed = text.trim();
    let value = trimmed.strip_suffix("px").unwrap_or(trimmed);
    match value.parse::<f32>() {
        Ok(width) if width.is_finite() => width,
        _ => 0.0,
    }
}

/// Resolve an element's fill against its local geometry and SVG transform.
fn resolved_fill(
    source: Option<&FillSource>,
    outline: &Outline,
    transform: &Transform,
    definitions: &HashMap<String, GradientDefinition>,
    viewport: [f32; 4],
) -> Result<Option<Fill>> {
    match source {
        Some(FillSource::Solid(color)) => Ok(Some(Fill::Solid(*color))),
        Some(FillSource::Gradient(id)) => {
            if !definitions.contains_key(id) {
                return Err(failure(SvgError::MissingGradient { id: id.clone() }));
            }
            let definition = resolve_gradient_definition(id, definitions, &mut Vec::new())
                .ok_or_else(|| {
                    failure(SvgError::Malformed {
                        attribute: "fill",
                        reason: "the gradient template is not supported",
                    })
                })?;
            match definition {
                ResolvedGradientDefinition::Linear(definition) => Ok(Some(Fill::LinearGradient(
                    resolve_linear_gradient(&definition, outline, transform, viewport)?,
                ))),
                ResolvedGradientDefinition::Radial(definition) => Ok(Some(Fill::RadialGradient(
                    resolve_radial_gradient(&definition, outline, transform, viewport)?,
                ))),
            }
        }
        None => Ok(None),
    }
}

/// Resolve a gradient template chain. Shared attributes inherit across types; geometry inherits
/// from the nearest template of the same type. Invalid, external, and cyclic references stop at
/// the last usable template rather than invalidating local values.
fn resolve_gradient_definition(
    id: &str,
    definitions: &HashMap<String, GradientDefinition>,
    resolving: &mut Vec<String>,
) -> Option<ResolvedGradientDefinition> {
    let definition = definitions.get(id)?;
    let attributes = resolve_shared_gradient_attributes(id, definitions, resolving)?;
    match definition {
        GradientDefinition::Linear(_) => {
            let linear_geometry = resolve_linear_geometry(id, definitions, &mut Vec::new())?;
            Some(ResolvedGradientDefinition::Linear(
                ResolvedLinearGradientDefinition {
                    attributes,
                    x1: linear_geometry.x1,
                    y1: linear_geometry.y1,
                    x2: linear_geometry.x2,
                    y2: linear_geometry.y2,
                },
            ))
        }
        GradientDefinition::Radial(_) => {
            let radial_geometry = resolve_radial_geometry(id, definitions, &mut Vec::new())?;
            Some(ResolvedGradientDefinition::Radial(
                ResolvedRadialGradientDefinition {
                    attributes,
                    cx: radial_geometry.cx,
                    cy: radial_geometry.cy,
                    radius: radial_geometry.radius,
                    fx: radial_geometry.fx,
                    fy: radial_geometry.fy,
                    focal_radius: radial_geometry.focal_radius,
                },
            ))
        }
    }
}

/// Resolve shared gradient attributes and stops across any href template types.
fn resolve_shared_gradient_attributes(
    id: &str,
    definitions: &HashMap<String, GradientDefinition>,
    resolving: &mut Vec<String>,
) -> Option<ResolvedGradientAttributes> {
    if resolving.iter().any(|active_id| active_id == id) {
        return None;
    }
    let definition = definitions.get(id)?;
    resolving.push(id.to_owned());
    let inherited = definition
        .attributes()
        .href
        .as_deref()
        .and_then(local_gradient_reference)
        .and_then(|referenced_id| {
            resolve_shared_gradient_attributes(referenced_id, definitions, resolving)
        });
    resolving.pop();
    Some(merge_gradient_attributes(
        definition.attributes(),
        inherited.as_ref(),
    ))
}

/// Resolve linear coordinates through a template chain, skipping radial templates.
fn resolve_linear_geometry(
    id: &str,
    definitions: &HashMap<String, GradientDefinition>,
    resolving: &mut Vec<String>,
) -> Option<LinearGradientGeometry> {
    if resolving.iter().any(|active_id| active_id == id) {
        return None;
    }
    let definition = definitions.get(id)?;
    resolving.push(id.to_owned());
    let inherited = definition
        .attributes()
        .href
        .as_deref()
        .and_then(local_gradient_reference)
        .and_then(|referenced_id| resolve_linear_geometry(referenced_id, definitions, resolving));
    resolving.pop();
    let mut coordinates = inherited.unwrap_or(LinearGradientGeometry {
        x1: GradientCoordinate {
            value: 0.0,
            percentage: true,
        },
        y1: GradientCoordinate {
            value: 0.0,
            percentage: true,
        },
        x2: GradientCoordinate {
            value: 1.0,
            percentage: true,
        },
        y2: GradientCoordinate {
            value: 0.0,
            percentage: true,
        },
    });
    if let GradientDefinition::Linear(local) = definition {
        if let Some(x1) = local.x1 {
            coordinates.x1 = x1;
        }
        if let Some(y1) = local.y1 {
            coordinates.y1 = y1;
        }
        if let Some(x2) = local.x2 {
            coordinates.x2 = x2;
        }
        if let Some(y2) = local.y2 {
            coordinates.y2 = y2;
        }
    }
    Some(coordinates)
}

/// Resolve radial coordinates through a template chain, skipping linear templates.
fn resolve_radial_geometry(
    id: &str,
    definitions: &HashMap<String, GradientDefinition>,
    resolving: &mut Vec<String>,
) -> Option<RadialGradientGeometry> {
    if resolving.iter().any(|active_id| active_id == id) {
        return None;
    }
    let definition = definitions.get(id)?;
    resolving.push(id.to_owned());
    let inherited = definition
        .attributes()
        .href
        .as_deref()
        .and_then(local_gradient_reference)
        .and_then(|referenced_id| resolve_radial_geometry(referenced_id, definitions, resolving));
    resolving.pop();
    let mut coordinates = inherited.unwrap_or(RadialGradientGeometry {
        cx: GradientCoordinate {
            value: 0.5,
            percentage: true,
        },
        cy: GradientCoordinate {
            value: 0.5,
            percentage: true,
        },
        radius: GradientCoordinate {
            value: 0.5,
            percentage: true,
        },
        fx: None,
        fy: None,
        focal_radius: GradientCoordinate {
            value: 0.0,
            percentage: true,
        },
    });
    if let GradientDefinition::Radial(local) = definition {
        if let Some(cx) = local.cx {
            coordinates.cx = cx;
        }
        if let Some(cy) = local.cy {
            coordinates.cy = cy;
        }
        if let Some(radius) = local.radius {
            coordinates.radius = radius;
        }
        if let Some(fx) = local.fx {
            coordinates.fx = Some(fx);
        }
        if let Some(fy) = local.fy {
            coordinates.fy = Some(fy);
        }
        if let Some(focal_radius) = local.focal_radius {
            coordinates.focal_radius = focal_radius;
        }
    }
    Some(coordinates)
}

impl GradientDefinition {
    /// Shared attributes regardless of gradient geometry.
    fn attributes(&self) -> &GradientAttributes {
        match self {
            GradientDefinition::Linear(definition) => &definition.attributes,
            GradientDefinition::Radial(definition) => &definition.attributes,
        }
    }
}

/// Apply local shared attributes over inherited values or SVG defaults.
fn merge_gradient_attributes(
    local: &GradientAttributes,
    inherited: Option<&ResolvedGradientAttributes>,
) -> ResolvedGradientAttributes {
    let mut resolved = inherited.cloned().unwrap_or(ResolvedGradientAttributes {
        units: GradientUnits::ObjectBoundingBox,
        transform: Transform::identity(),
        stops: Vec::new(),
        spread: SpreadMethod::Pad,
    });
    if let Some(units) = local.units {
        resolved.units = units;
    }
    if let Some(transform) = local.transform {
        resolved.transform = transform;
    }
    if let Some(stops) = &local.stops {
        resolved.stops.clone_from(stops);
    }
    if let Some(spread) = local.spread {
        resolved.spread = spread;
    }
    resolved
}

/// A local fragment reference supported by this SVG reader.
fn local_gradient_reference(href: &str) -> Option<&str> {
    let id = href.strip_prefix('#')?;
    if id.is_empty() || id.contains('#') {
        return None;
    }
    Some(id)
}

/// Resolve a linear gradient's coordinates into the shape's coordinate space.
fn resolve_linear_gradient(
    definition: &ResolvedLinearGradientDefinition,
    outline: &Outline,
    element_transform: &Transform,
    viewport: [f32; 4],
) -> Result<LinearGradient> {
    let (bounds_min, bounds_max) = outline_bounds(outline);
    let (gradient_transform, start, end) = match definition.attributes.units {
        GradientUnits::ObjectBoundingBox => {
            let bounds_transform = Transform::from_2d_matrix([
                finite(bounds_max[0] - bounds_min[0])?,
                0.0,
                0.0,
                finite(bounds_max[1] - bounds_min[1])?,
                bounds_min[0],
                bounds_min[1],
            ]);
            (
                bounds_transform.then(&definition.attributes.transform)?,
                [definition.x1.value, definition.y1.value],
                [definition.x2.value, definition.y2.value],
            )
        }
        GradientUnits::UserSpaceOnUse => (
            definition.attributes.transform,
            [
                user_space_coordinate(definition.x1, viewport[0], viewport[2])?,
                user_space_coordinate(definition.y1, viewport[1], viewport[3])?,
            ],
            [
                user_space_coordinate(definition.x2, viewport[0], viewport[2])?,
                user_space_coordinate(definition.y2, viewport[1], viewport[3])?,
            ],
        ),
    };
    let shape_transform = element_transform.then(&gradient_transform)?;
    let transformed_start = shape_transform.apply(start[0], start[1], 0.0)?;
    let transformed_end = shape_transform.apply(end[0], end[1], 0.0)?;
    Ok(LinearGradient {
        start: [transformed_start[0], transformed_start[1]],
        end: [transformed_end[0], transformed_end[1]],
        stops: definition.attributes.stops.clone(),
        spread: definition.attributes.spread,
    })
}

/// Resolve a radial gradient into its gradient space, retaining an inverse map for raster samples.
fn resolve_radial_gradient(
    definition: &ResolvedRadialGradientDefinition,
    outline: &Outline,
    element_transform: &Transform,
    viewport: [f32; 4],
) -> Result<RadialGradient> {
    let (bounds_min, bounds_max) = outline_bounds(outline);
    let (gradient_transform, center, focus, radius, focal_radius) =
        match definition.attributes.units {
            GradientUnits::ObjectBoundingBox => {
                let bounds_transform = Transform::from_2d_matrix([
                    finite(bounds_max[0] - bounds_min[0])?,
                    0.0,
                    0.0,
                    finite(bounds_max[1] - bounds_min[1])?,
                    bounds_min[0],
                    bounds_min[1],
                ]);
                (
                    bounds_transform.then(&definition.attributes.transform)?,
                    [definition.cx.value, definition.cy.value],
                    [
                        definition.fx.unwrap_or(definition.cx).value,
                        definition.fy.unwrap_or(definition.cy).value,
                    ],
                    definition.radius.value,
                    definition.focal_radius.value,
                )
            }
            GradientUnits::UserSpaceOnUse => {
                let radius_scale = user_space_radius_scale(viewport)?;
                (
                    definition.attributes.transform,
                    [
                        user_space_coordinate(definition.cx, viewport[0], viewport[2])?,
                        user_space_coordinate(definition.cy, viewport[1], viewport[3])?,
                    ],
                    [
                        user_space_coordinate(
                            definition.fx.unwrap_or(definition.cx),
                            viewport[0],
                            viewport[2],
                        )?,
                        user_space_coordinate(
                            definition.fy.unwrap_or(definition.cy),
                            viewport[1],
                            viewport[3],
                        )?,
                    ],
                    gradient_length(definition.radius, radius_scale)?,
                    gradient_length(definition.focal_radius, radius_scale)?,
                )
            }
        };
    let shape_transform = element_transform.then(&gradient_transform)?;
    let inverse_transform = shape_transform.inverse_plane()?.ok_or_else(|| {
        failure(SvgError::Malformed {
            attribute: "fill",
            reason: "the radial-gradient transform is not invertible",
        })
    })?;
    Ok(RadialGradient {
        center,
        focus,
        radius,
        focal_radius,
        stops: definition.attributes.stops.clone(),
        spread: definition.attributes.spread,
        inverse_transform,
    })
}

/// The SVG normalized viewport diagonal used for user-space radial radius percentages.
fn user_space_radius_scale(viewport: [f32; 4]) -> Result<f32> {
    let width_squared = finite(viewport[2] * viewport[2])?;
    let height_squared = finite(viewport[3] * viewport[3])?;
    finite(finite(finite(width_squared + height_squared)? / 2.0)?.sqrt())
}

/// Convert a length whose percentage is relative to a gradient's normalized diagonal.
fn gradient_length(coordinate: GradientCoordinate, percentage_scale: f32) -> Result<f32> {
    if coordinate.percentage {
        finite(coordinate.value * percentage_scale)
    } else {
        Ok(coordinate.value)
    }
}

/// Bounds of the geometry before its element transforms.
fn outline_bounds(outline: &Outline) -> ([f32; 2], [f32; 2]) {
    let mut points = outline.fill.iter().flatten();
    let first = points.next().copied().unwrap_or([0.0, 0.0]);
    let mut minimum = first;
    let mut maximum = first;
    for point in points {
        minimum[0] = minimum[0].min(point[0]);
        minimum[1] = minimum[1].min(point[1]);
        maximum[0] = maximum[0].max(point[0]);
        maximum[1] = maximum[1].max(point[1]);
    }
    (minimum, maximum)
}

/// Convert a gradient coordinate to user units for `userSpaceOnUse`.
fn user_space_coordinate(
    coordinate: GradientCoordinate,
    viewport_origin: f32,
    viewport_span: f32,
) -> Result<f32> {
    if coordinate.percentage {
        finite(viewport_origin + coordinate.value * viewport_span)
    } else {
        Ok(coordinate.value)
    }
}

/// Add the pieces of an element, and of its children when it is a group, to `pieces`.
fn collect(
    element: &Element,
    inherited: Presentation,
    inherited_transform: Transform,
    definitions: &HashMap<String, GradientDefinition>,
    viewport: [f32; 4],
    pieces: &mut Vec<Piece>,
) -> Result<()> {
    let paint = presentation(element, inherited)?;
    let transform = match element.attribute("transform") {
        Some(text) => inherited_transform.then(&parse_transform_list(text)?)?,
        None => inherited_transform,
    };
    let outline = match element.name.as_str() {
        "svg" | "g" => {
            for child in &element.children {
                collect(
                    child,
                    paint.clone(),
                    transform,
                    definitions,
                    viewport,
                    pieces,
                )?;
            }
            return Ok(());
        }
        "rect" => {
            let (x, y) = (optional(element, "x")?, optional(element, "y")?);
            let width = required(element, "width")?;
            let height = required(element, "height")?;
            primitive::rect(x, y, width, height, [0.0; 4])
        }
        "circle" => {
            let (cx, cy) = (optional(element, "cx")?, optional(element, "cy")?);
            let radius = required(element, "r")?;
            centred_ellipse(cx, cy, radius, radius)
        }
        "ellipse" => {
            let (cx, cy) = (optional(element, "cx")?, optional(element, "cy")?);
            let (rx, ry) = (required(element, "rx")?, required(element, "ry")?);
            centred_ellipse(cx, cy, rx, ry)
        }
        "line" => {
            let from = [optional(element, "x1")?, optional(element, "y1")?];
            let to = [optional(element, "x2")?, optional(element, "y2")?];
            Ok(primitive::line(from, to))
        }
        "polyline" => Ok(Outline::open(points(element)?)),
        "polygon" => Ok(Outline::closed(points(element)?)),
        "path" => {
            let text = element
                .attribute("d")
                .ok_or_else(|| failure(SvgError::Missing { attribute: "d" }))?;
            path(text)
        }
        _ => return Ok(()),
    }?;
    let fill = resolved_fill(
        paint.fill.as_ref(),
        &outline,
        &transform,
        definitions,
        viewport,
    )?;
    let transformed_outline = transformed_outline(&outline, &transform)?;
    let mut transformed_paint = paint;
    if transformed_paint.stroke.is_some() {
        transformed_paint.stroke_weight =
            finite(transformed_paint.stroke_weight * transform.plane_scale()?)?;
    }
    pieces.push(Piece {
        outline: transformed_outline,
        fill,
        stroke: transformed_paint.stroke,
        stroke_weight: transformed_paint.stroke_weight,
    });
    Ok(())
}

/// Map a point through the SVG root's viewBox scale and origin.
fn map_view_point(point: [f32; 2], scale: (f32, f32), origin: [f32; 2]) -> Result<[f32; 2]> {
    Ok([
        finite(origin[0] + point[0] * scale.0)?,
        finite(origin[1] + point[1] * scale.1)?,
    ])
}

/// Apply an affine matrix to every point of an outline.
fn transformed_outline(outline: &Outline, transform: &Transform) -> Result<Outline> {
    let map = |points: &[[f32; 2]]| -> Result<Vec<[f32; 2]>> {
        points
            .iter()
            .map(|point| {
                let transformed = transform.apply(point[0], point[1], 0.0)?;
                Ok([transformed[0], transformed[1]])
            })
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

/// The ellipse of centre (`cx`, `cy`) and radii (`rx`, `ry`).
fn centred_ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Result<Outline> {
    let x = finite(cx - rx)?;
    let y = finite(cy - ry)?;
    primitive::ellipse(x, y, finite(2.0 * rx)?, finite(2.0 * ry)?)
}

/// The points of a `points` list, as pairs of coordinates.
fn points(element: &Element) -> Result<Vec<[f32; 2]>> {
    let text = element.attribute("points").ok_or_else(|| {
        failure(SvgError::Missing {
            attribute: "points",
        })
    })?;
    let coordinates = numbers("points", text)?;
    let (pairs, rest) = coordinates.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(failure(SvgError::Malformed {
            attribute: "points",
            reason: "an odd number of coordinates",
        }));
    }
    Ok(pairs.to_vec())
}

/// A token of path data: a command letter, a number, or a single-character arc flag.
#[derive(Clone, Copy, Debug)]
enum Token {
    Command(char),
    Number(f32),
    ArcFlag(bool),
}

/// The tokens of path data. Separators are spaces and commas; a number is read as far as its
/// syntax goes, so that `1.5.5` is two numbers.
fn tokens(text: &str) -> Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut rest = text;
    let mut arc_parameter = None;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        let Some(first) = rest.chars().next() else {
            return Ok(tokens);
        };
        if first.is_ascii_alphabetic() {
            let (_, after) = rest.split_at(first.len_utf8());
            tokens.push(Token::Command(first));
            rest = after;
            arc_parameter = if matches!(first, 'A' | 'a') {
                Some(0)
            } else {
                None
            };
        } else if matches!(arc_parameter, Some(3 | 4)) && matches!(first, '0' | '1') {
            // SVG arc flags are single characters and may touch the next flag or coordinate.
            tokens.push(Token::ArcFlag(first == '1'));
            rest = rest.split_at(first.len_utf8()).1;
            arc_parameter = next_arc_parameter(arc_parameter);
        } else if first.is_ascii_digit() || matches!(first, '+' | '-' | '.') {
            let (number_text, after) = rest.split_at(number_length(rest));
            tokens.push(Token::Number(number("d", number_text)?));
            rest = after;
            arc_parameter = next_arc_parameter(arc_parameter);
        } else {
            return Err(failure(SvgError::Malformed {
                attribute: "d",
                reason: "a character that is neither a command nor a number",
            }));
        }
    }
}

/// The next parameter in a repeated SVG arc command.
fn next_arc_parameter(parameter: Option<usize>) -> Option<usize> {
    parameter.map(|index| (index + 1) % 7)
}

/// The length of the number that starts `text`, by the syntax of SVG numbers.
fn number_length(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut end = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let mut digits = false;
    let mut dot = false;
    while let Some(&byte) = bytes.get(end) {
        if byte.is_ascii_digit() {
            digits = true;
        } else if byte == b'.' && !dot {
            dot = true;
        } else {
            break;
        }
        end += 1;
    }
    if digits && matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let start = exponent;
        while bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            exponent += 1;
        }
        if exponent > start {
            end = exponent;
        }
    }
    end
}

/// The next `N` numbers of the path data, from `index` on, which is moved past them.
fn take<const N: usize>(tokens: &[Token], index: &mut usize) -> Result<[f32; N]> {
    let mut values = [0.0; N];
    for slot in &mut values {
        match tokens.get(*index) {
            Some(Token::Number(value)) => {
                *slot = *value;
                *index += 1;
            }
            _ => {
                return Err(failure(SvgError::Malformed {
                    attribute: "d",
                    reason: "a command with too few numbers",
                }));
            }
        }
    }
    Ok(values)
}

/// The next arc flag, or an error if the path has a number where only `0` or `1` is valid.
fn take_arc_flag(tokens: &[Token], index: &mut usize) -> Result<bool> {
    match tokens.get(*index) {
        Some(Token::ArcFlag(flag)) => {
            *index += 1;
            Ok(*flag)
        }
        Some(Token::Number(_)) => Err(failure(SvgError::Malformed {
            attribute: "d",
            reason: "an arc flag must be 0 or 1",
        })),
        _ => Err(failure(SvgError::Malformed {
            attribute: "d",
            reason: "a command with too few numbers",
        })),
    }
}

/// The subpaths of a path being read, and the point the path is at.
#[derive(Debug, Default)]
struct PathBuilder {
    subpaths: Vec<Subpath>,
    current: [f32; 2],
    start: [f32; 2],
    last_cubic_control: Option<[f32; 2]>,
    last_quadratic_control: Option<[f32; 2]>,
    open: bool,
}

impl PathBuilder {
    /// A point given by the path, absolute or relative to the current point.
    fn point(&self, relative: bool, [x, y]: [f32; 2]) -> Result<[f32; 2]> {
        let base = if relative { self.current } else { [0.0, 0.0] };
        Ok([finite(base[0] + x)?, finite(base[1] + y)?])
    }

    fn move_to(&mut self, point: [f32; 2]) {
        self.subpaths.push(Subpath {
            points: vec![point],
            closed: false,
        });
        self.start = point;
        self.current = point;
        self.open = true;
    }

    fn line_to(&mut self, point: [f32; 2]) -> Result<()> {
        // A command after `Z` starts a subpath at the point the closed one started at. With no
        // subpath at all, there is nothing to continue.
        if !self.open && !self.subpaths.is_empty() {
            self.move_to(self.start);
        }
        let subpath = self.subpaths.last_mut().ok_or_else(|| {
            failure(SvgError::Malformed {
                attribute: "d",
                reason: "a path that does not begin with a move",
            })
        })?;
        subpath.points.push(point);
        self.current = point;
        Ok(())
    }

    fn curve_to(&mut self, first: [f32; 2], second: [f32; 2], end: [f32; 2]) -> Result<()> {
        let curve = bezier_steps([self.current, first, second, end], CURVE_STEPS)?;
        for point in curve {
            self.line_to(point)?;
        }
        Ok(())
    }

    /// The reflected control point for a smooth curve, or the current point without a preceding
    /// curve of the same kind.
    fn smooth_control(&self, previous: Option<[f32; 2]>) -> Result<[f32; 2]> {
        let Some([x, y]) = previous else {
            return Ok(self.current);
        };
        Ok([
            finite(2.0 * self.current[0] - x)?,
            finite(2.0 * self.current[1] - y)?,
        ])
    }

    fn arc_to(
        &mut self,
        radii: [f32; 2],
        rotation: f32,
        large_arc: bool,
        sweep: bool,
        end: [f32; 2],
    ) -> Result<()> {
        if same_point(self.current, end) {
            return Ok(());
        }
        let radius_x = f64::from(radii[0].abs());
        let radius_y = f64::from(radii[1].abs());
        if radius_x == 0.0 || radius_y == 0.0 {
            return self.line_to(end);
        }

        let start_x = f64::from(self.current[0]);
        let start_y = f64::from(self.current[1]);
        let end_x = f64::from(end[0]);
        let end_y = f64::from(end[1]);
        let rotation_radians = f64::from(rotation).rem_euclid(360.0).to_radians();
        let rotation_cos = rotation_radians.cos();
        let rotation_sin = rotation_radians.sin();
        let half_dx = (start_x - end_x) / 2.0;
        let half_dy = (start_y - end_y) / 2.0;
        let x_prime = rotation_cos * half_dx + rotation_sin * half_dy;
        let y_prime = -rotation_sin * half_dx + rotation_cos * half_dy;
        let mut corrected_rx = radius_x;
        let mut corrected_ry = radius_y;
        let mut radius_ratio =
            x_prime.powi(2) / corrected_rx.powi(2) + y_prime.powi(2) / corrected_ry.powi(2);
        if radius_ratio > 1.0 {
            let correction = radius_ratio.sqrt();
            corrected_rx *= correction;
            corrected_ry *= correction;
            radius_ratio =
                x_prime.powi(2) / corrected_rx.powi(2) + y_prime.powi(2) / corrected_ry.powi(2);
        }

        let center_sign = if large_arc == sweep { -1.0 } else { 1.0 };
        let center_scale = center_sign * ((1.0 - radius_ratio).max(0.0) / radius_ratio).sqrt();
        let center_x_prime = center_scale * corrected_rx * y_prime / corrected_ry;
        let center_y_prime = center_scale * -corrected_ry * x_prime / corrected_rx;
        let center = [
            rotation_cos * center_x_prime - rotation_sin * center_y_prime
                + f64::midpoint(start_x, end_x),
            rotation_sin * center_x_prime
                + rotation_cos * center_y_prime
                + f64::midpoint(start_y, end_y),
        ];
        let start_unit_x = (x_prime - center_x_prime) / corrected_rx;
        let start_unit_y = (y_prime - center_y_prime) / corrected_ry;
        let end_unit_x = (-x_prime - center_x_prime) / corrected_rx;
        let end_unit_y = (-y_prime - center_y_prime) / corrected_ry;
        let start_angle = start_unit_y.atan2(start_unit_x);
        let mut sweep_angle = (start_unit_x * end_unit_y - start_unit_y * end_unit_x)
            .atan2(start_unit_x * end_unit_x + start_unit_y * end_unit_y);
        if !sweep && sweep_angle > 0.0 {
            sweep_angle -= 2.0 * std::f64::consts::PI;
        } else if sweep && sweep_angle < 0.0 {
            sweep_angle += 2.0 * std::f64::consts::PI;
        }

        let absolute_sweep = sweep_angle.abs();
        let segment_count = if absolute_sweep <= std::f64::consts::FRAC_PI_2 {
            1
        } else if absolute_sweep <= std::f64::consts::PI {
            2
        } else if absolute_sweep <= 3.0 * std::f64::consts::FRAC_PI_2 {
            3
        } else {
            4
        };
        let segment_angle = sweep_angle / f64::from(segment_count);
        // This fixed small count is exactly representable as f64.
        let fraction_step = 1.0 / (CURVE_STEPS as f64);
        let mut segment_start = start_angle;
        for segment in 0..segment_count {
            let segment_end = segment_start + segment_angle;
            let mut fraction = 0.0;
            for sample in 0..CURVE_STEPS {
                fraction += fraction_step;
                let angle = if sample + 1 == CURVE_STEPS {
                    segment_end
                } else {
                    segment_start + segment_angle * fraction
                };
                let point = if sample + 1 == CURVE_STEPS && segment + 1 == segment_count {
                    end
                } else {
                    arc_point(
                        center,
                        [corrected_rx, corrected_ry],
                        rotation_cos,
                        rotation_sin,
                        angle,
                    )?
                };
                self.line_to(point)?;
            }
            segment_start = segment_end;
        }
        Ok(())
    }

    fn close(&mut self) {
        if let Some(subpath) = self.subpaths.last_mut() {
            subpath.closed = true;
        }
        self.current = self.start;
        self.open = false;
    }
}

/// Whether two finite points have the same coordinates, treating signed zeros as equal.
fn same_point(first: [f32; 2], second: [f32; 2]) -> bool {
    first.into_iter().zip(second).all(|(left, right)| {
        let left_bits = left.to_bits();
        let right_bits = right.to_bits();
        left_bits == right_bits || left_bits << 1 == 0 && right_bits << 1 == 0
    })
}

/// A point on the rotated ellipse of an arc, narrowed to the path's coordinate type.
fn arc_point(
    center: [f64; 2],
    radii: [f64; 2],
    rotation_cos: f64,
    rotation_sin: f64,
    angle: f64,
) -> Result<[f32; 2]> {
    let ellipse_x = radii[0] * angle.cos();
    let ellipse_y = radii[1] * angle.sin();
    let x = center[0] + rotation_cos * ellipse_x - rotation_sin * ellipse_y;
    let y = center[1] + rotation_sin * ellipse_x + rotation_cos * ellipse_y;
    // The path stores f32 coordinates; narrowing an out-of-range result becomes infinity and fails
    // the finite check rather than silently drawing an invalid point.
    Ok([finite(x as f32)?, finite(y as f32)?])
}

/// The outline of path data: each subpath is stroked, and filled as a ring.
fn path(text: &str) -> Result<Outline> {
    let tokens = tokens(text)?;
    let mut builder = PathBuilder::default();
    let mut index = 0;
    while let Some(&Token::Command(first)) = tokens.get(index) {
        index += 1;
        let mut command = first;
        loop {
            let relative = command.is_ascii_lowercase();
            let path_command = command.to_ascii_uppercase();
            if !matches!(path_command, 'C' | 'S') {
                builder.last_cubic_control = None;
            }
            if !matches!(path_command, 'Q' | 'T') {
                builder.last_quadratic_control = None;
            }
            match path_command {
                'M' => {
                    let [x, y] = take::<2>(&tokens, &mut index)?;
                    let point = builder.point(relative, [x, y])?;
                    builder.move_to(point);
                }
                'L' => {
                    let [x, y] = take::<2>(&tokens, &mut index)?;
                    let point = builder.point(relative, [x, y])?;
                    builder.line_to(point)?;
                }
                'H' => {
                    let [x] = take::<1>(&tokens, &mut index)?;
                    let x = if relative { builder.current[0] + x } else { x };
                    builder.line_to([finite(x)?, builder.current[1]])?;
                }
                'V' => {
                    let [y] = take::<1>(&tokens, &mut index)?;
                    let y = if relative { builder.current[1] + y } else { y };
                    builder.line_to([builder.current[0], finite(y)?])?;
                }
                'C' => {
                    let [first_x, first_y, second_x, second_y, end_x, end_y] =
                        take::<6>(&tokens, &mut index)?;
                    let first = builder.point(relative, [first_x, first_y])?;
                    let second = builder.point(relative, [second_x, second_y])?;
                    let end = builder.point(relative, [end_x, end_y])?;
                    builder.curve_to(first, second, end)?;
                    builder.last_cubic_control = Some(second);
                }
                'S' => {
                    let [second_x, second_y, end_x, end_y] = take::<4>(&tokens, &mut index)?;
                    let first = builder.smooth_control(builder.last_cubic_control)?;
                    let second = builder.point(relative, [second_x, second_y])?;
                    let end = builder.point(relative, [end_x, end_y])?;
                    builder.curve_to(first, second, end)?;
                    builder.last_cubic_control = Some(second);
                }
                'Q' => {
                    let [a, b, c, d] = take::<4>(&tokens, &mut index)?;
                    let control = builder.point(relative, [a, b])?;
                    let end = builder.point(relative, [c, d])?;
                    // A quadratic curve is the cubic one with the same shape.
                    let start = builder.current;
                    let first = two_thirds_toward(start, control)?;
                    let second = two_thirds_toward(end, control)?;
                    builder.curve_to(first, second, end)?;
                    builder.last_quadratic_control = Some(control);
                }
                'T' => {
                    let [x, y] = take::<2>(&tokens, &mut index)?;
                    let control = builder.smooth_control(builder.last_quadratic_control)?;
                    let end = builder.point(relative, [x, y])?;
                    let start = builder.current;
                    let first = two_thirds_toward(start, control)?;
                    let second = two_thirds_toward(end, control)?;
                    builder.curve_to(first, second, end)?;
                    builder.last_quadratic_control = Some(control);
                }
                'A' => {
                    let [radius_x, radius_y, rotation] = take::<3>(&tokens, &mut index)?;
                    let large_arc = take_arc_flag(&tokens, &mut index)?;
                    let sweep = take_arc_flag(&tokens, &mut index)?;
                    let [x, y] = take::<2>(&tokens, &mut index)?;
                    let end = builder.point(relative, [x, y])?;
                    builder.arc_to([radius_x, radius_y], rotation, large_arc, sweep, end)?;
                }
                'Z' => {
                    builder.close();
                    break;
                }
                other => {
                    return Err(failure(SvgError::PathCommand { command: other }));
                }
            }
            if !matches!(tokens.get(index), Some(Token::Number(_))) {
                break;
            }
            // Numbers after a move are the pairs of lines to the following points.
            command = match command {
                'M' => 'L',
                'm' => 'l',
                repeated => repeated,
            };
        }
    }
    if index < tokens.len() {
        return Err(failure(SvgError::Malformed {
            attribute: "d",
            reason: "a number before any command",
        }));
    }
    let fill = builder.subpaths.iter().map(|s| s.points.clone()).collect();
    Ok(Outline {
        fill,
        stroke: builder.subpaths,
        points: Vec::new(),
    })
}

#[cfg(test)]
#[path = "svg_tests.rs"]
mod svg_tests;
