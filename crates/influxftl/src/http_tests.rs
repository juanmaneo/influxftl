// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Tests of the execution endpoint.

use std::ffi::OsString;
use std::io::{self, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

use crate::HostConfig;
use crate::host::{CAPABILITIES_VARIABLE, CAPADD_TOKENS_VARIABLE};

use super::{Rejection, handle, handle_configured, serve, serve_connections};

/// A connection: the request to read, the answer written (which fails after `writes` calls).
struct Fake {
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
    writes: Option<usize>,
}

impl Fake {
    fn new(request: &[u8]) -> Fake {
        Fake {
            input: Cursor::new(request.to_vec()),
            output: Vec::new(),
            writes: None,
        }
    }
}

impl Read for Fake {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.input.read(buf)
    }
}

impl Write for Fake {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.writes {
            Some(0) => Err(io::Error::new(io::ErrorKind::BrokenPipe, "client gone")),
            other => {
                if let Some(left) = other {
                    *left -= 1;
                }
                self.output.extend_from_slice(buf);
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The answer to a request, as text.
fn answer(request: &[u8]) -> String {
    let mut fake = Fake::new(request);
    handle(&mut fake, None).expect("the connection should not fail");
    String::from_utf8(fake.output).expect("the answer is UTF-8")
}

fn answer_with_config(request: &[u8], host_config: &HostConfig) -> String {
    let mut fake = Fake::new(request);
    handle_configured(&mut fake, None, host_config).expect("the connection should not fail");
    String::from_utf8(fake.output).expect("the answer is UTF-8")
}

fn capability_host_config() -> HostConfig {
    HostConfig::from_lookup(&|name| match name {
        CAPABILITIES_VARIABLE => Some(OsString::from(r#"{"shared":"host"}"#)),
        CAPADD_TOKENS_VARIABLE => Some(OsString::from(
            r#"{"first":{".cap:first":"first",".cap:shared":"token"},"second":{".cap:other":"second"}}"#,
        )),
        _ => None,
    })
    .expect("the capability configuration should be valid")
}

fn post_with_capabilities(body: &str, capabilities: &str) -> Vec<u8> {
    format!(
        "POST /api/v0/exec HTTP/1.1\r\nHost: x\r\nX-Warp10-Capabilities: {capabilities}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn post_exposing_headers(body: &str) -> Vec<u8> {
    format!(
        "POST /api/v0/exec HTTP/1.1\r\nHost: x\r\nX-Warp10-Expose-Headers: requestHeaders\r\nX-Test: one\r\nx-test: two\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// The status line and the body of an answer.
fn status_and_body(answer: &str) -> (&str, &str) {
    let (head, body) = answer.split_once("\r\n\r\n").expect("a head and a body");
    (head.lines().next().expect("a status line"), body)
}

fn post(path: &str, body: &str) -> Vec<u8> {
    format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn post_gzip(path: &str, body: &[u8], gzip_header: &str) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(body)
        .expect("the gzip body should be written");
    let compressed = encoder.finish().expect("the gzip body should be finished");
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\n{gzip_header}\r\nContent-Length: {}\r\n\r\n",
        compressed.len()
    )
    .into_bytes();
    request.extend_from_slice(&compressed);
    request
}

#[test]
fn a_script_is_run_and_the_stack_answered() {
    let text = answer(&post("/api/v0/exec", "1 2 +"));
    let (status, body) = status_and_body(&text);
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(body, "[3]");
    assert!(
        text.contains("Content-Type: application/json;charset=utf-8\r\n"),
        "{text}"
    );
    assert!(text.contains("X-Warp10-Ops: 3\r\n"), "{text}");
    assert!(text.contains("X-Warp10-Fetched: 0\r\n"), "{text}");
    assert!(text.contains("X-Warp10-Elapsed: "), "{text}");
    assert!(
        text.contains("Access-Control-Allow-Origin: *\r\n"),
        "{text}"
    );
    assert!(text.contains("X-Warp10-Timeunit: 1000000\r\n"), "{text}");
    assert!(
        text.contains(
            "Access-Control-Expose-Headers: X-Warp10-Elapsed, X-Warp10-Ops, X-Warp10-Fetched, X-Warp10-Timeunit\r\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("Content-Length: 3\r\nConnection: close\r\n"),
        "{text}"
    );
}

#[test]
fn warp10_lines_header_adds_section_context_to_body_lines() {
    let body = "1\nDROP DROP";
    let request = format!(
        "POST /api/v0/exec HTTP/1.1\r\nHost: x\r\nX-Warp10-Lines: false\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let text = answer(request.as_bytes());
    assert!(
        text.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "{text}"
    );
    assert!(text.contains("X-Warp10-Error-Line: 2\r\n"), "{text}");
    assert!(
        text.contains(
            "X-Warp10-Error-Message: Exception at 'DROP =>DROP<=' in section [Line #2] (Empty stack.)\r\n"
        ),
        "{text}"
    );
}

#[test]
fn script_headers_are_returned_and_exposed_to_cross_origin_clients() {
    let text = answer(&post(
        "/api/v0/exec",
        "'X-Trace' 'abc' HEADER 'X-Count' 42 HEADER 1",
    ));
    assert_eq!(status_and_body(&text), ("HTTP/1.1 200 OK", "[1]"));
    assert!(text.contains("X-Trace: abc\r\n"), "{text}");
    assert!(text.contains("X-Count: 42\r\n"), "{text}");
    assert!(
        text.contains("Access-Control-Expose-Headers: X-Trace,X-Count\r\n"),
        "{text}"
    );
}

#[test]
fn script_headers_are_returned_when_the_script_fails() {
    let text = answer(&post(
        "/api/v0/exec",
        "'X-Trace' 'kept' HEADER\n1 DROP DROP",
    ));
    assert!(
        text.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "{text}"
    );
    assert!(text.contains("X-Trace: kept\r\n"), "{text}");
    assert!(
        text.contains("Access-Control-Expose-Headers: X-Trace\r\n"),
        "{text}"
    );
}

#[test]
fn removing_the_last_script_header_still_exposes_an_empty_header_list() {
    let text = answer(&post(
        "/api/v0/exec",
        "'X-Trace' 'gone' HEADER 'X-Trace' NULL HEADER",
    ));
    assert!(!text.contains("X-Trace: gone\r\n"), "{text}");
    assert!(
        text.contains("Access-Control-Expose-Headers: \r\n"),
        "{text}"
    );
}

#[test]
fn invalid_or_reserved_script_headers_are_not_written() {
    let text = answer(&post(
        "/api/v0/exec",
        "'X-Bad: Injected' 'bad' HEADER 'X-Warp10-Ops' 'forged' HEADER 1",
    ));
    assert!(!text.contains("X-Bad: Injected: bad\r\n"), "{text}");
    assert!(!text.contains("X-Warp10-Ops: forged\r\n"), "{text}");
    assert_eq!(text.matches("X-Warp10-Ops:").count(), 1, "{text}");
    assert!(!super::valid_header_content("bad\r\nInjected: yes"));
    assert!(!super::valid_header_name("X-Bad: Injected"));
}

#[test]
fn capability_header_adds_tokens_without_overriding_host_capabilities() {
    let request = post_with_capabilities(
        "'first' CAPGET 'other' CAPGET 'shared' CAPGET",
        "first, second,",
    );
    let text = answer_with_config(&request, &capability_host_config());
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 200 OK", r#"["host","second","first"]"#)
    );
}

#[test]
fn null_capdel_preserves_host_defaults_from_the_request_context() {
    let request = post_with_capabilities("NULL CAPDEL NULL CAPGET", "first, second,");
    let text = answer_with_config(&request, &capability_host_config());
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 200 OK", r#"[{"shared":"host"}]"#)
    );
}

#[test]
fn expose_headers_stores_case_insensitive_request_headers_as_value_lists() {
    let text = answer(&post_exposing_headers("$requestHeaders 'X-Test' GET"));
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 200 OK", r#"[["one","two"]]"#)
    );
}

#[test]
fn exec_path_parameters_decode_and_store_values_before_the_body() {
    let request = post(
        "/api/v0/exec/sum=40+2+%2B/text=%27hello+world%27?ignored=yes",
        "$sum $text",
    );
    let text = answer(&request);
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 200 OK", r#"["hello world",42]"#)
    );
}

#[test]
fn exec_path_parameters_must_be_symbol_definitions() {
    let text = answer(&post("/api/v0/exec/missing", "1"));
    assert_eq!(
        status_and_body(&text),
        (
            "HTTP/1.1 400 Bad Request",
            "each path parameter must be symbol=script"
        )
    );
}

#[test]
fn exec_path_parameters_reject_invalid_url_encoding() {
    let text = answer(&post("/api/v0/exec/value=%Q0", "$value"));
    assert_eq!(
        status_and_body(&text),
        (
            "HTTP/1.1 400 Bad Request",
            "invalid URL encoding in path parameter"
        )
    );
}

#[test]
fn exec_path_parameter_script_must_leave_one_value() {
    let text = answer(&post("/api/v0/exec/empty=1+DROP", "$empty"));
    assert_eq!(
        status_and_body(&text),
        (
            "HTTP/1.1 500 Internal Server Error",
            "Each symbol definition must output one element."
        )
    );
}

#[test]
fn exec_appends_a_named_export_to_the_result_stack() {
    let text = answer(&post("/api/v0/exec", "42 'answer' STORE 'answer' EXPORT"));
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 200 OK", r#"[{"answer":42}]"#)
    );
}

#[test]
fn exec_exports_only_the_requested_symbols_and_uses_null_for_missing_symbols() {
    let text = answer(&post(
        "/api/v0/exec",
        "42 'answer' STORE [ 'answer' 'missing' ] EXPORT",
    ));
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 200 OK", r#"[{"answer":42,"missing":null}]"#)
    );
}

#[test]
fn exec_exports_all_symbols_when_export_receives_null() {
    let text = answer(&post("/api/v0/exec", "42 'answer' STORE [ NULL ] EXPORT"));
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 200 OK", r#"[{"answer":42}]"#)
    );
}

#[test]
fn an_unrecognized_capability_header_token_fails_execution() {
    let request = post_with_capabilities("'other' CAPGET", "not-configured");
    let text = answer_with_config(&request, &capability_host_config());
    let (status, body) = status_and_body(&text);
    assert_eq!(status, "HTTP/1.1 500 Internal Server Error");
    assert_eq!(body, "invalid token.");
}

#[test]
fn a_gzip_encoded_script_is_decompressed_before_execution() {
    let text = answer(&post_gzip(
        "/api/v0/exec",
        b"40 2 +",
        "Content-Type: application/gzip",
    ));
    assert_eq!(status_and_body(&text), ("HTTP/1.1 200 OK", "[42]"));
}

#[test]
fn a_gzip_content_encoding_is_also_decoded() {
    let text = answer(&post_gzip(
        "/api/v0/exec",
        b"40 2 +",
        "Content-Encoding: gzip",
    ));
    assert_eq!(status_and_body(&text), ("HTTP/1.1 200 OK", "[42]"));
}

#[test]
fn a_malformed_gzip_body_is_refused() {
    let text = answer(
        b"POST /api/v0/exec HTTP/1.1\r\nContent-Encoding: gzip\r\nContent-Length: 3\r\n\r\nbad",
    );
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 400 Bad Request", "invalid gzip request body")
    );
}

#[test]
fn an_unsupported_content_encoding_is_refused() {
    let text =
        answer(b"POST /api/v0/exec HTTP/1.1\r\nContent-Encoding: br\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(
        status_and_body(&text),
        (
            "HTTP/1.1 415 Unsupported Media Type",
            "unsupported Content-Encoding 'br'"
        )
    );
}

#[test]
fn a_script_that_fails_is_answered_with_its_line_and_message() {
    let text = answer(&post("/api/v0/exec", "1\nDROP DROP"));
    let (status, body) = status_and_body(&text);
    assert_eq!(status, "HTTP/1.1 500 Internal Server Error");
    assert!(body.contains("Empty stack."), "{body}");
    assert!(
        text.contains("Access-Control-Allow-Origin: *\r\n"),
        "{text}"
    );
    assert!(text.contains("X-Warp10-Timeunit: 1000000\r\n"), "{text}");
    assert!(text.contains("X-Warp10-Ops: "), "{text}");
    assert!(text.contains("X-Warp10-Fetched: 0\r\n"), "{text}");
    assert!(text.contains("X-Warp10-Elapsed: "), "{text}");
    assert!(text.contains("X-Warp10-Error-Line: 2\r\n"), "{text}");
    assert!(
        text.contains("X-Warp10-Error-Message: Exception at '"),
        "{text}"
    );
    assert!(
        text.contains(
            "Access-Control-Expose-Headers: X-Warp10-Error-Line,X-Warp10-Error-Message\r\n"
        ),
        "{text}"
    );
}

#[test]
fn a_failure_without_a_line_reports_line_zero() {
    let text = answer(&post("/api/v0/exec", "<% 1"));
    assert!(text.starts_with("HTTP/1.1 500 "), "{text}");
    assert!(text.contains("X-Warp10-Error-Line: 0\r\n"), "{text}");
    assert!(
        text.contains("X-Warp10-Error-Message: Unbalanced <% construct.\r\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "Access-Control-Expose-Headers: X-Warp10-Error-Line,X-Warp10-Error-Message\r\n"
        ),
        "{text}"
    );
}

#[test]
fn a_message_on_several_lines_is_a_header_on_one() {
    let text = answer(&post("/api/v0/exec", "'a\nb' MSGFAIL"));
    // The script is cut in lines: the first one fails on the unknown function.
    assert!(text.starts_with("HTTP/1.1 500 "), "{text}");
    let message = text
        .lines()
        .find(|line| line.starts_with("X-Warp10-Error-Message: "))
        .expect("the message header");
    assert!(!message.contains('\n'), "{message}");
}

#[test]
fn a_script_that_is_not_utf8_is_refused() {
    let mut request = b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 2\r\n\r\n".to_vec();
    request.extend_from_slice(&[0xff, 0xfe]);
    let text = answer(&request);
    let (status, body) = status_and_body(&text);
    assert_eq!(status, "HTTP/1.1 400 Bad Request");
    assert_eq!(body, "the script is not UTF-8");
}

#[test]
fn a_request_without_a_body_runs_the_empty_script() {
    let text = answer(b"POST /api/v0/exec HTTP/1.1\r\n\r\n");
    assert_eq!(status_and_body(&text).1, "[]");
}

#[test]
fn health_and_unknown_paths() {
    let text = answer(b"GET /health HTTP/1.1\r\n\r\n");
    assert_eq!(status_and_body(&text), ("HTTP/1.1 200 OK", "ok"));
    let text = answer(b"POST /health HTTP/1.1\r\n\r\n");
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 405 Method Not Allowed", "method not allowed")
    );
    let text = answer(b"GET /api/v0/exec HTTP/1.1\r\n\r\n");
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 405 Method Not Allowed", "method not allowed")
    );
    let text = answer(b"GET /elsewhere HTTP/1.1\r\n\r\n");
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 404 Not Found", "not found")
    );
}

