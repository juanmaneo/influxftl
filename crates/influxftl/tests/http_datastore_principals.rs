// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Datastore principals exercised through the configured public HTTP server over TCP.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use influxftl::exec::execute_with_config;
use influxftl::host::{CAPADD_TOKENS_VARIABLE, CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::{HostConfig, http};
use warpscript::datastore::{Datastore, MemoryDatastore};
use warpscript::datastore_auth::AuthorizationError;
use warpscript::encoding::hex_encode;
use warpscript::error::text::TextError;
use warpscript::format::url_encode;
use warpscript::quasar::{QuasarCodec, QuasarError, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug, thiserror::Error)]
enum HttpTestError {
    #[error("the HTTP server thread panicked")]
    ServerPanicked,
    #[error("the HTTP response has no header/body separator")]
    MissingBodySeparator,
    #[error("the HTTP response has no script error message header")]
    MissingErrorHeader,
    #[error("the script unexpectedly succeeded")]
    UnexpectedScriptSuccess,
}

// Public deterministic test credentials, never deployment secrets.
const AES: [u8; 16] = [0; 16];
const HASH: [u8; 16] = [1; 16];
const ENDPOINT_TOKEN: &str = "http-principal-endpoint+/==";
const LEGACY_CAPABILITY: &str = "http-principal-capability";

#[derive(Clone, Copy, Debug)]
enum ScriptLocation {
    Body,
    PathInitializer,
}

fn configured() -> Result<HostConfig, Box<dyn Error>> {
    let properties = serde_json::json!({
        "warp.aes.token": format!("hex:{}", hex_encode(&AES)),
        "warp.hash.token": format!("hex:{}", hex_encode(&HASH)),
        "warp.hash.app": format!("hex:{}", hex_encode(&[2; 16])),
    })
    .to_string();
    let capabilities = serde_json::json!({
        LEGACY_CAPABILITY: {".cap:http-principal": "legacy-grant"},
    })
    .to_string();
    Ok(HostConfig::from_lookup(&|name| match name {
        CONFIG_VARIABLE => Some(OsString::from(&properties)),
        CAPADD_TOKENS_VARIABLE => Some(OsString::from(&capabilities)),
        HTTP_BEARER_TOKEN_VARIABLE => Some(OsString::from(ENDPOINT_TOKEN)),
        _ => None,
    })?)
}

fn writer(owner: u8, producer: u8, application: &str, tenant: &str) -> WriteToken {
    WriteToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        producer_id: vec![producer; 16],
        owner_id: vec![owner; 16],
        app_name: application.into(),
        indices: None,
        labels: Some([("tenant".into(), tenant.into())].into_iter().collect()),
        attributes: None,
    }
}

fn reader(owner: u8, producer: u8, application: &str, tenant: &str) -> ReadToken {
    ReadToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        groovy: None,
        max_fetch_size: None,
        app_name: Some("issuer".into()),
        apps: vec![application.into()],
        owners: vec![vec![owner; 16]],
        producers: vec![vec![producer; 16]],
        billed_id: vec![owner; 16],
        hooks: None,
        attributes: None,
        labels: Some(
            [("tenant".into(), format!("={tenant}"))]
                .into_iter()
                .collect(),
        ),
        dataviz: None,
    }
}

fn unrestricted_reader(codec: &QuasarCodec) -> Result<String, Box<dyn Error>> {
    let mut record = reader(3, 3, "app", "north");
    record.apps.clear();
    record.owners.clear();
    record.producers.clear();
    record.labels = None;
    Ok(codec.encode_read(&record)?)
}

fn exchange(
    host_config: &HostConfig,
    datastore: &Arc<dyn Datastore>,
    headers: &str,
    location: ScriptLocation,
    script: &str,
) -> Result<String, Box<dyn Error>> {
    let (path, body) = match location {
        ScriptLocation::Body => ("/api/v0/exec".to_owned(), script.to_owned()),
        ScriptLocation::PathInitializer => (
            format!("/api/v0/exec/principal={}", url_encode(script)),
            "$principal".to_owned(),
        ),
    };
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {ENDPOINT_TOKEN}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    client.set_write_timeout(Some(Duration::from_secs(5)))?;
    client.write_all(request.as_bytes())?;

    thread::scope(|scope| {
        let server = scope.spawn(move || {
            http::serve_with_config(&listener, Some(1), Some(datastore), host_config)
        });
        let mut response = String::new();
        let response_result = client.read_to_string(&mut response);
        drop(client);
        let server_result = server.join().map_err(|_| {
            io::Error::new(
                io::ErrorKind::ConnectionAborted,
                HttpTestError::ServerPanicked,
            )
        })?;
        server_result?;
        response_result?;
        Ok(response)
    })
}

