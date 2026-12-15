// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! The HTTP execution endpoint: `POST /api/v0/exec` runs the script of the body and answers the
//! stack it leaves as JSON (top first), like the endpoint of Warp 10 does; a script that fails
//! gets a `500` with the line and the message in `X-Warp10-Error-Line` and
//! `X-Warp10-Error-Message`. `/api/v0/find` returns metadata using configured Quasar read
//! authorization (never the exec bearer). `POST /api/v0/update` ingests GTS text with configured
//! Quasar write authorization. `GET /health` answers `200`.
//!
//! This is a deliberately small server (one request per connection, `Content-Length` bodies).
//! `INFLUXFTL_HTTP_BEARER_TOKEN` optionally authenticates execution requests; this endpoint
//! credential is separate from WarpScript capabilities and InfluxDB credentials. `gzip` request
//! bodies are decoded, with the same maximum size as an uncompressed script.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use flate2::read::MultiGzDecoder;
use indexmap::IndexMap;
use subtle::ConstantTimeEq;
use warpscript::Value;
use warpscript::datastore::Datastore;

use crate::HostConfig;
use crate::exec::{self, ExecutionOptions, ExportBehavior, PathParameter, ScriptError};
use crate::host::valid_bearer_token;

#[path = "data_api.rs"]
mod data_api;
#[path = "delete_api.rs"]
mod delete_api;
#[path = "fetch_api.rs"]
mod fetch_api;
#[path = "meta_api.rs"]
mod meta_api;
#[path = "update_api.rs"]
mod update_api;

/// The largest head (request line and headers) of a request.
const MAX_HEAD: usize = 64 * 1024;
/// The largest script.
const MAX_BODY: usize = 64 * 1024 * 1024;
/// The execution endpoint and the prefix before path parameters.
const EXEC_PATH: &str = "/api/v0/exec";
/// Read and write inactivity limit of an accepted connection: it bounds a stalled client, not the
/// length of an active transfer.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(30);

/// A connection: something to read a request from and to write the answer to.
pub trait Duplex: Read + Write {}

impl<T: Read + Write> Duplex for T {}

/// A request that cannot be served, with the status that tells so.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    /// A request line or a header that is not HTTP.
    #[error("malformed request")]
    Malformed,
    /// A head larger than [`MAX_HEAD`].
    #[error("request head too large")]
    HeadTooLarge,
    /// A body larger than [`MAX_BODY`].
    #[error("request body too large")]
    BodyTooLarge,
    /// A `Content-Length` that is not a number.
    #[error("invalid Content-Length '{0}'")]
    BadContentLength(String),
    /// A body in chunks, which is not supported.
    #[error("chunked requests are not supported: send a Content-Length")]
    Chunked,
    /// A request uses a content encoding other than gzip or identity.
    #[error("unsupported Content-Encoding '{0}'")]
    UnsupportedContentEncoding(String),
    /// A gzip request body is malformed or corrupt.
    #[error("invalid gzip request body")]
    InvalidGzipBody,
    /// The request has no single valid configured bearer credential.
    #[error("authentication required")]
    Unauthorized,
    /// A path that is not served.
    #[error("not found")]
    NotFound,
    /// A method the path does not serve.
    #[error("method not allowed")]
    MethodNotAllowed,
    /// A path parameter is not a `symbol=script` definition.
    #[error("each path parameter must be symbol=script")]
    MalformedPathParameter,
    /// A path parameter contains invalid percent encoding or is not UTF-8 after decoding.
    #[error("invalid URL encoding in path parameter")]
    InvalidPathParameterEncoding,
    /// A script that is not UTF-8.
    #[error("the script is not UTF-8")]
    NotUtf8,
}

impl Rejection {
    /// The status code and the reason of the answer.
    fn status(&self) -> (u16, &'static str) {
        match self {
            Rejection::Malformed
            | Rejection::BadContentLength(_)
            | Rejection::InvalidGzipBody
            | Rejection::MalformedPathParameter
            | Rejection::InvalidPathParameterEncoding
            | Rejection::NotUtf8 => (400, "Bad Request"),
            Rejection::HeadTooLarge => (431, "Request Header Fields Too Large"),
            Rejection::BodyTooLarge => (413, "Payload Too Large"),
            Rejection::Chunked => (411, "Length Required"),
            Rejection::UnsupportedContentEncoding(_) => (415, "Unsupported Media Type"),
            Rejection::Unauthorized => (401, "Unauthorized"),
            Rejection::NotFound => (404, "Not Found"),
            Rejection::MethodNotAllowed => (405, "Method Not Allowed"),
        }
    }
}

