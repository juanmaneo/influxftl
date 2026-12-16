// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! FIND behavior through the public configured HTTP server, not interpreter test hooks.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use influxftl::host::{CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::{HostConfig, http};
use serde_json::json;
use warpscript::datastore::{Datastore, DeleteRequest, FetchRequest, MemoryDatastore, Selector};
use warpscript::datastore_auth::{AuthorizationError, LabelScope};
use warpscript::encoding::hex_encode;
use warpscript::error::datastore::DatastoreError;
use warpscript::format::url_encode;
use warpscript::gts::GeoTimeSerie;
use warpscript::gts::Metadata;
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};
use warpscript::{Stack, Value};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error("HTTP server thread panicked")]
    ServerPanicked,
    #[error("HTTP response lacks a body separator")]
    MissingBody,
    #[error("expected metadata output")]
    UnexpectedValue,
}

// Public deterministic codec fixtures, not deployment secrets.
fn codec() -> Result<QuasarCodec, Box<dyn Error>> {
    Ok(QuasarCodec::new(&[0; 16], &[1; 16])?)
}

fn configured() -> Result<HostConfig, Box<dyn Error>> {
    configured_with_properties(json!({}))
}

fn configured_with_properties(
    mut settings: serde_json::Value,
) -> Result<HostConfig, Box<dyn Error>> {
    settings["warp.aes.token"] = format!("hex:{}", hex_encode(&[0; 16])).into();
    settings["warp.hash.token"] = format!("hex:{}", hex_encode(&[1; 16])).into();
    settings["warp.hash.app"] = format!("hex:{}", hex_encode(&[2; 16])).into();
    let properties = settings.to_string();
    Ok(HostConfig::from_lookup(&|name| match name {
        CONFIG_VARIABLE => Some(OsString::from(&properties)),
        HTTP_BEARER_TOKEN_VARIABLE => Some(OsString::from("exec-only-fixture")),
        _ => None,
    })?)
}

fn reader() -> ReadToken {
    ReadToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        groovy: None,
        max_fetch_size: None,
        app_name: Some("issuer".into()),
        apps: vec!["app".into()],
        owners: vec![vec![3; 16]],
        producers: vec![vec![3; 16]],
        billed_id: vec![3; 16],
        hooks: None,
        attributes: None,
        labels: Some([("tenant".into(), "=north".into())].into()),
        dataviz: None,
    }
}

fn metadata(name: &str, tenant: &str) -> Metadata {
    Metadata {
        name: Some(name.into()),
        labels: [
            ("z".into(), "space + % ' é".into()),
            ("tenant".into(), tenant.into()),
            (
                ".owner".into(),
                "03030303-0303-0303-0303-030303030303".into(),
            ),
            (
                ".producer".into(),
                "03030303-0303-0303-0303-030303030303".into(),
            ),
            (".app".into(), "app".into()),
        ]
        .into(),
        attributes: [("z".into(), "last".into()), ("a".into(), "first".into())].into(),
        last_activity: 123,
        last_activity_set: true,
        ..Metadata::default()
    }
}

fn store() -> Result<Arc<dyn Datastore>, Box<dyn Error>> {
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    datastore.update_metadata(
        &[
            metadata("aaa", "south"),
            metadata("cpu", "north"),
            metadata("ram", "north"),
        ],
        false,
    )?;
    Ok(datastore)
}

fn exchange(
    host: &HostConfig,
    datastore: Option<&Arc<dyn Datastore>>,
    method: &str,
    path: &str,
    headers: &str,
    body: impl AsRef<[u8]>,
) -> Result<String, Box<dyn Error>> {
    let request_body = body.as_ref();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    client.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        client,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n",
        request_body.len()
    )?;
    client.write_all(request_body)?;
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

fn find(parameters: &str, token: &str) -> Result<String, Box<dyn Error>> {
    exchange(
        &configured()?,
        Some(&store()?),
        "GET",
        &format!("/api/v0/find?{parameters}"),
        &format!("X-Warp10-Token: {token}\r\n"),
        "",
    )
}

fn assert_status(response: &str, status: &str) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}\r\n")),
        "{response}"
    );
    assert!(
        response.contains("Access-Control-Allow-Origin: *\r\n"),
        "find responses need CORS: {response}"
    );
}

