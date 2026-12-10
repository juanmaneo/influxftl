// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public-API integration tests for the HTTP execution endpoint and server.

use std::error::Error;
use std::ffi::OsString;
use std::fmt::{self, Display, Formatter};
use std::io::{self, Cursor, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use influxftl::host::{CAPABILITIES_VARIABLE, CAPADD_TOKENS_VARIABLE};
use influxftl::{HostConfig, http};
use warpscript::datastore::{Datastore, MemoryDatastore};

const READ_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct ServerThreadPanicked;

impl Display for ServerThreadPanicked {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("the HTTP server thread panicked")
    }
}

impl Error for ServerThreadPanicked {}

struct Fake {
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
}

impl Fake {
    fn new(request: &[u8]) -> Self {
        Self {
            input: Cursor::new(request.to_vec()),
            output: Vec::new(),
        }
    }
}

impl Read for Fake {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.input.read(buffer)
    }
}

impl Write for Fake {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn response_for(request: &[u8]) -> Result<String, Box<dyn Error>> {
    let mut connection = Fake::new(request);
    http::handle(&mut connection, None)?;
    Ok(String::from_utf8(connection.output)?)
}

fn response_parts(response: &str) -> Result<(&str, &str), Box<dyn Error>> {
    let (headers, body) = response.split_once("\r\n\r\n").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the HTTP response has no header/body separator",
        )
    })?;
    let status = headers.lines().next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the HTTP response has no status line",
        )
    })?;
    Ok((status, body))
}

