// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! The datastore against a running InfluxDB 3 Core, which a test needs to be told about:
//!
//! ```sh
//! podman run -d --name idb3 -p 127.0.0.1:18181:8181 docker.io/library/influxdb:3-core \
//!     influxdb3 serve --node-id node0 --object-store memory --without-auth
//! INFLUXFTL_TEST_INFLUXDB3_URL=http://127.0.0.1:18181 cargo test -p influxftl --test influxdb3
//! ```
//!
//! Without `INFLUXFTL_TEST_INFLUXDB3_URL` the test says it is skipped: the coverage and the
//! other tests of the crate do not depend on a server.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use influxftl::host::{CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::influx::{InfluxDatastore, InfluxError};
use influxftl::{HostConfig, http};
use serde_json::{Value as Json, json};
use warpscript::Value;
use warpscript::datastore::{Datastore, DeleteRequest, FetchRequest, Selector};
use warpscript::encoder::GtsDecoder;
use warpscript::encoding::{hex_encode, opb64_decode};
use warpscript::format::url_encode;
use warpscript::gts::{GeoTimeSerie, Metadata, NO_ELEVATION, NO_LOCATION};
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};

/// The datastore on the server the environment names, or nothing.
fn connected() -> Result<Option<InfluxDatastore>, InfluxError> {
    let Some(url) = std::env::var_os("INFLUXFTL_TEST_INFLUXDB3_URL") else {
        return Ok(None);
    };
    let lookup = move |name: &str| match name {
        "INFLUXDB3_HOST_URL" => Some(url.clone()),
        "INFLUXDB3_DATABASE_NAME" => Some(OsString::from("influxftl_it")),
        _ => std::env::var_os(name),
    };
    influxftl::influx::connect(&lookup, Duration::from_secs(30)).map(Some)
}

fn selector(class: &str, labels: &[(&str, &str)]) -> Selector {
    Selector {
        class: class.to_owned(),
        labels: labels
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    }
}

fn series(class: &str, host: &str, values: &[(i64, Value)]) -> GeoTimeSerie {
    let mut gts = GeoTimeSerie::new();
    gts.metadata.name = Some(class.to_owned());
    gts.metadata.labels = [("host".to_owned(), host.to_owned())].into_iter().collect();
    for (tick, value) in values {
        gts.set_value(*tick, NO_LOCATION, NO_ELEVATION, value, false);
    }
    gts
}

fn request(class: &str, end: i64, count: Option<i64>) -> FetchRequest {
    FetchRequest {
        selectors: vec![selector(class, &[])],
        start: 0,
        end,
        count,
        value_type: None,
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

#[test]
fn a_series_is_written_read_described_and_deleted() {
    let Some(store) = connected().expect("a datastore on the server") else {
        eprintln!("INFLUXFTL_TEST_INFLUXDB3_URL is not set: skipped");
        return;
    };
    // The class is new for every run, whatever the previous ones left in the database.
    let class = format!("it_{}", std::process::id());
    let points: Vec<(i64, Value)> = (1..=5).map(|tick| (tick, Value::Long(tick * 10))).collect();
    store
        .update(&[
            series(&class, "a", &points),
            series(&class, "b", &[(2, Value::Long(7))]),
        ])
        .expect("an update");

    let fetched = store.fetch(&request(&class, 10, Some(3))).expect("a fetch");
    assert_eq!(fetched.len(), 2);
    assert_eq!(fetched[0].ticks, [5, 4, 3]);
    assert_eq!(fetched[1].ticks, [2]);

    // A write at an existing tick replaces the datapoint.
    store
        .update(&[series(&class, "b", &[(2, Value::from("text"))])])
        .expect("an update");
    let fetched = store.fetch(&request(&class, 10, None)).expect("a fetch");
    assert_eq!(fetched[1].value_at(0), Value::from("text"));

    let meta = Metadata {
        attributes: [("unit".to_owned(), "m".to_owned())].into_iter().collect(),
        ..series(&class, "a", &[]).metadata
    };
    store.update_metadata(&[meta], true).expect("a META");
    let found = store
        .find(&[selector(&class, &[("unit", "m")])])
        .expect("a find");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].labels.get("host").map(String::as_str), Some("a"));

    let partial = store.delete(&DeleteRequest {
        selectors: vec![selector(&class, &[("host", "a")])],
        range: None,
    });
    assert!(partial.is_err(), "the table would be left with a series");
    let deleted = store
        .delete(&DeleteRequest {
            selectors: vec![selector(&class, &[])],
            range: None,
        })
        .expect("a deletion");
    assert_eq!(deleted.len(), 2);
    assert_eq!(
        store.find(&[selector(&class, &[])]).expect("a find").len(),
        0
    );
}

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug, thiserror::Error)]
enum LiveHttpError {
    #[error("the live HTTP server thread panicked")]
    ServerPanicked,
    #[error("the live HTTP response has no header/body separator")]
    MissingBody,
}

