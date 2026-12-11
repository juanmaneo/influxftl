// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Text ingress through the public configured HTTP server, with trusted datastore observations.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use flate2::{Compression, write::GzEncoder};
use influxftl::host::{CAPADD_TOKENS_VARIABLE, CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::influx::InfluxDatastore;
use influxftl::influx::client::{Endpoint, HttpClient};
use influxftl::influx::transport::HttpTransport;
use influxftl::{HostConfig, http};
use serde_json::json;
use warpscript::Value;
use warpscript::datastore::{Datastore, DeleteRequest, FetchRequest, MemoryDatastore, Selector};
use warpscript::encoding::hex_encode;
use warpscript::error::datastore::DatastoreError;
use warpscript::gts::{GeoTimeSerie, Metadata, Type};
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error("HTTP server thread panicked")]
    ServerPanicked,
    #[error("HTTP response lacks a body separator")]
    MissingBody,
    #[error("backend request ended before its headers")]
    BackendEof,
    #[error("backend request has no Content-Length")]
    BackendLength,
}

// Public deterministic fixtures, not deployment secrets.
fn codec() -> Result<QuasarCodec, Box<dyn Error>> {
    Ok(QuasarCodec::new(&[0; 16], &[1; 16])?)
}

fn configured(extra: &[(&str, &str)]) -> Result<HostConfig, Box<dyn Error>> {
    let mut properties = json!({
        "warp.aes.token": format!("hex:{}", hex_encode(&[0; 16])),
        "warp.hash.token": format!("hex:{}", hex_encode(&[1; 16])),
        "warp.hash.app": format!("hex:{}", hex_encode(&[2; 16])),
        "ingress.parse.attributes": "true",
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

fn request(value_type: Option<Type>) -> FetchRequest {
    FetchRequest {
        selectors: selectors(),
        start: i64::MIN,
        end: i64::MAX,
        count: None,
        value_type,
        boundary_pre: 0,
        boundary_post: 0,
        keep_empty: false,
        skip: 0,
        step: 1,
        timestep: None,
        series_skip: 0,
        series_count: i64::MAX,
    }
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
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    client.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        client,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n",
        data.len()
    )?;
    client.write_all(data)?;
    thread::scope(|scope| {
        let server = scope.spawn(|| http::serve_with_config(&listener, Some(1), datastore, host));
        let mut response = String::new();
        let read_result = client.read_to_string(&mut response);
        drop(client);
        let server_result = server.join().map_err(|_| {
            io::Error::new(io::ErrorKind::ConnectionAborted, TestError::ServerPanicked)
        })?;
        server_result?;
        read_result?;
        Ok(response)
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
        "{response}"
    );
    assert!(
        response.contains("Access-Control-Allow-Origin: *\r\n"),
        "ingress needs CORS: {response}"
    );
}

fn update(store: &Arc<dyn Datastore>, text: &str) -> Result<String, Box<dyn Error>> {
    let token = codec()?.encode_write(&writer())?;
    exchange(
        &configured(&[])?,
        Some(store),
        "POST",
        "/api/v0/update",
        &format!("X-Warp10-Token: {token}\r\n"),
        text,
    )
}

#[test]
fn text_stamps_token_labels_and_identity_and_keeps_metadata_as_data() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let response = update(
        &store,
        "  # comment\r\n\r\n10/48:2/123 cpu%20load{tenant=south,.owner=evil,.producer=evil,.app=evil,host=a%2Bb}{note=%27%20DROP%20%27} 42\r\n=11// 43\n",
    )?;
    assert_status(&response, "200 OK");
    assert_eq!(
        body(&response)?,
        "",
        "the reference success entity is empty"
    );
    let found = store.find(&selectors())?;
    assert_eq!(found.len(), 1, "continuations reuse the stamped identity");
    let metadata = &found[0];
    assert_eq!(metadata.name.as_deref(), Some("cpu load"));
    for (name, expected) in [
        ("tenant", "north"),
        ("host", "a+b"),
        (".app", "app"),
        (".owner", "03030303-0303-0303-0303-030303030303"),
        (".producer", "04040404-0404-0404-0404-040404040404"),
    ] {
        assert_eq!(
            metadata.labels.get(name).map(String::as_str),
            Some(expected),
            "identity field {name}"
        );
    }
    assert_eq!(
        metadata.attributes.get("note").map(String::as_str),
        Some("' DROP '")
    );
    let fetched = store.fetch(&request(None))?;
    assert_eq!(fetched[0].ticks, [11, 10]);
    assert_eq!(
        fetched[0].location_at(1),
        warpscript::geoxp::to_geoxp_point(48.0, 2.0)
    );
    assert_eq!(fetched[0].elevation_at(1), 123);
    Ok(())
}

#[test]
fn mixed_types_replace_the_same_tick_in_input_order_not_type_groups() -> TestResult {
    let cases = [
        ("1", Type::Long, Value::Long(1)),
        ("2.5", Type::Double, Value::Double(2.5)),
        ("T", Type::Boolean, Value::Boolean(true)),
        ("'last'", Type::String, Value::from("last")),
    ];
    for (last, final_type, expected) in &cases {
        for (middle, _, _) in &cases {
            let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
            let response = update(
                &store,
                &format!("7// cpu{{}} {last}\n=7// {middle}\n=7// {last}\n"),
            )?;
            assert_status(&response, "200 OK");
            for (_, value_type, _) in &cases {
                let fetched = store.fetch(&request(Some(*value_type)))?;
                assert_eq!(
                    fetched.len(),
                    usize::from(value_type == final_type),
                    "overwritten types must not reappear: {last} {middle}"
                );
                if let Some(series) = fetched.first() {
                    assert_eq!(series.value_at(0), *expected, "last input wins");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn attributes_replace_only_when_supplied_including_empty_blocks() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(
        &update(
            &store,
            "1// cpu{}{a=first,b=old} 1\n2// cpu{}{a=last} 2\n3// cpu{} 3",
        )?,
        "200 OK",
    );
    assert_eq!(
        store.find(&selectors())?[0].attributes,
        indexmap::IndexMap::from([("a".to_owned(), "last".to_owned())])
    );
    assert_status(&update(&store, "4// cpu{} 4")?, "200 OK");
    assert_eq!(
        store.find(&selectors())?[0].attributes.len(),
        1,
        "omission preserves stored attributes"
    );
    assert_status(&update(&store, "5// cpu{}{} 5")?, "200 OK");
    assert!(
        store.find(&selectors())?[0].attributes.is_empty(),
        "explicit empty block clears attributes"
    );
    Ok(())
}

#[test]
fn gzip_uses_both_existing_reader_signals_and_numeric_timeshift_wraps_like_java() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let mut compressor = GzEncoder::new(Vec::new(), Compression::default());
    compressor.write_all(b"9223372036854775807// cpu{} 1\n=0// 2")?;
    let compressed = compressor.finish()?;
    for signal in [
        "Content-Type: application/gzip\r\n",
        "Content-Encoding: gzip\r\n",
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = exchange(
            &configured(&[])?,
            Some(&store),
            "POST",
            "/api/v0/update",
            &format!("x-warp10-token: {token}\r\nx-warp10-timeshift: 1\r\n{signal}"),
            &compressed,
        )?;
        assert_status(&response, "200 OK");
        assert_eq!(store.fetch(&request(None))?[0].ticks, [1, i64::MIN]);
    }
    Ok(())
}

#[test]
fn implicit_and_relative_timestamps_share_the_request_clock() -> TestResult {
    let before = warpscript::functions::runtime::current_time();
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(&update(&store, "// cpu{} 1\n=T-10// 2")?, "200 OK");
    let after = warpscript::functions::runtime::current_time();
    let fetched = store.fetch(&request(None))?;
    assert_eq!(
        fetched[0].ticks[0] - fetched[0].ticks[1],
        10,
        "now is request-scoped"
    );
    assert!(
        (before..=after).contains(&fetched[0].ticks[0]),
        "default time is microseconds since the epoch"
    );
    Ok(())
}

#[test]
fn authentication_is_required_before_empty_or_invalid_body_and_never_echoes_credentials()
-> TestResult {
    let host = configured(&[])?;
    let encoder = codec()?;
    let mut expired = writer();
    expired.expiry_timestamp = 0;
    let read_record = ReadToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        groovy: None,
        max_fetch_size: None,
        app_name: Some("issuer".into()),
        apps: vec![],
        owners: vec![],
        producers: vec![],
        billed_id: vec![3; 16],
        hooks: None,
        attributes: None,
        labels: None,
        dataviz: None,
    };
    let mut credentials = vec![
        String::new(),
        "private-malformed-token".into(),
        "exec-only-fixture".into(),
        "legacy-fixture".into(),
        encoder.encode_write(&expired)?,
        encoder.encode_read(&read_record)?,
    ];
    for name in [
        ".noupdate",
        ".scope",
        ".maxsize",
        ".maxpast",
        ".maxfuture",
        ".ignoor",
        ".fdbtp",
        "accel.nocache",
        "accel.nopersist",
    ] {
        let mut denied = writer();
        denied.attributes = Some([(name.into(), "false".into())].into());
        credentials.push(encoder.encode_write(&denied)?);
    }
    for credential in credentials {
        for content in ["", "not valid input", "1// cpu{} 1"] {
            let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
            let response = exchange(
                &host,
                Some(&store),
                "POST",
                "/api/v0/update",
                &format!(
                    "Authorization: Bearer exec-only-fixture\r\nX-Warp10-Token: {credential}\r\n"
                ),
                content,
            )?;
            assert_status(&response, "403 Forbidden");
            assert_eq!(
                body(&response)?,
                "Missing or invalid token.",
                "policy and token details must remain private"
            );
            assert!(
                store.find(&selectors())?.is_empty(),
                "denied request wrote metadata"
            );
        }
    }
    let response = exchange(&host, None, "POST", "/api/v0/update", "", "invalid")?;
    assert_status(&response, "403 Forbidden");
    Ok(())
}

#[test]
fn only_update_denial_applies_to_update_and_delegated_writes_are_valid() -> TestResult {
    let mut record = writer();
    record.attributes = Some(
        [
            ".nofind",
            ".nofetch",
            ".nometa",
            ".nodelete",
            ".expose",
            ".cap:unused",
            "description",
        ]
        .into_iter()
        .map(|name| (name.into(), "false".into()))
        .collect(),
    );
    let token = codec()?.encode_write(&record)?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let response = exchange(
        &configured(&[])?,
        Some(&store),
        "POST",
        "/api/v0/update",
        &format!("X-Warp10-Token: {token}\r\n"),
        "1// cpu{}{unit=percent} 1",
    )?;
    assert_status(&response, "200 OK");
    Ok(())
}

#[test]
fn path_tokens_override_headers_but_query_parameters_are_not_authentication() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let host = configured(&[])?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let response = exchange(
        &host,
        Some(&store),
        "POST",
        &format!("/api/v0/update/{token}"),
        "X-Warp10-Token: invalid\r\n",
        "1// cpu{} 1",
    )?;
    assert_status(&response, "200 OK");
    let encoded_path = format!("/api/v0/update/%{:02X}{}", token.as_bytes()[0], &token[1..]);
    let encoded_response = exchange(
        &host,
        Some(&store),
        "POST",
        &encoded_path,
        "",
        "1// cpu{} 1",
    )?;
    assert_status(&encoded_response, "200 OK");
    let empty_suffix = exchange(
        &host,
        Some(&store),
        "POST",
        "/api/v0/update/",
        &format!("X-Warp10-Token: {token}\r\n"),
        "2// cpu{} 2",
    )?;
    assert_status(&empty_suffix, "403 Forbidden");
    let denied = exchange(
        &host,
        Some(&store),
        "POST",
        "/api/v0/update/invalid",
        &format!("X-Warp10-Token: {token}\r\n"),
        "2// cpu{} 2",
    )?;
    assert_status(&denied, "403 Forbidden");
    let query = exchange(
        &host,
        Some(&store),
        "POST",
        &format!("/api/v0/update?token={token}"),
        &format!("X-Warp10-Token: {token}\r\n"),
        "2// cpu{} 2",
    )?;
    assert_status(&query, "400 Bad Request");
    assert_eq!(
        store.fetch(&request(None))?[0].ticks,
        [1],
        "refused options must not write"
    );
    Ok(())
}

#[test]
fn unconfigured_auth_never_falls_back_to_legacy_script_behavior() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let response = exchange(
        &HostConfig::default(),
        Some(&store),
        "POST",
        "/api/v0/update",
        &format!("X-Warp10-Token: {token}\r\n"),
        "1// cpu{} 1",
    )?;
    assert_status(&response, "403 Forbidden");
    assert!(
        store.find(&selectors())?.is_empty(),
        "unconfigured HTTP must not inherit permissive UPDATE"
    );
    Ok(())
}

#[test]
fn unsupported_options_fail_before_any_mutation_without_echoing_values() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for (path, extra) in [
        ("/api/v0/update?now=private-value", ""),
        ("/api/v0/update?ignoor=true", ""),
        ("/api/v0/update", "X-Warp10-Attributes: delta\r\n"),
        ("/api/v0/update", "X-Warp10-Attributes: private-value\r\n"),
        ("/api/v0/update", "X-Warp10-Now: private-value\r\n"),
        ("/api/v0/update", "X-Warp10-Timeshift: PT1S\r\n"),
        ("/api/v0/update", "X-Warp10-Timeshift: private-value\r\n"),
        ("/api/v0/update", "X-Warp10-Accelerator: nopersist\r\n"),
        ("/api/v0/update", "X-Warp10-Datalog: private-value\r\n"),
        (
            "/api/v0/update",
            "X-Warp10-Update-Signature: private-value\r\n",
        ),
        ("/api/v0/update", "X-Warp10-Unknown: private-value\r\n"),
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = exchange(
            &configured(&[])?,
            Some(&store),
            "POST",
            path,
            &format!("X-Warp10-Token: {token}\r\n{extra}"),
            "1// cpu{} 1",
        )?;
        assert_status(&response, "400 Bad Request");
        assert!(
            !response.contains("private-value"),
            "option values are private"
        );
        assert!(
            store.find(&selectors())?.is_empty(),
            "unsupported option wrote data"
        );
    }
    Ok(())
}

#[test]
fn malformed_or_unsupported_late_lines_are_validated_before_writes() -> TestResult {
    for invalid in [
        "bad-private-line",
        "=bad// 1",
        "2// cpu{} NaN",
        "2// cpu{} Infinity",
        "2// cpu{} -Infinity",
        "2/NaN:2/ cpu{} 1",
        "2/2:NaN/ cpu{} 1",
        "2/2:Infinity/ cpu{} 1",
        "2/2:-Infinity/ cpu{} 1",
        "2/Infinity:2/ cpu{} 1",
        "2/-Infinity:2/ cpu{} 1",
        "2// cpu{} hex:ff",
        "2// cpu{} HH:1:2",
        "2// cpu{} Q:1:0:0:0",
        "2// {} 1",
        "2// cpu{}{tenant=hidden} 1",
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = update(&store, &format!("1// cpu{{}}{{unit=percent}} 1\n{invalid}"))?;
        assert_status(&response, "400 Bad Request");
        assert!(
            !response.contains("bad-private-line"),
            "parser details stay private"
        );
        assert!(
            store.find(&selectors())?.is_empty(),
            "a bad late line must not leave an accepted prefix"
        );
    }
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(&update(&store, "=1// 1")?, "400 Bad Request");
    Ok(())
}

#[test]
fn attribute_parsing_and_unsupported_ingress_configuration_fail_closed() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for (property, value) in [
        ("ingress.parse.attributes", "false"),
        ("ingress.parse.attributes", "private-invalid-value"),
        ("accelerator.default.write", "nopersist"),
        ("http.header.token.UPDATE", "private-header"),
        ("fdb.use.tenant.prefix", "true"),
        ("warp.update.disabled", "true"),
        ("ingress.maxpast.default", "1000"),
        ("ingress.maxfuture.override", "1000"),
        ("ingress.outofrange.ignore", "true"),
        ("ingress.attributes.allowdelta", "true"),
        ("standalone.value.maxsize", "1"),
        ("ingress.plugin.class", "private-plugin"),
        ("http.header.token", "private-header"),
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = exchange(
            &configured(&[(property, value)])?,
            Some(&store),
            "POST",
            "/api/v0/update",
            &format!("X-Warp10-Token: {token}\r\n"),
            "1// cpu{}{unit=percent} 1",
        )?;
        assert_status(&response, "400 Bad Request");
        assert!(
            store.find(&selectors())?.is_empty(),
            "configured policy must not be silently discarded: {property}"
        );
    }
    Ok(())
}

