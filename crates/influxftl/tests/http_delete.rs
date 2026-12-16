// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Bounded deletion through the public configured HTTP server, using real Quasar tokens.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use influxftl::host::{CAPADD_TOKENS_VARIABLE, CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::influx::InfluxDatastore;
use influxftl::influx::client::{Endpoint, HttpClient};
use influxftl::influx::transport::HttpTransport;
use influxftl::{HostConfig, http};
use serde_json::json;
use warpscript::Value;
use warpscript::datastore::{
    BoundedDeleteError, Datastore, DeleteLimits, DeleteRequest, FetchRequest, MemoryDatastore,
    Selector,
};
use warpscript::datastore_auth::{AuthorizationError, LabelScope};
use warpscript::error::datastore::DatastoreError;
use warpscript::format::url_encode;
use warpscript::gts::{GeoTimeSerie, Metadata, NO_ELEVATION, NO_LOCATION};
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;
const OWNER: &str = "03030303-0303-0303-0303-030303030303";
const RAW_IO_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error("HTTP server thread panicked")]
    ServerPanicked,
    #[error("HTTP response is missing framing")]
    Framing,
}

fn configured(extra: &[(&str, &str)]) -> Result<HostConfig, Box<dyn Error>> {
    // Public deterministic fixtures, never deployment credentials.
    let mut properties = json!({
        "warp.aes.token": "hex:00000000000000000000000000000000",
        "warp.hash.token": "hex:01010101010101010101010101010101",
        "warp.hash.app": "hex:02020202020202020202020202020202",
    });
    for (name, value) in extra {
        properties[*name] = json!(value);
    }
    let text = properties.to_string();
    Ok(HostConfig::from_lookup(&|name| match name {
        CONFIG_VARIABLE => Some(OsString::from(&text)),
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
        producer_id: vec![3; 16],
        owner_id: vec![3; 16],
        app_name: "app".into(),
        indices: None,
        labels: Some(
            [
                ("tenant".into(), "north".into()),
                (".owner".into(), "forged".into()),
            ]
            .into(),
        ),
        attributes: None,
    }
}
fn metadata(name: &str) -> Metadata {
    Metadata {
        name: Some(name.into()),
        labels: [
            ("tenant".into(), "north".into()),
            (".owner".into(), OWNER.into()),
            (".producer".into(), OWNER.into()),
            (".app".into(), "app".into()),
        ]
        .into(),
        ..Metadata::default()
    }
}
fn selectors() -> Vec<Selector> {
    vec![Selector {
        class: "~.*".into(),
        labels: IndexMap::new(),
    }]
}
fn populated() -> Result<Arc<dyn Datastore>, Box<dyn Error>> {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    store.update_metadata(&[metadata("cpu")], false)?;
    Ok(store)
}

fn exchange(
    host: &HostConfig,
    store: Option<&Arc<dyn Datastore>>,
    method: &str,
    path: &str,
    headers: &str,
    body: impl AsRef<[u8]>,
) -> Result<String, Box<dyn Error>> {
    let data = body.as_ref();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(Duration::from_secs(10)))?;
    client.set_write_timeout(Some(Duration::from_secs(10)))?;
    thread::scope(|scope| {
        let server = scope.spawn(|| http::serve_with_config(&listener, Some(1), store, host));
        let transfer = (|| -> Result<String, Box<dyn Error>> {
            write!(
                client,
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n",
                data.len()
            )?;
            client.write_all(data)?;
            let mut reader = BufReader::new(&mut client);
            let mut response = String::new();
            let mut length = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 {
                    return Err(TestError::Framing.into());
                }
                response.push_str(&line);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = Some(value.trim().parse::<usize>()?);
                }
            }
            let length = length.ok_or(TestError::Framing)?;
            if method == "HEAD" {
                reader.read_to_string(&mut response)?;
            } else {
                let mut content = vec![0; length];
                reader.read_exact(&mut content)?;
                response.push_str(&String::from_utf8(content)?);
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
fn raw_exchange(
    host: &HostConfig,
    store: &Arc<dyn Datastore>,
    request: &[u8],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect_timeout(&listener.local_addr()?, RAW_IO_TIMEOUT)?;
    client.set_read_timeout(Some(RAW_IO_TIMEOUT))?;
    client.set_write_timeout(Some(RAW_IO_TIMEOUT))?;
    thread::scope(|scope| {
        let server = scope.spawn(|| http::serve_with_config(&listener, Some(1), Some(store), host));
        let transfer = (|| -> io::Result<Vec<u8>> {
            client.write_all(request)?;
            // Keep the write side open: EOF must not release a premature request-body read.
            let mut response = Vec::new();
            client.read_to_end(&mut response)?;
            Ok(response)
        })();
        // On timeout/error, close before joining to release a handler waiting for a missing body.
        drop(client);
        let served = server
            .join()
            .map_err(|_| {
                io::Error::new(io::ErrorKind::ConnectionAborted, TestError::ServerPanicked)
            })
            .and_then(|result| result);
        let response = transfer?;
        served?;
        Ok(response)
    })
}

fn body(response: &str) -> Result<&str, TestError> {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .ok_or(TestError::Framing)
}
fn assert_status(response: &str, code: u16) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {code} ")),
        "{response}"
    );
    assert!(
        response.contains("Access-Control-Allow-Origin: *\r\n"),
        "{response}"
    );
}
fn delete(
    store: &Arc<dyn Datastore>,
    params: &str,
    token: &WriteToken,
) -> Result<String, Box<dyn Error>> {
    exchange(
        &configured(&[])?,
        Some(store),
        "GET",
        &format!("/api/v0/delete?{params}"),
        &format!("X-Warp10-Token: {}\r\n", codec()?.encode_write(token)?),
        "",
    )
}

#[test]
fn token_scope_overrides_caller_and_never_uses_attributes_as_identity() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let own = metadata("cpu");
    let mut foreign_owner = own.clone();
    foreign_owner
        .labels
        .insert(".owner".into(), "foreign-owner".into());
    let mut foreign_app = own.clone();
    foreign_app
        .labels
        .insert(".app".into(), "foreign-app".into());
    let mut foreign_tenant = own.clone();
    foreign_tenant
        .labels
        .insert("tenant".into(), "south".into());
    let mut attribute_only = own.clone();
    attribute_only.labels.shift_remove("tenant");
    attribute_only
        .attributes
        .insert("tenant".into(), "north".into());
    let mut other_producer = own.clone();
    other_producer
        .labels
        .insert(".producer".into(), "another-producer".into());
    store.update_metadata(
        &[
            own,
            foreign_owner,
            foreign_app,
            foreign_tenant,
            attribute_only,
            other_producer,
        ],
        false,
    )?;
    let response = delete(
        &store,
        "selector=cpu%7B.owner=forged,.app=forged,tenant=south%7D&deleteall",
        &writer(),
    )?;
    assert_status(&response, 200);
    assert_eq!(
        body(&response)?.lines().count(),
        2,
        "owner/app/tenant forced, producer not forced"
    );
    assert_eq!(store.find(&selectors())?.len(), 4);
    Ok(())
}

#[test]
fn caller_producer_filter_survives_token_constraints() -> TestResult {
    let store = populated()?;
    assert_status(
        &delete(
            &store,
            "selector=cpu%7B.producer=someone-else%7D&deleteall",
            &writer(),
        )?,
        200,
    );
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}

#[test]
fn output_is_percent_encoded_with_both_blocks_crlf_and_owned_redaction() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let mut entry = metadata("~cpu +%'é");
    entry.labels.insert("x+y".into(), "a b\r\n{}".into());
    entry.attributes = [
        (".owner".into(), "visible attribute".into()),
        ("note".into(), "é +%".into()),
    ]
    .into();
    store.update_metadata(&[entry], false)?;
    let response = delete(
        &store,
        "selector=~.*%7B%7D&deleteall&dryrun=false",
        &writer(),
    )?;
    assert_status(&response, 200);
    assert!(response.contains("Content-Type: text/plain;charset=utf-8\r\n"));
    assert_eq!(
        body(&response)?,
        "%7Ecpu%20%2B%25%27%C3%A9{tenant=north,.app=app,x%2By=a%20b%0D%0A%7B%7D}{.owner=visible%20attribute,note=%C3%A9%20%2B%25}\r\n"
    );
    assert!(store.find(&selectors())?[0].labels.contains_key(".owner"));
    let mut exposed = writer();
    exposed.attributes = Some([(".expose".into(), "false".into())].into());
    let response = delete(&store, "selector=~.*%7B%7D&deleteall&dryrun", &exposed)?;
    assert!(body(&response)?.contains(&format!(".owner={OWNER}")));
    assert!(body(&response)?.contains(&format!(".producer={OWNER}")));
    Ok(())
}

#[test]
fn flags_use_presence_and_unbounded_preview_still_needs_confirmation() -> TestResult {
    for flags in [
        "deleteall&dryrun",
        "deleteall=&dryrun=",
        "deleteall=false&dryrun=false",
    ] {
        let store = populated()?;
        assert_status(
            &delete(&store, &format!("selector=cpu%7B%7D&{flags}"), &writer())?,
            200,
        );
        assert_eq!(store.find(&selectors())?.len(), 1);
    }
    let store = populated()?;
    assert_status(
        &delete(&store, "selector=cpu%7B%7D&dryrun=false", &writer())?,
        400,
    );
    assert_status(
        &delete(&store, "selector=cpu%7B%7D&deleteall=false", &writer())?,
        200,
    );
    assert_eq!(store.find(&selectors())?.len(), 0);
    Ok(())
}

fn write_points(store: &dyn Datastore) -> warpscript::Result<()> {
    let mut series = GeoTimeSerie::new();
    series.metadata = metadata("cpu");
    for tick in 0..5 {
        series.set_value(tick, NO_LOCATION, NO_ELEVATION, &Value::Long(tick), false);
    }
    store.update(&[series])
}
fn ticks(store: &dyn Datastore) -> warpscript::Result<Vec<i64>> {
    // The public datastore request is intentionally independent of script/HTTP auth.
    let request = FetchRequest {
        selectors: selectors(),
        start: i64::MIN,
        end: i64::MAX,
        count: None,
        value_type: None,
        boundary_pre: 0,
        boundary_post: 0,
        keep_empty: true,
        skip: 0,
        step: 1,
        timestep: None,
        series_skip: 0,
        series_count: i64::MAX,
    };

    Ok(store
        .fetch(&request)?
        .iter()
        .flat_map(|series| (0..series.size()).map(|index| series.tick_at(index)))
        .collect())
}

#[test]
fn ranges_are_paired_inclusive_numeric_or_iso_and_retain_metadata() -> TestResult {
    for range in [
        "start=1&end=3",
        "start=1970-01-01T00:00:00.000001Z&end=1970-01-01T00:00:00.000003Z",
        "start=%2B1&end=3&deleteall",
    ] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        write_points(store.as_ref())?;
        assert_status(
            &delete(&store, &format!("selector=cpu%7B%7D&{range}"), &writer())?,
            200,
        );
        assert_eq!(ticks(store.as_ref())?, vec![4, 0]);
        assert_eq!(store.find(&selectors())?.len(), 1);
    }
    let store = populated()?;
    assert_status(
        &delete(
            &store,
            "selector=cpu%7B%7D&start=-9223372036854775808&end=9223372036854775807",
            &writer(),
        )?,
        200,
    );
    assert_eq!(
        store.find(&selectors())?.len(),
        1,
        "explicit full range retains registration"
    );
    Ok(())
}