// Public deterministic key material and credentials, never deployment secrets.
const TEST_AES: [u8; 16] = [0; 16];
const TEST_HASH: [u8; 16] = [1; 16];
const TEST_ENDPOINT_TOKEN: &str = "influxdb3-live-public-exec-fixture";

struct LiveHttp {
    host: HostConfig,
    datastore: Arc<dyn Datastore>,
    codec: QuasarCodec,
    class: String,
    tick: i64,
}

impl LiveHttp {
    fn connected(case: &str) -> Result<Option<Self>, Box<dyn Error>> {
        let Some(store) = connected()? else {
            eprintln!("INFLUXFTL_TEST_INFLUXDB3_URL is not set: skipped");
            return Ok(None);
        };
        let properties = json!({
            "warp.aes.token": format!("hex:{}", hex_encode(&TEST_AES)),
            "warp.hash.token": format!("hex:{}", hex_encode(&TEST_HASH)),
            "warp.hash.app": format!("hex:{}", hex_encode(&[2; 16])),
            "ingress.parse.attributes": "true",
        })
        .to_string();
        let host = HostConfig::from_lookup(&|name| match name {
            CONFIG_VARIABLE => Some(OsString::from(&properties)),
            HTTP_BEARER_TOKEN_VARIABLE => Some(OsString::from(TEST_ENDPOINT_TOKEN)),
            _ => None,
        })?;
        let elapsed = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let class = format!(
            "it_http_{case}_{}_{}",
            std::process::id(),
            elapsed.as_nanos()
        );
        eprintln!("live HTTP fixture: influxftl_it / {class} (preserved after test)");
        Ok(Some(Self {
            host,
            datastore: Arc::new(store),
            codec: QuasarCodec::new(&TEST_AES, &TEST_HASH)?,
            class,
            tick: i64::try_from(elapsed.as_micros())?,
        }))
    }

    fn exchange(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> Result<String, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let mut client = TcpStream::connect(listener.local_addr()?)?;
        // The real Influx transport has a 30-second timeout, unlike the in-memory HTTP tests.
        client.set_read_timeout(Some(Duration::from_secs(40)))?;
        client.set_write_timeout(Some(Duration::from_secs(40)))?;
        write!(
            client,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TEST_ENDPOINT_TOKEN}\r\nContent-Length: {}\r\n",
            body.len()
        )?;
        if let Some(credential) = token {
            write!(client, "X-Warp10-Token: {credential}\r\n")?;
        }
        write!(client, "\r\n{body}")?;
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                http::serve_with_config(&listener, Some(1), Some(&self.datastore), &self.host)
            });
            let mut response = String::new();
            let read_result = client.read_to_string(&mut response);
            drop(client);
            let server_result = server.join().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    LiveHttpError::ServerPanicked,
                )
            })?;
            server_result?;
            read_result?;
            Ok(response)
        })
    }

    fn update(&self, token: &str, text: &str) -> TestResult {
        let response = self.exchange("POST", "/api/v0/update", Some(token), text)?;
        assert_http_status(&response, "200 OK");
        assert_eq!(http_body(&response)?, "", "update success has no entity");
        Ok(())
    }

    fn find_path(&self, labels: &str) -> String {
        format!(
            "/api/v0/find?selector={}&format=json",
            url_encode(&format!("{}{{{labels}}}", self.class))
        )
    }

    fn find(&self, token: &str, labels: &str) -> Result<Json, Box<dyn Error>> {
        let response = self.exchange("GET", &self.find_path(labels), Some(token), "")?;
        assert_http_status(&response, "200 OK");
        Ok(serde_json::from_str(http_body(&response)?)?)
    }

    fn fetch_path(&self, labels: &str, parameters: &str) -> String {
        format!(
            "/api/v0/fetch?selector={}&{parameters}&sortmeta",
            url_encode(&format!("{}{{{labels}}}", self.class))
        )
    }

    fn fetch_script(&self, token: &str, labels: &str, value_type: Option<&str>) -> String {
        let type_parameter =
            value_type.map_or_else(String::new, |kind| format!(" 'type' '{kind}'"));
        format!(
            "{{ 'token' '{token}' 'class' '{}' 'labels' {{ {labels} }} 'end' {} 'timespan' 1{type_parameter} }} FETCH",
            self.class, self.tick
        )
    }

    fn exec(&self, script: &str) -> Result<Json, Box<dyn Error>> {
        let response = self.exchange("POST", "/api/v0/exec", None, script)?;
        assert_http_status(&response, "200 OK");
        Ok(serde_json::from_str(http_body(&response)?)?)
    }
}