#[test]
fn routing_empty_success_and_missing_backend_have_explicit_results() -> TestResult {
    let host = configured(&[])?;
    let token = codec()?.encode_write(&writer())?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    for method in ["GET", "PUT", "DELETE", "HEAD"] {
        let response = exchange(
            &host,
            Some(&store),
            method,
            "/api/v0/update",
            &headers,
            "1// cpu{} 1",
        )?;
        assert_status(&response, "405 Method Not Allowed");
        if method == "HEAD" {
            assert_eq!(
                body(&response)?,
                "",
                "HEAD must never write or return an entity"
            );
        }
    }
    let not_found = exchange(
        &host,
        Some(&store),
        "POST",
        "/api/v0/update-other",
        &headers,
        "",
    )?;
    assert!(
        not_found.starts_with("HTTP/1.1 404 Not Found\r\n"),
        "update routing must have a boundary"
    );
    let empty = exchange(
        &host,
        None,
        "POST",
        "/api/v0/update",
        &headers,
        " \n# ignored",
    )?;
    assert_status(&empty, "200 OK");
    let missing = exchange(
        &host,
        None,
        "POST",
        "/api/v0/update",
        &headers,
        "1// cpu{} 1",
    )?;
    assert_status(&missing, "500 Internal Server Error");
    assert_eq!(body(&missing)?, "Update failed.");
    let options = exchange(&host, Some(&store), "OPTIONS", "/api/v0/update", "", "")?;
    assert_status(&options, "200 OK");
    assert!(
        store.find(&selectors())?.is_empty(),
        "non-POST methods must not mutate"
    );
    Ok(())
}