/// The validated request line, retaining the shared request-head size budget.
struct RequestLine {
    method: String,
    path: String,
    budget: usize,
}

/// The line and headers of a request, before its body is read.
struct RequestHead {
    method: String,
    path: String,
    content_length: usize,
    content_type: Option<String>,
    content_encoding: Option<String>,
    headers: Vec<(String, String)>,
    capabilities: Option<String>,
    expose_headers: Option<String>,
}

/// A request read.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
    capabilities: Option<String>,
    expose_headers: Option<String>,
}

/// The failure of reading a request: the connection, or the request.
#[derive(Debug, thiserror::Error)]
enum ReadFailure {
    #[error("reading the request: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Rejected(#[from] Rejection),
    #[error("invalid gzip request body")]
    Gzip(#[source] io::Error),
}

/// Read one line of the head, which has `budget` bytes left.
fn read_line(reader: &mut dyn BufRead, budget: &mut usize) -> Result<String, ReadFailure> {
    let mut line = String::new();
    let read = reader.take(*budget as u64 + 1).read_line(&mut line)?;
    if read > *budget {
        return Err(Rejection::HeadTooLarge.into());
    }
    if !line.ends_with('\n') {
        // The connection ended in the middle of the head.
        return Err(Rejection::Malformed.into());
    }
    *budget -= read;
    Ok(line.trim_end().to_owned())
}

/// Read the target before headers or body decoding can reject a recognized HEAD request.
fn read_request_line(reader: &mut dyn BufRead) -> Result<RequestLine, ReadFailure> {
    let mut budget = MAX_HEAD;
    let line = read_line(reader, &mut budget)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(path), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Rejection::Malformed.into());
    };
    if !version.starts_with("HTTP/") {
        return Err(Rejection::Malformed.into());
    }
    Ok(RequestLine {
        method: method.to_owned(),
        path: path.to_owned(),
        budget,
    })
}

