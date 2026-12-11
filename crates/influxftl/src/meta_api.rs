// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2024 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Bounded META text ingress, based on Warp 10 3.5.0 StandaloneIngressHandler.handleMeta,
//! Ingress.handleMeta, MetadataUtils and GTSHelper.parseLabels. Only exact stamped identities
//! reach storage. Datastore metadata upsert semantics apply; unlike the reference directory,
//! an unknown identity may be created. Backend batch failures need not be transactional.
//! Delta requests are refused until storage provides bounded, atomic merged-size validation.
//! Ingress budgets do not bound datastore history reads or backend snapshot serialization.

use indexmap::IndexMap;
use warpscript::Stack;
use warpscript::datastore::Datastore;
use warpscript::datastore_auth::{WriteOperation, WritePrincipal};
use warpscript::format::url_decode;
use warpscript::gts::Metadata;
use warpscript::selector::parse_labels_selectors;

use super::{Rejection, Request, Response};
use crate::HostConfig;

/// Bounds both wire and decompressed bodies, independently of retained metadata allocations.
pub(super) const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 256 * 1024;
const MAX_RECORDS: usize = 2048;
const MAX_EXPANDED_BYTES: usize = 8 * 1024 * 1024;
const METADATA_ALLOCATION: usize = 512;
const MAP_ENTRY_ALLOCATION: usize = 256;