#[derive(Debug)]
struct RefusingStore {
    refuse_points: bool,
}

fn backend_error() -> warpscript::Error {
    DatastoreError::Backend {
        operation: "update",
        message: "private-backend-password".into(),
    }
    .into()
}

impl Datastore for RefusingStore {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        Err(backend_error())
    }
    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        Err(backend_error())
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        if self.refuse_points {
            Err(backend_error())
        } else {
            Ok(())
        }
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Err(backend_error())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        Err(backend_error())
    }
}

#[test]
fn backend_failures_are_private_and_never_report_success() -> TestResult {
    for refuse_points in [true, false] {
        let store: Arc<dyn Datastore> = Arc::new(RefusingStore { refuse_points });
        let response = update(&store, "1// cpu{}{unit=percent} 1")?;
        assert_status(&response, "500 Internal Server Error");
        assert_eq!(
            body(&response)?,
            "Update failed.",
            "point and attribute failures must both stay private"
        );
    }
    Ok(())
}

#[test]
fn invalid_token_records_and_integrity_fail_before_writes() -> TestResult {
    let encoder = codec()?;
    let mut records = Vec::new();
    let mut bad_owner = writer();
    bad_owner.owner_id = vec![3; 15];
    records.push(bad_owner);
    let mut bad_producer = writer();
    bad_producer.producer_id.clear();
    records.push(bad_producer);
    let mut empty_application = writer();
    empty_application.app_name.clear();
    records.push(empty_application);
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
    tokens.push(QuasarCodec::new(&[0; 16], &[9; 16])?.encode_write(&writer())?);
    tokens.push(QuasarCodec::new(&[9; 16], &[1; 16])?.encode_write(&writer())?);
    for token in tokens {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = exchange(
            &configured(&[])?,
            Some(&store),
            "POST",
            "/api/v0/update",
            &format!("X-Warp10-Token: {token}\r\n"),
            "1// cpu{} 1",
        )?;
        assert_status(&response, "403 Forbidden");
        assert_eq!(body(&response)?, "Missing or invalid token.");
        assert!(
            store.find(&selectors())?.is_empty(),
            "bad token record wrote data"
        );
    }
    Ok(())
}