#[test]
fn json_uses_metadata_schema_and_scopes_before_pagination() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let response = find(
        "selector=~.*%7Btenant=south,.owner=forged%7D&format=json&gskip=1&limit=0&gcount=1",
        &token,
    )?;
    assert_status(&response, "200 OK");
    assert!(response.contains("Content-Type: application/json;charset=utf-8\r\n"));
    let output: serde_json::Value = serde_json::from_str(body(&response)?)?;
    assert_eq!(
        output,
        json!([{
            "c": "ram", "l": {"z": "space + % ' é", "tenant": "north", ".app": "app"},
            "a": {"z": "last", "a": "first"}, "la": 0
        }]),
        "JSON must contain metadata, not exec-stack GTS values"
    );
    Ok(())
}

#[test]
fn text_is_percent_encoded_and_flags_are_presence_based() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let response = find("selector=cpu%7B%7D&showattr=false&sortmeta=false", &token)?;
    assert_status(&response, "200 OK");
    assert_eq!(
        body(&response)?,
        "cpu{.app=app,tenant=north,z=space%20%2B%20%25%20%27%20%C3%A9}{a=first,z=last}\n"
    );
    let plain = find("selector=cpu%7B%7D", &token)?;
    assert!(
        !body(&plain)?.contains("first"),
        "attributes require showattr for text"
    );
    Ok(())
}

#[test]
fn selectors_preserve_order_duplicates_and_a_shared_page_budget() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let response = find(
        "selector=ram%7B%7D+cpu%7B%7D+cpu%7B%7D&format=json&gskip=1&gcount=2",
        &token,
    )?;
    assert_status(&response, "200 OK");
    let output: serde_json::Value = serde_json::from_str(body(&response)?)?;
    assert_eq!(
        output
            .as_array()
            .ok_or(TestError::UnexpectedValue)?
            .iter()
            .map(|entry| &entry["c"])
            .collect::<Vec<_>>(),
        vec![&json!("cpu"), &json!("cpu")]
    );
    for pagination in ["limit=0", "gcount=-1", "gskip=-1&gcount=0"] {
        let empty = find(
            &format!("selector=cpu%7B%7D&format=json&{pagination}"),
            &token,
        )?;
        assert_status(&empty, "200 OK");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body(&empty)?)?,
            json!([])
        );
    }
    Ok(())
}

#[test]
fn form_posts_decode_once_query_values_precede_body_and_token_parameter_precedes_header()
-> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let response = exchange(
        &configured()?,
        Some(&store()?),
        "POST",
        &format!(
            "/api/v0/find?token={}&selector=cpu%7B%7D",
            url_encode(&token)
        ),
        "cOnTeNt-TyPe: application/x-www-form-urlencoded; charset=UTF-8\r\nx-warp10-token: invalid-header\r\n",
        "selector=ram%7B%7D&showattr&sortmeta",
    )?;
    assert_status(&response, "200 OK");
    assert!(body(&response)?.starts_with("cpu{"));
    assert!(body(&response)?.contains("{a=first,z=last}"));
    let duplicate = find(
        &format!(
            "selector=cpu%7B%7D&selector=ram%7B%7D&token={}",
            url_encode(&token)
        ),
        "bad-header",
    )?;
    assert_status(&duplicate, "200 OK");
    assert!(body(&duplicate)?.starts_with("cpu{"));
    let bad_parameter = find("selector=cpu%7B%7D&token=", &token)?;
    assert_status(&bad_parameter, "403 Forbidden");
    Ok(())
}

#[test]
fn output_scripts_roundtrip_hostile_metadata_without_executing_it() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let name = "evil ' STOP % {}+é";
    let mut hostile = metadata(name, "north");
    hostile
        .attributes
        .insert("quote'".into(), "' EVAL\n%{}+".into());
    datastore.update_metadata(&[hostile], false)?;
    for format in ["warpscript", "clearwarpscript"] {
        let response = exchange(
            &configured()?,
            Some(&datastore),
            "GET",
            &format!("/api/v0/find?selector=~.*%7B%7D&format={format}"),
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        assert_status(&response, "200 OK");
        let mut stack = Stack::new();
        stack.exec(body(&response)?)?;
        let result = stack.pop()?;
        let recovered = match result {
            Value::Encoder(encoder) => encoder.borrow().metadata.clone(),
            Value::Gts(series) => series.borrow().metadata.clone(),
            _ => return Err(TestError::UnexpectedValue.into()),
        };
        assert_eq!(recovered.name.as_deref(), Some(name));
        assert_eq!(recovered.attributes["quote'"], "' EVAL\n%{}+");
        assert!(!recovered.labels.contains_key(".owner"));
        assert!(!recovered.labels.contains_key(".producer"));
        assert_eq!(stack.depth(), 0, "response must create exactly one value");
    }
    Ok(())
}

