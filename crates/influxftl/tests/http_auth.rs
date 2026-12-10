// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public-API tests of HTTP endpoint bearer authentication.

use std::error::Error;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use influxftl::host::{CAPADD_TOKENS_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::{HostConfig, http};

const ENDPOINT_TOKEN: &str = "high_entropy-token+/==";

fn config_with_token(token: &str) -> Result<HostConfig, Box<dyn Error>> {
    Ok(HostConfig::from_lookup(&|name| {
        (name == HTTP_BEARER_TOKEN_VARIABLE).then(|| OsString::from(token))
    })?)
}

fn config_with_token_and_capability(token: &str) -> Result<HostConfig, Box<dyn Error>> {
    Ok(HostConfig::from_lookup(&|name| match name {
        HTTP_BEARER_TOKEN_VARIABLE => Some(OsString::from(token)),
        CAPADD_TOKENS_VARIABLE => Some(OsString::from(
            r#"{"capability-secret":{".cap:testing":"enabled"}}"#,
        )),
        _ => None,
    })?)
}

fn post(path: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn exchange(host_config: HostConfig, request: &[u8]) -> Result<String, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let destination = listener.local_addr()?;
    exchange_on(listener, destination, host_config, request)
}

fn exchange_on(
    listener: TcpListener,
    destination: SocketAddr,
    host_config: HostConfig,
    request: &[u8],
) -> Result<String, Box<dyn Error>> {
    let mut client = TcpStream::connect(destination)?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    client.write_all(request)?;

    let server =
        thread::spawn(move || http::serve_with_config(&listener, Some(1), None, &host_config));
    let mut response = String::new();
    let response_result = client.read_to_string(&mut response);
    let server_result = server
        .join()
        .map_err(|_| std::io::Error::other("the HTTP server thread panicked"))
        .and_then(|result| result);
    response_result?;
    server_result?;
    Ok(response)
}

#[test]
fn invalid_or_duplicate_credentials_receive_a_bearer_challenge() -> Result<(), Box<dyn Error>> {
    let config = config_with_token(ENDPOINT_TOKEN)?;
    for authorization in [
        "",
        "Authorization: Basic wrong\r\n",
        "Authorization: Bearer\r\n",
        "Authorization: Bearer wrong\r\n",
        "Authorization: Bearer token with spaces\r\n",
        "Authorization: Bearer high_entropy-token+/==\r\nAuthorization: Bearer high_entropy-token+/==\r\n",
    ] {
        let response = exchange(config.clone(), &post("/api/v0/exec", authorization, "1"))?;
        assert!(
            response.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "invalid credentials should be rejected with 401: {response}"
        );
        assert!(
            response.contains("WWW-Authenticate: Bearer\r\n"),
            "a rejected request should receive a bearer challenge: {response}"
        );
    }
    Ok(())
}

#[test]
fn preflight_bypasses_bearer_authentication_and_body_decoding() -> Result<(), Box<dyn Error>> {
    let config = config_with_token(ENDPOINT_TOKEN)?;
    let valid_auth =
        format!("Authorization: Bearer {ENDPOINT_TOKEN}\r\nCookie: session=cookie-secret\r\n");
    for path in [
        "/api/v0/exec",
        "/api/v0/exec/value=%FF?x=1",
        "/api/v0/check",
        "/missing",
    ] {
        for authorization in [
            "",
            "Authorization: Bearer wrong\r\n",
            "Authorization: Bearer wrong\r\nAuthorization: Bearer wrong\r\n",
            valid_auth.as_str(),
        ] {
            let request = format!(
                "OPTIONS {path} HTTP/1.1\r\nHost: x\r\nOrigin: https://example.org\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization\r\n{authorization}Content-Length: 1024\r\nContent-Encoding: gzip\r\n\r\n"
            );
            let response = exchange(config.clone(), request.as_bytes())?;
            assert!(
                response.starts_with("HTTP/1.1 200 OK\r\n"),
                "{path}: {response}"
            );
            assert!(
                response.contains("Access-Control-Allow-Methods: OPTIONS,POST,GET\r\n"),
                "{response}"
            );
            assert!(response.contains("Access-Control-Allow-Headers: X-Warp10-Token,X-Warp10-WarpScriptSession,Access-Control-Request-Private-Network\r\n"), "{response}");
            assert!(!response.contains("WWW-Authenticate:"), "{response}");
            assert!(
                !response.contains("Access-Control-Allow-Credentials:"),
                "{response}"
            );
            assert!(!response.contains(ENDPOINT_TOKEN), "{response}");
            assert!(!response.contains("cookie-secret"), "{response}");
            assert!(
                response.ends_with("Content-Length: 0\r\nConnection: close\r\n\r\n"),
                "{response}"
            );
        }
    }
    Ok(())
}

#[test]
fn unsafe_preflight_framing_is_rejected_with_bearer_authentication() -> Result<(), Box<dyn Error>> {
    let config = config_with_token(ENDPOINT_TOKEN)?;
    for headers in [
        "Content-Length: 0\r\nContent-Length: 1\r\n",
        "Transfer-Encoding: gzip, chunked\r\nContent-Length: 0\r\n",
    ] {
        for path in ["/api/v0/exec", "/missing"] {
            let request = format!("OPTIONS {path} HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
            let response = exchange(config.clone(), request.as_bytes())?;
            assert!(!response.starts_with("HTTP/1.1 200"), "{response}");
            assert!(
                !response.contains("Access-Control-Allow-Origin:"),
                "{response}"
            );
        }
    }
    Ok(())
}

#[test]
fn preflight_headers_never_authorize_script_execution() -> Result<(), Box<dyn Error>> {
    let config = config_with_token(ENDPOINT_TOKEN)?;
    for path in ["/api/v0/exec", "/api/v0/exec/value=1?x=1"] {
        let request = post(
            path,
            "Origin: https://example.org\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization\r\n",
            "1 2 +",
        );
        let response = exchange(config.clone(), &request)?;
        assert!(
            response.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "{response}"
        );
        assert!(
            response.contains("WWW-Authenticate: Bearer\r\n"),
            "{response}"
        );
        assert!(!response.contains("[3]"), "{response}");
    }
    Ok(())
}

#[test]
fn invalid_credentials_are_rejected_before_the_body_is_read() -> Result<(), Box<dyn Error>> {
    let response = exchange(
        config_with_token(ENDPOINT_TOKEN)?,
        b"POST /api/v0/exec HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer wrong\r\nContent-Length: 1024\r\n\r\n",
    )?;
    assert!(
        response.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
        "invalid credentials should be rejected without a request body: {response}"
    );
    assert!(
        response.contains("WWW-Authenticate: Bearer\r\n"),
        "an early authentication rejection should include a bearer challenge: {response}"
    );
    Ok(())
}

#[test]
fn a_valid_bearer_credential_authorizes_a_non_loopback_listener() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("0.0.0.0:0")?;
    let port = listener.local_addr()?.port();
    let destination = SocketAddr::from(([127, 0, 0, 1], port));
    let request = post(
        "/api/v0/exec",
        &format!("Authorization: bEaReR   {ENDPOINT_TOKEN}\r\n"),
        "1 2 +",
    );
    let response = exchange_on(
        listener,
        destination,
        config_with_token(ENDPOINT_TOKEN)?,
        &request,
    )?;
    assert!(
        response.starts_with("HTTP/1.1 200 OK\r\n"),
        "the valid credential should authorize execution: {response}"
    );
    assert!(response.ends_with("\r\n\r\n[3]"), "{response}");
    Ok(())
}

#[test]
fn endpoint_authentication_does_not_grant_a_warpscript_capability() -> Result<(), Box<dyn Error>> {
    let request = post(
        "/api/v0/exec",
        &format!(
            "Authorization: Bearer {ENDPOINT_TOKEN}\r\nX-Warp10-Capabilities: {ENDPOINT_TOKEN}\r\n"
        ),
        &format!("'{ENDPOINT_TOKEN}' CAPADD"),
    );
    let response = exchange(config_with_token(ENDPOINT_TOKEN)?, &request)?;
    assert!(
        response.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "endpoint authentication must not resolve a script token: {response}"
    );
    assert!(
        response.contains("invalid token."),
        "the unconfigured capability token should remain unresolved: {response}"
    );
    Ok(())
}

#[test]
fn health_remains_public_when_execution_authentication_is_configured() -> Result<(), Box<dyn Error>>
{
    let response = exchange(
        config_with_token(ENDPOINT_TOKEN)?,
        b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n",
    )?;
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.ends_with("\r\n\r\nok"), "{response}");
    Ok(())
}

