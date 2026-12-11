// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! META ingress through the public HTTP server, never through private parser hooks.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use flate2::{Compression, write::GzEncoder};
use influxftl::host::{CAPADD_TOKENS_VARIABLE, CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::influx::InfluxDatastore;
use influxftl::influx::client::{Endpoint, HttpClient};
use influxftl::influx::transport::HttpTransport;
use influxftl::{HostConfig, http};
use serde_json::json;
use warpscript::datastore::{Datastore, DeleteRequest, FetchRequest, MemoryDatastore, Selector};
use warpscript::error::datastore::DatastoreError;
use warpscript::gts::{GeoTimeSerie, Metadata};
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error("HTTP server thread panicked")]
    ServerPanicked,
    #[error("HTTP response lacks a body separator")]
    MissingBody,
    #[error("HTTP response lacks Content-Length")]
    MissingLength,
    #[error("backend request ended before its headers")]
    BackendEof,
    #[error("preflight response lacks Access-Control-Allow-Headers")]
    MissingCorsAllowHeaders,
    #[error("client disconnected while writing the HTTP response head")]
    ClientDisconnected,
    #[error("HTTP handling did not propagate the response head write failure")]
    MissingWriteFailure,
}

fn configured(extra: &[(&str, &str)]) -> Result<HostConfig, Box<dyn Error>> {
    // Deterministic public fixtures, not deployment keys or credentials.
    let mut properties = json!({
        "warp.aes.token": "hex:00000000000000000000000000000000",
        "warp.hash.token": "hex:01010101010101010101010101010101",
        "warp.hash.app": "hex:02020202020202020202020202020202",
    });
    for (name, value) in extra {
        properties[*name] = json!(value);
    }
    let encoded = properties.to_string();
    Ok(HostConfig::from_lookup(&|name| match name {
        CONFIG_VARIABLE => Some(OsString::from(&encoded)),
        HTTP_BEARER_TOKEN_VARIABLE => Some(OsString::from("exec-only-fixture")),
        CAPADD_TOKENS_VARIABLE => Some(OsString::from(r#"{"legacy-fixture":{}}"#)),
        _ => None,
    })?)
}

fn codec() -> Result<QuasarCodec, Box<dyn Error>> {
    Ok(QuasarCodec::new(&[0; 16], &[1; 16])?)
}

fn writer() -> WriteToken {
    WriteToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        producer_id: vec![4; 16],
        owner_id: vec![3; 16],
        app_name: "app".into(),
        indices: None,
        labels: Some(
            [
                ("tenant".into(), "north".into()),
                (".owner".into(), "forged-token-owner".into()),
            ]
            .into(),
        ),
        attributes: None,
    }
}

fn selectors() -> Vec<Selector> {
    vec![Selector {
        class: "~.*".into(),
        labels: indexmap::IndexMap::new(),
    }]
}

fn exchange(
    host: &HostConfig,
    datastore: Option<&Arc<dyn Datastore>>,
    method: &str,
    path: &str,
    headers: &str,
    body: impl AsRef<[u8]>,
) -> Result<String, Box<dyn Error>> {
    let data = body.as_ref();
    let mut wire = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n",
        data.len()
    )
    .into_bytes();
    wire.extend_from_slice(data);
    raw_exchange(host, datastore, &wire, method == "HEAD")
}

fn raw_exchange(
    host: &HostConfig,
    datastore: Option<&Arc<dyn Datastore>>,
    wire: &[u8],
    head_only: bool,
) -> Result<String, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(Duration::from_secs(10)))?;
    client.set_write_timeout(Some(Duration::from_secs(10)))?;
    thread::scope(|scope| {
        let server = scope.spawn(|| http::serve_with_config(&listener, Some(1), datastore, host));
        let transfer = (|| -> Result<String, Box<dyn Error>> {
            client.write_all(wire)?;
            // Read HTTP framing, not EOF: early refusals intentionally do not consume a body.
            let mut reader = BufReader::new(&mut client);
            let mut response = String::new();
            let mut content_length = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        TestError::MissingBody,
                    )
                    .into());
                }
                response.push_str(&line);
                if line == "\r\n" {
                    break;
                }
                if let Some(length) = line.strip_prefix("Content-Length: ") {
                    content_length = Some(length.trim().parse::<usize>()?);
                }
            }
            let length = content_length.ok_or(TestError::MissingLength)?;
            if !head_only {
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes)?;
                response.push_str(&String::from_utf8(bytes)?);
            }
            Ok(response)
        })();
        drop(client);
        server.join().map_err(|_| {
            io::Error::new(io::ErrorKind::ConnectionAborted, TestError::ServerPanicked)
        })??;
        transfer
    })
}

fn body(response: &str) -> Result<&str, TestError> {
    response
        .split_once("\r\n\r\n")
        .map(|(_, content)| content)
        .ok_or(TestError::MissingBody)
}