#[test]
fn expose_applies_to_all_four_encodings_without_mutating_storage() -> TestResult {
    let mut record = reader();
    record.attributes = Some([(".expose".into(), "false".into())].into());
    let token = codec()?.encode_read(&record)?;
    for format in ["text", "json", "warpscript", "clearwarpscript"] {
        let response = find(&format!("selector=cpu%7B%7D&format={format}"), &token)?;
        assert_status(&response, "200 OK");
        if format == "warpscript" {
            let mut stack = Stack::new();
            stack.exec(body(&response)?)?;
            let Value::Encoder(encoder) = stack.pop()? else {
                return Err(TestError::UnexpectedValue.into());
            };
            assert!(encoder.borrow().metadata.labels.contains_key(".owner"));
        } else {
            assert!(body(&response)?.contains(".owner"));
            assert!(body(&response)?.contains(".producer"));
        }
    }
    let datastore = store()?;
    let hidden = codec()?.encode_read(&reader())?;
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "/api/v0/find?selector=cpu%7B%7D",
        &format!("X-Warp10-Token: {hidden}\r\n"),
        "",
    )?;
    assert_status(&response, "200 OK");
    let originals = datastore.find(&[Selector {
        class: "~.*".into(),
        labels: indexmap::IndexMap::new(),
    }])?;
    assert_eq!(
        originals.len(),
        3,
        "the storage check must inspect all seeded series"
    );
    assert!(
        originals
            .iter()
            .all(|entry| entry.labels.contains_key(".owner")),
        "redaction must not mutate backend metadata"
    );
    Ok(())
}

#[test]
fn global_owner_producer_exposure_requires_exact_true_and_needs_no_token_flag() -> TestResult {
    let datastore = store()?;
    let token = codec()?.encode_read(&reader())?;
    for (value, expected_visible) in [("true", true), ("TRUE", false), ("false", false)] {
        let host = configured_with_properties(json!({
            "warp10.expose.owner.producer": value,
        }))?;
        let response = exchange(
            &host,
            Some(&datastore),
            "GET",
            "/api/v0/find?selector=cpu%7B%7D&format=json",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        assert_status(&response, "200 OK");
        let output = body(&response)?;
        assert_eq!(
            output.contains(".owner") && output.contains(".producer"),
            expected_visible,
            "global exposure value {value:?} must apply without token .expose"
        );
    }
    Ok(())
}

#[test]
fn authentication_denials_are_private_even_for_empty_pages() -> TestResult {
    let codec = codec()?;
    let mut expired = reader();
    expired.expiry_timestamp = 1;
    let mut denied = reader();
    denied.attributes = Some([(".nofind".into(), "false".into())].into());
    let mut unsupported = reader();
    unsupported.attributes = Some([(".scope".into(), "private-policy-sentinel".into())].into());
    let mut bad_regex = reader();
    bad_regex.labels = Some(
        [(
            "private-label-sentinel".into(),
            "~[private-regex-sentinel".into(),
        )]
        .into(),
    );
    let writer = WriteToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        producer_id: vec![3; 16],
        owner_id: vec![3; 16],
        app_name: "app".into(),
        indices: None,
        labels: None,
        attributes: None,
    };
    for token in [
        "invalid-token-sentinel".into(),
        codec.encode_read(&expired)?,
        codec.encode_write(&writer)?,
        codec.encode_read(&denied)?,
        codec.encode_read(&unsupported)?,
        codec.encode_read(&bad_regex)?,
    ] {
        for page in ["", "&gcount=0"] {
            let response = find(&format!("selector=cpu%7B%7D{page}"), &token)?;
            assert_status(&response, "403 Forbidden");
            for secret in [
                &token,
                "private-policy-sentinel",
                "private-label-sentinel",
                "private-regex-sentinel",
            ] {
                assert!(
                    !response.contains(secret),
                    "find denial leaked token context"
                );
            }
        }
    }
    let missing = exchange(
        &configured()?,
        Some(&store()?),
        "GET",
        "/api/v0/find?selector=cpu%7B%7D",
        "Authorization: Bearer exec-only-fixture\r\nX-Warp10-Capabilities: ignored\r\n",
        "",
    )?;
    assert_status(&missing, "403 Forbidden");
    let unconfigured = exchange(
        &HostConfig::default(),
        Some(&store()?),
        "GET",
        "/api/v0/find?selector=cpu%7B%7D&token=anything",
        "",
        "",
    )?;
    assert_status(&unconfigured, "403 Forbidden");
    Ok(())
}