#[test]
fn configured_startup_revocations_apply_to_header_and_path_tokens() -> TestResult {
    let encoder = codec()?;
    let token = encoder.encode_write(&writer())?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "influxftl-update-trl-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory)?;
    std::fs::write(
        directory.join("update.full.1-0123456789abcdef0123456789abcdef.trl"),
        format!("{:016x}\n", encoder.token_revocation_hash(&token)),
    )?;
    let host = configured(&[("warp.trl.dir", &directory.display().to_string())])?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    for path in [
        "/api/v0/update".to_owned(),
        format!("/api/v0/update/{token}"),
    ] {
        let response = exchange(
            &host,
            Some(&store),
            "POST",
            &path,
            &format!("X-Warp10-Token: {token}\r\n"),
            "1// cpu{} 1",
        )?;
        assert_status(&response, "403 Forbidden");
        assert_eq!(body(&response)?, "Missing or invalid token.");
    }
    assert!(
        store.find(&selectors())?.is_empty(),
        "revoked credentials must not write"
    );
    Ok(())
}

#[test]
fn body_encoding_path_encoding_and_parser_causes_remain_private() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for (path, content) in [
        ("/api/v0/update/%GG", b"1// cpu{} 1".as_slice()),
        ("/api/v0/update/%ff", b"1// cpu{} 1".as_slice()),
        ("/api/v0/update", b"1// cpu{} 1\n\xff".as_slice()),
        ("/api/v0/update", b"1// private%GG{} 1".as_slice()),
        ("/api/v0/update", b"1/private:2/ cpu{} 1".as_slice()),
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = exchange(
            &configured(&[])?,
            Some(&store),
            "POST",
            path,
            &format!("X-Warp10-Token: {token}\r\n"),
            content,
        )?;
        assert_status(&response, "400 Bad Request");
        assert!(
            !response.contains("private%GG"),
            "parser values must not be echoed"
        );
        assert!(
            store.find(&selectors())?.is_empty(),
            "malformed encoding wrote data"
        );
    }
    Ok(())
}