fn assert_status(response: &str, status: &str) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}\r\n")),
        "unexpected META response: {response}"
    );
    assert!(
        response.contains("Access-Control-Allow-Origin: *\r\n"),
        "META needs CORS: {response}"
    );
}

fn meta(store: &Arc<dyn Datastore>, text: &str) -> Result<String, Box<dyn Error>> {
    let token = codec()?.encode_write(&writer())?;
    exchange(
        &configured(&[])?,
        Some(store),
        "POST",
        "/api/v0/meta",
        &format!("X-Warp10-Token: {token}\r\n"),
        text,
    )
}

#[test]
fn metadata_text_is_data_and_identity_is_forced_after_token_labels() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let response = meta(
        &store,
        "# comment\r\n\r\n  ~cpu+load{tenant=south,.owner=evil,.producer=evil,.app=evil,host=a%2Bb,empty=}{note=%27%20DROP%20%27,a=first,a=last,eq=x=y}  \r\n",
    )?;
    assert_status(&response, "200 OK");
    assert_eq!(body(&response)?, "", "success has no entity");
    let found = store.find(&selectors())?;
    assert_eq!(
        found.len(),
        1,
        "metadata-only input creates one backend identity"
    );
    assert_eq!(
        found[0].name.as_deref(),
        Some("~cpu+load"),
        "class names are literal, not selectors"
    );
    for (name, expected) in [
        ("tenant", "north"),
        ("host", "a+b"),
        ("empty", ""),
        (".owner", "03030303-0303-0303-0303-030303030303"),
        (".producer", "04040404-0404-0404-0404-040404040404"),
        (".app", "app"),
    ] {
        assert_eq!(
            found[0].labels.get(name).map(String::as_str),
            Some(expected),
            "stamped label {name}"
        );
    }
    for (name, expected) in [("note", "' DROP '"), ("a", "last"), ("eq", "x")] {
        assert_eq!(
            found[0].attributes.get(name).map(String::as_str),
            Some(expected),
            "parsed attribute {name}"
        );
    }
    Ok(())
}

#[test]
fn only_headers_select_token_and_delta_queries_are_not_parameters() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let host = configured(&[("ingress.attributes.allowdelta", "true")])?;
    let token = codec()?.encode_write(&writer())?;
    let headers = format!("x-WaRp10-ToKeN: {token}\r\n");
    let query = "/api/v0/meta?token=invalid&attributes=delta&%GG=%ff";
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            query,
            &headers,
            "cpu{}{a=1,b=2}",
        )?,
        "200 OK",
    );
    assert_status(
        &exchange(&host, Some(&store), "POST", query, &headers, "cpu{}{a=3}")?,
        "200 OK",
    );
    assert_eq!(
        store.find(&selectors())?[0].attributes.len(),
        1,
        "query cannot enable delta"
    );
    let query_token = format!("/api/v0/meta?token={token}");
    assert_status(
        &exchange(&host, Some(&store), "POST", &query_token, "", "cpu{}{}")?,
        "403 Forbidden",
    );
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            &query_token,
            "X-Warp10-Token: invalid\r\n",
            "cpu{}{}",
        )?,
        "403 Forbidden",
    );
    Ok(())
}

#[test]
fn full_replacement_and_clear_preserve_request_order() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(&meta(&store, "cpu{}{a=1,b=2}\ncpu{}{a=3}")?, "200 OK");
    assert_eq!(
        store.find(&selectors())?[0].attributes,
        [("a".to_owned(), "3".to_owned())].into(),
        "later records replace the complete attribute set"
    );
    assert_status(&meta(&store, "cpu{}{}")?, "200 OK");
    assert!(
        store.find(&selectors())?[0].attributes.is_empty(),
        "full empty block clears all attributes"
    );
    Ok(())
}

#[test]
fn delta_is_refused_even_when_enabled_without_accessing_storage() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let observed = Arc::new(RefusingStore::default());
    let store: Arc<dyn Datastore> = observed.clone();
    for setting in [Some("true"), None, Some("false")] {
        let extra = setting.map_or_else(Vec::new, |value| {
            vec![("ingress.attributes.allowdelta", value)]
        });
        let host = configured(&extra)?;
        for encoding in ["", "Content-Encoding: gzip\r\n"] {
            for length in [1, 8192] {
                // Sending only headers proves early refusal without racing the closed socket
                // with a body write. The framed response reader still propagates every I/O error.
                let wire = format!(
                    "POST /api/v0/meta HTTP/1.1\r\nX-Warp10-Token: {token}\r\nX-Warp10-Attributes: delta\r\n{encoding}Content-Length: {length}\r\n\r\n"
                );
                let response = raw_exchange(&host, Some(&store), wire.as_bytes(), false)?;
                let expected_body = "Delta metadata updates are unsupported.";
                assert_status(&response, "400 Bad Request");
                assert_eq!(
                    body(&response)?,
                    expected_body,
                    "delta refusal must precede body consumption and decompression regardless of configuration"
                );
                assert!(
                    response.contains(&format!("Content-Length: {}\r\n", expected_body.len())),
                    "early refusal must declare the exact response body length: {response}"
                );
                assert!(
                    response.contains("Connection: close\r\n"),
                    "early refusal must close the connection with the unread body: {response}"
                );
            }
        }
    }
    assert_eq!(
        observed.calls.load(Ordering::Relaxed),
        0,
        "refused delta requests must perform no datastore reads or writes"
    );
    Ok(())
}