#[test]
fn malformed_and_unsupported_requests_fail_explicitly_without_echoing_values() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for parameters in [
        "",
        "selector=",
        "selector=invalid",
        "selector=cpu%7B%7D&gskip=overflow",
        "selector=cpu%7B%7D&gcount=9223372036854775808",
        "selector=cpu%7B%7D&limit=no",
        "selector=%",
        "selector=%0",
        "selector=%Q0",
        "selector=%0Q",
        "selector=%FF",
        "selector=cpu%7B%7D&format=unsupported-private-sentinel",
        "selector=cpu%7B%7D&activeafter=0",
        "selector=cpu%7B%7D&quietafter=0",
        "selector=cpu%7B%7D&showuuid",
        "selector=cpu%7B%7D&showerrors=false",
        "selector=cpu%7B%7D&find.attr.private=sentinel",
        "selector=cpu%7B%7D&unknown-private-sentinel=anything",
    ] {
        let response = find(parameters, &token)?;
        assert_status(&response, "400 Bad Request");
        assert!(!response.contains(&token));
        assert!(!response.contains("unsupported-private-sentinel"));
        assert!(!response.contains("unknown-private-sentinel"));
    }
    let extension = exchange(
        &configured()?,
        Some(&store()?),
        "GET",
        "/api/v0/find?selector=cpu%7B%7D",
        &format!("X-Warp10-Token: {token}\r\nx-warp10-find-attr-private: sentinel\r\n"),
        "",
    )?;
    assert_status(&extension, "400 Bad Request");
    Ok(())
}

#[test]
fn exact_routing_cors_preflight_and_missing_backend() -> TestResult {
    let host = configured()?;
    let token = codec()?.encode_read(&reader())?;
    let datastore = store()?;
    for method in ["GET", "POST", "DELETE"] {
        let response = exchange(
            &host,
            Some(&datastore),
            method,
            "/api/v0/find?selector=cpu%7B%7D",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        assert_status(&response, "200 OK");
    }
    for credential in [token.as_str(), "invalid-head-token"] {
        let head = exchange(
            &host,
            Some(&datastore),
            "HEAD",
            "/api/v0/find?selector=cpu%7B%7D",
            &format!("X-Warp10-Token: {credential}\r\n"),
            "",
        )?;
        assert_status(
            &head,
            if credential == token {
                "200 OK"
            } else {
                "403 Forbidden"
            },
        );
        assert_eq!(body(&head)?, "", "HEAD must send headers without an entity");
        assert!(
            !head.contains("Content-Length: 0\r\n"),
            "HEAD retains the GET entity length"
        );
    }
    let missing = exchange(
        &host,
        None,
        "GET",
        "/api/v0/find?selector=cpu%7B%7D",
        &format!("X-Warp10-Token: {token}\r\n"),
        "",
    )?;
    assert_status(&missing, "500 Internal Server Error");
    assert!(!missing.contains(&token));
    let preflight = exchange(&host, None, "OPTIONS", "/api/v0/find", "", "")?;
    assert_status(&preflight, "200 OK");
    let trailing = exchange(&host, Some(&datastore), "GET", "/api/v0/find/", "", "")?;
    assert!(trailing.starts_with("HTTP/1.1 404 Not Found\r\n"));
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum DirectoryReply {
    Metadata,
    Failure,
    Unsupported,
}

fn backend_failure() -> warpscript::Error {
    DatastoreError::Backend {
        operation: "find",
        message: "private-backend-context-sentinel".into(),
    }
    .into()
}

// A directory simulator below the real authentication and HTTP APIs.
impl Datastore for DirectoryReply {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        Err(backend_failure())
    }

    fn find_scoped(
        &self,
        selectors: &[Selector],
        scope: &LabelScope,
    ) -> warpscript::Result<Vec<Metadata>> {
        match self {
            Self::Failure => Err(backend_failure()),
            Self::Unsupported => Err(AuthorizationError::UnsupportedBackend("FIND").into()),
            Self::Metadata => {
                let candidate = metadata("cpu", "north");
                if scope.matches(&candidate)? {
                    for selector in selectors {
                        if selector.matches(&candidate)? {
                            return Ok(vec![candidate]);
                        }
                    }
                }
                Ok(Vec::new())
            }
        }
    }

    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        Err(backend_failure())
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        Err(backend_failure())
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Err(backend_failure())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        Err(backend_failure())
    }
}