#[test]
fn early_framing_and_compression_errors_are_private_and_have_cors() -> TestResult {
    let token = codec()?.encode_write(&writer())?;
    for (headers, status, content) in [
        (
            "Content-Encoding: private-encoding\r\n",
            "415 Unsupported Media Type",
            b"1// cpu{} 1".as_slice(),
        ),
        (
            "Content-Encoding: gzip\r\n",
            "400 Bad Request",
            b"private-not-gzip".as_slice(),
        ),
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = exchange(
            &configured(&[])?,
            Some(&store),
            "POST",
            "/api/v0/update",
            &format!("X-Warp10-Token: {token}\r\n{headers}"),
            content,
        )?;
        assert_status(&response, status);
        assert_eq!(body(&response)?, "Invalid update request.");
        assert!(
            store.find(&selectors())?.is_empty(),
            "bad framing must not write"
        );
    }
    Ok(())
}

#[test]
fn default_limits_and_attribute_label_conflicts_reject_before_mutation() -> TestResult {
    for text in [
        format!("1// cpu{{}} '{}'", "x".repeat(65_537)),
        format!("1// cpu{{}} '{}'", "é".repeat(40_000)),
        "1// cpu{}{empty=} 1".into(),
        format!("1// {}{{}} 1", "x".repeat(1025)),
        format!("1// cpu{{x={}}} 1", "x".repeat(2049)),
        format!("1// cpu{{}}{{x={}}} 1", "x".repeat(8193)),
        "1// cpu{}{.owner=forged} 1".into(),
        "1// cpu{host=a}{host=hidden} 1".into(),
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        assert_status(&update(&store, &text)?, "400 Bad Request");
        assert!(
            store.find(&selectors())?.is_empty(),
            "invalid or excessive metadata/value wrote data"
        );
    }
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(
        &update(&store, &format!("1// cpu{{}} '{}'", "x".repeat(65_536)))?,
        "200 OK",
    );
    Ok(())
}