#[test]
fn invalid_parameters_are_private_and_leave_data_unchanged() -> TestResult {
    let store = populated()?;
    for params in [
        "deleteall",
        "selector=&deleteall",
        "selector=cpu&deleteall",
        "selector=%7B%7D&deleteall",
        "selector=cpu%7Bx%7D&deleteall",
        "selector=~%5B%7B%7D&deleteall",
        "selector=cpu%7B%7D&start=1",
        "selector=cpu%7B%7D&end=1",
        "selector=cpu%7B%7D&start=&end=1",
        "selector=cpu%7B%7D&start=3&end=2",
        "selector=cpu%7B%7D&start=now&end=3",
        "selector=cpu%7B%7D&start=%201&end=3",
        "selector=cpu%7B%7D&start=1&end=9223372036854775808",
        "selector=cpu%7B%7D&start=1970-01-01T00:00:00&end=3",
        "selector=%GG&deleteall",
        "selector=%FF&deleteall",
        "selector=cpu%7B%7D&deleteall&%GG=private-parameter-name",
        "selector=cpu%7B%7D&deleteall&%FF=private-parameter-name",
        "selector=cpu%7Bhost=%25GG%7D&deleteall",
    ] {
        let response = delete(&store, params, &writer())?;
        assert_status(&response, 400);
        assert!(!body(&response)?.contains(params));
    }
    for option in [
        "minage",
        "metaonly",
        "activeafter",
        "quietafter",
        "nocache",
        "cache",
        "nopersist",
        "persist",
        "format",
        "showerrors",
        "expected",
        "gcount",
        "unknown",
    ] {
        assert_status(
            &delete(
                &store,
                &format!("selector=cpu%7B%7D&deleteall&{option}=false"),
                &writer(),
            )?,
            400,
        );
    }
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}