#[test]
fn directory_metadata_keeps_last_activity_and_backend_errors_are_atomic_and_private() -> TestResult
{
    let token = codec()?.encode_read(&reader())?;
    for reply in [
        DirectoryReply::Metadata,
        DirectoryReply::Failure,
        DirectoryReply::Unsupported,
    ] {
        let datastore: Arc<dyn Datastore> = Arc::new(reply);
        let response = exchange(
            &configured()?,
            Some(&datastore),
            "GET",
            "/api/v0/find?selector=cpu%7B%7D&format=json",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        match reply {
            DirectoryReply::Metadata => {
                assert_status(&response, "200 OK");
                let result: serde_json::Value = serde_json::from_str(body(&response)?)?;
                assert_eq!(
                    result[0]["la"], 123,
                    "the HTTP layer must preserve backend activity metadata"
                );
            }
            DirectoryReply::Failure | DirectoryReply::Unsupported => {
                assert_status(&response, "500 Internal Server Error");
                assert_eq!(body(&response)?, "find failed");
                assert!(!response.contains("private-backend-context-sentinel"));
                assert!(!response.contains(&token));
            }
        }
    }
    let partial = find("selector=cpu%7B%7D+invalid&format=json", &token)?;
    assert_status(&partial, "400 Bad Request");
    assert!(
        !body(&partial)?.contains("cpu"),
        "errors must not emit partial successful metadata"
    );
    Ok(())
}

#[test]
fn empty_results_and_empty_attributes_have_the_reference_shapes() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for format in ["text", "json", "warpscript", "clearwarpscript"] {
        let response = find(&format!("selector=absent%7B%7D&format={format}"), &token)?;
        assert_status(&response, "200 OK");
        if format == "json" {
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(body(&response)?)?,
                json!([])
            );
        } else {
            assert_eq!(body(&response)?, "");
        }
    }
    let mut record = reader();
    record.apps.clear();
    record.owners.clear();
    record.producers.clear();
    record.labels = None;
    let unrestricted = codec()?.encode_read(&record)?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    datastore.update_metadata(
        &[Metadata {
            name: Some("bare".into()),
            ..Metadata::default()
        }],
        false,
    )?;
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "/api/v0/find?selector=bare%7B%7D&showattr",
        &format!("X-Warp10-Token: {unrestricted}\r\n"),
        "",
    )?;
    assert_status(&response, "200 OK");
    assert_eq!(
        body(&response)?,
        "bare{}\n",
        "no labels omit the label braces, showattr still emits empty braces"
    );
    let clear = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "/api/v0/find?selector=bare%7B%7D&format=clearwarpscript",
        &format!("X-Warp10-Token: {unrestricted}\r\n"),
        "",
    )?;
    assert_status(&clear, "200 OK");
    assert_eq!(
        body(&clear)?,
        "'bare%7B%7D%7B%7D' '0// ' SWAP + ' T' + PARSE 0 GET\n"
    );
    Ok(())
}

#[test]
fn form_encoding_errors_and_non_form_bodies_are_not_interpreted_as_scripts() -> TestResult {
    let host = configured()?;
    let token = codec()?.encode_read(&reader())?;
    let datastore = store()?;
    let headers =
        format!("Content-Type: application/x-www-form-urlencoded\r\nX-Warp10-Token: {token}\r\n");
    for invalid in [
        b"selector=cpu%7B%7D&extra=\xff".as_slice(),
        b"selector=%GG".as_slice(),
    ] {
        let response = exchange(
            &host,
            Some(&datastore),
            "POST",
            "/api/v0/find",
            &headers,
            invalid,
        )?;
        assert_status(&response, "400 Bad Request");
        assert!(!response.contains(&token));
    }
    let ignored = exchange(
        &host,
        Some(&datastore),
        "POST",
        "/api/v0/find?selector=cpu%7B%7D&gcount=1",
        &format!("Content-Type: text/plain\r\nX-Warp10-Token: {token}\r\n"),
        "'must not execute' FAIL",
    )?;
    assert_status(&ignored, "200 OK");
    assert!(body(&ignored)?.starts_with("cpu{"));
    let diagnostic = find("selector=cpu%7B%7D&showerrors", "private-token-sentinel")?;
    assert_status(&diagnostic, "400 Bad Request");
    assert!(!diagnostic.contains("private-token-sentinel"));
    Ok(())
}