/// Constructed only after token authentication and endpoint policy validation.
#[derive(Debug)]
pub(super) struct PreparedMeta {
    principal: WritePrincipal,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum MetaError {
    #[error("method not allowed")]
    Method,
    #[error("Missing or invalid token.")]
    MissingToken,
    #[error("META requires configured datastore token validation.")]
    Unconfigured,
    #[error("Missing or invalid token.")]
    Authorization(#[source] warpscript::Error),
    #[error("Unsupported metadata configuration.")]
    Configuration,
    #[error("Unsupported metadata header.")]
    UnsupportedHeader,
    #[error("Ambiguous metadata request headers.")]
    AmbiguousHeaders,
    #[error("Delta metadata updates are unsupported.")]
    DeltaUnsupported,
    #[error("Metadata body is not UTF-8.")]
    BodyEncoding(#[source] std::str::Utf8Error),
    #[error("Invalid metadata syntax.")]
    Syntax,
    #[error("Invalid metadata class encoding.")]
    ClassEncoding(#[source] warpscript::Error),
    #[error("Invalid metadata labels or attributes.")]
    Entries(#[source] warpscript::Error),
    #[error("Metadata labels and attributes must be literal.")]
    NonLiteral,
    #[error("Metadata class name is empty.")]
    Unnamed,
    #[error("Metadata class name is too large.")]
    ClassSize,
    #[error("Metadata labels are too large.")]
    LabelsSize,
    #[error("Metadata attributes are too large.")]
    AttributesSize,
    #[error("Metadata attribute hides a label.")]
    AttributeCollision,
    #[error("Empty-valued attributes are unsupported.")]
    EmptyAttribute,
    #[error("Metadata record budget exceeded.")]
    RecordBudget,
    #[error("Metadata line budget exceeded.")]
    LineBudget,
    #[error("Metadata expanded buffer budget exceeded.")]
    ExpandedBudget,
    #[error("Metadata update failed.")]
    Backend(#[source] warpscript::Error),
}

impl MetaError {
    pub(super) fn response(&self) -> Response {
        let (status, reason) = match self {
            Self::Method => (405, "Method Not Allowed"),
            Self::MissingToken | Self::Unconfigured | Self::Authorization(_) => (403, "Forbidden"),
            Self::RecordBudget | Self::LineBudget | Self::ExpandedBudget => {
                (413, "Payload Too Large")
            }
            Self::Backend(_) => (500, "Internal Server Error"),
            _ => (400, "Bad Request"),
        };
        // Only static messages cross HTTP; typed decoder, parser and backend causes stay private.
        let mut response = Response::text(status, reason, &self.to_string());
        if matches!(self, Self::Method) {
            response
                .headers
                .push(("Allow".to_owned(), "POST,OPTIONS".to_owned()));
        }
        cors(response)
    }
}

fn header<'a>(headers: &'a [(String, String)], wanted: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
        .map(|(_, value)| value.as_str())
}

/// Authenticate from headers before consuming or decoding input. Neither reference handler
/// consumes query parameters, including `token` and `attributes`; they are deliberately ignored.
pub(super) fn prepare(
    method: &str,
    headers: &[(String, String)],
    host: &HostConfig,
) -> Result<PreparedMeta, MetaError> {
    if method != "POST" {
        return Err(MetaError::Method);
    }
    let token = header(headers, "x-warp10-token").ok_or(MetaError::MissingToken)?;
    let mut stack = Stack::new();
    host.install(&mut stack);
    let resolver = stack
        .datastore_token_resolver()
        .ok_or(MetaError::Unconfigured)?;
    let principal = WritePrincipal::authorize(resolver.as_ref(), token, WriteOperation::Meta)
        .map_err(MetaError::Authorization)?;
    for property in [
        "ingress.plugin.class",
        "ingress.activity.meta",
        "ingress.activity.window",
        "directory.activity.window",
        "warp.class.maxsize",
        "warp.labels.maxsize",
        "warp.attributes.maxsize",
        "warp.relax.metadata.maxsize",
        "http.header.token",
        "http.header.attributes",
        "warp.meta.disabled",
        "accelerator",
        "accelerator.default.write",
        "accelerator.ephemeral",
        "datalog.manager",
        "fdb.use.tenant.prefix",
    ] {
        // Presence selects an unsupported policy, even with a false/empty value.
        if stack.config_property(property).is_some() {
            return Err(MetaError::Configuration);
        }
    }
    match stack.config_property("ingress.attributes.allowdelta") {
        // A shared configuration may permit delta elsewhere, but cannot enable it on this API.
        None | Some("false" | "true") => (),
        Some(_) => return Err(MetaError::Configuration),
    }
    for (name, value) in headers {
        if !super::valid_header_name(name) || !super::valid_header_content(value) {
            return Err(MetaError::AmbiguousHeaders);
        }
        if name
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-warp10-"))
            && !name.eq_ignore_ascii_case("x-warp10-token")
            && !name.eq_ignore_ascii_case("x-warp10-attributes")
        {
            return Err(MetaError::UnsupportedHeader);
        }
    }
    for singleton in [
        "content-length",
        "content-type",
        "content-encoding",
        "transfer-encoding",
    ] {
        let mut values = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(singleton));
        if let Some((_, value)) = values.next()
            && (values.next().is_some()
                || singleton == "transfer-encoding"
                || (singleton == "content-length"
                    && (value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()))))
        {
            return Err(MetaError::AmbiguousHeaders);
        }
    }
    if header(headers, "x-warp10-attributes") == Some("delta") {
        // A patch-only check cannot bound merged attributes, repeated snapshot expansion, or
        // concurrent read/modify/write operations. Refuse before reading input or storage.
        return Err(MetaError::DeltaUnsupported);
    }
    Ok(PreparedMeta { principal })
}

fn entries(text: &str) -> Result<IndexMap<String, String>, MetaError> {
    // The shared GTSHelper parser preserves duplicate-last-wins, URL decoding and a=b=c -> a=b.
    // Do not pass metadata through a WarpScript evaluator or interpret class names as selectors.
    parse_labels_selectors(text)
        .map_err(MetaError::Entries)?
        .into_iter()
        .map(|(name, value)| {
            let literal = value.strip_prefix('=').ok_or(MetaError::NonLiteral)?;
            Ok((name, literal.to_owned()))
        })
        .collect()
}

fn parse_metadata(line: &str) -> Result<Metadata, MetaError> {
    let trimmed = line.trim_matches(|character| character <= '\u{20}');
    let (class, rest) = trimmed.split_once('{').ok_or(MetaError::Syntax)?;
    let (labels, tail) = rest.split_once("}{").ok_or(MetaError::Syntax)?;
    let attributes = tail.strip_suffix('}').ok_or(MetaError::Syntax)?;
    if class.is_empty() || labels.contains('}') || attributes.contains('}') {
        return Err(MetaError::Syntax);
    }
    Ok(Metadata {
        name: Some(url_decode(class).map_err(MetaError::ClassEncoding)?),
        labels: entries(labels)?,
        attributes: entries(attributes)?,
        ..Metadata::default()
    })
}

fn validate_metadata(metadata: &Metadata) -> Result<(), MetaError> {
    let size = |values: &IndexMap<String, String>| {
        values
            .iter()
            .map(|(name, value)| name.encode_utf16().count() + value.encode_utf16().count())
            .sum::<usize>()
    };
    let class = metadata
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .ok_or(MetaError::Unnamed)?;
    if class.encode_utf16().count() > 1024 {
        return Err(MetaError::ClassSize);
    }
    let labels_limit = 2048 + 36 + 36 + ".producer".len() + ".owner".len() + ".app".len();
    if size(&metadata.labels) > labels_limit {
        return Err(MetaError::LabelsSize);
    }
    if size(&metadata.attributes) > 8192 {
        return Err(MetaError::AttributesSize);
    }
    if metadata.attributes.keys().any(|name| {
        matches!(name.as_str(), ".producer" | ".owner" | ".app")
            || metadata.labels.contains_key(name)
    }) {
        return Err(MetaError::AttributeCollision);
    }
    // Both production datastores remove empty values on full replacement. Refuse rather than
    // misrepresent a reference full-replacement empty string as an attribute deletion.
    if metadata.attributes.values().any(String::is_empty) {
        return Err(MetaError::EmptyAttribute);
    }
    Ok(())
}

fn update_metadata(
    request: &Request,
    prepared: &PreparedMeta,
    datastore: Option<&dyn Datastore>,
) -> Result<Response, MetaError> {
    let text = std::str::from_utf8(&request.body).map_err(MetaError::BodyEncoding)?;
    let mut metadata = Vec::new();
    let mut expanded_bytes = 0;
    // Validate the entire bounded batch so malformed suffixes cannot commit valid prefixes.
    // This is not a promise of backend transactional atomicity after the batch is submitted.
    for line in text.split(['\r', '\n']) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if metadata.len() == MAX_RECORDS {
            return Err(MetaError::RecordBudget);
        }
        if line.len() > MAX_LINE_BYTES {
            return Err(MetaError::LineBudget);
        }
        let mut record = parse_metadata(line)?;
        prepared.principal.stamp(&mut record);
        validate_metadata(&record)?;
        // Charge retained strings, map entries, vector spare capacity and per-record overhead,
        // including token-stamped labels on every record, not merely the encoded input size.
        let required = METADATA_ALLOCATION
            + record.name.as_ref().map_or(0, String::len)
            + record
                .labels
                .iter()
                .chain(&record.attributes)
                .map(|(name, value)| MAP_ENTRY_ALLOCATION + name.len() + value.len())
                .sum::<usize>();
        if required > MAX_EXPANDED_BYTES - expanded_bytes {
            return Err(MetaError::ExpandedBudget);
        }
        expanded_bytes += required;
        metadata.push(record);
    }
    if !metadata.is_empty() {
        let connected = datastore.ok_or_else(|| {
            MetaError::Backend(
                warpscript::error::datastore::DatastoreError::NotConnected {
                    function: "META".to_owned(),
                }
                .into(),
            )
        })?;
        // Every identity has been stamped by the authenticated principal. This exact-key write
        // needs no discovery and must never fall back to unscoped find/fetch or script execution.
        connected
            .update_metadata(&metadata, false)
            .map_err(MetaError::Backend)?;
    }
    Ok(cors(Response::text(200, "OK", "")))
}

fn cors(mut response: Response) -> Response {
    response
        .headers
        .push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
    response
}

pub(super) fn is_target(target: &str) -> bool {
    target == "/api/v0/meta"
}

/// Redact errors detected before a complete Request exists, including framing and gzip failures.
pub(super) fn rejection_response(rejection: &Rejection) -> Response {
    let (status, reason) = rejection.status();
    cors(Response::text(status, reason, "Invalid metadata request."))
}

pub(super) fn response(
    request: &Request,
    prepared: &PreparedMeta,
    datastore: Option<&dyn Datastore>,
) -> Response {
    update_metadata(request, prepared, datastore).unwrap_or_else(|source| source.response())
}