#[test]
fn missing_attribute_opt_in_rejects_blocks_but_accepts_scalar_updates() -> TestResult {
    let properties = json!({
        "warp.aes.token": format!("hex:{}", hex_encode(&[0; 16])),
        "warp.hash.token": format!("hex:{}", hex_encode(&[1; 16])),
        "warp.hash.app": format!("hex:{}", hex_encode(&[2; 16])),
    })
    .to_string();
    let host = HostConfig::from_lookup(&|name| {
        (name == CONFIG_VARIABLE).then(|| OsString::from(&properties))
    })?;
    let token = codec()?.encode_write(&writer())?;
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    for (content, status) in [
        ("1// cpu{}{x=y} 1", "400 Bad Request"),
        ("2// cpu{} 2", "200 OK"),
    ] {
        let response = exchange(
            &host,
            Some(&store),
            "POST",
            "/api/v0/update",
            &format!("X-Warp10-Token: {token}\r\n"),
            content,
        )?;
        assert_status(&response, status);
    }
    assert_eq!(store.fetch(&request(None))?[0].ticks, [2]);
    Ok(())
}

#[test]
fn interleaved_series_and_calls_preserve_replacements_without_attribute_leakage() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    assert_status(
        &update(
            &store,
            "3// cpu{}{unit=percent} 3\n1// cpu{} 'old'\n2// other{} T\n1// cpu{} 42",
        )?,
        "200 OK",
    );
    let longs = store.fetch(&request(Some(Type::Long)))?;
    assert_eq!(
        longs.len(),
        1,
        "interleaved series must keep their own scalar types"
    );
    assert_eq!(
        longs[0].ticks,
        [3, 1],
        "writes preserve input order while reads sort by tick"
    );
    assert_eq!(
        longs[0].value_at(1),
        Value::Long(42),
        "returning to a series must not resurrect an overwritten value"
    );
    assert!(
        store.fetch(&request(Some(Type::String)))?.is_empty(),
        "old type must stay replaced"
    );
    let metadata = store.find(&selectors())?;
    assert_eq!(
        metadata[0].attributes.get("unit").map(String::as_str),
        Some("percent")
    );
    assert!(
        metadata[1].attributes.is_empty(),
        "attributes must not leak between series"
    );
    assert_status(&update(&store, "1// cpu{} 'last call'")?, "200 OK");
    assert_eq!(
        store.fetch(&request(Some(Type::String)))?[0].value_at(0),
        Value::from("last call")
    );
    Ok(())
}

#[test]
fn scalar_refusal_uses_the_actual_value_boundary_even_with_literal_closing_braces() -> TestResult {
    for metadata in [
        "cpu}x{}",
        "cpu%7Dx{}",
        "cpu{}",
        "cpu}x{}{unit=percent}",
        "cpu%7Dx{}{unit=percent}",
        "cpu{}{unit=percent}",
    ] {
        for value in [
            "HH:1:2",
            "HH:NaN:2",
            "HH:Infinity:2",
            "HH:-Infinity:2",
            "Q:1:0:0:0",
            "hex:ff",
            "b64:YQ==",
            ":custom",
        ] {
            let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
            let response = update(&store, &format!("1// safe{{}} 1\n2// {metadata} {value}"))?;
            assert_status(&response, "400 Bad Request");
            assert_eq!(
                body(&response)?,
                "invalid update line",
                "unsupported syntax must be refused by the parser before extended conversion"
            );
            assert!(
                store.find(&selectors())?.is_empty(),
                "a malformed value must not commit the valid prefix"
            );
        }
    }
    Ok(())
}