fn post(path: &str, body: &str) -> Vec<u8> {
    format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn post_with_capabilities(body: &str, capabilities: &str) -> Vec<u8> {
    format!(
        "POST /api/v0/exec HTTP/1.1\r\nHost: x\r\nX-Warp10-Capabilities: {capabilities}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn post_gzip(path: &str, body: &[u8], gzip_header: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body)?;
    let compressed = encoder.finish()?;
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\n{gzip_header}\r\nContent-Length: {}\r\n\r\n",
        compressed.len()
    )
    .into_bytes();
    request.extend_from_slice(&compressed);
    Ok(request)
}

fn capability_host_config() -> Result<HostConfig, Box<dyn Error>> {
    Ok(HostConfig::from_lookup(&|name| match name {
        CAPABILITIES_VARIABLE => Some(OsString::from(r#"{"shared":"host"}"#)),
        CAPADD_TOKENS_VARIABLE => Some(OsString::from(
            r#"{"first":{".cap:first":"first",".cap:shared":"token"},"second":{".cap:other":"second"}}"#,
        )),
        _ => None,
    })?)
}

fn exchange_with_server<F>(request: &[u8], serve: F) -> Result<String, Box<dyn Error>>
where
    F: FnOnce(TcpListener) -> io::Result<()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let mut client = TcpStream::connect(address)?;
    client.set_read_timeout(Some(READ_TIMEOUT))?;
    client.write_all(request)?;

    let server = thread::spawn(move || serve(listener));
    let mut response = String::new();
    let response_result = client.read_to_string(&mut response);
    drop(client);
    let server_result = server.join().map_err(|_| ServerThreadPanicked)?;
    server_result?;
    response_result?;
    Ok(response)
}

fn exchange_many_with_server<F>(
    requests: &[Vec<u8>],
    serve: F,
) -> Result<Vec<String>, Box<dyn Error>>
where
    F: FnOnce(TcpListener) -> io::Result<()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let mut clients = Vec::with_capacity(requests.len());
    for request in requests {
        let mut client = TcpStream::connect(address)?;
        client.set_read_timeout(Some(READ_TIMEOUT))?;
        client.write_all(request)?;
        clients.push(client);
    }

    let server = thread::spawn(move || serve(listener));
    let mut responses = Vec::with_capacity(clients.len());
    let mut read_error = None;
    for mut client in clients {
        let mut response = String::new();
        if let Err(error) = client.read_to_string(&mut response) {
            read_error.get_or_insert(error);
        }
        responses.push(response);
    }
    let server_result = server.join().map_err(|_| ServerThreadPanicked)?;
    server_result?;
    if let Some(error) = read_error {
        return Err(Box::new(error));
    }
    Ok(responses)
}

#[test]
fn execution_success_formats_the_response_and_contract_headers() -> Result<(), Box<dyn Error>> {
    let response = response_for(&post("/api/v0/exec", "1 2 +"))?;
    assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", "[3]"));
    assert!(
        response.contains("Content-Type: application/json;charset=utf-8\r\n"),
        "{response}"
    );
    assert!(response.contains("X-Warp10-Ops: 3\r\n"), "{response}");
    assert!(response.contains("X-Warp10-Fetched: 0\r\n"), "{response}");
    assert!(response.contains("X-Warp10-Elapsed: "), "{response}");
    assert!(
        response.contains("Access-Control-Allow-Origin: *\r\n"),
        "{response}"
    );
    assert!(
        response.contains("X-Warp10-Timeunit: 1000000\r\n"),
        "{response}"
    );
    assert!(
        response.contains(
            "Access-Control-Expose-Headers: X-Warp10-Elapsed, X-Warp10-Ops, X-Warp10-Fetched, X-Warp10-Timeunit\r\n"
        ),
        "{response}"
    );
    assert!(
        response.contains("Content-Length: 3\r\nConnection: close\r\n"),
        "{response}"
    );
    Ok(())
}

#[test]
fn script_headers_are_returned_and_exposed_on_success_and_failure() -> Result<(), Box<dyn Error>> {
    let response = response_for(&post(
        "/api/v0/exec",
        "'X-Trace' 'abc' HEADER 'X-Count' 42 HEADER 1",
    ))?;
    assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", "[1]"));
    assert!(response.contains("X-Trace: abc\r\n"), "{response}");
    assert!(response.contains("X-Count: 42\r\n"), "{response}");
    assert!(
        response.contains("Access-Control-Expose-Headers: X-Trace,X-Count\r\n"),
        "{response}"
    );

    let failed = response_for(&post(
        "/api/v0/exec",
        "'X-Trace' 'kept' HEADER\n1 DROP DROP",
    ))?;
    assert!(
        failed.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "{failed}"
    );
    assert!(failed.contains("X-Trace: kept\r\n"), "{failed}");
    assert!(
        failed.contains("Access-Control-Expose-Headers: X-Trace\r\n"),
        "{failed}"
    );
    Ok(())
}

#[test]
fn removed_and_invalid_script_headers_are_not_emitted() -> Result<(), Box<dyn Error>> {
    let removed = response_for(&post(
        "/api/v0/exec",
        "'X-Trace' 'gone' HEADER 'X-Trace' NULL HEADER",
    ))?;
    assert!(!removed.contains("X-Trace: gone\r\n"), "{removed}");
    assert!(
        removed.contains("Access-Control-Expose-Headers: \r\n"),
        "{removed}"
    );

    let invalid = response_for(&post(
        "/api/v0/exec",
        "'X-Bad: Injected' 'bad' HEADER 'X-Warp10-Ops' 'forged' HEADER 1",
    ))?;
    assert!(!invalid.contains("X-Bad: Injected: bad\r\n"), "{invalid}");
    assert!(!invalid.contains("X-Warp10-Ops: forged\r\n"), "{invalid}");
    assert_eq!(invalid.matches("X-Warp10-Ops:").count(), 1, "{invalid}");
    Ok(())
}

#[test]
fn exports_add_named_values_to_the_result_stack() -> Result<(), Box<dyn Error>> {
    let named = response_for(&post("/api/v0/exec", "42 'answer' STORE 'answer' EXPORT"))?;
    assert_eq!(
        response_parts(&named)?,
        ("HTTP/1.1 200 OK", r#"[{"answer":42}]"#)
    );

    let selected = response_for(&post(
        "/api/v0/exec",
        "42 'answer' STORE [ 'answer' 'missing' ] EXPORT",
    ))?;
    assert_eq!(
        response_parts(&selected)?,
        ("HTTP/1.1 200 OK", r#"[{"answer":42,"missing":null}]"#)
    );

    let all = response_for(&post("/api/v0/exec", "42 'answer' STORE [ NULL ] EXPORT"))?;
    assert_eq!(
        response_parts(&all)?,
        ("HTTP/1.1 200 OK", r#"[{"answer":42}]"#)
    );
    Ok(())
}

#[test]
fn host_capabilities_and_request_exposed_headers_reach_the_script() -> Result<(), Box<dyn Error>> {
    let config = capability_host_config()?;
    let request = post_with_capabilities(
        "'first' CAPGET 'other' CAPGET 'shared' CAPGET",
        "first, second,",
    );
    let response = exchange_with_server(&request, move |listener| {
        http::serve_with_config(&listener, Some(1), None, &config)
    })?;
    assert_eq!(
        response_parts(&response)?,
        ("HTTP/1.1 200 OK", r#"["token","second","first"]"#)
    );

    let mut request = post("/api/v0/exec", "$requestHeaders 'X-Test' GET");
    let head = b"X-Warp10-Expose-Headers: requestHeaders\r\nX-Test: one\r\nx-test: two\r\n";
    let body_offset = request
        .windows(2)
        .position(|window| window == b"\r\n")
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the request has no request-line terminator",
            )
        })?
        + 2;
    request.splice(body_offset..body_offset, head.iter().copied());
    let response = response_for(&request)?;
    assert_eq!(
        response_parts(&response)?,
        ("HTTP/1.1 200 OK", r#"[["one","two"]]"#)
    );
    Ok(())
}

#[test]
fn unrecognized_capability_tokens_fail_configured_requests() -> Result<(), Box<dyn Error>> {
    let config = capability_host_config()?;
    let request = post_with_capabilities("'other' CAPGET", "not-configured");
    let response = exchange_with_server(&request, move |listener| {
        http::serve_with_config(&listener, Some(1), None, &config)
    })?;
    assert_eq!(
        response_parts(&response)?,
        ("HTTP/1.1 500 Internal Server Error", "invalid token.")
    );
    Ok(())
}

#[test]
fn gzip_bodies_are_decoded_and_invalid_encodings_are_rejected() -> Result<(), Box<dyn Error>> {
    for header in ["Content-Type: application/gzip", "Content-Encoding: gzip"] {
        let request = post_gzip("/api/v0/exec", b"40 2 +", header)?;
        let response = response_for(&request)?;
        assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", "[42]"));
    }

    let malformed = response_for(
        b"POST /api/v0/exec HTTP/1.1\r\nContent-Encoding: gzip\r\nContent-Length: 3\r\n\r\nbad",
    )?;
    assert_eq!(
        response_parts(&malformed)?,
        ("HTTP/1.1 400 Bad Request", "invalid gzip request body")
    );
    let unsupported = response_for(
        b"POST /api/v0/exec HTTP/1.1\r\nContent-Encoding: br\r\nContent-Length: 0\r\n\r\n",
    )?;
    assert_eq!(
        response_parts(&unsupported)?,
        (
            "HTTP/1.1 415 Unsupported Media Type",
            "unsupported Content-Encoding 'br'"
        )
    );
    Ok(())
}

#[test]
fn script_errors_include_line_context_and_safe_headers() -> Result<(), Box<dyn Error>> {
    let response = response_for(&post("/api/v0/exec", "1\nDROP DROP"))?;
    let (status, body) = response_parts(&response)?;
    assert_eq!(status, "HTTP/1.1 500 Internal Server Error");
    assert!(body.contains("Empty stack."), "{body}");
    assert!(response.contains("Access-Control-Allow-Origin: *\r\n"));
    assert!(response.contains("X-Warp10-Timeunit: 1000000\r\n"));
    assert!(response.contains("X-Warp10-Fetched: 0\r\n"));
    assert!(response.contains("X-Warp10-Elapsed: "));
    assert!(response.contains("X-Warp10-Error-Line: 2\r\n"));
    assert!(response.contains("X-Warp10-Error-Message: Exception at '"));
    assert!(
        response.contains(
            "Access-Control-Expose-Headers: X-Warp10-Error-Line,X-Warp10-Error-Message\r\n"
        )
    );

    let no_line = response_for(&post("/api/v0/exec", "<% 1"))?;
    assert!(no_line.starts_with("HTTP/1.1 500 "), "{no_line}");
    assert!(no_line.contains("X-Warp10-Error-Line: 0\r\n"), "{no_line}");
    assert!(
        no_line.contains("X-Warp10-Error-Message: Unbalanced <% construct.\r\n"),
        "{no_line}"
    );
    Ok(())
}

#[test]
fn warp10_lines_adds_section_context_to_script_errors() -> Result<(), Box<dyn Error>> {
    let script = "1\nDROP DROP";
    let request = format!(
        "POST /api/v0/exec HTTP/1.1\r\nHost: x\r\nX-Warp10-Lines: false\r\nContent-Length: {}\r\n\r\n{script}",
        script.len()
    );
    let response = response_for(request.as_bytes())?;
    assert!(
        response.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "{response}"
    );
    assert!(
        response.contains("X-Warp10-Error-Line: 2\r\n"),
        "{response}"
    );
    assert!(
        response.contains(
            "X-Warp10-Error-Message: Exception at 'DROP =>DROP<=' in section [Line #2] (Empty stack.)\r\n"
        ),
        "{response}"
    );
    Ok(())
}

#[test]
fn script_error_messages_do_not_create_additional_response_lines() -> Result<(), Box<dyn Error>> {
    let response = response_for(&post("/api/v0/exec", "'a\nb' MSGFAIL"))?;
    assert!(response.starts_with("HTTP/1.1 500 "), "{response}");
    let message = response
        .lines()
        .find(|line| line.starts_with("X-Warp10-Error-Message: "))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the response has no script error message header",
            )
        })?;
    assert!(!message.contains('\n'), "{message}");
    Ok(())
}