#[test]
fn header_is_the_only_authority_and_invalid_auth_precedes_selector_inspection() -> TestResult {
    let store = populated()?;
    let host = configured(&[])?;
    let valid = codec()?.encode_write(&writer())?;
    for (headers, path) in [
        (
            String::new(),
            format!("/api/v0/delete?token={valid}&selector=cpu%7B%7D&deleteall"),
        ),
        (
            "Authorization: Bearer exec-only-fixture\r\n".into(),
            "/api/v0/delete?selector=cpu%7B%7D&deleteall".into(),
        ),
        (
            "X-Warp10-Token: private-invalid-token\r\n".into(),
            format!("/api/v0/delete?token={valid}&selector=~%5B%7B%7D&deleteall"),
        ),
        (
            "X-Warp10-Token: legacy-fixture\r\n".into(),
            "/api/v0/delete".into(),
        ),
    ] {
        let response = exchange(&host, Some(&store), "GET", &path, &headers, "")?;
        assert_status(&response, 403);
        for secret in [
            valid.as_str(),
            "private-invalid-token",
            "legacy-fixture",
            "regex",
        ] {
            assert!(!body(&response)?.contains(secret));
        }
    }
    let response = exchange(
        &host,
        Some(&store),
        "GET",
        "/api/v0/delete?token=wrong&selector=cpu%7B%7D&deleteall&dryrun",
        &format!("x-WaRp10-ToKeN: {valid}\r\n"),
        "",
    )?;
    assert_status(&response, 200);
    assert_status(
        &exchange(
            &HostConfig::default(),
            Some(&store),
            "GET",
            "/api/v0/delete?selector=cpu%7B%7D&deleteall",
            &format!("X-Warp10-Token: {valid}\r\n"),
            "",
        )?,
        403,
    );
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}

