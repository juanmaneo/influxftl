// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2024 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Bounded standalone DELETE. GET/POST/HEAD can ALL mutate, as in the source; only the
//! presence of `dryrun` prevents mutation. HEAD suppresses the entity, not the operation.
//! Numeric and ISO bounds use microseconds. No range requires `deleteall`, even for preview.
//! Limits cover complete unredacted metadata and encoded output, not directory lookup work or
//! allocation. Real deletion requires the backend's atomic bounded scoped operation; table-drop
//! backends remain refused. Results use lexical backend order, not Warp 10 class/labels IDs.

use indexmap::IndexMap;
use warpscript::Stack;
use warpscript::datastore::{BoundedDeleteError, Datastore, DeleteLimits, DeleteRequest, Selector};
use warpscript::datastore_auth::{AuthorizationError, WriteOperation, WritePrincipal};
use warpscript::format::url_encode;
use warpscript::functions::time::parse_timestamp;
use warpscript::gts::Metadata;
use warpscript::selector::{MetadataSelectorMatcher, parse_selector};

use super::{Rejection, Request, Response, decode_url_component};
use crate::HostConfig;

pub(super) const MAX_BODY: usize = 64 * 1024;
const LIMITS: DeleteLimits = DeleteLimits {
    max_series: 100,
    max_metadata_bytes: 8 * 1024 * 1024,
};