#[test]
fn invalid_delta_configuration_is_refused_and_other_header_values_replace() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for setting in ["TRUE", ""] {
        let response = exchange(
            &configured(&[("ingress.attributes.allowdelta", setting)])?,
            None,
            "POST",
            "/api/v0/meta",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        assert_status(&response, "400 Bad Request");
    }
    for mode in ["Delta", "replace", "", "true"] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        assert_status(&meta(&store, "cpu{}{a=1,b=2}")?, "200 OK");
        assert_status(
            &exchange(
                &configured(&[])?,
                Some(&store),
                "POST",
                "/api/v0/meta",
                &format!("X-Warp10-Token: {token}\r\nX-Warp10-Attributes: {mode}\r\n"),
                "cpu{}{a=3}",
            )?,
            "200 OK",
        );
        assert_eq!(
            store.find(&selectors())?[0].attributes.len(),
            1,
            "non-delta header values retain the reference full-replacement behavior"
        );
    }
    Ok(())
}

#[test]
fn full_replacement_preserves_empty_values_instead_of_deleting_them() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(&meta(&store, "cpu{}{a=old,omitted=old}")?, "200 OK");
    assert_status(
        &meta(&store, "other{}{empty=}\ncpu{}{a=,added=,unit=C}")?,
        "200 OK",
    );
    let found = store.find(&selectors())?;
    assert_eq!(found.len(), 2, "both full replacements must commit");
    assert_eq!(found[0].name.as_deref(), Some("cpu"));
    assert_eq!(
        found[0].attributes,
        [
            ("a".to_owned(), String::new()),
            ("added".to_owned(), String::new()),
            ("unit".to_owned(), "C".to_owned())
        ]
        .into(),
        "replacement must retain supplied empty strings and discard omitted attributes"
    );
    assert_eq!(found[1].name.as_deref(), Some("other"));
    assert_eq!(
        found[1].attributes.get("empty").map(String::as_str),
        Some(""),
        "a new identity may have an empty-only attribute map"
    );
    assert_status(&meta(&store, "cpu{}{}")?, "200 OK");
    let cleared = store.find(&selectors())?;
    assert_eq!(cleared.len(), 2, "full clear must retain both identities");
    assert!(
        cleared[0].attributes.is_empty(),
        "{{}} must still clear all attributes"
    );
    assert_eq!(
        cleared[1], found[1],
        "another identity must remain unchanged"
    );
    Ok(())
}

#[test]
fn malformed_metadata_never_commits_a_valid_prefix_or_leaks_input() -> TestResult {
    let malformed = [
        "private-marker{}",
        "{}{a=private-marker}",
        "private-marker{}{}suffix",
        "private-marker{x~.*}{}",
        "private-marker{}{a~.*}",
        "private-marker{no-equals}{}",
        "private-marker{}{no-equals}",
        "private-marker%GG{}{}",
        "private-marker{%GG=x}{}",
        "private-marker{}{a=%GG}",
        "private-marker{a=1}{a=2}",
        "private-marker{}{.owner=evil}",
        "private-marker{}{.producer=evil}",
        "private-marker{}{.app=evil}",
        "private-marker{}{tenant=evil}",
        "private-marker{}{}{}",
        " ",
        "  # private-marker is not a comment",
    ];
    for line in malformed {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = meta(&store, &format!("valid{{}}{{a=1,empty=}}\n{line}"))?;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "malformed candidate must fail independently: {line:?}; {response}"
        );
        assert_status(&response, "400 Bad Request");
        assert!(
            !body(&response)?.contains("private-marker"),
            "input is private"
        );
        assert!(
            store.find(&selectors())?.is_empty(),
            "invalid line committed prefix: {line}"
        );
    }
    Ok(())
}

#[test]
fn percent_encoded_invalid_utf8_uses_reference_replacement_characters() -> TestResult {
    // WarpURLDecoder delegates percent bytes to URLDecoder's replacing UTF-8 conversion.
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let response = meta(&store, "private-marker%ff{label=%ff}{attribute=%ff}")?;
    assert_status(&response, "200 OK");
    let found = store.find(&selectors())?;
    assert_eq!(
        found.len(),
        1,
        "accepted percent decoding must store one identity"
    );
    assert_eq!(found[0].name.as_deref(), Some("private-marker\u{fffd}"));
    assert_eq!(
        found[0].labels.get("label").map(String::as_str),
        Some("\u{fffd}")
    );
    assert_eq!(
        found[0].attributes.get("attribute").map(String::as_str),
        Some("\u{fffd}")
    );
    Ok(())
}