#[test]
fn selector_components_have_their_own_encoding_layer_and_remain_data() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let name = "evil' <% STOP %> %27 +é";
    let mut series = metadata(name, "north");
    series.labels.insert("host".into(), "a,+%27{é}".into());
    datastore.update_metadata(&[series], false)?;
    let selector = format!("{}{{host={}}}", url_encode(name), url_encode("a,+%27{é}"));
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        &format!(
            "/api/v0/find?selector={}&format=json",
            url_encode(&selector)
        ),
        &format!("X-Warp10-Token: {token}\r\n"),
        "",
    )?;
    assert_status(&response, "200 OK");
    let result: serde_json::Value = serde_json::from_str(body(&response)?)?;
    assert_eq!(result[0]["c"], name);
    assert_eq!(result[0]["l"]["host"], "a,+%27{é}");
    Ok(())
}

#[test]
fn token_constraints_never_fall_back_to_attributes_and_regex_evaluation_errors_stay_private()
-> TestResult {
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let mut attribute_only = metadata("cpu", "south");
    attribute_only.labels.shift_remove("tenant");
    attribute_only
        .attributes
        .insert("tenant".into(), "north".into());
    datastore.update_metadata(&[attribute_only], false)?;
    let token = codec()?.encode_read(&reader())?;
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "/api/v0/find?selector=cpu%7B%7D&format=json",
        &format!("X-Warp10-Token: {token}\r\n"),
        "",
    )?;
    assert_status(&response, "200 OK");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body(&response)?)?,
        json!([])
    );
    let mut pathological = metadata("cpu", "north");
    pathological
        .labels
        .insert("private-regex-label".into(), "a".repeat(46));
    datastore.update_metadata(&[pathological], false)?;
    let mut record = reader();
    record.labels = Some([("private-regex-label".into(), r"~(a|a)*\1b".into())].into());
    let bad_token = codec()?.encode_read(&record)?;
    let denied = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "/api/v0/find?selector=cpu%7B%7D&format=json",
        &format!("X-Warp10-Token: {bad_token}\r\n"),
        "",
    )?;
    assert_status(&denied, "403 Forbidden");
    assert!(!denied.contains(&bad_token));
    assert!(!denied.contains("private-regex-label"));
    assert!(!denied.contains(r"(a|a)*\1b"));
    Ok(())
}

#[test]
fn clearwarpscript_preserves_the_reference_buildselector_prefix_for_special_class_names()
-> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for name in ["~name", "=name"] {
        let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
        datastore.update_metadata(&[metadata(name, "north")], false)?;
        let response = exchange(
            &configured()?,
            Some(&datastore),
            "GET",
            "/api/v0/find?selector=~.*%7B%7D&format=clearwarpscript",
            &format!("X-Warp10-Token: {token}\r\n"),
            "",
        )?;
        assert_status(&response, "200 OK");
        assert!(
            body(&response)?.starts_with(&format!(
                "'{}",
                url_encode(&format!("={}", url_encode(name)))
            )),
            "3.5.0 buildSelector adds '=' before encoding a class starting with '=' or '~'"
        );
        let mut stack = Stack::new();
        stack.exec(body(&response)?)?;
        let Value::Gts(series) = stack.pop()? else {
            return Err(TestError::UnexpectedValue.into());
        };
        assert_eq!(
            series.borrow().metadata.name,
            Some(format!("={name}")),
            "the reference clear encoding retains this extra prefix when parsed"
        );
    }
    Ok(())
}

#[test]
fn sortmeta_uses_java_utf16_key_order() -> TestResult {
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    let mut entry = metadata("cpu", "north");
    entry.attributes = [
        ("\u{e000}".into(), "bmp".into()),
        ("\u{10000}".into(), "supplementary".into()),
    ]
    .into();
    datastore.update_metadata(&[entry], false)?;
    let token = codec()?.encode_read(&reader())?;
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "/api/v0/find?selector=cpu%7B%7D&showattr&sortmeta",
        &format!("X-Warp10-Token: {token}\r\n"),
        "",
    )?;
    assert_status(&response, "200 OK");
    assert!(
        body(&response)?.ends_with("{%F0%90%80%80=supplementary,%EE%80%80=bmp}\n"),
        "TreeMap compares UTF-16 code units, not Unicode scalar values"
    );
    Ok(())
}