pub(super) struct PreparedDelete {
    principal: WritePrincipal,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum DeleteError {
    #[error("Method not allowed.")]
    Method,
    #[error("Missing or invalid token.")]
    MissingToken,
    #[error("DELETE requires configured datastore token validation.")]
    Unconfigured,
    #[error("Missing or invalid token.")]
    Authorization(#[source] warpscript::Error),
    #[error("Deletion is disabled.")]
    Disabled,
    #[error("Unsupported delete configuration.")]
    Configuration,
    #[error("Invalid or unsupported delete headers.")]
    Headers,
    #[error("Invalid URL encoding in delete parameters.")]
    Encoding(#[source] Rejection),
    #[error("Delete form body is not UTF-8.")]
    FormEncoding(#[source] std::str::Utf8Error),
    #[error("Invalid or unsupported delete parameters.")]
    Parameters,
    #[error("Invalid delete timestamp.")]
    Number(#[source] std::num::ParseIntError),
    #[error("Invalid delete timestamp.")]
    Timestamp(#[source] warpscript::Error),
    #[error("Invalid delete selector.")]
    Selector(#[source] warpscript::Error),
    #[error("DELETE requires a datastore.")]
    Unconnected,
    #[error("Delete failed.")]
    Backend(#[source] BoundedDeleteError),
}

impl DeleteError {
    pub(super) fn response(&self) -> Response {
        let (status, reason, message) = match self {
            Self::Method => (405, "Method Not Allowed", self.to_string()),
            Self::MissingToken | Self::Unconfigured | Self::Authorization(_) | Self::Disabled => {
                (403, "Forbidden", self.to_string())
            }
            Self::Backend(BoundedDeleteError::SeriesLimit | BoundedDeleteError::MetadataLimit) => (
                413,
                "Payload Too Large",
                "Delete resource limit exceeded.".to_owned(),
            ),
            Self::Backend(BoundedDeleteError::Datastore(
                warpscript::Error::DatastoreAuthorization(cause),
            )) if !matches!(cause, AuthorizationError::UnsupportedBackend(_)) => {
                (403, "Forbidden", "Missing or invalid token.".to_owned())
            }
            Self::Backend(_) | Self::Unconnected => {
                (500, "Internal Server Error", self.to_string())
            }
            _ => (400, "Bad Request", self.to_string()),
        };
        let mut response = cors(Response::text(status, reason, &message));
        if matches!(self, Self::Method) {
            response
                .headers
                .push(("Allow".into(), "GET,POST,HEAD,OPTIONS".into()));
        }
        response
    }
}

pub(super) fn is_target(path: &str) -> bool {
    path == "/api/v0/delete"
}

fn header<'a>(headers: &'a [(String, String)], wanted: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
        .map(|(_, value)| value.as_str())
}

/// Authenticate before reading a form or inspecting selectors. Query/form tokens never authorize.
pub(super) fn prepare(
    method: &str,
    headers: &[(String, String)],
    host: &HostConfig,
) -> Result<PreparedDelete, DeleteError> {
    if !matches!(method, "GET" | "POST" | "HEAD") {
        return Err(DeleteError::Method);
    }
    let token = header(headers, "x-warp10-token").ok_or(DeleteError::MissingToken)?;
    let mut stack = Stack::new();
    host.install(&mut stack);
    let resolver = stack
        .datastore_token_resolver()
        .ok_or(DeleteError::Unconfigured)?;
    let principal = WritePrincipal::authorize(resolver.as_ref(), token, WriteOperation::Delete)
        .map_err(DeleteError::Authorization)?;
    if stack.config_property("warp.delete.disabled").is_some() {
        // This is a non-null reason, NOT a boolean: even "false" disables Java deletion.
        return Err(DeleteError::Disabled);
    }
    for property in [
        "standalone.delete.disable",
        "ingress.delete.metaonly.support",
        "ingress.delete.activity.support",
        "ingress.plugin.class",
        "ingress.activity.update",
        "ingress.activity.meta",
        "ingress.activity.window",
        "directory.activity.window",
        "http.header.token",
        "http.header.token.DELETE",
        "accelerator",
        "accelerator.default.delete",
        "accelerator.ephemeral",
        "datalog.manager",
        "datalog.shards",
        "fdb.use.tenant.prefix",
        "warp.token.file",
    ] {
        // Presence selects unsupported policy, including empty/false values. Refusing a disabled
        // endpoint is safe without claiming to implement its runtime management or plugin hooks.
        if stack.config_property(property).is_some() {
            return Err(DeleteError::Configuration);
        }
    }
    for (property, supported) in [
        ("warp.timeunits", "us"),
        ("warp10.absent.label.support", "true"),
        ("warp10.expose.owner.producer", "false"),
    ] {
        if stack
            .config_property(property)
            .is_some_and(|value| value != supported)
        {
            return Err(DeleteError::Configuration);
        }
    }
    for (name, value) in headers {
        if !super::valid_header_name(name)
            || !super::valid_header_content(value)
            || (name
                .get(..9)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-warp10-"))
                && !name.eq_ignore_ascii_case("x-warp10-token"))
        {
            return Err(DeleteError::Headers);
        }
    }
    for singleton in [
        "x-warp10-token",
        "content-length",
        "content-type",
        "content-encoding",
        "transfer-encoding",
    ] {
        if headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(singleton))
            .count()
            > 1
        {
            return Err(DeleteError::Headers);
        }
    }
    if header(headers, "content-length")
        .is_some_and(|value| value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()))
        || header(headers, "transfer-encoding").is_some()
        || header(headers, "content-encoding")
            .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
        || header(headers, "content-type").is_some_and(|value| {
            method != "POST"
                || !value.split(';').next().is_some_and(|media| {
                    media
                        .trim()
                        .eq_ignore_ascii_case("application/x-www-form-urlencoded")
                })
        })
    {
        return Err(DeleteError::Headers);
    }
    Ok(PreparedDelete { principal })
}

fn form(encoded: &str, values: &mut IndexMap<String, String>) -> Result<(), DeleteError> {
    for pair in encoded.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = decode_url_component(name).map_err(DeleteError::Encoding)?;
        let value = decode_url_component(value).map_err(DeleteError::Encoding)?;
        // Servlet semantics: first repeated value, with query values before form values.
        values.entry(name).or_insert(value);
    }
    Ok(())
}

fn timestamp(value: &str) -> Result<i64, DeleteError> {
    if value.contains('T') {
        parse_timestamp(value).map_err(DeleteError::Timestamp)
    } else {
        // Not FETCH's permissive timestamp helper: no now, whitespace or absent/NULL spelling.
        value.parse().map_err(DeleteError::Number)
    }
}

fn parameters(request: &Request) -> Result<(DeleteRequest, bool), DeleteError> {
    let mut values = IndexMap::new();
    if let Some((_, query)) = request.path.split_once('?') {
        form(query, &mut values)?;
    }
    if !request.body.is_empty() {
        if request.method != "POST"
            || !header(&request.headers, "content-type").is_some_and(|value| {
                value.split(';').next().is_some_and(|media| {
                    media
                        .trim()
                        .eq_ignore_ascii_case("application/x-www-form-urlencoded")
                })
            })
        {
            return Err(DeleteError::Parameters);
        }
        form(
            std::str::from_utf8(&request.body).map_err(DeleteError::FormEncoding)?,
            &mut values,
        )?;
    }
    if values.keys().any(|name| {
        !matches!(
            name.as_str(),
            "selector" | "start" | "end" | "deleteall" | "dryrun" | "token"
        )
    }) {
        return Err(DeleteError::Parameters);
    }
    let selector = values
        .get("selector")
        .filter(|value| !value.is_empty())
        .ok_or(DeleteError::Parameters)?;
    let (class, labels) = parse_selector(selector)
        .ok_or(DeleteError::Parameters)?
        .map_err(DeleteError::Selector)?;
    let selector = Selector { class, labels };
    // Compile even when storage is empty. Never turn invalid regular expressions into success.
    MetadataSelectorMatcher::new(&selector.text()).map_err(DeleteError::Selector)?;
    let range = match (values.get("start"), values.get("end")) {
        (Some(start), Some(end)) => {
            let start = timestamp(start)?;
            let end = timestamp(end)?;
            if start > end {
                return Err(DeleteError::Parameters);
            }
            Some((start, end))
        }
        (None, None) if values.contains_key("deleteall") => None,
        _ => return Err(DeleteError::Parameters),
    };
    Ok((
        DeleteRequest {
            selectors: vec![selector],
            range,
        },
        values.contains_key("dryrun"),
    ))
}

fn labels(output: &mut String, entries: &IndexMap<String, String>) {
    output.push('{');
    for (index, (name, value)) in entries.iter().enumerate() {
        if index != 0 {
            output.push(',');
        }
        output.push_str(&url_encode(name));
        output.push('=');
        output.push_str(&url_encode(value));
    }
    output.push('}');
}

fn render(metadata: &[Metadata]) -> String {
    let mut output = String::new();
    for entry in metadata {
        output.push_str(&url_encode(entry.name.as_deref().unwrap_or_default()));
        labels(&mut output, &entry.labels);
        labels(&mut output, &entry.attributes);
        output.push_str("\r\n");
    }
    output
}

fn delete(
    request: &Request,
    prepared: &PreparedDelete,
    datastore: Option<&dyn Datastore>,
) -> Result<Response, DeleteError> {
    let (mut selection, dryrun) = parameters(request)?;
    let datastore = datastore.ok_or(DeleteError::Unconnected)?;
    let metadata = if dryrun {
        prepared
            .principal
            .preview_delete(datastore, &mut selection.selectors, LIMITS)
    } else {
        prepared
            .principal
            .delete_bounded(datastore, &mut selection, LIMITS)
    }
    .map_err(DeleteError::Backend)?;
    // Principal/backend checked the complete unredacted output bound before mutation. Rendering
    // only removes identities and cannot grow beyond that conservative bound.
    Ok(cors(Response::text(200, "OK", &render(&metadata))))
}

fn cors(mut response: Response) -> Response {
    response
        .headers
        .push(("Access-Control-Allow-Origin".into(), "*".into()));
    response
}

pub(super) fn response(
    request: &Request,
    prepared: &PreparedDelete,
    datastore: Option<&dyn Datastore>,
) -> Response {
    delete(request, prepared, datastore).unwrap_or_else(|source| source.response())
}

pub(super) fn rejection_response(rejection: &Rejection) -> Response {
    let (status, reason) = match rejection {
        Rejection::Chunked | Rejection::UnsupportedContentEncoding(_) => (400, "Bad Request"),
        _ => rejection.status(),
    };
    // Transport errors can contain header text; preserve bounds/framing status, not input.
    cors(Response::text(status, reason, "Invalid delete request."))
}
