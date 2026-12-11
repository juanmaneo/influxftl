// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2024 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Metadata HTTP API, following the 3.5.0 EgressFindHandler contract where supported.

use std::cell::RefCell;
use std::rc::Rc;

use indexmap::IndexMap;
use warpscript::datastore::{Datastore, Selector};
use warpscript::datastore_auth::{AuthorizationError, ReadOperation, ReadPrincipal};
use warpscript::encoder::GtsEncoder;
use warpscript::error::datastore::DatastoreError;
use warpscript::format::url_encode;
use warpscript::gts::Metadata;
use warpscript::selector::parse_selector;
use warpscript::{Stack, Value, snapshot};

use super::{Rejection, Request, Response, decode_url_component};
use crate::HostConfig;

#[derive(Debug, thiserror::Error)]
enum FindError {
    #[error("Missing token.")]
    MissingToken,
    #[error("FIND requires configured datastore token validation.")]
    Unconfigured,
    #[error("invalid URL encoding in find parameters")]
    Encoding(#[source] Rejection),
    #[error("find form body is not UTF-8")]
    FormEncoding(#[source] std::str::Utf8Error),
    #[error("missing or invalid find parameter: {0}")]
    Parameter(&'static str),
    #[error("invalid integer find parameter: {name}")]
    Number {
        name: &'static str,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("unsupported find option: {0}")]
    Unsupported(&'static str),
    #[error("invalid find selector")]
    Selector(#[source] warpscript::Error),
    #[error("find failed")]
    Find(#[source] warpscript::Error),

    #[error("could not encode find response")]
    Snapshot(#[source] warpscript::Error),
}

impl FindError {
    fn response(&self) -> Response {
        let (status, reason, message) = match self {
            Self::MissingToken | Self::Unconfigured => (403, "Forbidden", self.to_string()),
            Self::Find(warpscript::Error::DatastoreAuthorization(source))
                if !matches!(source, AuthorizationError::UnsupportedBackend(_)) =>
            {
                // No token text, policy names, regex details or backend context crosses HTTP.
                (403, "Forbidden", "Missing or invalid token.".to_owned())
            }
            Self::Find(_) | Self::Snapshot(_) => (500, "Internal Server Error", self.to_string()),
            _ => (400, "Bad Request", self.to_string()),
        };
        Response::text(status, reason, &message)
    }
}

#[derive(Clone, Copy, Debug)]
enum Format {
    Text,
    Json,
    WarpScript,
    ClearWarpScript,
}

struct FindParameters<'a> {
    token: &'a str,
    selectors: Option<&'a str>,
    skip: i64,
    count: i64,
    format: Format,
    show_attributes: bool,
    sort_metadata: bool,
}

fn form_parameters(
    encoded: &str,
    parameters: &mut IndexMap<String, String>,
) -> Result<(), FindError> {
    for pair in encoded.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded_name = decode_url_component(name).map_err(FindError::Encoding)?;
        let decoded_value = decode_url_component(value).map_err(FindError::Encoding)?;
        // Servlet getParameter uses the first value, with query values before form values.
        parameters.entry(decoded_name).or_insert(decoded_value);
    }
    Ok(())
}

fn parameters(request: &Request) -> Result<IndexMap<String, String>, FindError> {
    let mut result = IndexMap::new();
    if let Some((_, query)) = request.path.split_once('?') {
        form_parameters(query, &mut result)?;
    }
    let form_body = request.method == "POST"
        && request.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("content-type")
                && value.split(';').next().is_some_and(|media_type| {
                    media_type
                        .trim()
                        .eq_ignore_ascii_case("application/x-www-form-urlencoded")
                })
        });
    if form_body {
        let encoded_body = std::str::from_utf8(&request.body).map_err(FindError::FormEncoding)?;
        form_parameters(encoded_body, &mut result)?;
    }
    Ok(result)
}

fn number(
    parameters: &IndexMap<String, String>,
    name: &'static str,
    default: i64,
) -> Result<i64, FindError> {
    parameters.get(name).map_or(Ok(default), |value| {
        value
            .parse()
            .map_err(|source| FindError::Number { name, source })
    })
}

impl<'a> FindParameters<'a> {
    fn parse(
        request: &'a Request,
        parameters: &'a IndexMap<String, String>,
    ) -> Result<Self, FindError> {
        let token = parameters
            .get("token")
            .map(String::as_str)
            .or_else(|| {
                request
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("x-warp10-token"))
                    .map(|(_, value)| value.as_str())
            })
            .ok_or(FindError::MissingToken)?;
        for name in parameters.keys() {
            match name.as_str() {
                "token" | "selector" | "gskip" | "gcount" | "limit" | "format" | "showattr"
                | "sortmeta" => (),
                "showerrors" => return Err(FindError::Unsupported("showerrors")),
                "activeafter" => return Err(FindError::Unsupported("activeafter")),
                "quietafter" => return Err(FindError::Unsupported("quietafter")),
                // Neither backend computes Warp 10 class/labels IDs. Never invent UUIDs.
                "showuuid" => return Err(FindError::Unsupported("showuuid")),
                _ if name.starts_with("find.attr.") => {
                    return Err(FindError::Unsupported("find.attr.*"));
                }
                _ => return Err(FindError::Unsupported("unknown parameter")),
            }
        }
        if request.headers.iter().any(|(name, _)| {
            name.get(..19)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-warp10-find-attr-"))
        }) {
            return Err(FindError::Unsupported("X-Warp10-Find-Attr-*"));
        }
        let selectors = parameters.get("selector").map(String::as_str);
        let format = match parameters.get("format").map(String::as_str) {
            None | Some("text") => Format::Text,
            Some("json") => Format::Json,
            Some("warpscript") => Format::WarpScript,
            Some("clearwarpscript") => Format::ClearWarpScript,
            Some(_) => return Err(FindError::Unsupported("format")),
        };
        let limit = number(parameters, "limit", i64::MAX)?;
        Ok(Self {
            token,
            selectors,
            skip: number(parameters, "gskip", 0)?.max(0),
            count: number(parameters, "gcount", limit)?,
            format,
            show_attributes: parameters.contains_key("showattr"),
            sort_metadata: parameters.contains_key("sortmeta"),
        })
    }
}

fn find_selector(
    principal: &ReadPrincipal,
    datastore: Option<&dyn Datastore>,
    selector: &str,
) -> Result<Vec<Metadata>, FindError> {
    let (class, labels) = parse_selector(selector)
        .ok_or(FindError::Parameter("selector"))?
        .map_err(FindError::Selector)?;
    let connected = datastore.ok_or_else(|| {
        FindError::Find(
            DatastoreError::NotConnected {
                function: "FIND".to_owned(),
            }
            .into(),
        )
    })?;
    principal
        .find(connected, &mut [Selector { class, labels }])
        .map_err(FindError::Find)
}

fn labels_text(output: &mut String, entries: &IndexMap<String, String>, sort: bool) {
    let mut ordered: Vec<_> = entries.iter().collect();
    if sort {
        ordered.sort_by(|left, right| left.0.encode_utf16().cmp(right.0.encode_utf16()));
    }
    output.push('{');
    for (index, (name, value)) in ordered.into_iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        output.push_str(&url_encode(name));
        output.push('=');
        output.push_str(&url_encode(value));
    }
    output.push('}');
}

fn json_entries(entries: IndexMap<String, String>) -> serde_json::Value {
    serde_json::Value::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key, serde_json::Value::String(value)))
            .collect(),
    )
}

