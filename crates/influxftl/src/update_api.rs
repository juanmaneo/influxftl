// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2024 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Bounded text ingress from the Warp 10 3.5.0 standalone/ingress update handlers.

use warpscript::Stack;
use warpscript::datastore::Datastore;
use warpscript::datastore_auth::{WriteOperation, WritePrincipal};
use warpscript::encoder::{EncodedValue, GtsEncoder};
use warpscript::finite::{NotFinite, ensure_finite};
use warpscript::functions::runtime::current_time;
use warpscript::gts::{GeoTimeSerie, Metadata};
use warpscript::gtsparse::{LineError, parse_line_with_mode};
use warpscript::valueparse::ValueMode;

use super::{Request, Response, decode_url_component};
use crate::HostConfig;

const UPDATE_PATH: &str = "/api/v0/update";
const MAX_VALUE: usize = 65_536;
const MAX_POINTS: usize = 2048;
const MAX_EXPANDED_BYTES: usize = 8 * 1024 * 1024;

// Accounting includes conservative allowances for containers, spare vector capacity and map
// entries, not just payload length. The input body and transient parser allocations are separate.
const POINT_ALLOCATION: usize = 1024;
const METADATA_ALLOCATION: usize = 512;
const MAP_ENTRY_ALLOCATION: usize = 256;

#[derive(Default)]
struct BufferBudget {
    points: usize,
    expanded_bytes: usize,
}