#[test]
fn utf8_and_metadata_limits_are_checked_after_stamping() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    let bad_utf8 = exchange(&host, None, "POST", "/api/v0/meta", &headers, [0xff])?;
    assert_status(&bad_utf8, "400 Bad Request");
    for text in [
        format!("{}{{}}{{}}", "x".repeat(1025)),
        format!("{}{{}}{{}}", "😀".repeat(513)),
        format!("cpu{{a={}}}{{}}", "x".repeat(2048)),
        format!("cpu{{}}{{a={}}}", "x".repeat(8192)),
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        assert_status(&meta(&store, &text)?, "400 Bad Request");
        assert!(
            store.find(&selectors())?.is_empty(),
            "oversized metadata must not write"
        );
    }
    for name in ["x".repeat(1024), "😀".repeat(512)] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        assert_status(&meta(&store, &format!("{name}{{}}{{}}"))?, "200 OK");
    }
    Ok(())
}

#[test]
fn authentication_precedes_body_options_and_gzip_even_for_empty_input() -> TestResult {
    let encoder = codec()?;
    let mut records = Vec::new();
    for attribute in [
        ".nometa",
        ".unknown-policy",
        ".maxpast",
        "accel.nopersist",
        "accel.nocache",
    ] {
        let mut denied = writer();
        denied.attributes = Some([(attribute.into(), "false".into())].into());
        records.push(denied);
    }
    let mut expired = writer();
    expired.expiry_timestamp = 1;
    records.push(expired);
    let mut owner = writer();
    owner.owner_id.clear();
    records.push(owner);
    let mut producer = writer();
    producer.producer_id = vec![0; 15];
    records.push(producer);
    let mut application = writer();
    application.app_name.clear();
    records.push(application);
    let mut lookup = writer();
    lookup.lookup = Some(true);
    records.push(lookup);
    let mut indices = writer();
    indices.indices = Some(vec![1]);
    records.push(indices);
    let mut tokens = records
        .iter()
        .map(|record| encoder.encode_write(record))
        .collect::<Result<Vec<_>, _>>()?;
    tokens.extend([
        String::new(),
        "private-invalid-token".into(),
        "legacy-fixture".into(),
    ]);
    tokens.push(QuasarCodec::new(&[0; 16], &[9; 16])?.encode_write(&writer())?);
    tokens.push(encoder.encode_read(&ReadToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,

        lookup: None,
        groovy: None,
        max_fetch_size: None,
        app_name: Some("app".into()),
        billed_id: vec![0; 16],
        apps: vec![],
        owners: vec![],
        producers: vec![],
        labels: None,
        hooks: None,
        attributes: None,
        dataviz: None,
    })?);
    for token in tokens {
        for (content_headers, content) in [
            ("", b"".as_slice()),
            ("Content-Encoding: gzip\r\n", b"not-gzip".as_slice()),
            ("X-Warp10-Attributes: delta\r\n", b"\xff".as_slice()),
        ] {
            let response = exchange(
                &configured(&[])?,
                None,
                "POST",
                "/api/v0/meta?token=ignored",
                &format!("X-Warp10-Token: {token}\r\n{content_headers}"),
                content,
            )?;
            assert_status(&response, "403 Forbidden");
            assert_eq!(
                body(&response)?,
                "Missing or invalid token.",
                "all authorization details stay private"
            );
        }
    }
    let valid_token = encoder.encode_write(&writer())?;
    let unconfigured = exchange(
        &HostConfig::default(),
        None,
        "POST",
        "/api/v0/meta",
        &format!("X-Warp10-Token: {valid_token}\r\n"),
        "",
    )?;
    assert_status(&unconfigured, "403 Forbidden");
    Ok(())
}

#[test]
fn unrelated_write_denials_do_not_disable_meta() -> TestResult {
    let mut record = writer();
    record.attributes = Some(
        [
            (".noupdate".into(), String::new()),
            (".nodelete".into(), String::new()),
        ]
        .into(),
    );
    let token = codec()?.encode_write(&record)?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(
        &exchange(
            &configured(&[])?,
            Some(&store),
            "POST",
            "/api/v0/meta",
            &format!("X-Warp10-Token: {token}\r\n"),
            "cpu{}{}",
        )?,
        "200 OK",
    );
    Ok(())
}