#[test]
fn unauthorized_post_is_rejected_before_reading_the_declared_form_body() -> TestResult {
    let host = configured(&[])?;
    let mut denied = writer();
    denied.attributes = Some([(".nodelete".into(), "false".into())].into());
    let denied_token = codec()?.encode_write(&denied)?;
    for (case, token) in [
        ("missing", None),
        ("invalid", Some("invalid-delete-token")),
        ("denied", Some(denied_token.as_str())),
    ] {
        let probe = Arc::new(AccessProbe::default());
        let store: Arc<dyn Datastore> = probe.clone();
        let credential =
            token.map_or_else(String::new, |token| format!("X-Warp10-Token: {token}\r\n"));
        let request = format!(
            "POST /api/v0/delete?selector=cpu%7B%7D&deleteall HTTP/1.1\r\n\
             Host: localhost\r\n{credential}\
             Content-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: 64\r\n\r\n"
        );
        let started = Instant::now();
        let response = raw_exchange(&host, &store, request.as_bytes())?;
        assert!(
            started.elapsed() < RAW_IO_TIMEOUT,
            "{case}: authorization must not wait for the withheld body"
        );
        assert!(
            response.starts_with(b"HTTP/1.1 403 "),
            "{case}: expected forbidden before sending any form bytes"
        );
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            0,
            "{case}: authorization rejection must not access the backend"
        );
        if let Some(token) = token {
            assert!(
                !response
                    .windows(token.len())
                    .any(|bytes| bytes == token.as_bytes()),
                "{case}: response must not expose the fixture credential"
            );
        }
    }
    Ok(())
}