fn response_body(response: &str) -> Result<&str, io::Error> {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                HttpTestError::MissingBodySeparator,
            )
        })
}

fn assert_stack(response: &str, expected: &serde_json::Value) -> TestResult {
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    let stack: serde_json::Value = serde_json::from_str(response_body(response)?)?;
    assert_eq!(&stack, expected, "{response}");
    Ok(())
}

fn invalid_scripts(codec: &QuasarCodec) -> Result<Vec<(&'static str, String)>, Box<dyn Error>> {
    let mut expired_read = reader(3, 3, "app", "north");
    expired_read.expiry_timestamp = 0;
    let mut expired_write = writer(3, 3, "app", "north");
    expired_write.expiry_timestamp = 0;
    let mut scripts = Vec::new();
    for read_credential in [
        String::new(),
        "malformed-datastore-secret".into(),
        ENDPOINT_TOKEN.into(),
        LEGACY_CAPABILITY.into(),
        codec.encode_read(&expired_read)?,
        codec.encode_write(&writer(3, 3, "app", "north"))?,
    ] {
        scripts.push((
            "FIND",
            format!("[ '{read_credential}' 'cpu' {{}} ] FIND SIZE"),
        ));
        scripts.push((
            "FETCH",
            format!("[ '{read_credential}' 'cpu' {{}} 9 9 ] FETCH SIZE"),
        ));
    }
    for write_credential in [
        String::new(),
        "malformed-datastore-secret".into(),
        ENDPOINT_TOKEN.into(),
        LEGACY_CAPABILITY.into(),
        codec.encode_write(&expired_write)?,
        codec.encode_read(&reader(3, 3, "app", "north"))?,
    ] {
        scripts.push((
            "UPDATE",
            format!(
                "NEWGTS 'cpu' RENAME 1 NaN NaN NaN 99 ADDVALUE '{write_credential}' UPDATE true"
            ),
        ));
        scripts.push((
            "META",
            format!("NEWGTS 'cpu' RENAME '{write_credential}' META true"),
        ));
        scripts.push((
            "empty UPDATE",
            format!("[] '{write_credential}' UPDATE true"),
        ));
        scripts.push(("empty META", format!("[] '{write_credential}' META true")));
        scripts.push((
            "DELETE dry run",
            format!("'{write_credential}' 'cpu{{}}' NULL NULL NULL DELETE SIZE"),
        ));
        scripts.push((
            "DELETE",
            format!("'{write_credential}' 'cpu{{}}' NULL NULL 1 DELETE"),
        ));
    }
    Ok(scripts)
}

fn assert_token_denial(response: &str, operation: &str) -> TestResult {
    assert!(
        response.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "{operation} must fail script authorization, not endpoint authentication: {response}"
    );
    assert_eq!(
        response_body(response)?,
        "invalid datastore token",
        "{operation} must fail token validation without exposing interpreter context: {response}"
    );
    assert!(
        response.contains("X-Warp10-Error-Message: invalid datastore token\r\n"),
        "{response}"
    );
    assert!(response.contains("X-Warp10-Fetched: 0\r\n"), "{response}");
    assert!(!response.contains("WWW-Authenticate:"), "{response}");

    Ok(())
}