#[test]
fn requests_that_are_not_http_are_refused() {
    for request in [
        &b"GET /health\r\n\r\n"[..],
        b"GET /health HTTP/1.1 more\r\n\r\n",
        b"GET /health SPDY/3\r\n\r\n",
        b"GET /health HTTP/1.1\r\nno colon here\r\n\r\n",
        b"GET /health HTTP/1.1\r\nHost: x",
        b"",
    ] {
        let text = answer(request);
        assert_eq!(
            status_and_body(&text),
            ("HTTP/1.1 400 Bad Request", "malformed request"),
            "{}",
            String::from_utf8_lossy(request)
        );
    }
}

#[test]
fn a_head_that_is_too_large_is_refused() {
    let request = format!(
        "GET /health HTTP/1.1\r\nX-Long: {}\r\n\r\n",
        "a".repeat(70_000)
    );
    let text = answer(request.as_bytes());
    assert_eq!(
        status_and_body(&text),
        (
            "HTTP/1.1 431 Request Header Fields Too Large",
            "request head too large"
        )
    );
}

#[test]
fn a_length_that_is_not_a_number_is_refused() {
    let text = answer(b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: many\r\n\r\n");
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 400 Bad Request", "invalid Content-Length 'many'")
    );
}

#[test]
fn a_body_that_is_too_large_is_refused() {
    let text = answer(b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 99999999999\r\n\r\n");
    assert_eq!(
        status_and_body(&text),
        ("HTTP/1.1 413 Payload Too Large", "request body too large")
    );
}

#[test]
fn a_body_in_chunks_is_refused() {
    let text = answer(b"POST /api/v0/exec HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n");
    assert_eq!(
        status_and_body(&text),
        (
            "HTTP/1.1 411 Length Required",
            "chunked requests are not supported: send a Content-Length"
        )
    );
    // Another encoding is not chunked.
    let text = answer(b"POST /api/v0/exec HTTP/1.1\r\nTransfer-Encoding: identity\r\n\r\n");
    assert_eq!(status_and_body(&text).1, "[]");
}

/// A connection that cannot be read.
struct Unreadable;

impl Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
    }
}