#[test]
fn empty_binary_and_null_like_values_never_reach_storage_or_delete_existing_points() -> TestResult {
    for value in ["hex:", "b64:", "[ ]", "[! ]", "null", "NULL"] {
        for prefix in ["1// cpu{}", "=1//", "1//"] {
            let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
            assert_status(&update(&store, "1// cpu{}{unit=original} 7")?, "200 OK");
            let response = update(
                &store,
                &format!("2// cpu{{}}{{unit=changed}} 2\n{prefix} {value}"),
            )?;
            assert_status(&response, "400 Bad Request");
            assert_eq!(
                body(&response)?,
                "invalid update line",
                "unsupported values must be refused before any binary/delete-marker conversion"
            );
            let fetched = store.fetch(&request(None))?;
            assert_eq!(fetched.len(), 1, "no series may be added or removed");
            assert_eq!(
                fetched[0].ticks,
                [1],
                "the valid prefix must not be written"
            );
            assert_eq!(
                fetched[0].value_at(0),
                Value::Long(7),
                "the existing point must not be replaced or deleted"
            );
            assert_eq!(
                fetched[0]
                    .metadata
                    .attributes
                    .get("unit")
                    .map(String::as_str),
                Some("original"),
                "the refused request must not replace stored attributes"
            );
        }
    }
    Ok(())
}

#[test]
fn shallow_valid_nested_values_are_refused_by_scalar_parsing_not_after_encoding() -> TestResult {
    // Small depths are safe with the old parser too. Its post-encoding rejection has a
    // different public response; no stack-overflow probe is needed to establish the boundary.
    for depth in [1, 2, 4, 8] {
        let nested = format!("{}1{}", "[ ".repeat(depth), " ]".repeat(depth));
        for metadata in ["cpu{}", "cpu}x{}", "cpu{}{unit=percent}"] {
            let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
            let response = update(&store, &format!("1// safe{{}} 1\n2// {metadata} {nested}"))?;
            assert_status(&response, "400 Bad Request");
            assert_eq!(
                body(&response)?,
                "invalid update line",
                "nested syntax must be rejected before recursive parsing/encoding"
            );
            assert!(
                store.find(&selectors())?.is_empty(),
                "nested values must not leave an accepted prefix"
            );
        }
    }
    Ok(())
}

#[test]
fn closing_braces_and_quoted_extended_prefixes_remain_valid_scalar_data() -> TestResult {
    for value in [
        "HH:NaN:2",
        "Q:1:0:0:0",
        "[ [ 1 ] ]",
        "hex:ff",
        "b64:YQ==",
        ":custom",
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = update(
            &store,
            &format!("1// cpu}}x{{}}{{unit=percent}} '{value}'\n=2// '{value}'"),
        )?;
        assert_status(&response, "200 OK");
        let fetched = store.fetch(&request(Some(Type::String)))?;
        assert_eq!(fetched[0].metadata.name.as_deref(), Some("cpu}x"));
        assert_eq!(
            fetched[0].value_at(0),
            Value::from(value),
            "quoted syntax must stay literal text"
        );
        assert_eq!(fetched[0].ticks, [2, 1]);
    }
    Ok(())
}

#[test]
fn point_budget_is_checked_before_buffering_or_mutating_storage() -> TestResult {
    for points in [2048, 2049] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let text = format!("1// cpu{{}} 1\n{}", "=1// 2\n".repeat(points - 1));
        let response = update(&store, &text)?;
        if points == 2048 {
            assert_status(&response, "200 OK");
            assert_eq!(
                store.fetch(&request(None))?[0].value_at(0),
                Value::Long(2),
                "the allowed boundary must retain replacement order"
            );
        } else {
            assert_status(&response, "413 Payload Too Large");
            assert_eq!(body(&response)?, "Update point budget exceeded.");
            assert!(
                store.find(&selectors())?.is_empty(),
                "the entire over-budget request must be refused before writes"
            );
        }
    }
    Ok(())
}