fn http_body(response: &str) -> Result<&str, LiveHttpError> {
    response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .ok_or(LiveHttpError::MissingBody)
}

fn assert_http_status(response: &str, status: &str) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}\r\n")),
        "expected {status}: {response}"
    );
}

fn assert_raw_fetch(body: &str, metadata: &str, expected: &[(i64, Value)]) -> TestResult {
    assert!(body.ends_with("\r\n"), "raw records use CRLF");
    assert_eq!(body.lines().count(), 1, "expected one raw series record");
    let fields: Vec<_> = body.trim_end_matches("\r\n").split(' ').collect();
    assert_eq!(
        fields.len(),
        3,
        "raw record has count, metadata, and encoder"
    );
    assert_eq!(fields[0], format!("0//{}", expected.len()));
    assert_eq!(fields[1], metadata, "raw metadata obeys token redaction");
    let bytes = opb64_decode(fields[2])?;
    let mut decoder = GtsDecoder::new(0, bytes.into());
    for (tick, value) in expected {
        assert!(
            decoder.next()?,
            "raw encoder ended before the expected point"
        );
        assert_eq!(decoder.timestamp(), *tick);
        assert_eq!(
            decoder.value().to_value(),
            *value,
            "raw scalar type and value"
        );
        assert_eq!(decoder.location(), NO_LOCATION);
        assert_eq!(decoder.elevation(), NO_ELEVATION);
    }
    assert!(
        !decoder.next()?,
        "raw encoder must not contain extra points"
    );
    Ok(())
}

fn write_identity(owner: u8, producer: u8, application: &str, tenant: &str) -> WriteToken {
    WriteToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        producer_id: vec![producer; 16],
        owner_id: vec![owner; 16],
        app_name: application.into(),
        indices: None,
        labels: Some([("tenant".into(), tenant.into())].into()),
        attributes: None,
    }
}

fn read_identity(owner: u8, producer: u8, application: &str, tenant: &str) -> ReadToken {
    ReadToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        groovy: None,
        max_fetch_size: None,
        app_name: Some("public-live-test-issuer".into()),
        apps: vec![application.into()],
        owners: vec![vec![owner; 16]],
        producers: vec![vec![producer; 16]],
        billed_id: vec![owner; 16],
        hooks: None,
        attributes: None,
        labels: Some([("tenant".into(), format!("={tenant}"))].into()),
        dataviz: None,
    }
}

#[test]
fn live_http_scalar_replacements_keep_only_the_last_type_at_a_tick() -> TestResult {
    let Some(fixture) = LiveHttp::connected("scalars")? else {
        return Ok(());
    };
    let write_token = fixture
        .codec
        .encode_write(&write_identity(3, 4, "app", "north"))?;
    let read_token = fixture
        .codec
        .encode_read(&read_identity(3, 4, "app", "north"))?;
    // Every point is replaced in one batch and again in separate acknowledged HTTP requests.
    // A single remaining tick avoids claiming heterogeneous GTS support across distinct ticks.
    for (input, kind, expected) in [
        ("1", "LONG", json!(1)),
        ("2.5", "DOUBLE", json!(2.5)),
        ("T", "BOOLEAN", json!(true)),
        ("'last'", "STRING", json!("last")),
        ("42", "LONG", json!(42)),
    ] {
        let middle = if kind == "STRING" {
            "-9"
        } else {
            "'overwritten'"
        };
        fixture.update(
            &write_token,
            &format!(
                "{}// {}{{host=a}} {input}\n={}// {middle}\n={}// {input}\n",
                fixture.tick, fixture.class, fixture.tick, fixture.tick
            ),
        )?;
        let fetch = fixture.fetch_script(&read_token, "'host' '=a'", None);
        assert_eq!(
            fixture.exec(&format!(
                "{fetch} DUP SIZE SWAP 0 GET DUP TICKLIST SWAP VALUES"
            ))?,
            json!([[expected], [fixture.tick], 1]),
            "{kind}: last input wins without stale rows or scalar coercion"
        );
        for candidate in ["LONG", "DOUBLE", "BOOLEAN", "STRING"] {
            let typed = fixture.fetch_script(&read_token, "'host' '=a'", Some(candidate));
            assert_eq!(
                fixture.exec(&format!("{typed} SIZE"))?,
                json!([usize::from(candidate == kind)]),
                "after {kind}, overwritten {candidate} fields must not resurrect a point"
            );
        }
    }
    assert_eq!(
        fixture.find(&read_token, "")?,
        json!([{
            "c": fixture.class,
            "l": {"host": "a", "tenant": "north", ".app": "app"},
            "a": {}, "la": 0,
        }]),
        "replacement must preserve one discoverable series with hidden owner/producer"
    );
    Ok(())
}