impl Write for Unreadable {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_connection_that_cannot_be_read_fails() {
    let err = handle(&mut Unreadable, None).expect_err("the connection was reset");
    assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn a_connection_that_ends_in_the_body_fails() {
    let mut fake = Fake::new(b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc");
    let err = handle(&mut fake, None).expect_err("the body is cut");
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn a_connection_that_cannot_be_written_fails() {
    for writes in 0.. {
        let mut fake = Fake::new(b"GET /health HTTP/1.1\r\n\r\n");
        fake.writes = Some(writes);
        match handle(&mut fake, None) {
            Ok(()) => {
                // Every write could be done: the answer has been written whole.
                assert!(writes > 4, "{writes}");
                break;
            }
            Err(err) => assert_eq!(err.kind(), io::ErrorKind::BrokenPipe, "{writes}"),
        }
    }
}

#[test]
fn rejections_have_a_status() {
    assert_eq!(Rejection::NotUtf8.to_string(), "the script is not UTF-8");
}

#[test]
fn a_listener_serves_its_connections() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("an address");
    let server = thread::spawn(move || serve(&listener, Some(2), None));
    let mut answers = Vec::new();
    for script in ["1", "'a' 'b'"] {
        let mut client = TcpStream::connect(address).expect("the server should accept");
        write!(
            client,
            "POST /api/v0/exec HTTP/1.1\r\nContent-Length: {}\r\n\r\n{script}",
            script.len()
        )
        .expect("the request should be sent");
        let mut text = String::new();
        client
            .read_to_string(&mut text)
            .expect("the answer should be read");
        answers.push(status_and_body(&text).1.to_owned());
    }
    server
        .join()
        .expect("the server should not panic")
        .expect("the connections should be accepted");
    assert_eq!(answers, ["[1]", "[\"b\",\"a\"]"]);
}

#[test]
fn a_client_that_goes_away_does_not_stop_the_server() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("an address");
    let server = thread::spawn(move || serve(&listener, Some(1), None));
    let mut client = TcpStream::connect(address).expect("the server should accept");
    client
        .write_all(b"POST /api/v0/exec HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc")
        .expect("the request should be sent");
    drop(client);
    server
        .join()
        .expect("the server should not panic")
        .expect("the connection should be accepted");
}

#[test]
fn a_connection_that_cannot_be_accepted_stops_the_server() {
    let failing = io::Error::new(io::ErrorKind::ConnectionAborted, "aborted");
    let err = serve_connections(&mut vec![Err(failing)].into_iter(), None, None)
        .expect_err("the connection failed");
    assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
}

#[test]
fn the_connections_share_the_datastore() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("an address");
    let datastore: std::sync::Arc<dyn warpscript::datastore::Datastore> =
        std::sync::Arc::new(warpscript::datastore::MemoryDatastore::new());
    let server = thread::spawn(move || serve(&listener, Some(2), Some(&datastore)));
    let mut answers = Vec::new();
    let mut fetched_headers = Vec::new();
    for script in [
        "NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE 'tok' UPDATE",
        "[ 'tok' 'cpu' { } 9 9 ] FETCH 0 GET VALUES",
    ] {
        let mut client = TcpStream::connect(address).expect("the server should accept");
        write!(
            client,
            "POST /api/v0/exec HTTP/1.1\r\nContent-Length: {}\r\n\r\n{script}",
            script.len()
        )
        .expect("the request should be sent");
        let mut text = String::new();
        client
            .read_to_string(&mut text)
            .expect("the answer should be read");
        answers.push(status_and_body(&text).1.to_owned());
        fetched_headers.push(
            text.lines()
                .find(|line| line.starts_with("X-Warp10-Fetched: "))
                .expect("the fetched-count header")
                .to_owned(),
        );
    }
    server
        .join()
        .expect("the server should not panic")
        .expect("the connections should be accepted");
    assert_eq!(answers, ["[]", "[[5]]"]);
    assert_eq!(
        fetched_headers,
        ["X-Warp10-Fetched: 0", "X-Warp10-Fetched: 1"]
    );
}