#[test]
fn warp10_check_remains_public_when_execution_authentication_is_configured()
-> Result<(), Box<dyn Error>> {
    let response = exchange(
        config_with_token(ENDPOINT_TOKEN)?,
        b"GET /api/v0/check HTTP/1.1\r\nHost: x\r\n\r\n",
    )?;
    assert!(
        response.starts_with("HTTP/1.1 200 OK\r\n"),
        "the Warp 10 check endpoint should remain public: {response}"
    );
    assert!(response.ends_with("\r\n\r\n"), "{response}");
    Ok(())
}

#[test]
fn sensitive_request_headers_are_never_exposed_to_scripts() -> Result<(), Box<dyn Error>> {
    let headers = format!(
        "Authorization: Bearer {ENDPOINT_TOKEN}\r\nCookie: session=cookie-secret\r\nProxy-Authorization: Basic proxy-secret\r\nX-Warp10-Capabilities: capability-secret\r\nX-Warp10-Expose-Headers: requestHeaders\r\nX-Visible: visible-value\r\n"
    );
    let response = exchange(
        config_with_token_and_capability(ENDPOINT_TOKEN)?,
        &post("/api/v0/exec", &headers, "$requestHeaders"),
    )?;
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    for secret in [
        ENDPOINT_TOKEN,
        "cookie-secret",
        "proxy-secret",
        "capability-secret",
    ] {
        assert!(
            !response.contains(secret),
            "the exposed header map must not contain sensitive value {secret:?}: {response}"
        );
    }
    assert!(
        response.contains("visible-value"),
        "ordinary headers remain visible: {response}"
    );
    Ok(())
}

#[test]
fn a_non_loopback_listener_requires_a_bearer_credential() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("0.0.0.0:0")?;
    let error = http::serve_with_config(&listener, Some(1), None, &HostConfig::default())
        .err()
        .ok_or_else(|| {
            std::io::Error::other("an unauthenticated wildcard listener was accepted")
        })?;
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains(HTTP_BEARER_TOKEN_VARIABLE));
    Ok(())
}