#[test]
fn unsupported_configuration_and_warp_headers_fail_closed() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for property in [
        "ingress.plugin.class",
        "ingress.activity.meta",
        "ingress.activity.window",
        "warp.class.maxsize",
        "warp.labels.maxsize",
        "warp.attributes.maxsize",
        "warp.relax.metadata.maxsize",
        "http.header.token",
        "http.header.attributes",
        "warp.meta.disabled",
        "datalog.manager",
        "accelerator",
        "fdb.use.tenant.prefix",
    ] {
        let response = exchange(
            &configured(&[(property, "false")])?,
            None,
            "POST",
            "/api/v0/meta",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        assert_status(&response, "400 Bad Request");
    }
    for header in [
        "X-Warp10-Capabilities: legacy-fixture",
        "X-Warp10-Now: 1",
        "X-Warp10-Future: false",
    ] {
        let response = exchange(
            &configured(&[])?,
            None,
            "POST",
            "/api/v0/meta",
            &format!("X-Warp10-Token: {token}\r\n{header}\r\n"),
            "",
        )?;
        assert_status(&response, "400 Bad Request");
    }
    Ok(())
}

#[test]
fn bounded_record_and_expanded_metadata_buffers_reject_before_writing() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(&meta(&store, &"cpu{}{}\n".repeat(2048))?, "200 OK");
    assert_status(
        &meta(&store, &"other{}{}\n".repeat(2049))?,
        "413 Payload Too Large",
    );
    assert_eq!(
        store.find(&selectors())?.len(),
        1,
        "record overflow must not write a prefix"
    );
    let entries = (0..250)
        .map(|index| format!("a{index}=x"))
        .collect::<Vec<_>>()
        .join(",");
    assert_status(
        &meta(&store, &format!("other{{}}{{{entries}}}\n").repeat(140))?,
        "413 Payload Too Large",
    );
    assert_eq!(
        store.find(&selectors())?.len(),
        1,
        "expanded allocation overflow must not write a prefix"
    );
    assert_status(
        &meta(
            &store,
            &format!("other{{}}{{a={}}}", "x".repeat(256 * 1024)),
        )?,
        "413 Payload Too Large",
    );
    Ok(())
}

fn gzip(content: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(content)?;
    Ok(encoder.finish()?)
}

#[test]
fn gzip_media_type_content_encoding_and_concatenated_members_are_supported() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for header in ["Content-Type: application/gzip", "Content-Encoding: gzip"] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let mut compressed = gzip(b"cpu{}{a=1}\n")?;
        compressed.extend(gzip(b"cpu{}{b=2}\n")?);
        let response = exchange(
            &configured(&[])?,
            Some(&store),
            "POST",
            "/api/v0/meta",
            &format!("X-Warp10-Token: {token}\r\n{header}\r\n"),
            compressed,
        )?;
        assert_status(&response, "200 OK");
        assert_eq!(
            store.find(&selectors())?[0]
                .attributes
                .get("b")
                .map(String::as_str),
            Some("2")
        );
    }
    Ok(())
}

#[test]
fn gzip_corruption_expansion_and_early_framing_failures_are_private() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let mut corrupt = gzip(b"cpu{}{}")?;
    let checksum = corrupt.len() - 8;
    corrupt[checksum] ^= 1;
    for (header, data, expected) in [
        (
            "Content-Encoding: gzip",
            b"private-invalid-gzip".to_vec(),
            "400 Bad Request",
        ),
        ("Content-Encoding: gzip", corrupt, "400 Bad Request"),
        (
            "Content-Encoding: private-encoding",
            Vec::new(),
            "415 Unsupported Media Type",
        ),
        (
            "Content-Length: private-length",
            Vec::new(),
            "400 Bad Request",
        ),
        (
            "Transfer-Encoding: chunked",
            Vec::new(),
            "411 Length Required",
        ),
        (
            "Content-Encoding: gzip",
            gzip(&vec![b' '; 8 * 1024 * 1024 + 1])?,
            "413 Payload Too Large",
        ),
    ] {
        let response = exchange(
            &configured(&[])?,
            None,
            "POST",
            "/api/v0/meta",
            &format!("X-Warp10-Token: {token}\r\n{header}\r\n"),
            data,
        )?;
        assert_status(&response, expected);
        assert!(
            !body(&response)?.contains("private-"),
            "early errors must not echo input"
        );
    }
    Ok(())
}

#[derive(Debug, Default)]
struct RefusingStore {
    calls: AtomicUsize,
}

impl RefusingStore {
    fn failure(&self) -> warpscript::Error {
        self.calls.fetch_add(1, Ordering::Relaxed);
        backend_error()
    }
}

fn backend_error() -> warpscript::Error {
    DatastoreError::Backend {
        operation: "meta",
        message: "private-backend-password".into(),
    }
    .into()
}

impl Datastore for RefusingStore {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        Err(self.failure())
    }
    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        Err(self.failure())
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        Err(self.failure())
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Err(self.failure())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        Err(self.failure())
    }
}