#[test]
fn expired_wrong_kind_denied_delegated_and_unsupported_tokens_are_private() -> TestResult {
    let store = populated()?;
    let mut records = vec![];
    let mut expired = writer();
    expired.expiry_timestamp = 1;
    records.push(expired);
    let mut delegated = writer();
    delegated.producer_id = vec![4; 16];
    records.push(delegated);
    let mut lookup = writer();
    lookup.lookup = Some(true);
    records.push(lookup);
    let mut indexed = writer();
    indexed.indices = Some(vec![1]);
    records.push(indexed);
    let mut malformed = writer();
    malformed.owner_id = vec![3; 15];
    records.push(malformed);
    for policy in [
        ".nodelete",
        ".scope",
        "accel.nocache",
        "accel.nopersist",
        ".fdbtp",
    ] {
        let mut token = writer();
        token.attributes = Some([(policy.into(), "private-policy=false".into())].into());
        records.push(token);
    }
    for value in ["", "=north", "~private.*"] {
        let mut token = writer();
        token.labels = Some([("tenant".into(), value.into())].into());
        records.push(token);
        let mut token = writer();
        token.app_name = value.into();
        records.push(token);
    }
    for record in records {
        let token = codec()?.encode_write(&record)?;
        let response = exchange(
            &configured(&[])?,
            Some(&store),
            "GET",
            "/api/v0/delete?selector=%GG&deleteall",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        assert_status(&response, 403);
        for secret in [
            token.as_str(),
            "private-policy",
            "private.*",
            ".scope",
            "tenant",
            "producer",
        ] {
            assert!(!body(&response)?.contains(secret));
        }
    }
    let read = ReadToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        groovy: None,
        max_fetch_size: None,
        app_name: None,
        apps: vec![],
        owners: vec![],
        producers: vec![],
        billed_id: vec![3; 16],
        hooks: None,
        attributes: None,
        labels: None,
        dataviz: None,
    };
    let token = codec()?.encode_read(&read)?;
    assert_status(
        &exchange(
            &configured(&[])?,
            Some(&store),
            "GET",
            "/api/v0/delete?selector=cpu%7B%7D&deleteall",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?,
        403,
    );
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}

#[test]
fn methods_head_and_preflight_have_explicit_semantics() -> TestResult {
    let host = configured(&[])?;
    let token = codec()?.encode_write(&writer())?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    for method in ["GET", "POST", "HEAD"] {
        let store = populated()?;
        let response = exchange(
            &host,
            Some(&store),
            method,
            "/api/v0/delete?selector=cpu%7B%7D&deleteall",
            &headers,
            "",
        )?;
        assert_status(&response, 200);
        assert!(
            store.find(&selectors())?.is_empty(),
            "{method} really mutates, including HEAD"
        );
        if method == "HEAD" {
            assert_eq!(body(&response)?, "");
            assert!(!response.contains("Content-Length: 0\r\n"));
        }
    }
    for method in ["PUT", "DELETE", "PATCH"] {
        assert_status(
            &exchange(
                &host,
                Some(&populated()?),
                method,
                "/api/v0/delete",
                &headers,
                "",
            )?,
            405,
        );
    }
    let response = exchange(
        &HostConfig::default(),
        None,
        "OPTIONS",
        "/api/v0/delete",
        "",
        "",
    )?;
    assert_status(&response, 200);
    assert_eq!(body(&response)?, "");
    let response = exchange(&host, Some(&populated()?), "HEAD", "/api/v0/delete", "", "")?;
    assert_status(&response, 403);
    assert_eq!(body(&response)?, "");
    Ok(())
}

#[test]
fn raw_head_has_no_entity_for_deletion_or_early_framing_and_auth_rejections() -> TestResult {
    let host = configured(&[])?;
    let token = codec()?.encode_write(&writer())?;
    let credential = format!("X-Warp10-Token: {token}\r\n");
    let mut denied = writer();
    denied.attributes = Some([(".nodelete".into(), "false".into())].into());
    let denied_token = codec()?.encode_write(&denied)?;
    let target = "/api/v0/delete?selector=cpu%7B%7D&deleteall";
    for (case, path, headers, status) in [
        (
            "deletion",
            target,
            format!("{credential}Content-Length: 0\r\n"),
            200,
        ),
        (
            "invalid parameters",
            "/api/v0/delete?selector=%GG&deleteall",
            format!("{credential}Content-Length: 0\r\n"),
            400,
        ),
        (
            "early header rejection",
            target,
            format!("{credential}X-Warp10-Now: 0\r\nContent-Length: 64\r\n"),
            400,
        ),
        (
            "invalid length",
            target,
            format!("{credential}Content-Length: invalid\r\n"),
            400,
        ),
        (
            "chunked framing",
            target,
            format!("{credential}Transfer-Encoding: chunked\r\n"),
            400,
        ),
        (
            "body limit",
            target,
            format!("{credential}Content-Length: 65537\r\n"),
            413,
        ),
        ("missing token", target, "Content-Length: 0\r\n".into(), 403),
        (
            "invalid token",
            target,
            "X-Warp10-Token: invalid-delete-token\r\nContent-Length: 0\r\n".into(),
            403,
        ),
        (
            "denied token",
            target,
            format!("X-Warp10-Token: {denied_token}\r\nContent-Length: 0\r\n"),
            403,
        ),
    ] {
        let store = populated()?;
        let request = format!("HEAD {path} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n");
        let response = raw_exchange(&host, &store, request.as_bytes())?;
        assert!(
            response.starts_with(format!("HTTP/1.1 {status} ").as_bytes()),
            "{case}: unexpected HEAD status"
        );
        let head_end = response
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .ok_or(TestError::Framing)?
            + 4;
        assert_eq!(
            response.len(),
            head_end,
            "{case}: HEAD emitted entity bytes"
        );
        let head = std::str::from_utf8(&response[..head_end])?;
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "))
            .ok_or(TestError::Framing)?
            .parse()?;
        assert!(
            length > 0,
            "{case}: HEAD must retain the representation length"
        );
        if status == 200 {
            assert!(
                store.find(&selectors())?.is_empty(),
                "successful HEAD must actually delete the selected series"
            );
        } else {
            assert_eq!(
                store.find(&selectors())?.len(),
                1,
                "{case}: rejected HEAD must leave data unchanged"
            );
        }
    }
    Ok(())
}

#[test]
fn post_form_uses_query_first_values_and_never_body_tokens_for_auth() -> TestResult {
    let store = populated()?;
    let host = configured(&[])?;
    let token = codec()?.encode_write(&writer())?;
    let headers = format!(
        "X-Warp10-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded; charset=utf-8\r\n"
    );
    let response = exchange(
        &host,
        Some(&store),
        "POST",
        "/api/v0/delete?selector=cpu%7B%7D&selector=wrong%7B%7D&dryrun=false",
        &headers,
        "selector=wrong%7B%7D&deleteall=false&token=invalid",
    )?;
    assert_status(&response, 200);
    assert!(body(&response)?.starts_with("cpu{"));
    assert_eq!(store.find(&selectors())?.len(), 1);
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            "/api/v0/delete",
            "Content-Type: application/x-www-form-urlencoded\r\n",
            format!("selector=cpu%7B%7D&deleteall&token={token}"),
        )?,
        403,
    );
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            "/api/v0/delete",
            &headers,
            [0xff],
        )?,
        400,
    );
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            "/api/v0/delete",
            &headers,
            "selector=cpu%7B%7D&deleteall&dryrun&x=%GG",
        )?,
        400,
    );
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "GET",
            "/api/v0/delete?selector=cpu%7B%7D&deleteall",
            &headers,
            "dryrun",
        )?,
        400,
    );
    assert_status(
        &exchange(
            &host,
            Some(&store),
            "POST",
            "/api/v0/delete?selector=cpu%7B%7D&deleteall",
            &format!("X-Warp10-Token: {token}\r\nContent-Type: application/json\r\n"),
            "{}",
        )?,
        400,
    );
    Ok(())
}