/// Read the headers without consuming the request body.
fn read_request_head(
    reader: &mut dyn BufRead,
    line: RequestLine,
) -> Result<RequestHead, ReadFailure> {
    let mut budget = line.budget;
    let mut content_length = 0;
    let mut content_type = None;
    let mut content_encoding = None;
    let mut capabilities = None;
    let mut expose_headers = None;
    let mut headers = Vec::new();
    loop {
        let header = read_line(reader, &mut budget)?;
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            return Err(Rejection::Malformed.into());
        };
        let value = value.trim();
        headers.push((name.to_owned(), value.to_owned()));
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value
                .parse::<usize>()
                .map_err(|_| Rejection::BadContentLength(value.to_owned()))?;
        } else if name.eq_ignore_ascii_case("content-type") {
            content_type = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("content-encoding") {
            content_encoding = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("x-warp10-capabilities") && capabilities.is_none() {
            capabilities = Some(value.to_owned());
        } else if (name.eq_ignore_ascii_case("x-warp10-exposeheaders")
            || name.eq_ignore_ascii_case("x-warp10-expose-headers"))
            && expose_headers.is_none()
        {
            expose_headers = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.eq_ignore_ascii_case("chunked")
        {
            return Err(Rejection::Chunked.into());
        }
    }
    if content_length > MAX_BODY {
        return Err(Rejection::BodyTooLarge.into());
    }
    Ok(RequestHead {
        method: line.method,
        path: line.path,
        content_length,
        content_type,
        content_encoding,
        headers,
        capabilities,
        expose_headers,
    })
}

/// Read and decode the body after the request head has been accepted.
fn read_request_body(reader: &mut dyn BufRead, head: RequestHead) -> Result<Request, ReadFailure> {
    let body_limit = if meta_api::is_target(path_without_query(&head.path)) {
        meta_api::MAX_BODY
    } else if delete_api::is_target(path_without_query(&head.path)) {
        delete_api::MAX_BODY
    } else {
        MAX_BODY
    };
    if head.content_length > body_limit {
        return Err(Rejection::BodyTooLarge.into());
    }
    let mut request_body = vec![0; head.content_length];
    reader.read_exact(&mut request_body)?;
    let gzip_content_type = head
        .content_type
        .as_deref()
        .is_some_and(|value| value.eq_ignore_ascii_case("application/gzip"));
    let gzip_content_encoding = match head.content_encoding.as_deref() {
        Some(encoding) if encoding.eq_ignore_ascii_case("gzip") => true,
        Some(encoding) if !encoding.eq_ignore_ascii_case("identity") => {
            return Err(Rejection::UnsupportedContentEncoding(encoding.to_owned()).into());
        }
        _ => false,
    };
    let body = if gzip_content_type || gzip_content_encoding {
        let mut decoded = Vec::new();
        MultiGzDecoder::new(request_body.as_slice())
            .take(body_limit as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(ReadFailure::Gzip)?;
        if decoded.len() > body_limit {
            return Err(Rejection::BodyTooLarge.into());
        }
        decoded
    } else {
        request_body
    };
    Ok(Request {
        method: head.method,
        path: head.path,
        body,
        headers: head.headers,
        capabilities: head.capabilities,
        expose_headers: head.expose_headers,
    })
}

enum IncomingRequest {
    Options,
    Routed(Request),
    Meta(Request, meta_api::PreparedMeta),
    Delete(Request, delete_api::PreparedDelete),
    Answered(Response),
}

/// Authenticate execution requests from their head before reading or decoding the body.
fn read_request(
    reader: &mut dyn BufRead,
    host_config: &HostConfig,
    line: RequestLine,
) -> Result<IncomingRequest, ReadFailure> {
    let head = read_request_head(reader, line)?;
    if head.method == "OPTIONS" {
        // The body is not consumed and the connection is closed, so reject ambiguous framing.
        let mut has_length = false;
        for (name, value) in &head.headers {
            if !valid_header_name(name) || !valid_header_content(value) {
                return Err(Rejection::Malformed.into());
            }
            if name.eq_ignore_ascii_case("transfer-encoding") {
                return Err(Rejection::Chunked.into());
            }
            if name.eq_ignore_ascii_case("content-length") {
                if has_length
                    || value.is_empty()
                    || !value.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return Err(Rejection::Malformed.into());
                }
                has_length = true;
            }
        }
        return Ok(IncomingRequest::Options);
    }
    let target_path = path_without_query(&head.path);
    if delete_api::is_target(target_path) {
        return match delete_api::prepare(&head.method, &head.headers, host_config) {
            Ok(prepared) => read_request_body(reader, head)
                .map(|request| IncomingRequest::Delete(request, prepared)),
            Err(source) => Ok(IncomingRequest::Answered(source.response())),
        };
    }
    if meta_api::is_target(target_path) {
        return match meta_api::prepare(&head.method, &head.headers, host_config) {
            Ok(prepared) => read_request_body(reader, head)
                .map(|request| IncomingRequest::Meta(request, prepared)),
            Err(source) => Ok(IncomingRequest::Answered(source.response())),
        };
    }
    if let Some(expected_token) = host_config.http_bearer_token()
        && is_exec_target(target_path)
        && !has_valid_bearer_credential(&head.headers, expected_token)
    {
        return Err(Rejection::Unauthorized.into());
    }
    read_request_body(reader, head).map(IncomingRequest::Routed)
}

/// An answer: the status, the headers and the body.
struct Response {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn text(status: u16, reason: &'static str, body: &str) -> Response {
        Response {
            status,
            reason,
            headers: vec![(
                "Content-Type".to_owned(),
                "text/plain;charset=utf-8".to_owned(),
            )],
            body: body.as_bytes().to_vec(),
        }
    }

    fn write_head_to(&self, out: &mut dyn Write) -> io::Result<()> {
        write!(out, "HTTP/1.1 {} {}\r\n", self.status, self.reason)?;
        for (name, value) in &self.headers {
            write!(out, "{name}: {value}\r\n")?;
        }
        write!(
            out,
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            self.body.len()
        )
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        self.write_head_to(out)?;
        out.write_all(&self.body)?;
        out.flush()
    }
}

/// The answer to a header value: a line.
fn header_value(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

/// Whether a response header name contains only HTTP token characters.
fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Whether a response header value contains no line breaks or other forbidden controls.
fn valid_header_content(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (byte >= b' ' && byte != 0x7f))
}

/// Add script headers without allowing them to replace built-in response headers or inject lines.
fn append_script_headers(response: &mut Response, script_headers: Option<Vec<(String, String)>>) {
    let Some(entries) = script_headers else {
        return;
    };
    let mut exposed = Vec::new();
    for (name, value) in entries {
        let replaces_existing = response
            .headers
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(&name));
        let replaces_timeunit = name.eq_ignore_ascii_case("X-Warp10-Timeunit");
        if !valid_header_name(&name)
            || !valid_header_content(&value)
            || replaces_existing
            || replaces_timeunit
        {
            continue;
        }
        exposed.push(name.clone());
        response.headers.push((name, value));
    }
    response.headers.push((
        "Access-Control-Expose-Headers".to_owned(),
        exposed.join(","),
    ));
}

