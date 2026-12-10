// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public-API tests of Warp 10 HTTP endpoint behavior.

use std::error::Error;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use influxftl::http;

fn post(path: &str, body: &str) -> Vec<u8> {
    format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn exchange(request: &[u8]) -> Result<String, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let destination = listener.local_addr()?;
    let mut client = TcpStream::connect(destination)?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    client.write_all(request)?;

    let server = thread::spawn(move || http::serve(&listener, Some(1), None));
    let mut response = String::new();
    let response_result = client.read_to_string(&mut response);
    let server_result = server
        .join()
        .map_err(|_| io::Error::other("the HTTP server thread panicked"))
        .and_then(|result| result);
    response_result?;
    server_result?;
    Ok(response)
}

fn response_parts(response: &str) -> Result<(&str, &str), Box<dyn Error>> {
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .ok_or_else(|| io::Error::other("the HTTP response has no header/body separator"))?;
    let status = headers
        .lines()
        .next()
        .ok_or_else(|| io::Error::other("the HTTP response has no status line"))?;
    Ok((status, body))
}

#[test]
fn check_matches_warp10_for_methods_queries_and_preflight() -> Result<(), Box<dyn Error>> {
    for method in ["GET", "POST", "HEAD", "DELETE"] {
        let request = format!(
            "{method} /api/v0/check?probe=1 HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n"
        );
        let response = exchange(request.as_bytes())?;
        assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", ""));
        assert!(!response.contains("Access-Control-Allow-Origin:"));
    }

    let response = exchange(b"OPTIONS /api/v0/check HTTP/1.1\r\nHost: x\r\n\r\n")?;
    assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", ""));
    for header in [
        "Access-Control-Allow-Origin: *\r\n",
        "Access-Control-Allow-Private-Network: true\r\n",
        "Access-Control-Allow-Methods: OPTIONS,POST,GET\r\n",
        "Access-Control-Allow-Headers: X-Warp10-Token,X-Warp10-WarpScriptSession,Access-Control-Request-Private-Network\r\n",
        "Access-Control-Max-Age: 2592000\r\n",
    ] {
        assert!(response.contains(header), "missing {header:?}: {response}");
    }
    let response = exchange(b"GET /api/v0/check/ HTTP/1.1\r\nHost: x\r\n\r\n")?;
    assert_eq!(response_parts(&response)?.0, "HTTP/1.1 404 Not Found");
    Ok(())
}