#[test]
fn live_http_encoded_strings_roundtrip_controls_quotes_and_literal_escapes() -> TestResult {
    let Some(fixture) = LiveHttp::connected("strings")? else {
        return Ok(());
    };
    let write_token = fixture
        .codec
        .encode_write(&write_identity(3, 4, "app", "north"))?;
    let read_token = fixture
        .codec
        .encode_read(&read_identity(3, 4, "app", "north"))?;
    let values = [
        "plain",
        "line\nfeed",
        "carriage\rreturn",
        "both\r\ncontrols",
        "quotes: \" ' backslash: \\ and\nLF\rCR",
        "literal \\n and \\r, trailing slash \\",
        "literal %0A %0D + spaces é",
        "\\\"\n\\\r\"\\",
    ];
    let mut text = String::from("# public string fixtures\r\n");
    for (index, value) in values.iter().enumerate() {
        text.push_str(&format!(
            "{}// {}{{host=case{index}}} '{}'\r\n",
            fixture.tick,
            fixture.class,
            url_encode(value)
        ));
    }
    fixture.update(&write_token, &text)?;
    for (index, value) in values.iter().enumerate() {
        let fetch = fixture.fetch_script(&read_token, &format!("'host' '=case{index}'"), None);
        assert_eq!(
            fixture.exec(&format!("{fetch} DUP SIZE SWAP 0 GET VALUES"))?,
            json!([[value], 1]),
            "string case {index}: decode once and preserve controls separately from backslash letters"
        );
    }
    // Literal record separators are not supported inside HTTP ingress values. Percent encoding
    // above is the supported path; a rejected body must not commit even its valid prefix.
    for separator in ['\n', '\r'] {
        let response = fixture.exchange(
            "POST",
            "/api/v0/update",
            Some(&write_token),
            &format!(
                "{}// {}{{host=rejected}} 1\n={}// 'literal{separator}separator'",
                fixture.tick, fixture.class, fixture.tick
            ),
        )?;
        assert_http_status(&response, "400 Bad Request");
        assert_eq!(fixture.find(&read_token, "host=rejected")?, json!([]));
    }
    Ok(())
}

#[test]
fn live_http_metadata_stamps_identity_and_replaces_only_explicit_attributes() -> TestResult {
    let Some(fixture) = LiveHttp::connected("metadata")? else {
        return Ok(());
    };
    let write_token = fixture
        .codec
        .encode_write(&write_identity(3, 4, "app", "north"))?;
    let read_token = fixture
        .codec
        .encode_read(&read_identity(3, 4, "app", "north"))?;
    let host = "a,+%27{é}";
    let note = "quote ' \" \\ + % é\n\r";
    let identity = format!(
        "host={},tenant=south,.owner=forged-owner,.producer=forged-producer,.app=forged-app",
        url_encode(host)
    );
    fixture.update(
        &write_token,
        &format!(
            "{}// {}{{{identity}}}{{note={},old=remove-me}} 1",
            fixture.tick,
            fixture.class,
            url_encode(note)
        ),
    )?;
    let expected_labels = json!({"host": host, "tenant": "north", ".app": "app"});
    assert_eq!(
        fixture.find(&read_token, "")?,
        json!([{
            "c": fixture.class, "l": expected_labels,
            "a": {"note": note, "old": "remove-me"}, "la": 0,
        }]),
        "metadata remains data and token identity overrides forged ingress labels"
    );
    let fetch = fixture.fetch_script(&read_token, "", None);
    assert_eq!(
        fixture.exec(&format!("{fetch} 0 GET LABELS"))?,
        json!([expected_labels])
    );
    assert_eq!(
        fixture.exec(&format!("{fetch} 0 GET ATTRIBUTES"))?,
        json!([{"note": note, "old": "remove-me"}])
    );
    for (attributes, expected) in [
        ("", json!({"note": note, "old": "remove-me"})),
        ("{note=replaced}", json!({"note": "replaced"})),
        ("{}", json!({})),
    ] {
        fixture.update(
            &write_token,
            &format!(
                "{}// {}{{{identity}}}{attributes} 2",
                fixture.tick, fixture.class
            ),
        )?;
        let found = fixture.find(&read_token, "")?;
        assert_eq!(found[0]["a"], expected, "attribute block {attributes:?}");
        assert_eq!(
            found[0]["l"], expected_labels,
            "metadata writes retain stamped identity"
        );
        assert_eq!(
            fixture.exec(&format!("{fetch} 0 GET ATTRIBUTES"))?,
            json!([expected])
        );
    }
    // Exposure is an explicit token policy, not a mutation of stored identity.
    let mut exposed_record = read_identity(3, 4, "app", "north");
    exposed_record.attributes = Some([(".expose".into(), "true".into())].into());
    let exposed_token = fixture.codec.encode_read(&exposed_record)?;
    let exposed = fixture.find(&exposed_token, "")?;
    assert_eq!(
        exposed[0]["l"][".owner"],
        "03030303-0303-0303-0303-030303030303"
    );
    assert_eq!(
        exposed[0]["l"][".producer"],
        "04040404-0404-0404-0404-040404040404"
    );
    assert_eq!(fixture.find(&read_token, "")?[0]["l"], expected_labels);
    Ok(())
}