/// The request headers as a WarpScript map of header names to lists of values.
fn exposed_headers(headers: &[(String, String)]) -> Value {
    let mut grouped: Vec<(String, Vec<Value>)> = Vec::new();
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("cookie")
            || name.eq_ignore_ascii_case("x-warp10-capabilities")
        {
            continue;
        }
        if let Some((_, values)) = grouped
            .iter_mut()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
        {
            values.push(Value::from(value.as_str()));
        } else {
            grouped.push((name.clone(), vec![Value::from(value.as_str())]));
        }
    }
    let entries = IndexMap::from_iter(
        grouped
            .into_iter()
            .map(|(name, values)| (Value::from(name), Value::list(values))),
    );
    Value::map(entries)
}

/// Convert one `application/x-www-form-urlencoded` path component to UTF-8.
fn decode_url_component(encoded: &str) -> Result<String, Rejection> {
    let source_bytes = encoded.as_bytes();
    let mut decoded_bytes = Vec::with_capacity(source_bytes.len());
    let mut index = 0;
    while index < source_bytes.len() {
        match source_bytes[index] {
            b'+' => {
                decoded_bytes.push(b' ');
                index += 1;
            }
            b'%' => {
                let Some(hex) = source_bytes.get(index + 1..index + 3) else {
                    return Err(Rejection::InvalidPathParameterEncoding);
                };
                let [high_byte, low_byte] = hex else {
                    return Err(Rejection::InvalidPathParameterEncoding);
                };
                let high_digit =
                    hex_digit(*high_byte).ok_or(Rejection::InvalidPathParameterEncoding)?;
                let low_digit =
                    hex_digit(*low_byte).ok_or(Rejection::InvalidPathParameterEncoding)?;
                decoded_bytes.push(high_digit * 16 + low_digit);
                index += 3;
            }
            byte => {
                decoded_bytes.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded_bytes).map_err(|_| Rejection::InvalidPathParameterEncoding)
}

/// A hexadecimal digit, when `byte` is one.
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The script-valued symbols encoded in an `/api/v0/exec/<symbol>=<script>` suffix.
fn path_parameters(path_info: &str) -> Result<Vec<PathParameter>, Rejection> {
    path_info
        .split('/')
        .map(|component| {
            let Some((encoded_symbol, encoded_script)) = component.split_once('=') else {
                return Err(Rejection::MalformedPathParameter);
            };
            Ok(PathParameter {
                symbol: decode_url_component(encoded_symbol)?,
                script: decode_url_component(encoded_script)?,
            })
        })
        .collect()
}

/// Run the script of a request and answer.
fn exec(
    script: &[u8],
    datastore: Option<Arc<dyn Datastore>>,
    host_config: &HostConfig,
    capabilities: Option<&str>,
    initial_symbols: IndexMap<String, Value>,
    path_parameters: &[PathParameter],
    line_numbers_header: bool,
) -> Result<Response, Rejection> {
    let script = std::str::from_utf8(script).map_err(|_| Rejection::NotUtf8)?;
    let capability_tokens: Vec<&str> = capabilities
        .map(|header| {
            let mut tokens: Vec<&str> = header.split(',').collect();
            while tokens.last() == Some(&"") {
                tokens.pop();
            }
            tokens.into_iter().map(str::trim).collect()
        })
        .unwrap_or_default();
    let start = Instant::now();
    let (mut response, script_headers) = match exec::execute_with_request_context(
        script,
        datastore,
        host_config,
        &capability_tokens,
        initial_symbols,
        path_parameters,
        ExecutionOptions {
            export_behavior: ExportBehavior::Append,
            line_tracking: true,
            line_numbers_header,
        },
    ) {
        Ok(execution) => {
            let script_headers = execution.response_headers;
            let response = Response {
                status: 200,
                reason: "OK",
                headers: vec![
                    (
                        "Content-Type".to_owned(),
                        "application/json;charset=utf-8".to_owned(),
                    ),
                    (
                        "X-Warp10-Elapsed".to_owned(),
                        start.elapsed().as_nanos().to_string(),
                    ),
                    ("X-Warp10-Ops".to_owned(), execution.ops.to_string()),
                    ("X-Warp10-Fetched".to_owned(), execution.fetched.to_string()),
                ],
                body: execution.json.into_bytes(),
            };
            (response, script_headers)
        }
        Err(ScriptError {
            cause: _,
            line,
            message,
            ops,
            fetched,
            response_headers,
        }) => {
            let mut response = Response::text(500, "Internal Server Error", &message);
            response.headers.push((
                "X-Warp10-Elapsed".to_owned(),
                start.elapsed().as_nanos().to_string(),
            ));
            response
                .headers
                .push(("X-Warp10-Ops".to_owned(), ops.to_string()));
            response
                .headers
                .push(("X-Warp10-Fetched".to_owned(), fetched.to_string()));
            response
                .headers
                .push(("X-Warp10-Error-Message".to_owned(), header_value(&message)));
            response.headers.push((
                "X-Warp10-Error-Line".to_owned(),
                line.unwrap_or(0).to_string(),
            ));
            (response, response_headers)
        }
    };
    append_script_headers(&mut response, script_headers);
    response
        .headers
        .push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
    response
        .headers
        .push(("X-Warp10-Timeunit".to_owned(), "1000000".to_owned()));
    response.headers.push((
        "Access-Control-Expose-Headers".to_owned(),
        "X-Warp10-Elapsed, X-Warp10-Ops, X-Warp10-Fetched, X-Warp10-Timeunit".to_owned(),
    ));
    if response.status == 500 {
        response.headers.push((
            "Access-Control-Expose-Headers".to_owned(),
            "X-Warp10-Error-Line,X-Warp10-Error-Message".to_owned(),
        ));
    }
    Ok(response)
}

/// The request path without its query string.
fn path_without_query(path: &str) -> &str {
    path.split_once('?').map_or(path, |(target, _)| target)
}

/// Whether the target is the execution endpoint or a path-parameter form of it.
fn is_exec_target(target_path: &str) -> bool {
    target_path == EXEC_PATH || target_path.starts_with("/api/v0/exec/")
}

/// The fixed Warp 10 preflight response, independent of the target and request headers.
fn options_response() -> Response {
    Response {
        status: 200,
        reason: "OK",
        headers: vec![
            ("Access-Control-Allow-Origin".to_owned(), "*".to_owned()),
            (
                "Access-Control-Allow-Private-Network".to_owned(),
                "true".to_owned(),
            ),
            (
                "Access-Control-Allow-Methods".to_owned(),
                "OPTIONS,POST,GET".to_owned(),
            ),
            (
                "Access-Control-Allow-Headers".to_owned(),
                "X-Warp10-Token,X-Warp10-WarpScriptSession,Access-Control-Request-Private-Network"
                    .to_owned(),
            ),
            ("Access-Control-Max-Age".to_owned(), "2592000".to_owned()),
        ],
        body: Vec::new(),
    }
}

/// The answer to a request.
fn route(
    request: &Request,
    datastore: Option<Arc<dyn Datastore>>,
    host_config: &HostConfig,
) -> Result<Response, Rejection> {
    let target_path = path_without_query(&request.path);
    if is_exec_target(target_path) {
        if let Some(expected_token) = host_config.http_bearer_token()
            && !has_valid_bearer_credential(&request.headers, expected_token)
        {
            return Err(Rejection::Unauthorized);
        }
        if request.method != "POST" {
            return Err(Rejection::MethodNotAllowed);
        }
        let path_parameters = if target_path == EXEC_PATH {
            Vec::new()
        } else {
            path_parameters(&target_path[EXEC_PATH.len() + 1..])?
        };
        let mut initial_symbols = IndexMap::new();
        if let Some(symbol) = request.expose_headers.as_deref() {
            initial_symbols.insert(symbol.to_owned(), exposed_headers(&request.headers));
        }
        let line_numbers_header = request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("x-warp10-lines"));
        return exec(
            &request.body,
            datastore,
            host_config,
            request.capabilities.as_deref(),
            initial_symbols,
            &path_parameters,
            line_numbers_header,
        );
    }
    if update_api::is_target(target_path) {
        return Ok(update_api::response(
            request,
            datastore.as_deref(),
            host_config,
        ));
    }
    if target_path == "/api/v0/fetch" {
        return Ok(fetch_api::response(
            request,
            datastore.as_deref(),
            host_config,
        ));
    }
    if target_path == "/api/v0/find" {
        return Ok(data_api::response(
            request,
            datastore.as_deref(),
            host_config,
        ));
    }
    match (request.method.as_str(), target_path) {
        (_, "/api/v0/check") => Ok(Response {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            body: Vec::new(),
        }),
        ("GET", "/health") => Ok(Response::text(200, "OK", "ok")),
        (_, "/health") => Err(Rejection::MethodNotAllowed),
        _ => Err(Rejection::NotFound),
    }
}

/// Serve the request of a connection.
///
/// # Errors
///
/// The connection failed: the request ended early or the answer could not be written.
pub fn handle(
    connection: &mut dyn Duplex,
    datastore: Option<Arc<dyn Datastore>>,
) -> io::Result<()> {
    handle_configured(connection, datastore, &HostConfig::default())
}

fn handle_configured(
    connection: &mut dyn Duplex,
    datastore: Option<Arc<dyn Datastore>>,
    host_config: &HostConfig,
) -> io::Result<()> {
    let (request, head_only, update_target, meta_target, delete_target) = {
        let mut reader = BufReader::new(&mut *connection);
        match read_request_line(&mut reader) {
            Ok(line) => {
                let target = path_without_query(&line.path);
                let is_update = update_api::is_target(target);
                let is_meta = meta_api::is_target(target);
                let is_delete = delete_api::is_target(target);
                let suppress_body = line.method == "HEAD"
                    && (matches!(target, "/api/v0/find" | "/api/v0/fetch" | "/api/v0/delete")
                        || is_update
                        || is_meta);
                (
                    read_request(&mut reader, host_config, line),
                    suppress_body,
                    is_update,
                    is_meta,
                    is_delete,
                )
            }
            Err(failure) => (Err(failure), false, false, false, false),
        }
    };
    let response = match request {
        Err(ReadFailure::Io(err)) => return Err(err),
        Err(ReadFailure::Rejected(rejection)) => {
            if delete_target {
                delete_api::rejection_response(&rejection)
            } else if meta_target {
                meta_api::rejection_response(&rejection)
            } else if update_target {
                update_api::rejection_response(&rejection)
            } else {
                rejection_response(&rejection)
            }
        }
        Err(ReadFailure::Gzip(_)) => {
            if delete_target {
                delete_api::rejection_response(&Rejection::InvalidGzipBody)
            } else if meta_target {
                meta_api::rejection_response(&Rejection::InvalidGzipBody)
            } else if update_target {
                update_api::rejection_response(&Rejection::InvalidGzipBody)
            } else {
                rejection_response(&Rejection::InvalidGzipBody)
            }
        }
        Ok(IncomingRequest::Options) => options_response(),
        Ok(IncomingRequest::Answered(response)) => response,
        Ok(IncomingRequest::Meta(request, prepared)) => {
            meta_api::response(&request, &prepared, datastore.as_deref())
        }
        Ok(IncomingRequest::Delete(request, prepared)) => {
            delete_api::response(&request, &prepared, datastore.as_deref())
        }
        Ok(IncomingRequest::Routed(request)) => route(&request, datastore, host_config)
            .unwrap_or_else(|rejection| rejection_response(&rejection)),
    };
    if head_only {
        response.write_head_to(connection)?;
        connection.flush()
    } else {
        response.write_to(connection)
    }
}

/// Whether exactly one well-formed bearer credential matches the configured secret.
fn has_valid_bearer_credential(headers: &[(String, String)], expected_token: &str) -> bool {
    let mut authorization_headers = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"));
    let Some((_, authorization)) = authorization_headers.next() else {
        return false;
    };
    if authorization_headers.next().is_some() {
        return false;
    }
    let Some((scheme, credential)) = authorization.split_once(' ') else {
        return false;
    };
    let token = credential.trim_start_matches(' ');
    scheme.eq_ignore_ascii_case("Bearer")
        && valid_bearer_token(token)
        && bool::from(token.as_bytes().ct_eq(expected_token.as_bytes()))
}

/// The answer to a request that cannot be served.
fn rejection_response(rejection: &Rejection) -> Response {
    let (status, reason) = rejection.status();
    let mut response = Response::text(status, reason, &rejection.to_string());
    if matches!(rejection, Rejection::Unauthorized) {
        response
            .headers
            .push(("WWW-Authenticate".to_owned(), "Bearer".to_owned()));
    }
    response
}

/// Serve the connections of a listener, a thread for each one, `limit` of them or forever.
///
/// # Errors
///
/// Accepting a connection, configuring its timeouts, or spawning a worker failed, or a worker
/// panicked.
pub fn serve(
    listener: &TcpListener,
    limit: Option<usize>,
    datastore: Option<&Arc<dyn Datastore>>,
) -> io::Result<()> {
    serve_with_config(listener, limit, datastore, &HostConfig::default())
}

/// Serve connections with the stack settings supplied by the host.
///
/// Non-loopback listeners require `INFLUXFTL_HTTP_BEARER_TOKEN` to be set in [`HostConfig`].
///
/// # Errors
///
/// Accepting a connection, configuring its timeouts, or spawning a worker failed, a worker
/// panicked, or a non-loopback listener has no bearer token.
pub fn serve_with_config(
    listener: &TcpListener,
    limit: Option<usize>,
    datastore: Option<&Arc<dyn Datastore>>,
    host_config: &HostConfig,
) -> io::Result<()> {
    validate_listener(listener, host_config)?;
    serve_connections_configured(&mut listener.incoming(), limit, datastore, host_config)
}

/// Validate that an externally reachable listener has endpoint authentication configured.
pub(crate) fn validate_listener(
    listener: &TcpListener,
    host_config: &HostConfig,
) -> io::Result<()> {
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() && host_config.http_bearer_token().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "non-loopback HTTP listeners require INFLUXFTL_HTTP_BEARER_TOKEN",
        ));
    }
    Ok(())
}