#[test]
fn expanded_budget_charges_inherited_attributes_and_explicit_metadata_snapshots() -> TestResult {
    // Dense, individually small entries exercise map-allocation charges with a small body and
    // only a few MiB of allocations even before the fix, not the multi-GiB review reproducer.
    let entries = (0..1000)
        .map(|index| format!("a{index}=v"))
        .collect::<Vec<_>>()
        .join(",");
    for (text, accepted) in [
        (
            format!("1// cpu{{}}{{{entries}}} 1\n{}", "=1// 2\n".repeat(29)),
            true,
        ),
        (
            format!("1// cpu{{}}{{{entries}}} 1\n{}", "=1// 2\n".repeat(39)),
            false,
        ),
        (format!("1// cpu{{}}{{{entries}}} 1\n").repeat(15), true),
        (format!("1// cpu{{}}{{{entries}}} 1\n").repeat(22), false),
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let response = update(&store, &text)?;
        if accepted {
            assert_status(&response, "200 OK");
            assert_eq!(
                store.find(&selectors())?[0].attributes.len(),
                1000,
                "under-budget requests must retain every attribute"
            );
        } else {
            assert_status(&response, "413 Payload Too Large");
            assert_eq!(body(&response)?, "Update expanded buffer budget exceeded.");
            assert!(
                store.find(&selectors())?.is_empty(),
                "neither datapoints nor attribute replacements may be written before the budget check"
            );
        }
    }
    Ok(())
}

fn backend_request(stream: &mut TcpStream) -> io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut request_text = String::new();
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                TestError::BackendEof,
            ));
        }
        request_text.push_str(&line);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?,
            );
        }
    }
    let count = length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, TestError::BackendLength))?;
    let mut data = vec![0; count];
    reader.read_exact(&mut data)?;
    request_text.push_str(
        std::str::from_utf8(&data)
            .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?,
    );
    Ok(request_text)
}

#[test]
fn ingress_reaches_production_influx_http_transport_in_order_with_stamped_metadata() -> TestResult {
    let backend = TcpListener::bind("127.0.0.1:0")?;
    backend.set_nonblocking(true)?;
    let endpoint = Endpoint::parse(&format!("http://{}", backend.local_addr()?))?;
    let transport = HttpTransport::new(
        HttpClient::new(endpoint, Duration::from_secs(5)),
        "wire-fixture".into(),
        None,
    )?;
    let store: Arc<dyn Datastore> = Arc::new(InfluxDatastore::new(Box::new(transport)));
    thread::scope(|scope| -> TestResult {
        let server = scope.spawn(move || -> io::Result<Vec<String>> {
            let mut requests = Vec::new();
            for _ in 0..3 {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let (mut stream, _) = loop {
                    match backend.accept() {
                        Ok(connection) => break connection,
                        Err(source)
                            if source.kind() == io::ErrorKind::WouldBlock
                                && std::time::Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(source) => return Err(source),
                    }
                };
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                let incoming = backend_request(&mut stream)?;
                let reply = if incoming.starts_with("POST /api/v3/query_sql ") {
                    "[]"
                } else {
                    ""
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )?;
                stream.flush()?;
                requests.push(incoming);
            }
            Ok(requests)
        });
        let response_result = update(
            &store,
            "7// cpu{tenant=south}{unit=percent} 1\n=7// 'obsolete'\n=7// 2",
        );
        let requests = server.join().map_err(|_| TestError::ServerPanicked)??;
        let response = response_result?;
        assert_status(&response, "200 OK");
        assert!(requests[0].starts_with("POST /api/v3/write_lp?db=wire-fixture&precision=nanosecond&accept_partial=false HTTP/1.1\r\n"), "ingress must use the real transport's fail-closed write mode");
        let lines: Vec<_> = body(&requests[0])?.lines().collect();
        assert_eq!(lines.len(), 3, "all type transitions must reach storage");
        for (line, expected) in
            lines
                .iter()
                .zip(["value_l=1i", "value_s=\"obsolete\"", "value_l=2i"])
        {
            assert!(line.contains(expected), "input order lost: {lines:?}");
            assert!(
                line.contains(".owner=03030303-0303-0303-0303-030303030303"),
                "owner missing: {line}"
            );
            assert!(
                line.contains(".producer=04040404-0404-0404-0404-040404040404"),
                "producer missing: {line}"
            );
            assert!(
                line.contains("tenant=north"),
                "token labels must override input: {line}"
            );
            assert!(
                line.ends_with(" 7000"),
                "ticks must become nanoseconds: {line}"
            );
        }
        assert!(
            requests[1].starts_with("POST /api/v3/query_sql HTTP/1.1\r\n"),
            "attribute storage needs the production schema query"
        );
        let attributes = body(&requests[2])?;
        assert!(
            attributes.starts_with("_influxftl_series,"),
            "attributes must reach the metadata table: {attributes}"
        );
        assert!(
            attributes.contains("percent"),
            "attribute value was lost: {attributes}"
        );
        assert!(
            attributes.contains("03030303-0303-0303-0303-030303030303"),
            "attribute identity must be stamped too"
        );
        Ok(())
    })
}