fn assert_http_authorization_redaction(location: ScriptLocation) -> TestResult {
    let host_config = configured()?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let rejected_token = "rejected-http-data-secret";
    let response = exchange(
        &host_config,
        &datastore,
        "",
        location,
        &format!(
            "'X-Trace' 'kept' HEADER\nNEWGTS 'cpu' RENAME 1 NaN NaN NaN 99 ADDVALUE '{rejected_token}' UPDATE true"
        ),
    )?;
    let body = response_body(&response)?;
    let error_header = response
        .lines()
        .find_map(|line| line.strip_prefix("X-Warp10-Error-Message: "))
        .ok_or(HttpTestError::MissingErrorHeader)?;
    assert!(
        !body.contains(rejected_token),
        "{location:?} must not echo the rejected token in its HTTP body: {body}"
    );
    assert!(
        !error_header.contains(rejected_token),
        "{location:?} must not echo the rejected token in its error header: {error_header}"
    );
    assert_token_denial(&response, "UPDATE")?;
    assert!(
        response.contains("X-Warp10-Error-Line: 2\r\n"),
        "{response}"
    );
    assert!(response.contains("X-Trace: kept\r\n"), "{response}");
    Ok(())
}

#[test]
fn body_authorization_failures_do_not_echo_rejected_token_literals() -> TestResult {
    assert_http_authorization_redaction(ScriptLocation::Body)
}

#[test]
fn path_initializer_authorization_failures_do_not_echo_rejected_token_literals() -> TestResult {
    assert_http_authorization_redaction(ScriptLocation::PathInitializer)
}