#[test]
fn nonempty_body_without_content_type_is_rejected_before_storage() -> TestResult {
    let host = configured(&[])?;
    let token = codec()?.encode_write(&writer())?;
    for method in ["GET", "POST"] {
        let backend = Arc::new(AccessProbe::default());
        let probe: Arc<dyn Datastore> = backend.clone();
        let populated = populated()?;
        let before = populated.find(&selectors())?;
        for store in [&probe, &populated] {
            let response = exchange(
                &host,
                Some(store),
                method,
                "/api/v0/delete?selector=cpu%7B%7D&deleteall",
                &format!("X-Warp10-Token: {token}\r\n"),
                "private-untyped-body",
            )?;
            assert_status(&response, 400);
            assert_eq!(
                body(&response)?,
                "Invalid or unsupported delete parameters."
            );
        }
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        assert_eq!(populated.find(&selectors())?, before);
    }
    Ok(())
}

#[test]
fn series_budget_refuses_the_whole_selection_for_preview_and_mutation() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    store.update_metadata(
        &(0..101)
            .map(|i| metadata(&format!("cpu{i:03}")))
            .collect::<Vec<_>>(),
        false,
    )?;
    let points: Vec<_> = (0..101)
        .map(|i| {
            let mut series = GeoTimeSerie::new();
            series.metadata = metadata(&format!("cpu{i:03}"));
            series.set_value(1, NO_LOCATION, NO_ELEVATION, &Value::Long(7), false);
            series
        })
        .collect();
    store.update(&points)?;
    for suffix in ["&dryrun", "", "&start=1&end=2"] {
        assert_status(
            &delete(
                &store,
                &format!("selector=~.*%7B%7D&deleteall{suffix}"),
                &writer(),
            )?,
            413,
        );
        assert_eq!(store.find(&selectors())?.len(), 101);
        assert_eq!(
            ticks(store.as_ref())?,
            vec![1; 101],
            "points survive ranged refusal too"
        );
    }
    assert_status(
        &delete(&store, "selector=~cpu0.*%7B%7D&deleteall", &writer())?,
        200,
    );
    assert_eq!(
        store.find(&selectors())?.len(),
        1,
        "exactly 100 is accepted"
    );
    Ok(())
}

#[test]
fn metadata_budget_is_aggregate_includes_attributes_and_never_mutates_on_refusal() -> TestResult {
    for (count, bytes) in [(1, 3_000_000), (2, 1_500_000)] {
        let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        let entries: Vec<_> = (0..count)
            .map(|i| {
                let mut entry = metadata(&format!("cpu{i}"));
                entry
                    .attributes
                    .insert("huge".into(), "é".repeat(bytes / 2));
                entry
            })
            .collect();
        store.update_metadata(&entries, false)?;
        for suffix in ["&dryrun=false", "", "&start=0&end=1"] {
            assert_status(
                &delete(
                    &store,
                    &format!("selector=~.*%7B%7D&deleteall{suffix}"),
                    &writer(),
                )?,
                413,
            );
            assert_eq!(store.find(&selectors())?, entries);
        }
    }
    Ok(())
}

#[test]
fn unsupported_config_and_header_policies_fail_closed() -> TestResult {
    let store = populated()?;
    let token = codec()?.encode_write(&writer())?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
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
        for value in ["", "false", "true"] {
            assert_status(
                &exchange(
                    &configured(&[(property, value)])?,
                    Some(&store),
                    "GET",
                    "/api/v0/delete?selector=cpu%7B%7D&deleteall",
                    &headers,
                    "",
                )?,
                400,
            );
        }
    }
    for value in ["", "false", "private disable reason"] {
        let response = exchange(
            &configured(&[("warp.delete.disabled", value)])?,
            Some(&store),
            "GET",
            "/api/v0/delete?selector=cpu%7B%7D&deleteall",
            &headers,
            "",
        )?;
        assert_status(&response, 403);
        assert!(!body(&response)?.contains("private disable reason"));
    }
    for (property, value) in [
        ("warp.timeunits", "ns"),
        ("warp10.absent.label.support", "false"),
    ] {
        assert_status(
            &exchange(
                &configured(&[(property, value)])?,
                Some(&store),
                "GET",
                "/api/v0/delete?selector=cpu%7B%7D&deleteall",
                &headers,
                "",
            )?,
            400,
        );
    }
    let exposed = exchange(
        &configured(&[("warp10.expose.owner.producer", "true")])?,
        Some(&store),
        "GET",
        "/api/v0/delete?selector=cpu%7B%7D&deleteall&dryrun",
        &headers,
        "",
    )?;
    assert_status(&exposed, 200);
    assert!(body(&exposed)?.contains(&format!(".owner={OWNER}")));
    assert!(body(&exposed)?.contains(&format!(".producer={OWNER}")));
    for extra in [
        "X-Warp10-Accelerator: nocache\r\n",
        "X-Warp10-Datalog: private\r\n",
        "X-Warp10-Find-Attr-X: private\r\n",
        "X-Warp10-Now: 0\r\n",
        "Content-Encoding: gzip\r\n",
        "Content-Type: application/json\r\n",
        "Content-Type: application/gzip\r\n",
        "X-Warp10-Token: second-token\r\n",
        "Content-Length: 0\r\n",
        "Content-Type: text/plain\r\nContent-Type: application/json\r\n",
        "Transfer-Encoding: chunked\r\n",
    ] {
        assert_status(
            &exchange(
                &configured(&[])?,
                Some(&store),
                "GET",
                "/api/v0/delete?selector=cpu%7B%7D&deleteall",
                &format!("{headers}{extra}"),
                "",
            )?,
            400,
        );
    }
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}