#[test]
fn live_http_meta_preserves_empty_strings_and_clears_without_changing_points() -> TestResult {
    let Some(fixture) = LiveHttp::connected("meta_empty")? else {
        return Ok(());
    };
    let write_token = fixture
        .codec
        .encode_write(&write_identity(3, 4, "app", "north"))?;
    let read_token = fixture
        .codec
        .encode_read(&read_identity(3, 4, "app", "north"))?;
    fixture.update(
        &write_token,
        &format!(
            "{}// {}{{host=a}}{{old=remove}} 7",
            fixture.tick, fixture.class
        ),
    )?;
    for (attributes, expected) in [
        ("empty=,unit=C", json!({"empty": "", "unit": "C"})),
        ("only-empty=", json!({"only-empty": ""})),
        ("", json!({})),
    ] {
        let response = fixture.exchange(
            "POST",
            "/api/v0/meta",
            Some(&write_token),
            &format!(
                "{}{{host=a,tenant=south,.owner=forged}}{{{attributes}}}",
                fixture.class
            ),
        )?;
        assert_http_status(&response, "200 OK");
        assert_eq!(http_body(&response)?, "", "META success has no entity");
        let found = fixture.find(&read_token, "")?;
        assert_eq!(found.as_array().map(Vec::len), Some(1));
        assert_eq!(found[0]["a"], expected, "META replacement {attributes:?}");
        assert_eq!(
            found[0]["l"],
            json!({"host": "a", "tenant": "north", ".app": "app"}),
            "META retains the authenticated identity instead of forged labels"
        );
        let fetch = fixture.fetch_script(&read_token, "", None);
        assert_eq!(
            fixture.exec(&format!("{fetch} 0 GET VALUES"))?,
            json!([[7]]),
            "metadata replacement must not rewrite datapoints"
        );
        assert_eq!(
            fixture.exec(&format!("{fetch} 0 GET ATTRIBUTES"))?,
            json!([expected]),
            "FETCH and FIND must agree on stored empty values and clearing"
        );
    }
    Ok(())
}