#[test]
fn read_authorization_precedes_missing_or_malformed_selectors() -> TestResult {
    let mut expired = reader();
    expired.expiry_timestamp = 1;
    let mut forbidden = reader();
    forbidden.attributes = Some([(".nofind".into(), "false".into())].into());
    let mut policy = reader();
    policy.attributes = Some([(".scope".into(), "private-policy-sentinel".into())].into());
    let mut invalid_selector = reader();
    invalid_selector.labels = Some(
        [(
            "private-label-sentinel".into(),
            "~[private-regex-sentinel".into(),
        )]
        .into(),
    );
    for token in [
        "invalid-token-sentinel".into(),
        codec()?.encode_read(&expired)?,
        codec()?.encode_read(&forbidden)?,
        codec()?.encode_read(&policy)?,
        codec()?.encode_read(&invalid_selector)?,
    ] {
        for selector in [
            "",
            "selector=",
            "selector=broken",
            "selector=cpu%7Bbroken%7D",
        ] {
            for count in ["", "&gcount=0"] {
                let response = find(&format!("{selector}{count}"), &token)?;
                assert_status(&response, "403 Forbidden");
                for secret in [
                    &token,
                    "private-policy-sentinel",
                    "private-label-sentinel",
                    "private-regex-sentinel",
                ] {
                    assert!(
                        !response.contains(secret),
                        "authorization-first errors must not expose token context"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn nonpositive_counts_authenticate_without_parsing_selectors_or_reading_directory() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let host = configured()?;
    let failing: Arc<dyn Datastore> = Arc::new(DirectoryReply::Failure);
    let unsupported: Arc<dyn Datastore> = Arc::new(DirectoryReply::Unsupported);
    for datastore in [None, Some(&failing), Some(&unsupported)] {
        for count in [
            "gcount=0",
            "gcount=-1",
            "limit=0",
            "limit=1&gcount=-9223372036854775808",
        ] {
            for selector in ["", "broken", "cpu%7Bbroken%7D", "%25GG%7B%7D"] {
                for format in ["text", "json", "warpscript", "clearwarpscript"] {
                    let response = exchange(
                        &host,
                        datastore,
                        "GET",
                        &format!("/api/v0/find?selector={selector}&{count}&format={format}"),
                        &format!("X-Warp10-Token: {token}\r\n"),
                        "",
                    )?;
                    assert_status(&response, "200 OK");
                    if format == "json" {
                        assert_eq!(
                            serde_json::from_str::<serde_json::Value>(body(&response)?)?,
                            json!([])
                        );
                    } else {
                        assert_eq!(
                            body(&response)?,
                            "",
                            "empty pages must not parse selectors or contact storage"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn head_suppresses_entities_for_early_decoding_and_framing_rejections() -> TestResult {
    let host = configured()?;
    for (headers, request_body, expected_status) in [
        ("Content-Encoding: br\r\n", "", "415 Unsupported Media Type"),
        (
            "Content-Encoding: gzip\r\n",
            "invalid-gzip",
            "400 Bad Request",
        ),
        (
            "Content-Type: application/gzip\r\n",
            "invalid-gzip",
            "400 Bad Request",
        ),
        ("Content-Length: invalid\r\n", "", "400 Bad Request"),
        ("Transfer-Encoding: chunked\r\n", "", "411 Length Required"),
    ] {
        let get = exchange(&host, None, "GET", "/api/v0/find", headers, request_body)?;
        let head = exchange(&host, None, "HEAD", "/api/v0/find", headers, request_body)?;
        assert!(
            head.starts_with(&format!("HTTP/1.1 {expected_status}\r\n")),
            "{head}"
        );
        assert_eq!(
            body(&head)?,
            "",
            "HEAD must suppress even pre-handler failure bodies"
        );
        let get_length = get.lines().find(|line| line.starts_with("Content-Length:"));
        let head_length = head
            .lines()
            .find(|line| line.starts_with("Content-Length:"));
        assert_eq!(
            head_length, get_length,
            "HEAD keeps the rejected GET entity length"
        );
        assert!(
            !body(&get)?.is_empty(),
            "the GET control must contain an error entity"
        );
    }
    Ok(())
}

#[test]
fn text_keeps_original_label_block_when_only_hidden_identities_remain() -> TestResult {
    let mut record = reader();
    record.apps.clear();
    record.owners.clear();
    record.producers.clear();
    record.labels = None;
    let token = codec()?.encode_read(&record)?;
    let datastore: Arc<dyn Datastore> = Arc::new(MemoryDatastore::new());
    for (attributes, with_attributes) in [
        (indexmap::IndexMap::new(), "identity{}{}\n"),
        (
            [("a".into(), "value".into())].into(),
            "identity{}{a=value}\n",
        ),
    ] {
        let entry = Metadata {
            name: Some("identity".into()),
            labels: [
                (".owner".into(), "owner-private-sentinel".into()),
                (".producer".into(), "producer-private-sentinel".into()),
            ]
            .into(),
            attributes,
            ..Metadata::default()
        };
        datastore.update_metadata(&[entry], false)?;
        for (flags, expected) in [
            ("", "identity{}\n"),
            ("&showattr&sortmeta", with_attributes),
        ] {
            let response = exchange(
                &configured()?,
                Some(&datastore),
                "GET",
                &format!("/api/v0/find?selector=identity%7B%7D{flags}"),
                &format!("X-Warp10-Token: {token}\r\n"),
                "",
            )?;
            assert_status(&response, "200 OK");
            assert_eq!(
                body(&response)?,
                expected,
                "hidden identity labels still require their own braces before attributes"
            );
            assert!(!response.contains("private-sentinel"));
        }
    }
    Ok(())
}

#[test]
fn malformed_parameter_names_are_rejected_in_queries_and_form_bodies() -> TestResult {
    let host = configured()?;
    let datastore = store()?;
    let token = codec()?.encode_read(&reader())?;
    for name in ["%", "%0", "%Q0", "%0Q", "%FF"] {
        let parameters = format!("selector=cpu%7B%7D&{name}=private-parameter-sentinel");
        for (method, path, request_body) in [
            ("GET", format!("/api/v0/find?{parameters}"), ""),
            ("POST", "/api/v0/find".to_owned(), parameters.as_str()),
        ] {
            let response = exchange(
                &host,
                Some(&datastore),
                method,
                &path,
                &format!(
                    "X-Warp10-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded\r\n"
                ),
                request_body,
            )?;
            assert_status(&response, "400 Bad Request");
            assert_eq!(
                body(&response)?,
                "invalid URL encoding in find parameters",
                "malformed names must fail during HTTP parameter decoding"
            );
            assert!(!response.contains(&token));
            assert!(!response.contains("private-parameter-sentinel"));
        }
    }
    Ok(())
}

#[test]
fn authenticated_inner_selector_errors_are_rejected_without_echoing_input() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for selector in [
        "cpu{private-selector-sentinel}",
        "%GG{}",
        "cpu{%GG=value}",
        "cpu{host=%GG}",
    ] {
        let response = find(&format!("selector={}", url_encode(selector)), &token)?;
        assert_status(&response, "400 Bad Request");
        assert_eq!(
            body(&response)?,
            "invalid find selector",
            "valid HTTP encoding must reach the selector parser's own decoding/syntax error"
        );
        assert!(!response.contains(&token));
        assert!(!response.contains("private-selector-sentinel"));
        assert!(!response.contains("%GG"));
    }
    Ok(())
}

#[test]
fn positive_limits_stop_inside_a_directory_result_and_before_later_selectors() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    // The first selector returns cpu and ram within this token's scope. Its first result
    // exhausts the count, so the remaining metadata and malformed second selector are ignored.
    for pagination in ["gcount=1", "limit=1", "limit=2&gcount=1"] {
        let response = find(
            &format!("selector=~.*%7B%7D+invalid-selector&format=json&{pagination}"),
            &token,
        )?;
        assert_status(&response, "200 OK");
        let result: serde_json::Value = serde_json::from_str(body(&response)?)?;
        let entries = result.as_array().ok_or(TestError::UnexpectedValue)?;
        assert_eq!(
            entries.len(),
            1,
            "the count must stop before emitting the second scoped directory result"
        );
        assert_eq!(
            entries[0]["c"], "cpu",
            "the first authorized series is retained"
        );
        assert_eq!(entries[0]["l"]["tenant"], "north");
        assert!(entries[0]["l"].get(".owner").is_none());
        assert!(entries[0]["l"].get(".producer").is_none());
    }
    Ok(())
}