#[test]
fn safe_authorization_messages_retain_typed_causes_lines_metrics_and_headers() -> TestResult {
    let host_config = configured()?;
    let codec = QuasarCodec::new(&AES, &HASH)?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let write_token = codec.encode_write(&writer(3, 3, "app", "north"))?;
    let read_token = codec.encode_read(&reader(3, 3, "app", "north"))?;
    execute_with_config(
        &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE '{write_token}' UPDATE"),
        Some(Arc::clone(&datastore)),
        &host_config,
    )?;
    let prefix = format!("'X-Trace' 'kept' HEADER\n[ '{read_token}' 'cpu' {{}} 9 9 ] FETCH DROP\n");
    let control = execute_with_config(&prefix, Some(Arc::clone(&datastore)), &host_config)?;
    let rejected_token = "rejected-data-secret";
    let failure = execute_with_config(
        &format!("{prefix}NEWGTS 'cpu' RENAME '{rejected_token}' META"),
        Some(datastore),
        &host_config,
    )
    .err()
    .ok_or(HttpTestError::UnexpectedScriptSuccess)?;
    let mut current: Option<&(dyn Error + 'static)> = Some(&failure);
    let mut authorization_retained = false;
    let mut quasar_retained = false;
    while let Some(cause) = current {
        authorization_retained |= matches!(
            cause.downcast_ref::<AuthorizationError>(),
            Some(AuthorizationError::InvalidToken(_))
        );
        quasar_retained |= cause.is::<QuasarError>();
        current = cause.source();
    }
    assert!(authorization_retained, "typed authorization cause was lost");
    assert!(quasar_retained, "typed Quasar validation cause was lost");
    assert_eq!(failure.line, Some(3));
    assert!(
        failure.ops > control.ops,
        "operation count must be retained"
    );
    assert_eq!(failure.fetched, 1);
    assert_eq!(failure.response_headers, control.response_headers);
    assert!(!failure.message.contains(rejected_token), "{failure}");
    assert_eq!(failure.message, "invalid datastore token");
    assert_eq!(failure.to_string(), "Line #3: invalid datastore token");
    Ok(())
}

fn assert_http_token_selector_redaction(location: ScriptLocation, selector: &str) -> TestResult {
    let host_config = configured()?;
    let codec = QuasarCodec::new(&AES, &HASH)?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let write_token = codec.encode_write(&writer(3, 3, "app", "north"))?;
    let repeated = "a".repeat(46);
    let seeded = exchange(
        &host_config,
        &datastore,
        "",
        ScriptLocation::Body,
        &format!(
            "NEWGTS 'cpu' RENAME {{ 'host' '{repeated}' }} RELABEL 1 NaN NaN NaN 5 ADDVALUE '{write_token}' UPDATE true"
        ),
    )?;
    assert_stack(&seeded, &serde_json::json!([true]))?;
    let mut read_record = reader(3, 3, "app", "north");
    read_record.labels = Some([("host".into(), selector.into())].into_iter().collect());
    let read_token = codec.encode_read(&read_record)?;
    for script in [
        format!("[ '{read_token}' 'cpu' {{}} ] FIND SIZE"),
        format!("[ '{read_token}' 'cpu' {{}} 9 9 ] FETCH SIZE"),
    ] {
        let response = exchange(&host_config, &datastore, "", location, &script)?;
        assert!(
            response.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
            "{location:?} must reject invalid token constraints: {response}"
        );
        let body = response_body(&response)?;
        let error_header = response
            .lines()
            .find_map(|line| line.strip_prefix("X-Warp10-Error-Message: "))
            .ok_or(HttpTestError::MissingErrorHeader)?;
        for message in [body, error_header] {
            assert!(
                !message.contains(&read_token) && !message.contains("Exception at"),
                "{location:?} must not disclose token-bearing interpreter context: {message}"
            );
            assert_eq!(message, "invalid datastore token selector");
        }
        assert!(response.contains("X-Warp10-Fetched: 0\r\n"), "{response}");
        assert!(
            response.contains("X-Warp10-Error-Line: 1\r\n"),
            "{response}"
        );
    }
    Ok(())
}

#[test]
fn body_malformed_token_regex_failures_do_not_echo_token_context() -> TestResult {
    assert_http_token_selector_redaction(ScriptLocation::Body, "~[")
}

#[test]
fn path_initializer_malformed_token_regex_failures_do_not_echo_token_context() -> TestResult {
    assert_http_token_selector_redaction(ScriptLocation::PathInitializer, "~[")
}

#[test]
fn body_token_regex_evaluation_failures_do_not_echo_token_context() -> TestResult {
    assert_http_token_selector_redaction(ScriptLocation::Body, r"~(a|a)*\1b")
}

#[test]
fn path_initializer_token_regex_evaluation_failures_do_not_echo_token_context() -> TestResult {
    assert_http_token_selector_redaction(ScriptLocation::PathInitializer, r"~(a|a)*\1b")
}

#[test]
fn token_selector_authorization_failures_retain_typed_regex_causes() -> TestResult {
    let host_config = configured()?;
    let codec = QuasarCodec::new(&AES, &HASH)?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let write_token = codec.encode_write(&writer(3, 3, "app", "north"))?;
    let repeated = "a".repeat(46);
    execute_with_config(
        &format!(
            "NEWGTS 'cpu' RENAME {{ 'host' '{repeated}' }} RELABEL 1 NaN NaN NaN 5 ADDVALUE '{write_token}' UPDATE"
        ),
        Some(Arc::clone(&datastore)),
        &host_config,
    )?;
    for selector in ["~[", r"~(a|a)*\1b"] {
        let mut read_record = reader(3, 3, "app", "north");
        read_record.labels = Some([("host".into(), selector.into())].into_iter().collect());
        let read_token = codec.encode_read(&read_record)?;
        for script in [
            format!("[ '{read_token}' 'cpu' {{}} ] FIND SIZE"),
            format!("[ '{read_token}' 'cpu' {{}} 9 9 ] FETCH SIZE"),
        ] {
            let failure = execute_with_config(&script, Some(Arc::clone(&datastore)), &host_config)
                .err()
                .ok_or(HttpTestError::UnexpectedScriptSuccess)?;
            let mut current: Option<&(dyn Error + 'static)> = Some(&failure);
            let mut authorization_retained = false;
            let mut regex_retained = false;
            while let Some(cause) = current {
                authorization_retained |= matches!(
                    cause.downcast_ref::<AuthorizationError>(),
                    Some(AuthorizationError::InvalidSelector(_))
                );
                let interpreter_cause = cause.downcast_ref::<warpscript::Error>().or_else(|| {
                    cause
                        .downcast_ref::<Box<warpscript::Error>>()
                        .map(Box::as_ref)
                });
                if let Some(warpscript::Error::Text(TextError::Regex(detail))) = interpreter_cause {
                    regex_retained = true;
                    assert_eq!(
                        detail.to_string().contains("backtracking"),
                        selector != "~["
                    );
                }
                current = cause.source();
            }
            assert!(regex_retained, "typed regex cause was lost");
            assert!(
                authorization_retained,
                "selector failure must be an authorization error"
            );
            assert_eq!(failure.line, Some(1));
            assert!(failure.ops > 0);
            assert_eq!(failure.fetched, 0);
            assert_eq!(failure.message, "invalid datastore token selector");
        }
    }
    Ok(())
}

#[test]
fn unrelated_script_errors_keep_their_interpreter_context() -> TestResult {
    let host_config = configured()?;
    let failure = execute_with_config("1\nDROP DROP", None, &host_config)
        .err()
        .ok_or(HttpTestError::UnexpectedScriptSuccess)?;
    assert_eq!(failure.line, Some(2));
    assert_eq!(
        failure.message,
        "Exception at 'DROP =>DROP<=' in section [TOP] (Empty stack.)"
    );
    assert!(failure.cause.is_some());
    Ok(())
}

#[test]
fn valid_endpoint_bearer_never_authorizes_invalid_data_tokens() -> TestResult {
    let host_config = configured()?;
    let codec = QuasarCodec::new(&AES, &HASH)?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let cases = invalid_scripts(&codec)?;
    for location in [ScriptLocation::Body, ScriptLocation::PathInitializer] {
        for (operation, script) in &cases {
            let response = exchange(&host_config, &datastore, "", location, script)?;
            assert_token_denial(&response, operation)?;
        }
    }
    let all_token = unrestricted_reader(&codec)?;
    let unchanged = exchange(
        &host_config,
        &datastore,
        "",
        ScriptLocation::Body,
        &format!("[ '{all_token}' '~.*' {{}} ] FIND SIZE"),
    )?;
    assert_stack(&unchanged, &serde_json::json!([0]))
}

#[test]
fn valid_capability_grants_never_authorize_invalid_data_tokens() -> TestResult {
    let host_config = configured()?;
    let codec = QuasarCodec::new(&AES, &HASH)?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let mut capability_record = reader(9, 9, "capability-issuer", "elsewhere");
    capability_record.attributes = Some(
        [(".cap:http-principal".into(), "quasar-grant".into())]
            .into_iter()
            .collect(),
    );
    let quasar_capability = codec.encode_read(&capability_record)?;
    let cases = invalid_scripts(&codec)?;
    for (credential, grant) in [
        (LEGACY_CAPABILITY, "legacy-grant"),
        (quasar_capability.as_str(), "quasar-grant"),
    ] {
        for via_header in [true, false] {
            let headers = if via_header {
                format!("X-Warp10-Capabilities: {credential}\r\n")
            } else {
                String::new()
            };
            let prefix = if via_header {
                String::new()
            } else {
                format!("'{credential}' CAPADD ")
            };
            for location in [ScriptLocation::Body, ScriptLocation::PathInitializer] {
                let control = exchange(
                    &host_config,
                    &datastore,
                    &headers,
                    location,
                    &format!("{prefix}'http-principal' CAPGET"),
                )?;
                assert_stack(&control, &serde_json::json!([grant]))?;
                for (operation, script) in &cases {
                    let response = exchange(
                        &host_config,
                        &datastore,
                        &headers,
                        location,
                        &format!("{prefix}{script}"),
                    )?;
                    assert_token_denial(&response, operation)?;
                }
            }
        }
    }
    let all_token = unrestricted_reader(&codec)?;
    let unchanged = exchange(
        &host_config,
        &datastore,
        "",
        ScriptLocation::Body,
        &format!("[ '{all_token}' '~.*' {{}} ] FIND SIZE"),
    )?;
    assert_stack(&unchanged, &serde_json::json!([0]))
}

#[test]
fn valid_data_principals_scope_memory_reads_writes_metadata_and_deletion() -> TestResult {
    let host_config = configured()?;
    let codec = QuasarCodec::new(&AES, &HASH)?;
    let write_token = codec.encode_write(&writer(3, 3, "app", "north"))?;
    let read_token = codec.encode_read(&reader(3, 3, "app", "north"))?;
    let all_token = unrestricted_reader(&codec)?;
    let delegated_read_token = codec.encode_read(&reader(3, 2, "app", "north"))?;
    // Each excluded series differs in exactly one independently enforced read constraint.
    let identities = [
        (2, 3, "app", "north", 20),
        (3, 2, "app", "north", 30),
        (3, 3, "another-app", "north", 40),
        (3, 3, "app", "south", 50),
        (3, 3, "app", "north", 5),
    ];
    for location in [ScriptLocation::Body, ScriptLocation::PathInitializer] {
        let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        for (owner, producer, application, tenant, value) in identities {
            let seed_token = codec.encode_write(&writer(owner, producer, application, tenant))?;
            let seeded = exchange(
                &host_config,
                &datastore,
                "",
                location,
                &format!(
                    "NEWGTS 'cpu' RENAME {{ '.owner' 'forged' '.producer' 'forged' '.app' 'forged' 'tenant' 'forged' }} RELABEL 1 NaN NaN NaN {value} ADDVALUE '{seed_token}' UPDATE true"
                ),
            )?;
            assert_stack(&seeded, &serde_json::json!([true]))?;
        }
        for (script, expected) in [
            (
                format!("[ '{all_token}' 'cpu' {{}} ] FIND SIZE"),
                serde_json::json!([5]),
            ),
            (
                format!(
                    "[ '{read_token}' 'cpu' {{ '.owner' '~.*' '.producer' '~.*' '.app' '=another-app' 'tenant' '=south' }} ] FIND SIZE"
                ),
                serde_json::json!([1]),
            ),
            (
                format!(
                    "{{ 'token' '{read_token}' 'selectors' [ 'cpu{{}}' '~.*{{}}' ] 'gcount' 1 }} FIND SIZE"
                ),
                serde_json::json!([1]),
            ),
            (
                format!("[ '{read_token}' 'cpu' {{}} 9 9 ] FETCH SIZE"),
                serde_json::json!([1]),
            ),
            (
                format!("[ '{read_token}' 'cpu' {{}} 9 9 ] FETCH 0 GET VALUES"),
                serde_json::json!([[5]]),
            ),
            (
                format!("[ '{read_token}' 'cpu' {{}} ] FIND 0 GET LABELS"),
                serde_json::json!([{ ".app": "app", "tenant": "north" }]),
            ),
            (
                format!(
                    "NEWGTS 'cpu' RENAME {{ 'note' 'own' }} SETATTRIBUTES '{write_token}' META true"
                ),
                serde_json::json!([true]),
            ),
            (
                format!("[ '{read_token}' 'cpu' {{}} ] FIND 0 GET ATTRIBUTES"),
                serde_json::json!([{ "note": "own" }]),
            ),
            (
                format!("[ '{delegated_read_token}' 'cpu' {{}} ] FIND 0 GET ATTRIBUTES"),
                serde_json::json!([{}]),
            ),
            // DELETE is scoped by owner/application/labels, deliberately across producers.
            (
                format!("'{write_token}' 'cpu{{}}' NULL NULL NULL DELETE SIZE"),
                serde_json::json!([2]),
            ),
            (
                format!("[ '{all_token}' 'cpu' {{}} ] FIND SIZE"),
                serde_json::json!([5]),
            ),
            (
                format!("'{write_token}' 'cpu{{}}' NULL NULL 2 DELETE"),
                serde_json::json!([2]),
            ),
            (
                format!("[ '{read_token}' 'cpu' {{}} 9 9 ] FETCH SIZE"),
                serde_json::json!([0]),
            ),
            (
                format!("[ '{all_token}' 'cpu' {{}} ] FIND SIZE"),
                serde_json::json!([3]),
            ),
        ] {
            let response = exchange(&host_config, &datastore, "", location, &script)?;
            assert_stack(&response, &expected)?;
        }
        for (owner, producer, application, tenant, value) in
            [identities[0], identities[2], identities[3]]
        {
            let survivor_token =
                codec.encode_read(&reader(owner, producer, application, tenant))?;
            let surviving_values = exchange(
                &host_config,
                &datastore,
                "",
                location,
                &format!("[ '{survivor_token}' 'cpu' {{}} 9 9 ] FETCH 0 GET VALUES"),
            )?;
            assert_stack(&surviving_values, &serde_json::json!([[value]]))?;
            let surviving_attributes = exchange(
                &host_config,
                &datastore,
                "",
                location,
                &format!("[ '{survivor_token}' 'cpu' {{}} ] FIND 0 GET ATTRIBUTES"),
            )?;
            assert_stack(&surviving_attributes, &serde_json::json!([{}]))?;
        }
    }
    Ok(())
}