#[derive(Debug, Default)]
struct AccessProbe {
    calls: AtomicUsize,
}

impl AccessProbe {
    fn accessed<T>(&self) -> warpscript::Result<T> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(DatastoreError::Unnamed.into())
    }
}

impl Datastore for AccessProbe {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        self.accessed()
    }
    fn find_scoped(&self, _: &[Selector], _: &LabelScope) -> warpscript::Result<Vec<Metadata>> {
        self.accessed()
    }
    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        self.accessed()
    }
    fn fetch_scoped(
        &self,
        _: &FetchRequest,
        _: &LabelScope,
    ) -> warpscript::Result<Vec<GeoTimeSerie>> {
        self.accessed()
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        self.accessed()
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        self.accessed()
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        self.accessed()
    }
    fn delete_scoped(
        &self,
        _: &DeleteRequest,
        _: &LabelScope,
    ) -> warpscript::Result<Vec<Metadata>> {
        self.accessed()
    }
    fn delete_scoped_bounded(
        &self,
        _: &DeleteRequest,
        _: &LabelScope,
        _: DeleteLimits,
    ) -> Result<Vec<Metadata>, BoundedDeleteError> {
        self.accessed().map_err(Into::into)
    }
}

#[derive(Debug, Default)]
struct Refusing {
    reads: AtomicUsize,
    mutations: AtomicUsize,
    invalid_metadata: bool,
    authorization_error: bool,
}
impl Datastore for Refusing {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
    fn find_scoped(&self, _: &[Selector], _: &LabelScope) -> warpscript::Result<Vec<Metadata>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.authorization_error {
            Err(AuthorizationError::UnsupportedPolicy("private backend credential".into()).into())
        } else if self.invalid_metadata {
            Ok(vec![Metadata::default()])
        } else {
            Err(DatastoreError::Backend {
                operation: "private backend detail",
                message: "private backend credential".into(),
            }
            .into())
        }
    }
    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        Err(DatastoreError::Unnamed.into())
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        Err(DatastoreError::Unnamed.into())
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Err(DatastoreError::Unnamed.into())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
    fn delete_scoped(
        &self,
        _: &DeleteRequest,
        _: &LabelScope,
    ) -> warpscript::Result<Vec<Metadata>> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
}