#[test]
fn backend_failures_are_redacted_and_empty_requests_need_no_backend() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    for text in ["", "# comment\r\n\n"] {
        assert_status(
            &exchange(&host, None, "POST", "/api/v0/meta", &headers, text)?,
            "200 OK",
        );
    }
    let refusing: Arc<dyn Datastore> = Arc::new(RefusingStore::default());
    for store in [None, Some(&refusing)] {
        let response = exchange(&host, store, "POST", "/api/v0/meta", &headers, "cpu{}{}")?;
        assert_status(&response, "500 Internal Server Error");
        assert_eq!(
            body(&response)?,
            "Metadata update failed.",
            "backend details are private"
        );
    }
    Ok(())
}

fn backend_request(stream: &mut TcpStream) -> io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut incoming = String::new();
    let mut content_length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                TestError::BackendEof,
            ));
        }
        incoming.push_str(&line);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?,
            );
        }
    }
    let length = content_length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, TestError::MissingLength))?;
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    incoming.push_str(
        std::str::from_utf8(&bytes)
            .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?,
    );
    Ok(incoming)
}

#[test]
fn metadata_reaches_production_influx_transport_with_stamped_identity_and_ordered_attributes()
-> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for backend_failure in [false, true] {
        let backend = TcpListener::bind("127.0.0.1:0")?;
        backend.set_nonblocking(true)?;
        let endpoint = Endpoint::parse(&format!("http://{}", backend.local_addr()?))?;
        let transport = HttpTransport::new(
            HttpClient::new(endpoint, Duration::from_secs(5)),
            "meta-fixture".into(),
            None,
        )?;
        let store: Arc<dyn Datastore> = Arc::new(InfluxDatastore::new(Box::new(transport)));
        thread::scope(|scope| -> TestResult {
            let server = scope.spawn(move || -> io::Result<Vec<String>> {
                let mut requests = Vec::new();
                for index in 0..2 {
                    let deadline = std::time::Instant::now() + Duration::from_secs(5);
                    let (mut stream, _) = loop {
                        match backend.accept() {
                            Ok(connection) => break connection,
                            Err(source) if source.kind() == io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                            Err(source) => return Err(source),
                        }
                    };
                    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                    let incoming = backend_request(&mut stream)?;
                    let (status, reply) = if index == 0 { ("200 OK", "[]") }
                        else if backend_failure { ("503 Service Unavailable", "private-influx-password") }
                        else { ("200 OK", "") };
                    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len())?;
                    stream.flush()?;
                    requests.push(incoming);
                }
                Ok(requests)
            });
            let host = configured(&[])?;
            let text = "cpu{tenant=forged}{a=1,b=2,empty=}\ncpu{}{a=,c=3}\ncpu{}{}";
            let response_result = exchange(
                &host,
                Some(&store),
                "POST",
                "/api/v0/meta",
                &format!("X-Warp10-Token: {token}\r\n"),
                text,
            );
            let requests = server.join().map_err(|_| TestError::ServerPanicked)??;
            let response = response_result?;
            assert_status(
                &response,
                if backend_failure {
                    "500 Internal Server Error"
                } else {
                    "200 OK"
                },
            );
            assert!(
                !body(&response)?.contains("private-"),
                "real backend errors stay private"
            );
            assert!(
                requests[0].starts_with("POST /api/v3/query_sql HTTP/1.1\r\n"),
                "metadata uses the production schema query"
            );
            assert!(requests[1].starts_with("POST /api/v3/write_lp?db=meta-fixture&precision=nanosecond&accept_partial=false HTTP/1.1\r\n"), "production writes must refuse partial acceptance");
            let lines = body(&requests[1])?.lines().collect::<Vec<_>>();
            assert_eq!(lines.len(), 3, "records reach the backend in input order");
            for line in &lines {
                assert!(
                    line.starts_with("_influxftl_series,"),
                    "META writes only metadata rows: {line}"
                );
                for expected in [
                    "03030303-0303-0303-0303-030303030303",
                    "04040404-0404-0404-0404-040404040404",
                    "north",
                    "app",
                ] {
                    assert!(line.contains(expected), "stamped identity missing: {line}");
                }
                assert!(
                    !line.contains("forged"),
                    "caller cannot choose a different tenant"
                );
            }
            assert!(
                lines[0].contains(r#"attributes="{\"a\":\"1\",\"b\":\"2\",\"empty\":\"\"}""#),
                "initial attributes were lost: {}",
                lines[0]
            );
            assert!(
                lines[1].contains(r#"attributes="{\"a\":\"\",\"c\":\"3\"}""#),
                "full replacement state was not preserved: {}",
                lines[1]
            );
            assert!(
                lines[2].contains(r#"attributes="{}""#),
                "full clear must serialize an empty map: {}",
                lines[2]
            );
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn headers_alone_authorize_or_refuse_without_reading_the_declared_body() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    for (credential, length, expected) in [
        ("invalid", 1024, "403 Forbidden"),
        (token.as_str(), 8 * 1024 * 1024 + 1, "413 Payload Too Large"),
    ] {
        let wire = format!(
            "POST /api/v0/meta HTTP/1.1\r\nX-Warp10-Token: {credential}\r\nContent-Length: {length}\r\n\r\n"
        );
        let response = raw_exchange(&host, None, wire.as_bytes(), false)?;
        assert_status(&response, expected);
    }
    let wire = format!(
        "HEAD /api/v0/meta HTTP/1.1\r\nX-Warp10-Token: {token}\r\nContent-Length: private-length\r\n\r\n"
    );
    let response = raw_exchange(&host, None, wire.as_bytes(), true)?;
    assert_status(&response, "400 Bad Request");
    assert_eq!(
        body(&response)?,
        "",
        "early HEAD framing failures have no entity"
    );
    Ok(())
}

#[derive(Debug)]
struct HeadWriteFailure {
    input: io::Cursor<&'static [u8]>,
}

impl Read for HeadWriteFailure {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.input.read(buffer)
    }
}

impl Write for HeadWriteFailure {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            TestError::ClientDisconnected,
        ))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn meta_head_propagates_response_head_write_failures() -> TestResult {
    let mut connection = HeadWriteFailure {
        input: io::Cursor::new(b"HEAD /api/v0/meta HTTP/1.1\r\nContent-Length: 0\r\n\r\n"),
    };
    match http::handle(&mut connection, None) {
        Err(source) => assert_eq!(
            source.kind(),
            io::ErrorKind::BrokenPipe,
            "HEAD must propagate the original response head write failure"
        ),
        Ok(()) => return Err(TestError::MissingWriteFailure.into()),
    }
    Ok(())
}

#[test]
fn malformed_exec_path_symbol_encoding_is_refused_before_execution() -> TestResult {
    for path in ["/api/v0/exec/%GG=1", "/api/v0/exec/%0G=1"] {
        let response = exchange(&HostConfig::default(), None, "POST", path, "", "")?;
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "invalid symbol encoding must be refused: {response}"
        );
        assert_eq!(
            body(&response)?,
            "invalid URL encoding in path parameter",
            "the malformed symbol must not be evaluated as a script"
        );
    }
    Ok(())
}

#[test]
fn truncated_authenticated_meta_body_cannot_write_a_valid_prefix() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    let observed = Arc::new(RefusingStore::default());
    let store: Arc<dyn Datastore> = observed.clone();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(Duration::from_secs(10)))?;
    client.set_write_timeout(Some(Duration::from_secs(10)))?;
    let prefix = "cpu{}{a=valid}\n";
    let declared_length = prefix.len() + 1;
    thread::scope(|scope| -> TestResult {
        let server =
            scope.spawn(|| http::serve_with_config(&listener, Some(1), Some(&store), &host));
        let transfer = (|| -> Result<Vec<u8>, Box<dyn Error>> {
            write!(
                client,
                "POST /api/v0/meta HTTP/1.1\r\nX-Warp10-Token: {token}\r\nContent-Length: {declared_length}\r\n\r\n{prefix}"
            )?;
            client.shutdown(Shutdown::Write)?;
            let mut response = Vec::new();
            client.read_to_end(&mut response)?;
            Ok(response)
        })();
        drop(client);
        server.join().map_err(|_| TestError::ServerPanicked)??;
        let received = transfer?;
        assert!(
            received.is_empty(),
            "a truncated body must close the connection, not report HTTP success"
        );
        Ok(())
    })?;
    assert_eq!(
        observed.calls.load(Ordering::Relaxed),
        0,
        "an incomplete framed body must not read or mutate storage"
    );
    Ok(())
}