#[test]
fn invalid_utf8_and_empty_scripts_have_defined_responses() -> Result<(), Box<dyn Error>> {
    let mut invalid_utf8 = b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 2\r\n\r\n".to_vec();
    invalid_utf8.extend_from_slice(&[0xff, 0xfe]);
    let response = response_for(&invalid_utf8)?;
    assert_eq!(
        response_parts(&response)?,
        ("HTTP/1.1 400 Bad Request", "the script is not UTF-8")
    );

    let empty = response_for(b"POST /api/v0/exec HTTP/1.1\r\n\r\n")?;
    assert_eq!(response_parts(&empty)?.1, "[]");
    Ok(())
}

#[test]
fn health_unknown_paths_and_methods_have_stable_responses() -> Result<(), Box<dyn Error>> {
    assert_eq!(
        response_parts(&response_for(b"GET /health HTTP/1.1\r\n\r\n")?)?,
        ("HTTP/1.1 200 OK", "ok")
    );
    assert_eq!(
        response_parts(&response_for(b"POST /health HTTP/1.1\r\n\r\n")?)?,
        ("HTTP/1.1 405 Method Not Allowed", "method not allowed")
    );
    assert_eq!(
        response_parts(&response_for(b"GET /api/v0/exec HTTP/1.1\r\n\r\n")?)?,
        ("HTTP/1.1 405 Method Not Allowed", "method not allowed")
    );
    assert_eq!(
        response_parts(&response_for(b"GET /elsewhere HTTP/1.1\r\n\r\n")?)?,
        ("HTTP/1.1 404 Not Found", "not found")
    );
    Ok(())
}