#[test]
fn live_http_read_tokens_independently_restrict_owner_producer_app_and_labels() -> TestResult {
    let Some(fixture) = LiveHttp::connected("identities")? else {
        return Ok(());
    };
    let identities = [
        (3, 4, "app", "north", 10),
        (5, 4, "app", "north", 20),
        (3, 6, "app", "north", 30),
        (3, 4, "other-app", "north", 40),
        (3, 4, "app", "south", 50),
    ];
    for (owner, producer, application, tenant, value) in identities {
        let token =
            fixture
                .codec
                .encode_write(&write_identity(owner, producer, application, tenant))?;
        fixture.update(
            &token,
            &format!(
                "{}// {}{{host=a,tenant=forged,.owner=forged,.producer=forged,.app=forged}} {value}",
                fixture.tick, fixture.class
            ),
        )?;
    }
    let mut unrestricted = read_identity(3, 4, "app", "north");
    unrestricted.owners.clear();
    unrestricted.producers.clear();
    unrestricted.apps.clear();
    unrestricted.labels = None;
    let all_token = fixture.codec.encode_read(&unrestricted)?;
    assert_eq!(
        fixture
            .find(&all_token, "")?
            .as_array()
            .expect("a metadata array")
            .len(),
        identities.len(),
        "all exclusion fixtures must exist, not merely be absent from restricted results"
    );
    for (owner, producer, application, tenant, value) in identities {
        let token =
            fixture
                .codec
                .encode_read(&read_identity(owner, producer, application, tenant))?;
        for labels in ["", ".owner=~.*,.producer=~.*,.app=forged,tenant=forged"] {
            assert_eq!(
                fixture.find(&token, labels)?,
                json!([{
                    "c": fixture.class,
                    "l": {"host": "a", "tenant": tenant, ".app": application},
                    "a": {}, "la": 0,
                }]),
                "caller selectors cannot widen or replace any token identity constraint"
            );
        }
        let fetch = fixture.fetch_script(
            &token,
            "'.owner' '~.*' '.producer' '~.*' '.app' '=forged' 'tenant' '=forged'",
            None,
        );
        assert_eq!(
            fixture.exec(&format!("{fetch} DUP SIZE SWAP 0 GET VALUES"))?,
            json!([[value], 1]),
            "FETCH must enforce the same independent identity restrictions as FIND"
        );
        let metadata = format!(
            "{}{{.app={application},host=a,tenant={tenant}}}",
            fixture.class
        );
        for format in ["text", "fulltext", "raw"] {
            let path = fixture.fetch_path(
                ".owner=~.*,.producer=~.*,.app=forged,tenant=forged",
                &format!("end={}&count=1&format={format}", fixture.tick),
            );
            let response = fixture.exchange("GET", &path, Some(&token), "")?;
            assert_http_status(&response, "200 OK");
            if format == "raw" {
                assert_raw_fetch(
                    http_body(&response)?,
                    &metadata,
                    &[(fixture.tick, Value::Long(value))],
                )?;
            } else {
                assert_eq!(
                    http_body(&response)?,
                    format!("{}// {metadata} {value}\n", fixture.tick),
                    "{format}: HTTP fetch must enforce each identity constraint and hide owner/producer"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn live_http_invalid_data_tokens_fail_privately_despite_valid_endpoint_bearer() -> TestResult {
    let Some(fixture) = LiveHttp::connected("denials")? else {
        return Ok(());
    };
    let write_token = fixture
        .codec
        .encode_write(&write_identity(3, 4, "app", "north"))?;
    let read_token = fixture
        .codec
        .encode_read(&read_identity(3, 4, "app", "north"))?;
    let mut expired_write = write_identity(3, 4, "app", "north");
    expired_write.expiry_timestamp = 1;
    let mut expired_read = read_identity(3, 4, "app", "north");
    expired_read.expiry_timestamp = 1;
    let valid_body = format!("{}// {}{{host=a}} 7", fixture.tick, fixture.class);
    fixture.update(&write_token, &valid_body)?;
    for credential in [
        None,
        Some("malformed-public-live-token".to_owned()),
        Some(TEST_ENDPOINT_TOKEN.to_owned()),
        Some(read_token.clone()),
        Some(fixture.codec.encode_write(&expired_write)?),
    ] {
        let response = fixture.exchange(
            "POST",
            "/api/v0/update",
            credential.as_deref(),
            &format!("{}// {}{{host=denied}} 99", fixture.tick, fixture.class),
        )?;
        assert_http_status(&response, "403 Forbidden");
        if let Some(rejected) = &credential {
            assert!(
                !response.contains(rejected),
                "UPDATE denial leaked its credential"
            );
        }
        assert!(
            !response.contains("host=denied"),
            "UPDATE denial leaked body context"
        );
    }
    for credential in [
        "malformed-public-live-token".to_owned(),
        TEST_ENDPOINT_TOKEN.to_owned(),
        write_token,
        fixture.codec.encode_read(&expired_read)?,
    ] {
        let response = fixture.exchange("GET", &fixture.find_path(""), Some(&credential), "")?;
        assert_http_status(&response, "403 Forbidden");
        assert!(
            !response.contains(&credential),
            "FIND denial leaked its credential"
        );
        assert!(
            !response.contains(&fixture.class),
            "FIND denial leaked selector context"
        );
        let denied_fetch = fixture.exchange(
            "GET",
            &fixture.fetch_path("", &format!("end={}&count=1", fixture.tick)),
            Some(&credential),
            "",
        )?;
        assert_http_status(&denied_fetch, "403 Forbidden");
        assert_eq!(http_body(&denied_fetch)?, "Missing or invalid token.");
        assert!(
            !denied_fetch.contains(&credential),
            "HTTP fetch denial leaked its credential"
        );
        assert!(
            !denied_fetch.contains(&fixture.class),
            "HTTP fetch denial leaked selector context"
        );
        let fetch = fixture.fetch_script(&credential, "", None);
        let denied_exec =
            fixture.exchange("POST", "/api/v0/exec", None, &format!("{fetch} SIZE"))?;
        assert_http_status(&denied_exec, "500 Internal Server Error");
        assert_eq!(http_body(&denied_exec)?, "invalid datastore token");
        assert!(denied_exec.contains("X-Warp10-Fetched: 0\r\n"));
        assert!(
            !denied_exec.contains(&credential),
            "FETCH denial leaked its credential"
        );
        assert!(
            !denied_exec.contains(&fixture.class),
            "FETCH denial leaked script context"
        );
    }
    assert_eq!(
        fixture.find(&read_token, "host=denied")?,
        json!([]),
        "denied writes must not mutate data"
    );
    let missing_fetch = fixture.exchange(
        "GET",
        &fixture.fetch_path("", &format!("end={}&count=1", fixture.tick)),
        None,
        "",
    )?;
    assert_http_status(&missing_fetch, "403 Forbidden");
    assert_eq!(http_body(&missing_fetch)?, "Missing token.");
    let fetch = fixture.fetch_script(&read_token, "", None);
    assert_eq!(
        fixture.exec(&format!("{fetch} DUP SIZE SWAP 0 GET VALUES"))?,
        json!([[7], 1])
    );
    Ok(())
}

#[test]
fn live_http_fetch_homogeneous_formats_preserve_types_ranges_counts_and_encoded_controls()
-> TestResult {
    let Some(fixture) = LiveHttp::connected("fetch_formats")? else {
        return Ok(());
    };
    let write_token = fixture
        .codec
        .encode_write(&write_identity(3, 4, "app", "north"))?;
    let read_token = fixture
        .codec
        .encode_read(&read_identity(3, 4, "app", "north"))?;
    let cases = [
        (
            "long",
            [
                ("10", Value::Long(10)),
                ("20", Value::Long(20)),
                ("30", Value::Long(30)),
                ("40", Value::Long(40)),
            ],
        ),
        (
            "double",
            [
                ("1.25", Value::Double(1.25)),
                ("2.5", Value::Double(2.5)),
                ("3.75", Value::Double(3.75)),
                ("4.25", Value::Double(4.25)),
            ],
        ),
        (
            "boolean",
            [
                ("F", Value::Boolean(false)),
                ("T", Value::Boolean(true)),
                ("F", Value::Boolean(false)),
                ("T", Value::Boolean(true)),
            ],
        ),
        (
            "string",
            [
                ("'line%0Afeed'", Value::from("line\nfeed")),
                ("'carriage%0Dreturn'", Value::from("carriage\rreturn")),
                ("'both%0D%0Acontrols'", Value::from("both\r\ncontrols")),
                (
                    "'literal%20%5Cn%20%5Cr%20%250A%20%2B%20%27%20%22%20%5C'",
                    Value::from("literal \\n \\r %0A + ' \" \\"),
                ),
            ],
        ),
    ];
    for (kind, values) in &cases {
        let mut text = String::new();
        for (index, (input, _)) in values.iter().enumerate() {
            let tick = fixture.tick - 3 + i64::try_from(index)?;
            text.push_str(&format!(
                "{tick}// {}{{host={kind}}}{{unit=public%20%2B%20%27}} {input}\n",
                fixture.class
            ));
        }
        fixture.update(&write_token, &text)?;
        let metadata = format!("{}{{.app=app,host={kind},tenant=north}}", fixture.class);
        let bounds: [(String, &[usize]); 4] = [
            (
                format!("start={}&end={}", fixture.tick - 2, fixture.tick - 1),
                &[2, 1],
            ),
            (format!("end={}&count=2", fixture.tick), &[3, 2]),
            (
                format!(
                    "start={}&end={}&count=1",
                    fixture.tick - 2,
                    fixture.tick - 1
                ),
                &[2],
            ),
            (format!("end={}&timespan=4", fixture.tick), &[3, 2, 1, 0]),
        ];
        for (parameters, indices) in bounds {
            for format in ["text", "fulltext", "raw"] {
                let path = fixture.fetch_path(
                    &format!("host={kind}"),
                    &format!("{parameters}&format={format}&showattr"),
                );
                let response = fixture.exchange("GET", &path, Some(&read_token), "")?;
                assert_http_status(&response, "200 OK");
                assert!(response.contains("X-Warp10-Timeunit: 1000000\r\n"));
                assert!(response.contains("Access-Control-Allow-Origin: *\r\n"));
                if format == "raw" {
                    let expected_points = indices
                        .iter()
                        .map(|&index| {
                            Ok((
                                fixture.tick - 3 + i64::try_from(index)?,
                                values[index].1.clone(),
                            ))
                        })
                        .collect::<Result<Vec<_>, std::num::TryFromIntError>>()?;
                    assert_raw_fetch(http_body(&response)?, &metadata, &expected_points)?;
                } else {
                    let mut expected_text = String::new();
                    for (position, &index) in indices.iter().enumerate() {
                        let tick = fixture.tick - 3 + i64::try_from(index)?;
                        if position == 0 || format == "fulltext" {
                            expected_text.push_str(&format!(
                                "{tick}// {metadata}{{unit=public%20%2B%20%27}} {}\n",
                                values[index].0
                            ));
                        } else {
                            expected_text.push_str(&format!("={tick}// {}\n", values[index].0));
                        }
                    }
                    assert_eq!(
                        http_body(&response)?,
                        expected_text,
                        "{kind}/{format}/{parameters}: inclusive bounds, descending count and percent-encoded controls"
                    );
                }
            }
        }
        let empty = fixture.exchange(
            "GET",
            &fixture.fetch_path(
                &format!("host={kind}"),
                &format!("start={}&end={}", fixture.tick + 1, fixture.tick + 2),
            ),
            Some(&read_token),
            "",
        )?;
        assert_http_status(&empty, "200 OK");
        assert_eq!(
            http_body(&empty)?,
            "",
            "out-of-range series emits no points"
        );
    }
    Ok(())
}

#[test]
fn live_http_fetch_mixed_stored_types_are_refused_even_when_count_hides_the_older_type()
-> TestResult {
    let Some(fixture) = LiveHttp::connected("fetch_mixed")? else {
        return Ok(());
    };
    let write_token = fixture
        .codec
        .encode_write(&write_identity(3, 4, "app", "north"))?;
    let read_token = fixture
        .codec
        .encode_read(&read_identity(3, 4, "app", "north"))?;
    fixture.update(
        &write_token,
        &format!(
            "{}// {}{{host=a}} 7\n={}// 'mixed-public-fixture'",
            fixture.tick - 1,
            fixture.class,
            fixture.tick
        ),
    )?;
    // Typed public script reads prove both stored types exist without relying on a coercing GTS.
    for (function, expected) in [
        ("FETCHLONG", json!([[7]])),
        ("FETCHSTRING", json!([["mixed-public-fixture"]])),
    ] {
        assert_eq!(
            fixture.exec(&format!(
                "[ '{read_token}' '{}' {{ 'host' '=a' }} {} 2 ] {function} 0 GET VALUES",
                fixture.class, fixture.tick
            ))?,
            expected
        );
    }
    for count in [1, 2] {
        for format in ["text", "fulltext", "raw"] {
            let response = fixture.exchange(
                "GET",
                &fixture.fetch_path(
                    "host=a",
                    &format!(
                        "start={}&end={}&count={count}&format={format}",
                        fixture.tick - 1,
                        fixture.tick
                    ),
                ),
                Some(&read_token),
                "",
            )?;
            assert_http_status(&response, "400 Bad Request");
            assert_eq!(
                http_body(&response)?,
                "unsupported fetch option (see DATASTORE.md): mixed stored value types; lossless decoder reads unavailable",
                "{format}/count={count}: refusing mixed storage is expected, not heterogeneous read support"
            );
            for private in [&read_token, &fixture.class, "mixed-public-fixture"] {
                assert!(
                    !response.contains(private),
                    "mixed-type refusal must not expose a partial result"
                );
            }
        }
    }
    // Narrowing the actual time range to one stored type is supported.
    let only_newest = fixture.exchange(
        "GET",
        &fixture.fetch_path(
            "host=a",
            &format!("start={}&end={}&format=text", fixture.tick, fixture.tick),
        ),
        Some(&read_token),
        "",
    )?;
    assert_http_status(&only_newest, "200 OK");
    assert_eq!(
        http_body(&only_newest)?,
        format!(
            "{}// {}{{.app=app,host=a,tenant=north}} 'mixed-public-fixture'\n",
            fixture.tick, fixture.class
        )
    );
    Ok(())
}