#[test]
fn options_returns_the_warp10_preflight_for_every_target() -> Result<(), Box<dyn Error>> {
    for path in [
        "/api/v0/exec",
        "/api/v0/exec/bad=%FF?probe=1",
        "/api/v0/check?probe=1",
        "/api/v0/check/",
        "/health",
        "/missing",
        "*",
    ] {
        for headers in [
            "",
            "Origin: https://example.org\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization,content-type,x-custom\r\nAccess-Control-Request-Private-Network: true\r\n",
            "Origin: null\r\nAccess-Control-Request-Method: DELETE\r\n",
        ] {
            let request = format!("OPTIONS {path} HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
            let response = exchange(request.as_bytes())?;
            assert_eq!(
                response_parts(&response)?,
                ("HTTP/1.1 200 OK", ""),
                "{path}"
            );
            let cors_headers: Vec<&str> = response
                .lines()
                .filter(|line| line.starts_with("Access-Control-"))
                .collect();
            assert_eq!(
                cors_headers,
                [
                    "Access-Control-Allow-Origin: *",
                    "Access-Control-Allow-Private-Network: true",
                    "Access-Control-Allow-Methods: OPTIONS,POST,GET",
                    "Access-Control-Allow-Headers: X-Warp10-Token,X-Warp10-WarpScriptSession,Access-Control-Request-Private-Network",
                    "Access-Control-Max-Age: 2592000",
                ],
                "preflight must use the fixed Warp 10 policy for {path}"
            );
            assert!(response.contains("Content-Length: 0\r\nConnection: close\r\n"));
        }
    }
    Ok(())
}

#[test]
fn options_ignores_request_bodies_and_content_encodings() -> Result<(), Box<dyn Error>> {
    for content_headers in [
        "Content-Encoding: gzip\r\n",
        "Content-Encoding: br\r\n",
        "Content-Type: application/gzip\r\n",
    ] {
        let request = format!(
            "OPTIONS /api/v0/exec HTTP/1.1\r\nHost: x\r\n{content_headers}Content-Length: 5\r\n\r\n1 2 +"
        );
        let response = exchange(request.as_bytes())?;
        assert_eq!(response_parts(&response)?, ("HTTP/1.1 200 OK", ""));
        assert!(!response.contains("X-Warp10-Ops:"), "{response}");
    }
    Ok(())
}

#[test]
fn options_rejects_invalid_or_ambiguous_framing() -> Result<(), Box<dyn Error>> {
    for (headers, expected_status) in [
        (
            "Content-Length: not-a-number\r\n",
            "HTTP/1.1 400 Bad Request",
        ),
        ("Content-Length: +1\r\n", "HTTP/1.1 400 Bad Request"),
        (
            "Content-Length: 0\r\ncontent-length: 0\r\n",
            "HTTP/1.1 400 Bad Request",
        ),
        (
            "Content-Length: 0\r\nContent-Length: 1\r\n",
            "HTTP/1.1 400 Bad Request",
        ),
        ("Content-Length : 0\r\n", "HTTP/1.1 400 Bad Request"),
        ("X-Invalid: bad\0value\r\n", "HTTP/1.1 400 Bad Request"),
        (
            "Content-Length: 67108865\r\n",
            "HTTP/1.1 413 Payload Too Large",
        ),
        (
            "Transfer-Encoding: chunked\r\n",
            "HTTP/1.1 411 Length Required",
        ),
        (
            "Transfer-Encoding: gzip, chunked\r\n",
            "HTTP/1.1 411 Length Required",
        ),
        (
            "Transfer-Encoding: identity\r\nContent-Length: 0\r\n",
            "HTTP/1.1 411 Length Required",
        ),
    ] {
        let request = format!("OPTIONS /api/v0/exec HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
        let response = exchange(request.as_bytes())?;
        assert_eq!(response_parts(&response)?.0, expected_status, "{headers:?}");
        assert!(
            !response.contains("Access-Control-Allow-Origin:"),
            "{response}"
        );
    }
    Ok(())
}

#[test]
fn non_options_routing_is_unchanged_by_preflight_headers() -> Result<(), Box<dyn Error>> {
    for (method, path, expected_status, expected_body) in [
        ("GET", "/api/v0/check", "HTTP/1.1 200 OK", ""),
        ("GET", "/health", "HTTP/1.1 200 OK", "ok"),
        ("GET", "/missing", "HTTP/1.1 404 Not Found", "not found"),
        (
            "GET",
            "/api/v0/exec",
            "HTTP/1.1 405 Method Not Allowed",
            "method not allowed",
        ),
        ("options", "/missing", "HTTP/1.1 404 Not Found", "not found"),
    ] {
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nOrigin: https://example.org\r\nAccess-Control-Request-Method: POST\r\n\r\n"
        );
        let response = exchange(request.as_bytes())?;
        assert_eq!(response_parts(&response)?, (expected_status, expected_body));
        assert!(
            !response.contains("Access-Control-Allow-Methods:"),
            "{response}"
        );
    }
    Ok(())
}

#[test]
fn exec_accepts_warp10_exposeheaders_and_the_existing_alias() -> Result<(), Box<dyn Error>> {
    let script = "$requestHeaders 'X-Test' GET";
    for header in ["X-Warp10-ExposeHeaders", "x-warp10-expose-headers"] {
        let request = format!(
            "POST /api/v0/exec HTTP/1.1\r\nHost: x\r\n{header}: requestHeaders\r\nX-Test: one\r\nContent-Length: {}\r\n\r\n{script}",
            script.len()
        );
        let response = exchange(request.as_bytes())?;
        assert_eq!(
            response_parts(&response)?,
            ("HTTP/1.1 200 OK", r#"[["one"]]"#),
            "{header} should expose the request headers"
        );
    }
    Ok(())
}

#[test]
fn exec_path_parameters_decode_before_the_script_and_ignore_the_query() -> Result<(), Box<dyn Error>>
{
    let request = post(
        "/api/v0/exec/sum=40+2+%2B/text=%27hello+world%27?ignored=yes",
        "$sum $text",
    );
    let response = exchange(&request)?;
    assert_eq!(
        response_parts(&response)?,
        ("HTTP/1.1 200 OK", r#"["hello world",42]"#)
    );
    Ok(())
}

#[test]
fn exec_path_parameters_reject_malformed_definitions_and_encodings() -> Result<(), Box<dyn Error>> {
    for (path, expected_body) in [
        (
            "/api/v0/exec/missing",
            "each path parameter must be symbol=script",
        ),
        (
            "/api/v0/exec/value=%",
            "invalid URL encoding in path parameter",
        ),
        (
            "/api/v0/exec/value=%0",
            "invalid URL encoding in path parameter",
        ),
        (
            "/api/v0/exec/value=%Q0",
            "invalid URL encoding in path parameter",
        ),
        (
            "/api/v0/exec/value=%FF",
            "invalid URL encoding in path parameter",
        ),
    ] {
        let response = exchange(&post(path, "$value"))?;
        assert_eq!(
            response_parts(&response)?,
            ("HTTP/1.1 400 Bad Request", expected_body)
        );
    }
    Ok(())
}

#[test]
fn exec_path_parameter_scripts_must_leave_exactly_one_value() -> Result<(), Box<dyn Error>> {
    let response = exchange(&post("/api/v0/exec/empty=1+DROP", "$empty"))?;
    assert_eq!(
        response_parts(&response)?,
        (
            "HTTP/1.1 500 Internal Server Error",
            "Each symbol definition must output one element."
        )
    );
    Ok(())
}