#[test]
fn malformed_and_oversized_requests_are_rejected() -> Result<(), Box<dyn Error>> {
    for request in [
        &b"GET /health\r\n\r\n"[..],
        b"GET /health HTTP/1.1 more\r\n\r\n",
        b"GET /health SPDY/3\r\n\r\n",
        b"GET /health HTTP/1.1\r\nno colon here\r\n\r\n",
        b"GET /health HTTP/1.1\r\nHost: x",
        b"",
    ] {
        let response = response_for(request)?;
        assert_eq!(
            response_parts(&response)?,
            ("HTTP/1.1 400 Bad Request", "malformed request"),
            "{}",
            String::from_utf8_lossy(request)
        );
    }

    let oversized_head = format!(
        "GET /health HTTP/1.1\r\nX-Long: {}\r\n\r\n",
        "a".repeat(70_000)
    );
    assert_eq!(
        response_parts(&response_for(oversized_head.as_bytes())?)?,
        (
            "HTTP/1.1 431 Request Header Fields Too Large",
            "request head too large"
        )
    );
    assert_eq!(
        response_parts(&response_for(
            b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: many\r\n\r\n"
        )?)?,
        ("HTTP/1.1 400 Bad Request", "invalid Content-Length 'many'")
    );
    assert_eq!(
        response_parts(&response_for(
            b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 99999999999\r\n\r\n"
        )?)?,
        ("HTTP/1.1 413 Payload Too Large", "request body too large")
    );
    Ok(())
}