/// Serve connections, a thread for each one, `limit` of them or all of them.
///
/// # Errors
///
/// Accepting a connection, configuring its timeouts, or spawning a worker failed, or a worker
/// panicked.
pub fn serve_connections(
    connections: &mut dyn Iterator<Item = io::Result<TcpStream>>,
    limit: Option<usize>,
    datastore: Option<&Arc<dyn Datastore>>,
) -> io::Result<()> {
    serve_connections_configured(connections, limit, datastore, &HostConfig::default())
}

fn serve_connections_configured(
    connections: &mut dyn Iterator<Item = io::Result<TcpStream>>,
    limit: Option<usize>,
    datastore: Option<&Arc<dyn Datastore>>,
    host_config: &HostConfig,
) -> io::Result<()> {
    let shared_config = Arc::new(host_config.clone());
    let mut handlers = Vec::new();
    let result = (|| -> io::Result<()> {
        for (served, accepted) in connections.enumerate() {
            let mut connection = accepted?;
            connection.set_read_timeout(Some(SOCKET_TIMEOUT))?;
            connection.set_write_timeout(Some(SOCKET_TIMEOUT))?;
            let worker_datastore = datastore.cloned();
            let worker_config = Arc::clone(&shared_config);
            handlers.push(thread::Builder::new().spawn(move || {
                // A client that goes away is not the concern of the server.
                if let Err(err) =
                    handle_configured(&mut connection, worker_datastore, &worker_config)
                {
                    eprintln!("influxftl: {err}");
                }
            })?);
            if limit.is_some_and(|limit| served + 1 >= limit) {
                break;
            }
        }
        Ok(())
    })();
    let mut worker_panicked = false;
    for handler in handlers {
        if handler.join().is_err() {
            worker_panicked = true;
        }
    }
    if worker_panicked {
        if result.is_err() {
            eprintln!("influxftl: HTTP worker panicked while handling a server error");
        } else {
            return Err(io::Error::other("HTTP worker panicked"));
        }
    }
    result
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod http_tests;