#[test]
fn default_backend_never_falls_back_or_prelooks_up_and_errors_are_private() -> TestResult {
    let backend = Arc::new(Refusing::default());
    let store: Arc<dyn Datastore> = backend.clone();
    assert_status(
        &delete(&store, "selector=cpu%7B%7D&deleteall", &writer())?,
        500,
    );
    assert_eq!(backend.reads.load(Ordering::SeqCst), 0);
    assert_eq!(backend.mutations.load(Ordering::SeqCst), 0);
    let response = delete(&store, "selector=cpu%7B%7D&deleteall&dryrun", &writer())?;
    assert_status(&response, 500);
    assert!(!body(&response)?.contains("private backend"));
    let invalid: Arc<dyn Datastore> = Arc::new(Refusing {
        invalid_metadata: true,
        ..Refusing::default()
    });
    assert_status(
        &delete(&invalid, "selector=cpu%7B%7D&deleteall&dryrun", &writer())?,
        500,
    );
    let token = codec()?.encode_write(&writer())?;
    assert_status(
        &exchange(
            &configured(&[])?,
            None,
            "GET",
            "/api/v0/delete?selector=cpu%7B%7D&deleteall",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?,
        500,
    );
    Ok(())
}

#[test]
fn backend_authorization_failure_after_valid_quasar_auth_is_private() -> TestResult {
    let backend = Arc::new(Refusing {
        authorization_error: true,
        ..Refusing::default()
    });
    let store: Arc<dyn Datastore> = backend.clone();
    let response = delete(&store, "selector=cpu%7B%7D&deleteall&dryrun", &writer())?;
    assert_status(&response, 403);
    assert_eq!(body(&response)?, "Missing or invalid token.");
    assert_eq!(backend.reads.load(Ordering::SeqCst), 1);
    assert_eq!(backend.mutations.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn influx_table_drop_backend_refuses_without_contacting_transport() -> TestResult {
    let backend = TcpListener::bind("127.0.0.1:0")?;
    backend.set_nonblocking(true)?;
    let endpoint = Endpoint::parse(&format!("http://{}", backend.local_addr()?))?;
    let transport = HttpTransport::new(
        HttpClient::new(endpoint, Duration::from_secs(1)),
        "test".into(),
        None,
    )?;
    let store: Arc<dyn Datastore> = Arc::new(InfluxDatastore::new(Box::new(transport)));
    assert_status(
        &delete(&store, "selector=cpu%7B%7D&deleteall", &writer())?,
        500,
    );
    assert!(
        matches!(backend.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock),
        "scoped refusal must not contact Influx at all"
    );
    Ok(())
}

#[test]
fn equal_negative_and_nonintersecting_ranges_and_previews() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    write_points(store.as_ref())?;
    assert_status(
        &delete(
            &store,
            "selector=cpu%7B%7D&start=0&end=4&dryrun=false",
            &writer(),
        )?,
        200,
    );
    assert_eq!(ticks(store.as_ref())?, vec![4, 3, 2, 1, 0]);
    let response = delete(&store, "selector=cpu%7B%7D&start=-3&end=-1", &writer())?;
    assert_status(&response, 200);
    assert!(
        body(&response)?.starts_with("cpu{"),
        "selected metadata is returned even without matching points"
    );
    assert_status(
        &delete(&store, "selector=cpu%7B%7D&start=2&end=2", &writer())?,
        200,
    );
    assert_eq!(ticks(store.as_ref())?, vec![4, 3, 1, 0]);
    let response = delete(&store, "selector=absent%7B%7D&deleteall", &writer())?;
    assert_status(&response, 200);
    assert_eq!(body(&response)?, "");
    Ok(())
}

#[test]
fn form_body_limit_refuses_before_mutation_with_cors() -> TestResult {
    let store = populated()?;
    let token = codec()?.encode_write(&writer())?;
    // Withhold the rejected body: sending it after an early response races TCP reset on close.
    let request = format!(
        "POST /api/v0/delete?selector=cpu%7B%7D&deleteall HTTP/1.1\r\nHost: localhost\r\nX-Warp10-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 65537\r\n\r\n"
    );
    let response = String::from_utf8(raw_exchange(&configured(&[])?, &store, request.as_bytes())?)?;
    assert_status(&response, 413);
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}

#[test]
fn redacted_identity_metadata_is_still_charged_and_large_success_is_bounded() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let mut entry = metadata("cpu");
    entry
        .labels
        .insert(".producer".into(), "x".repeat(3_000_000));
    store.update_metadata(&[entry.clone()], false)?;
    assert_status(
        &delete(&store, "selector=cpu%7B%7D&deleteall", &writer())?,
        413,
    );
    assert_eq!(store.find(&selectors())?, vec![entry]);
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let mut entry = metadata("cpu");
    entry.attributes.insert("note".into(), "%".repeat(500_000));
    store.update_metadata(&[entry], false)?;
    let response = delete(&store, "selector=cpu%7B%7D&deleteall", &writer())?;
    assert_status(&response, 200);
    assert!(body(&response)?.len() > 1_500_000);
    assert!(body(&response)?.len() <= 8 * 1024 * 1024);
    assert_eq!(store.find(&selectors())?.len(), 0);
    Ok(())
}

#[test]
fn unsupported_gzip_content_type_cannot_turn_an_empty_decoded_body_into_deletion() -> TestResult {
    let store = populated()?;
    let token = codec()?.encode_write(&writer())?;
    let gzip =
        flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default()).finish()?;
    let response = exchange(
        &configured(&[])?,
        Some(&store),
        "POST",
        "/api/v0/delete?selector=cpu%7B%7D&deleteall",
        &format!("X-Warp10-Token: {token}\r\nContent-Type: application/gzip\r\n"),
        gzip,
    )?;
    assert_status(&response, 400);
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}

#[test]
fn encoded_selector_layers_are_data_not_script() -> TestResult {
    let store: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let name = "cpu+' DROP 'é";
    store.update_metadata(&[metadata(name)], false)?;
    let selector = format!("{}{{}}", url_encode(name));
    let response = delete(
        &store,
        &format!("selector={}&deleteall&dryrun", url_encode(&selector)),
        &writer(),
    )?;
    assert_status(&response, 200);
    assert!(body(&response)?.starts_with(&url_encode(name)));
    assert_eq!(store.find(&selectors())?.len(), 1);
    Ok(())
}