#[test]
fn chunked_requests_are_refused_but_identity_transfer_encoding_is_accepted()
-> Result<(), Box<dyn Error>> {
    let chunked =
        response_for(b"POST /api/v0/exec HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n")?;
    assert_eq!(
        response_parts(&chunked)?,
        (
            "HTTP/1.1 411 Length Required",
            "chunked requests are not supported: send a Content-Length"
        )
    );
    let identity =
        response_for(b"POST /api/v0/exec HTTP/1.1\r\nTransfer-Encoding: identity\r\n\r\n")?;
    assert_eq!(response_parts(&identity)?.1, "[]");
    Ok(())
}

struct Unreadable;

impl Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
    }
}

impl Write for Unreadable {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct BrokenWriter {
    input: Cursor<Vec<u8>>,
}

struct FailingAfterWrites {
    input: Cursor<Vec<u8>>,
    writes_before_failure: usize,
}

impl Read for FailingAfterWrites {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.input.read(buffer)
    }
}

impl Write for FailingAfterWrites {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.writes_before_failure == 0 {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "client gone"));
        }
        self.writes_before_failure -= 1;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for BrokenWriter {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.input.read(buffer)
    }
}

impl Write for BrokenWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "client gone"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn handle_propagates_connection_read_body_and_write_failures() -> Result<(), Box<dyn Error>> {
    let mut unreadable = Unreadable;
    let read_result = http::handle(&mut unreadable, None);
    assert_eq!(
        read_result.err().map(|error| error.kind()),
        Some(io::ErrorKind::ConnectionReset)
    );

    let mut cut_body = Fake::new(b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc");
    let body_result = http::handle(&mut cut_body, None);
    assert_eq!(
        body_result.err().map(|error| error.kind()),
        Some(io::ErrorKind::UnexpectedEof)
    );

    let mut broken_writer = BrokenWriter {
        input: Cursor::new(b"GET /health HTTP/1.1\r\n\r\n".to_vec()),
    };
    let write_result = http::handle(&mut broken_writer, None);
    assert_eq!(
        write_result.err().map(|error| error.kind()),
        Some(io::ErrorKind::BrokenPipe)
    );

    let mut reached_success = false;
    for writes_before_failure in 0..32 {
        let mut connection = FailingAfterWrites {
            input: Cursor::new(b"GET /health HTTP/1.1\r\n\r\n".to_vec()),
            writes_before_failure,
        };
        match http::handle(&mut connection, None) {
            Ok(()) => {
                reached_success = true;
                break;
            }
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::BrokenPipe),
        }
    }
    assert!(
        reached_success,
        "the response should complete after its final write"
    );
    Ok(())
}

#[test]
fn rejection_text_is_available_through_the_public_api() {
    assert_eq!(
        http::Rejection::NotUtf8.to_string(),
        "the script is not UTF-8"
    );
}

#[test]
fn a_listener_serves_multiple_connections() -> Result<(), Box<dyn Error>> {
    let requests = [post("/api/v0/exec", "1"), post("/api/v0/exec", "'a' 'b'")];
    let responses =
        exchange_many_with_server(&requests, |listener| http::serve(&listener, Some(2), None))?;
    let bodies = responses
        .iter()
        .map(|response| response_parts(response).map(|(_, body)| body.to_owned()))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(bodies.len(), 2);
    assert!(bodies.iter().any(|body| body == "[1]"));
    assert!(bodies.iter().any(|body| body == "[\"b\",\"a\"]"));
    Ok(())
}

#[test]
fn a_disconnected_client_does_not_stop_serving_other_connections() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let mut disconnected = TcpStream::connect(address)?;
    disconnected.set_read_timeout(Some(READ_TIMEOUT))?;
    disconnected.write_all(b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc")?;
    disconnected.shutdown(Shutdown::Write)?;
    drop(disconnected);

    let mut client = TcpStream::connect(address)?;
    client.set_read_timeout(Some(READ_TIMEOUT))?;
    client.write_all(&post("/api/v0/exec", "42"))?;
    let server = thread::spawn(move || http::serve(&listener, Some(2), None));
    let mut response = String::new();
    let response_result = client.read_to_string(&mut response);
    drop(client);
    let server_result = server.join().map_err(|_| ServerThreadPanicked)?;
    server_result?;
    response_result?;
    assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", "[42]"));
    Ok(())
}