fn render(
    output: &mut String,
    mut metadata: Metadata,
    principal: &ReadPrincipal,
    parameters: &FindParameters<'_>,
    first: bool,
) -> Result<(), FindError> {
    let has_label_block = !metadata.labels.is_empty();
    principal.redact_metadata(&mut metadata);
    let name = metadata.name.as_deref().unwrap_or("");
    match parameters.format {
        Format::Text => {
            output.push_str(&url_encode(name));
            if has_label_block {
                labels_text(output, &metadata.labels, parameters.sort_metadata);
            }
            if parameters.show_attributes {
                labels_text(output, &metadata.attributes, parameters.sort_metadata);
            }
        }
        Format::Json => {
            if !first {
                output.push_str(",\n");
            }
            let object = serde_json::json!({
                "c": name,
                "l": json_entries(metadata.labels),
                "a": json_entries(metadata.attributes),
                "la": metadata.last_activity,
            });
            output.push_str(&object.to_string());
        }
        Format::WarpScript => {
            let mut encoder = GtsEncoder::new(0);
            encoder.metadata = metadata;
            snapshot::add_element(
                output,
                &Value::Encoder(Rc::new(RefCell::new(encoder))),
                false,
            )
            .map_err(FindError::Snapshot)?;
        }
        Format::ClearWarpScript => {
            let mut selector = String::new();
            if name.starts_with(['=', '~']) {
                selector.push('=');
            }
            selector.push_str(&url_encode(name));
            labels_text(&mut selector, &metadata.labels, true);
            labels_text(&mut selector, &metadata.attributes, false);
            output.push('\'');
            output.push_str(&url_encode(&selector));
            output.push_str("' '0// ' SWAP + ' T' + PARSE 0 GET");
        }
    }
    output.push('\n');
    Ok(())
}

fn find(
    request: &Request,
    datastore: Option<&dyn Datastore>,
    host: &HostConfig,
) -> Result<Response, FindError> {
    let values = parameters(request)?;
    let mut options = FindParameters::parse(request, &values)?;
    let mut stack = Stack::new();
    host.install(&mut stack);
    let resolver = stack
        .datastore_token_resolver()
        .ok_or(FindError::Unconfigured)?;
    // Authorization must precede selector inspection, including requests with no results.
    let principal = ReadPrincipal::authorize(resolver.as_ref(), options.token, ReadOperation::Find)
        .map_err(FindError::Find)?;
    let selectors = options.selectors.ok_or(FindError::Parameter("selector"))?;
    if options.count > 0 && selectors.trim().is_empty() {
        return Err(FindError::Parameter("selector"));
    }
    let mut output = String::new();
    if matches!(options.format, Format::Json) {
        output.push_str("[\n");
    }
    let mut first = true;
    for selector in selectors.split_ascii_whitespace() {
        if options.count <= 0 {
            break;
        }
        let found = find_selector(&principal, datastore, selector)?;
        for metadata in found {
            if options.count <= 0 {
                break;
            }
            if options.skip > 0 {
                options.skip -= 1;
                continue;
            }
            render(&mut output, metadata, &principal, &options, first)?;
            first = false;
            options.count -= 1;
        }
        if options.count <= 0 {
            break;
        }
    }
    if matches!(options.format, Format::Json) {
        output.push_str("\n]\n");
    }
    let mut response = Response::text(200, "OK", &output);
    if matches!(options.format, Format::Json) {
        response.headers = vec![(
            "Content-Type".to_owned(),
            "application/json;charset=utf-8".to_owned(),
        )];
    }
    Ok(response)
}

/// Serve an authenticated metadata request, redacting typed failures at the HTTP boundary.
pub(super) fn response(
    request: &Request,
    datastore: Option<&dyn Datastore>,
    host: &HostConfig,
) -> Response {
    let mut response = find(request, datastore, host).unwrap_or_else(|source| source.response());
    response
        .headers
        .push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
    response
}