#[test]
fn ambiguous_framing_is_refused_without_consuming_a_body() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    for headers in [
        "Content-Length: 1\r\nContent-Length: 1\r\n",
        "Content-Length: +1\r\n",
        "Content-Type: text/plain\r\nContent-Type: application/gzip\r\n",
        "Content-Encoding: gzip\r\nContent-Encoding: identity\r\n",
        "Transfer-Encoding: identity\r\n",
        "Invalid Header: value\r\n",
        "Control: private-\u{1}value\r\n",
    ] {
        let wire =
            format!("POST /api/v0/meta HTTP/1.1\r\nX-Warp10-Token: {token}\r\n{headers}\r\n");
        let response = raw_exchange(&host, None, wire.as_bytes(), false)?;
        assert_status(&response, "400 Bad Request");
        assert!(
            !body(&response)?.contains("private-"),
            "framing details stay private"
        );
    }
    Ok(())
}

#[test]
fn token_label_expansion_is_charged_even_for_tiny_input_lines() -> TestResult {
    let mut record = writer();
    record.labels = Some(
        (0..400)
            .map(|index| (format!("k{index}"), "x".to_owned()))
            .collect(),
    );
    let token = codec()?.encode_write(&record)?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let response = exchange(
        &configured(&[])?,
        Some(&store),
        "POST",
        "/api/v0/meta",
        &format!("X-Warp10-Token: {token}\r\n"),
        "cpu{}{}\n".repeat(100),
    )?;
    assert_status(&response, "413 Payload Too Large");
    assert!(
        store.find(&selectors())?.is_empty(),
        "expanded token labels must not defeat the buffer limit"
    );
    Ok(())
}