#[test]
fn serve_connections_handles_an_accepted_stream() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let mut client = TcpStream::connect(address)?;
    client.set_read_timeout(Some(READ_TIMEOUT))?;
    let (server_stream, _) = listener.accept()?;
    client.write_all(&post("/api/v0/exec", "6 7 *"))?;

    let server = thread::spawn(move || {
        let mut connections = vec![Ok(server_stream)].into_iter();
        http::serve_connections(&mut connections, Some(1), None)
    });
    let mut response = String::new();
    let response_result = client.read_to_string(&mut response);
    drop(client);
    let server_result = server.join().map_err(|_| ServerThreadPanicked)?;
    server_result?;
    response_result?;
    assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", "[42]"));
    Ok(())
}

#[test]
fn accepted_streams_receive_read_and_write_timeouts() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    let (stream, _) = listener.accept()?;
    let observed = stream.try_clone()?;
    client.write_all(b"GET /health HTTP/1.1\r\n\r\n")?;
    let mut connections = vec![Ok(stream)].into_iter();
    http::serve_connections(&mut connections, None, None)?;
    assert_eq!(observed.read_timeout()?, Some(Duration::from_secs(30)));
    assert_eq!(observed.write_timeout()?, Some(Duration::from_secs(30)));
    Ok(())
}

#[test]
fn accept_error_waits_for_started_workers_and_preserves_error() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(READ_TIMEOUT))?;
    let (stream, _) = listener.accept()?;
    let server = thread::spawn(move || {
        let failure = io::Error::new(io::ErrorKind::ConnectionAborted, "accept failed");
        let mut connections = vec![Ok(stream), Err(failure)].into_iter();
        http::serve_connections(&mut connections, None, None)
    });
    thread::sleep(Duration::from_millis(200));
    let finished_early = server.is_finished();
    client.write_all(b"GET /health HTTP/1.1\r\n\r\n")?;
    let mut response = String::new();
    let response_result = client.read_to_string(&mut response);
    drop(client);
    let result = server.join().map_err(|_| ServerThreadPanicked)?;
    assert!(
        !finished_early,
        "the server must wait for the started worker before returning the accept error"
    );
    response_result?;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    let error = result.expect_err("accept error must be returned");
    assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    assert_eq!(error.to_string(), "accept failed");
    Ok(())
}

#[test]
fn an_accept_error_stops_serve_connections() {
    let failure = io::Error::new(io::ErrorKind::ConnectionAborted, "aborted");
    let mut connections = vec![Err(failure)].into_iter();
    let result = http::serve_connections(&mut connections, None, None);
    assert_eq!(
        result.err().map(|error| error.kind()),
        Some(io::ErrorKind::ConnectionAborted)
    );
}

#[test]
fn connections_share_the_datastore() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let mut first = TcpStream::connect(address)?;
    first.set_read_timeout(Some(READ_TIMEOUT))?;
    first.write_all(&post(
        "/api/v0/exec",
        "NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE 'tok' UPDATE",
    ))?;

    let server_datastore = Arc::clone(&datastore);
    let server = thread::spawn(move || http::serve(&listener, Some(2), Some(&server_datastore)));

    let mut first_response = String::new();
    let first_result = first.read_to_string(&mut first_response);
    drop(first);

    let mut second = TcpStream::connect(address)?;
    second.set_read_timeout(Some(READ_TIMEOUT))?;
    let second_write_result = second.write_all(&post(
        "/api/v0/exec",
        "[ 'tok' 'cpu' { } 9 9 ] FETCH 0 GET VALUES",
    ));
    let mut second_response = String::new();
    let second_result = if second_write_result.is_ok() {
        Some(second.read_to_string(&mut second_response))
    } else {
        None
    };
    drop(second);

    let server_result = server.join().map_err(|_| ServerThreadPanicked)?;
    server_result?;
    first_result?;
    second_write_result?;
    if let Some(second_result) = second_result {
        second_result?;
    }

    assert_eq!(response_parts(&first_response)?, ("HTTP/1.1 200 OK", "[]"));
    assert_eq!(
        response_parts(&second_response)?,
        ("HTTP/1.1 200 OK", "[[5]]")
    );
    assert!(first_response.contains("X-Warp10-Fetched: 0\r\n"));
    assert!(second_response.contains("X-Warp10-Fetched: 1\r\n"));
    Ok(())
}