impl BufferBudget {
    fn reserve(
        &mut self,
        metadata: &Metadata,
        scalar: &warpscript::Value,
        has_attributes: bool,
    ) -> Result<(), UpdateError> {
        if self.points == MAX_POINTS {
            return Err(UpdateError::PointBudget);
        }
        // Metadata and the scalar already passed their individual limits. Charge every retained
        // clone, including inherited attributes on continuations and explicit attribute snapshots.
        let metadata_bytes = metadata.name.as_ref().map_or(0, String::len)
            + metadata
                .labels
                .iter()
                .chain(&metadata.attributes)
                .map(|(name, text)| MAP_ENTRY_ALLOCATION + name.len() + text.len())
                .sum::<usize>();
        let value_bytes = match scalar {
            warpscript::Value::String(text) => text.len(),
            _ => 0,
        };
        let snapshot_bytes = if has_attributes {
            METADATA_ALLOCATION + metadata_bytes
        } else {
            0
        };
        let required = POINT_ALLOCATION + metadata_bytes + value_bytes + snapshot_bytes;
        if required > MAX_EXPANDED_BYTES - self.expanded_bytes {
            return Err(UpdateError::ExpandedBudget);
        }
        self.points += 1;
        self.expanded_bytes += required;
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
enum UpdateError {
    #[error("Missing or invalid token.")]
    MissingToken,
    #[error("UPDATE requires configured datastore token validation.")]
    Unconfigured,
    #[error("Missing or invalid token.")]
    Authorization(#[source] warpscript::Error),
    #[error("invalid update token path encoding")]
    PathEncoding(#[source] super::Rejection),
    #[error("method not allowed")]
    Method,
    #[error("unsupported update option: {0}")]
    Unsupported(&'static str),
    #[error("unsupported update configuration: {0}")]
    Configuration(&'static str),
    #[error("update body is not UTF-8")]
    BodyEncoding(#[source] std::str::Utf8Error),
    #[error("invalid numeric update timeshift")]
    Timeshift(#[source] std::num::ParseIntError),
    #[error("invalid update line")]
    Parse(#[source] warpscript::Error),
    #[error("invalid update location")]
    Location(#[source] std::num::ParseFloatError),
    #[error("non-finite update number")]
    NotFinite(#[from] NotFinite),
    #[error("update class name is empty")]
    Unnamed,
    #[error("update class name is too large")]
    ClassSize,
    #[error("update labels are too large")]
    LabelsSize,
    #[error("update attributes are too large")]
    AttributesSize,
    #[error("update attribute hides a label")]
    AttributeCollision,
    #[error("update value too large")]
    ValueSize,
    #[error("Update point budget exceeded.")]
    PointBudget,
    #[error("Update expanded buffer budget exceeded.")]
    ExpandedBudget,
    #[error("Update failed.")]
    Backend(#[source] warpscript::Error),
}

impl UpdateError {
    fn response(&self) -> Response {
        let (status, reason) = match self {
            Self::MissingToken | Self::Unconfigured | Self::Authorization(_) => (403, "Forbidden"),
            Self::Method => (405, "Method Not Allowed"),
            Self::PointBudget | Self::ExpandedBudget => (413, "Payload Too Large"),
            Self::Backend(_) => (500, "Internal Server Error"),
            _ => (400, "Bad Request"),
        };
        // Display deliberately contains no input values or source details. Causes stay typed.
        let mut response = Response::text(status, reason, &self.to_string());
        if matches!(self, Self::Method) {
            response
                .headers
                .push(("Allow".to_owned(), "POST,OPTIONS".to_owned()));
        }
        response
    }
}

fn parse_failure(failure: LineError) -> UpdateError {
    UpdateError::Parse(match failure {
        LineError::Parse(source) => source.into_error(),
        LineError::Other(source) => source,
    })
}

fn header<'a>(request: &'a Request, wanted: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
        .map(|(_, value)| value.as_str())
}

fn validate_options(request: &Request, stack: &Stack) -> Result<(i64, bool), UpdateError> {
    // Neither reference update handler consumes query parameters, including `token` and `now`.
    if request
        .path
        .split_once('?')
        .is_some_and(|(_, query)| !query.is_empty())
    {
        return Err(UpdateError::Unsupported("query parameters"));
    }
    for (name, _) in &request.headers {
        if name
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-warp10-"))
            && !name.eq_ignore_ascii_case("x-warp10-token")
            && !name.eq_ignore_ascii_case("x-warp10-timeshift")
        {
            return Err(UpdateError::Unsupported("X-Warp10 header"));
        }
    }
    // These properties select policies/storage side effects we cannot implement. Refuse their
    // presence, including false/empty values, rather than implying they were applied.
    for property in [
        "ingress.maxpast.default",
        "ingress.maxpast.override",
        "ingress.maxfuture.default",
        "ingress.maxfuture.override",
        "ingress.outofrange.ignore",
        "ingress.attributes.allowdelta",
        "ingress.plugin.class",
        "ingress.value.maxsize",
        "standalone.value.maxsize",
        "ingress.activity.update",
        "ingress.activity.meta",
        "ingress.activity.window",
        "warp.class.maxsize",
        "warp.labels.maxsize",
        "warp.attributes.maxsize",
        "warp.relax.value.maxsize",
        "http.header.token",
        "http.header.token.UPDATE",
        "http.header.attributes",
        "http.header.now",
        "warp.update.disabled",
        "warp.relax.metadata.maxsize",
        "accelerator",
        "accelerator.default.write",
        "accelerator.ephemeral",
        "datalog.manager",
        "fdb.use.tenant.prefix",
    ] {
        if stack.config_property(property).is_some() {
            return Err(UpdateError::Configuration(property));
        }
    }
    let parse_attributes = match stack.config_property("ingress.parse.attributes") {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(UpdateError::Configuration("ingress.parse.attributes")),
    };
    let timeshift = match header(request, "x-warp10-timeshift") {
        None => 0,
        Some(value) if value.starts_with('P') => {
            return Err(UpdateError::Unsupported("duration timeshift"));
        }
        Some(value) => value.parse().map_err(UpdateError::Timeshift)?,
    };
    Ok((timeshift, parse_attributes))
}

fn validate_metadata(metadata: &Metadata) -> Result<(), UpdateError> {
    let size = |entries: &indexmap::IndexMap<String, String>| {
        entries
            .iter()
            .map(|(name, value)| name.encode_utf16().count() + value.encode_utf16().count())
            .sum::<usize>()
    };
    let labels_limit = 2048 + 36 + 36 + ".producer".len() + ".owner".len() + ".app".len();
    let name = metadata
        .name
        .as_deref()
        .filter(|text| !text.is_empty())
        .ok_or(UpdateError::Unnamed)?;
    if name.encode_utf16().count() > 1024 {
        return Err(UpdateError::ClassSize);
    }
    if size(&metadata.labels) > labels_limit {
        return Err(UpdateError::LabelsSize);
    }
    if size(&metadata.attributes) > 8192 {
        return Err(UpdateError::AttributesSize);
    }
    if metadata
        .attributes
        .keys()
        .any(|key| metadata.labels.contains_key(key))
    {
        return Err(UpdateError::AttributeCollision);
    }
    Ok(())
}

fn validate_location(line: &str) -> Result<(), UpdateError> {
    // The parser converts coordinates to an integer HHCode. Check before that conversion can
    // erase non-finite coordinates. Empty locations and integer HHCodes remain parser-owned.
    if let Some(location) = line.split('/').nth(1)
        && let Some((latitude, longitude)) = location.split_once(':')
    {
        for coordinate in [latitude, longitude] {
            let number = coordinate.parse::<f64>().map_err(UpdateError::Location)?;
            ensure_finite(number)?;
        }
    }
    Ok(())
}

fn validate_value(value: &EncodedValue) -> Result<warpscript::Value, UpdateError> {
    let scalar = value.to_value();
    // Decimal and IEEE inputs both become datastore DOUBLE values. Validate that conversion
    // once, at the shared scalar boundary, including decimal-to-double overflow.
    if let warpscript::Value::Double(number) = &scalar {
        ensure_finite(*number)?;
    }
    match value {
        EncodedValue::String(text) if text.len() > MAX_VALUE => {
            return Err(UpdateError::ValueSize);
        }
        EncodedValue::Bytes(_) | EncodedValue::Null => {
            return Err(UpdateError::Unsupported("binary or delete-marker values"));
        }
        _ => (),
    }
    Ok(scalar)
}

fn update(
    request: &Request,
    datastore: Option<&dyn Datastore>,
    host: &HostConfig,
) -> Result<Response, UpdateError> {
    if request.method != "POST" {
        return Err(UpdateError::Method);
    }
    let target = super::path_without_query(&request.path);
    let path_token = target
        .strip_prefix("/api/v0/update/")
        .map(decode_url_component)
        .transpose()
        .map_err(UpdateError::PathEncoding)?;
    let token = path_token
        .as_deref()
        .or_else(|| header(request, "x-warp10-token"))
        .ok_or(UpdateError::MissingToken)?;
    let mut stack = Stack::new();
    host.install(&mut stack);
    let resolver = stack
        .datastore_token_resolver()
        .ok_or(UpdateError::Unconfigured)?;
    let principal = WritePrincipal::authorize(resolver.as_ref(), token, WriteOperation::Update)
        .map_err(UpdateError::Authorization)?;
    let (timeshift, parse_attributes) = validate_options(request, &stack)?;
    let text = std::str::from_utf8(&request.body).map_err(UpdateError::BodyEncoding)?;
    let now = current_time();
    let mut previous: Option<GtsEncoder> = None;
    let mut series = Vec::new();
    let mut attributes = Vec::new();
    let mut budget = BufferBudget::default();
    // Buffered validation is intentional: malformed later lines must not commit a valid prefix.
    for raw_line in text.split(['\r', '\n']) {
        let line = raw_line.trim_matches(|character| character <= '\u{20}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        validate_location(line)?;
        let parsed = parse_line_with_mode(previous.as_ref(), line, now, ValueMode::Scalar)
            .map_err(parse_failure)?;
        let scalar = validate_value(&parsed.point.3)?;
        let mut encoder = previous.take().unwrap_or_else(|| GtsEncoder::new(0));
        if let Some((name, labels)) = parsed.metadata {
            let mut identity = Metadata {
                name: Some(name),
                labels,
                ..Metadata::default()
            };
            principal.stamp(&mut identity);
            if identity.name != encoder.metadata.name || identity.labels != encoder.metadata.labels
            {
                encoder.metadata = identity;
            }
        }
        let has_attributes = parsed.attributes.is_some();
        if let Some(values) = parsed.attributes {
            if !parse_attributes {
                return Err(UpdateError::Unsupported(
                    "attributes require ingress.parse.attributes=true",
                ));
            }
            // Both current datastores remove empty values even for full replacement. Do not
            // silently turn an explicit empty attribute into an absent attribute.
            if values.values().any(String::is_empty) {
                return Err(UpdateError::Unsupported("empty-valued attributes"));
            }
            encoder.metadata.attributes = values;
        }
        validate_metadata(&encoder.metadata)?;
        budget.reserve(&encoder.metadata, &scalar, has_attributes)?;
        if has_attributes {
            attributes.push(encoder.metadata.clone());
        }
        let (tick, location, elevation, _) = parsed.point;
        // A GTS is homogeneous. One point per series preserves every cross-type replacement in
        // input order without grouping types or coercing values through the script evaluator.
        let mut point = GeoTimeSerie::new();
        point.metadata = encoder.metadata.clone();
        point.set_value(
            tick.wrapping_add(timeshift),
            location,
            elevation,
            &scalar,
            false,
        );
        series.push(point);
        previous = Some(encoder);
    }
    if !series.is_empty() {
        let connected = datastore.ok_or_else(|| {
            UpdateError::Backend(
                warpscript::error::datastore::DatastoreError::NotConnected {
                    function: "UPDATE".to_owned(),
                }
                .into(),
            )
        })?;
        connected.update(&series).map_err(UpdateError::Backend)?;
        if !attributes.is_empty() {
            connected
                .update_metadata(&attributes, false)
                .map_err(UpdateError::Backend)?;
        }
    }
    Ok(Response::text(200, "OK", ""))
}

/// Keep early framing/decoding errors private too, before a Request can be constructed.
pub(super) fn rejection_response(rejection: &super::Rejection) -> Response {
    let (status, reason) = rejection.status();
    let mut response = Response::text(status, reason, "Invalid update request.");
    response
        .headers
        .push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
    response
}

pub(super) fn is_target(target: &str) -> bool {
    target == UPDATE_PATH || target.starts_with("/api/v0/update/")
}

pub(super) fn response(
    request: &Request,
    datastore: Option<&dyn Datastore>,
    host: &HostConfig,
) -> Response {
    let mut response = update(request, datastore, host).unwrap_or_else(|source| source.response());
    response
        .headers
        .push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
    response
}