#[test]
fn forged_identity_cannot_replace_another_principals_attributes_or_points() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let token_a = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    let headers_a = format!("X-Warp10-Token: {token_a}\r\n");
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            "/api/v0/update",
            &headers_a,
            "10// cpu{} 42",
        )?,
        "200 OK",
    );
    assert_status(&meta(&store, "cpu{}{unit=original}")?, "200 OK");
    let mut other = writer();
    other.owner_id = vec![5; 16];
    other.producer_id = vec![6; 16];
    other.labels = Some([("tenant".into(), "south".into())].into());
    let token_b = codec()?.encode_write(&other)?;
    let spoofed = "cpu{tenant=north,.owner=03030303-0303-0303-0303-030303030303,.producer=04040404-0404-0404-0404-040404040404}{unit=forged}";
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            "/api/v0/meta",
            &format!("X-Warp10-Token: {token_b}\r\n"),
            spoofed,
        )?,
        "200 OK",
    );
    let found = store.find(&selectors())?;
    assert_eq!(
        found.len(),
        2,
        "backend upserts only each principal's exact identity"
    );
    for metadata in found {
        let north = metadata.labels.get("tenant").map(String::as_str) == Some("north");
        assert_eq!(
            metadata.attributes.get("unit").map(String::as_str),
            Some(if north { "original" } else { "forged" }),
            "another principal's metadata must stay untouched"
        );
    }
    let request = FetchRequest {
        selectors: selectors(),
        start: i64::MIN,
        end: i64::MAX,
        count: None,
        value_type: None,
        boundary_pre: 0,
        boundary_post: 0,
        keep_empty: false,
        skip: 0,
        step: 1,
        timestep: None,
        series_skip: 0,
        series_count: i64::MAX,
    };
    let fetched = store.fetch(&request)?;
    assert_eq!(
        fetched.len(),
        1,
        "META must not create or remove datapoints"
    );
    assert_eq!(
        fetched[0].value_at(0),
        warpscript::Value::Long(42),
        "existing datapoints must be unchanged"
    );
    Ok(())
}

#[test]
fn methods_head_preflight_and_path_boundaries_do_not_mutate() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let headers = format!("X-Warp10-Token: {token}\r\n");
    for method in ["GET", "PUT", "DELETE", "HEAD"] {
        let response = exchange(
            &host,
            Some(&store),
            method,
            "/api/v0/meta",
            &headers,
            "cpu{}{}",
        )?;
        assert_status(&response, "405 Method Not Allowed");
        assert!(
            response.contains("Allow: POST,OPTIONS\r\n"),
            "method response advertises supported methods"
        );
        if method == "HEAD" {
            assert_eq!(body(&response)?, "", "HEAD never has an entity");
        }
    }
    let head_gzip = exchange(
        &host,
        None,
        "HEAD",
        "/api/v0/meta",
        "Content-Encoding: gzip\r\n",
        "bad",
    )?;
    assert_status(&head_gzip, "405 Method Not Allowed");
    assert_eq!(body(&head_gzip)?, "");
    let preflight = exchange(
        &host,
        Some(&store),
        "OPTIONS",
        "/api/v0/meta",
        "Origin: https://example.test\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: X-Warp10-Token,X-Warp10-Attributes\r\n",
        "",
    )?;
    assert_status(&preflight, "200 OK");
    let allowed = preflight
        .lines()
        .find_map(|line| line.strip_prefix("Access-Control-Allow-Headers: "))
        .ok_or(TestError::MissingCorsAllowHeaders)?;
    assert!(
        allowed
            .split(',')
            .any(|name| name.eq_ignore_ascii_case("X-Warp10-Token")),
        "preflight must permit authenticated full replacements"
    );
    assert!(
        !allowed
            .split(',')
            .any(|name| name.eq_ignore_ascii_case("X-Warp10-Attributes")),
        "preflight must not advertise unsupported delta updates"
    );
    for path in ["/api/v0/metax", "/api/v0/meta/", "/api/v0/meta/token"] {
        let response = exchange(&host, Some(&store), "POST", path, &headers, "cpu{}{}")?;
        assert!(
            response.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "META is an exact route: {response}"
        );
    }
    assert!(
        store.find(&selectors())?.is_empty(),
        "non-POST requests must not write"
    );
    Ok(())
}
