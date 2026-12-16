// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Fetch conformance through the public configured HTTP server over TCP.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use influxftl::host::{CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE};
use influxftl::{HostConfig, http};
use warpscript::Value;
use warpscript::datastore::{Datastore, DeleteRequest, FetchRequest, MemoryDatastore, Selector};
use warpscript::datastore_auth::LabelScope;
use warpscript::encoder::GtsDecoder;
use warpscript::encoding::{hex_encode, opb64_decode};
use warpscript::error::datastore::DatastoreError;
use warpscript::format::url_encode;
use warpscript::gts::{GeoTimeSerie, Metadata, NO_ELEVATION, NO_LOCATION};
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error("server thread panicked")]
    ServerPanicked,
    #[error("response lacks body separator")]
    MissingBody,
    #[error("raw response lacks encoder")]
    MissingEncoder,
}

fn codec() -> Result<QuasarCodec, Box<dyn Error>> {
    Ok(QuasarCodec::new(&[0; 16], &[1; 16])?)
}

fn configured() -> Result<HostConfig, Box<dyn Error>> {
    configured_properties(serde_json::json!({}))
}

fn configured_properties(mut properties: serde_json::Value) -> Result<HostConfig, Box<dyn Error>> {
    properties["warp.aes.token"] = format!("hex:{}", hex_encode(&[0; 16])).into();
    properties["warp.hash.token"] = format!("hex:{}", hex_encode(&[1; 16])).into();
    properties["warp.hash.app"] = format!("hex:{}", hex_encode(&[2; 16])).into();
    let encoded = properties.to_string();
    Ok(HostConfig::from_lookup(&|name| match name {
        CONFIG_VARIABLE => Some(OsString::from(&encoded)),
        HTTP_BEARER_TOKEN_VARIABLE => Some(OsString::from("exec-only")),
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

fn series(name: &str, tenant: &str, points: i64) -> GeoTimeSerie {
    let mut result = GeoTimeSerie::new();
    result.metadata.name = Some(name.into());
    result.metadata.labels = [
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
    .into();
    result.metadata.attributes = [("unit".into(), "a + ' é".into())].into();
    for tick in 1..=points {
        result.set_value(
            tick,
            NO_LOCATION,
            NO_ELEVATION,
            &Value::Long(tick * 10),
            false,
        );
    }
    result
}

fn store() -> Result<Arc<dyn Datastore>, Box<dyn Error>> {
    let memory = MemoryDatastore::new();
    memory.update(&[
        series("aaa", "south", 9),
        series("cpu", "north", 9),
        series("ram", "north", 9),
    ])?;
    memory.update_metadata(&[series("cpu", "north", 0).metadata], false)?;
    Ok(Arc::new(memory))
}

fn exchange(
    host: &HostConfig,
    datastore: Option<&Arc<dyn Datastore>>,
    method: &str,
    query: &str,
    headers: &str,
    input: &[u8],
) -> Result<String, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_read_timeout(Some(Duration::from_secs(10)))?;
    client.set_write_timeout(Some(Duration::from_secs(10)))?;
    write!(
        client,
        "{method} /api/v0/fetch{query} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n",
        input.len()
    )?;
    client.write_all(input)?;
    thread::scope(|scope| {
        let server = scope.spawn(|| http::serve_with_config(&listener, Some(1), datastore, host));
        let mut response = String::new();
        let read_result = client.read_to_string(&mut response);
        drop(client);
        let joined = server.join().map_err(|_| {
            io::Error::new(io::ErrorKind::ConnectionAborted, TestError::ServerPanicked)
        })?;
        joined?;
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

fn status(response: &str, expected: u16) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {expected} ")),
        "{response}"
    );
    assert!(
        response.contains("Access-Control-Allow-Origin: *\r\n"),
        "fetch needs CORS: {response}"
    );
    assert!(
        response.contains("X-Warp10-Timeunit: 1000000\r\n"),
        "fetch needs the platform time unit: {response}"
    );
}

fn fetch(parameters: &str, token: &str) -> Result<String, Box<dyn Error>> {
    exchange(
        &configured()?,
        Some(&store()?),
        "GET",
        &format!("?{parameters}"),
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )
}

fn fetch_from(
    datastore: &Arc<dyn Datastore>,
    parameters: &str,
    token: &str,
) -> Result<String, Box<dyn Error>> {
    exchange(
        &configured()?,
        Some(datastore),
        "GET",
        &format!("?{parameters}"),
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )
}

fn valued_series(name: &str, values_newest_first: &[Value]) -> GeoTimeSerie {
    let mut result = series(name, "north", 0);
    for (tick, value) in (1..).zip(values_newest_first.iter().rev()) {
        result.set_value(tick, NO_LOCATION, NO_ELEVATION, value, false);
    }
    result
}

type DecodedPoint = (i64, i64, i64, Value);

fn raw_points(response: &str) -> Result<Vec<DecodedPoint>, Box<dyn Error>> {
    let mut points = Vec::new();
    for line in body(response)?.lines() {
        let fields: Vec<_> = line.split(' ').collect();
        let encoded = fields.get(2).ok_or(TestError::MissingEncoder)?;
        let mut decoder = GtsDecoder::new(0, opb64_decode(encoded)?.into());
        let mut count = 0;
        while decoder.next()? {
            points.push((
                decoder.timestamp(),
                decoder.location(),
                decoder.elevation(),
                decoder.binary_value().to_value(),
            ));
            count += 1;
        }
        assert_eq!(fields.first(), Some(&format!("0//{count}").as_str()));
    }
    Ok(points)
}

fn response_ticks(response: &str, format: &str) -> Result<Vec<i64>, Box<dyn Error>> {
    if format == "raw" {
        return Ok(raw_points(response)?
            .into_iter()
            .map(|point| point.0)
            .collect());
    }
    body(response)?
        .lines()
        .filter(|line| format != "tsv" || !line.starts_with("# "))
        .map(|line| {
            let tick = match format {
                "tsv" => line.split('\t').next(),
                "fulltsv" => line.split('\t').nth(3),
                _ => line.split('/').next(),
            }
            .ok_or(TestError::MissingBody)?;
            Ok(tick.trim_start_matches('=').parse()?)
        })
        .collect()
}

#[test]
fn dedup_is_presence_based_in_query_and_form_for_all_supported_formats() -> TestResult {
    let memory = MemoryDatastore::new();
    memory.update(&[valued_series("cpu", &[const { Value::Long(7) }; 4])])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    for format in ["text", "fulltext", "tsv", "fulltsv", "raw"] {
        let query = format!("selector=cpu%7B%7D&start=1&end=4&format={format}");
        let unchanged = fetch_from(&datastore, &query, &token)?;
        status(&unchanged, 200);
        assert_eq!(response_ticks(&unchanged, format)?, [4, 3, 2, 1]);
        for parameter in [
            "dedup",
            "dedup=",
            "dedup=false",
            "dedup=0",
            "dedup=anything",
        ] {
            let response = fetch_from(&datastore, &format!("{query}&{parameter}"), &token)?;
            status(&response, 200);
            assert_eq!(response_ticks(&response, format)?, [4, 1], "{parameter}");
        }
        let posted = exchange(
            &configured()?,
            Some(&datastore),
            "POST",
            &format!("?{query}"),
            &format!(
                "X-Warp10-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded\r\n"
            ),
            b"dedup=false",
        )?;
        status(&posted, 200);
        assert_eq!(response_ticks(&posted, format)?, [4, 1]);
    }
    Ok(())
}

#[test]
fn dedup_compares_adjacent_scalar_values_and_only_preserves_the_global_tail() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for (first, second, first_text, second_text) in [
        (
            Value::Long(i64::MAX),
            Value::Long(i64::MAX - 1),
            "9223372036854775807",
            "9223372036854775806",
        ),
        (Value::Double(1.25), Value::Double(2.5), "1.25", "2.5"),
        (Value::Boolean(true), Value::Boolean(false), "T", "F"),
        (
            Value::from("' DROP é + %\n"),
            Value::from("other"),
            "'%27%20DROP%20%C3%A9%20%2B%20%25%0A'",
            "'other'",
        ),
    ] {
        let values = [
            first.clone(),
            first.clone(),
            first.clone(),
            second.clone(),
            second.clone(),
            first.clone(),
            first.clone(),
            first.clone(),
        ];
        let memory = MemoryDatastore::new();
        memory.update(&[valued_series("cpu", &values)])?;
        let datastore: Arc<dyn Datastore> = Arc::new(memory);
        for format in ["text", "fulltext", "raw"] {
            let response = fetch_from(
                &datastore,
                &format!("selector=cpu%7B%7D&start=1&end=8&dedup&sortmeta&format={format}"),
                &token,
            )?;
            status(&response, 200);
            assert_eq!(response_ticks(&response, format)?, [8, 5, 3, 1]);
            if format == "raw" {
                let decoded: Vec<_> = raw_points(&response)?
                    .into_iter()
                    .map(|point| point.3)
                    .collect();
                assert_eq!(
                    decoded,
                    [first.clone(), second.clone(), first.clone(), first.clone()]
                );
            } else {
                let mut expected = String::new();
                for (index, (tick, value)) in [
                    (8, first_text),
                    (5, second_text),
                    (3, first_text),
                    (1, first_text),
                ]
                .into_iter()
                .enumerate()
                {
                    if index == 0 || format == "fulltext" {
                        expected
                            .push_str(&format!("{tick}// cpu{{.app=app,tenant=north}} {value}\n"));
                    } else {
                        expected.push_str(&format!("={tick}// {value}\n"));
                    }
                }
                assert_eq!(body(&response)?, expected);
            }
        }
    }
    Ok(())
}

#[test]
fn dedup_distinguishes_signed_zero_during_selection_and_keeps_native_raw_encoding() -> TestResult {
    let values = [-0.0, -0.0, 0.0, 0.0, 1.0, -0.0, -0.0, 0.0, 0.0].map(Value::Double);
    let memory = MemoryDatastore::new();
    memory.update(&[valued_series("cpu", &values)])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    for format in ["text", "fulltext", "raw"] {
        let response = fetch_from(
            &datastore,
            &format!("selector=cpu%7B%7D&start=1&end=9&dedup&sortmeta&format={format}"),
            &token,
        )?;
        status(&response, 200);
        assert_eq!(response_ticks(&response, format)?, [9, 7, 5, 4, 2, 1]);
        if format == "raw" {
            // GTSEncoder's native identical-double flag uses numeric equality, like Java,
            // so opposite signed zeros retain their timestamps but inherit the prior sign.
            for (point, expected) in raw_points(&response)?
                .iter()
                .zip([-0.0_f64, -0.0, 1.0, -0.0, -0.0, -0.0])
            {
                let Value::Double(value) = &point.3 else {
                    return Err(TestError::MissingEncoder.into());
                };
                assert_eq!(value.to_bits(), expected.to_bits());
            }
        } else {
            let rendered: Vec<_> = body(&response)?
                .lines()
                .filter_map(|line| line.rsplit_once(' ').map(|(_, value)| value))
                .collect();
            assert_eq!(rendered, ["-0.0", "0.0", "1.0", "-0.0", "0.0", "0.0"]);
        }
    }
    Ok(())
}

#[test]
fn dedup_includes_location_and_elevation_presence_and_changes() -> TestResult {
    let a = warpscript::geoxp::to_geoxp_point(48.0, 2.0);
    let b = warpscript::geoxp::to_geoxp_point(49.0, 3.0);
    let n = NO_LOCATION;
    let e = NO_ELEVATION;
    let tuples = [
        (n, e, 1),
        (n, e, 1),
        (a, e, 1),
        (a, e, 1),
        (b, e, 1),
        (b, 123, 1),
        (b, 123, 1),
        (n, 123, 1),
        (n, e, 1),
        (n, e, 2),
        (n, e, 2),
    ];
    let mut located = series("cpu", "north", 0);
    for (tick, &(location, elevation, value)) in (1..).zip(tuples.iter().rev()) {
        located.set_value(tick, location, elevation, &Value::Long(value), false);
    }
    let memory = MemoryDatastore::new();
    memory.update(&[located])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let expected_ticks = [11, 9, 7, 6, 4, 3, 2, 1];
    for format in ["text", "fulltext", "raw"] {
        let response = fetch_from(
            &datastore,
            &format!("selector=cpu%7B%7D&start=1&end=11&dedup&format={format}"),
            &token,
        )?;
        status(&response, 200);
        assert_eq!(response_ticks(&response, format)?, expected_ticks);
        if format == "raw" {
            let expected: Vec<_> = expected_ticks
                .iter()
                .map(|&tick| {
                    let (location, elevation, value) = tuples[(11 - tick) as usize];
                    (tick, location, elevation, Value::Long(value))
                })
                .collect();
            assert_eq!(raw_points(&response)?, expected);
        } else {
            assert!(body(&response)?.contains("/123 "));
        }
    }
    Ok(())
}

#[test]
fn dedup_empty_singleton_pair_and_changed_final_point_have_no_extra_tail() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for (values, expected) in [
        (vec![], vec![]),
        (vec![Value::Boolean(false)], vec![1]),
        (vec![Value::Long(7); 2], vec![2, 1]),
        (
            vec![Value::Long(7), Value::Long(7), Value::Long(8)],
            vec![3, 1],
        ),
    ] {
        let memory = MemoryDatastore::new();
        memory.update(&[valued_series("cpu", &values)])?;
        memory.update_metadata(&[series("empty", "north", 0).metadata], false)?;
        let datastore: Arc<dyn Datastore> = Arc::new(memory);
        for format in ["text", "fulltext", "raw"] {
            for count in ["", "&count=0", "&count=1"] {
                let response = fetch_from(
                    &datastore,
                    &format!("selector=~.*%7B%7D&start=1&end=3&dedup&format={format}{count}"),
                    &token,
                )?;
                status(&response, 200);
                let ticks = if count == "&count=0" {
                    vec![]
                } else if count == "&count=1" {
                    expected.iter().copied().take(1).collect()
                } else {
                    expected.clone()
                };
                assert_eq!(response_ticks(&response, format)?, ticks);
            }
        }
    }
    Ok(())
}

#[test]
fn dedup_follows_skip_timestep_step_and_input_count_without_refilling() -> TestResult {
    let memory = MemoryDatastore::new();
    let values = [999, 7, 8, 8, 8, 7, 8, 8, 8, 7, 8, 9].map(Value::Long);
    memory.update(&[valued_series("cpu", &values)])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    for format in ["text", "fulltext", "raw"] {
        for (count, ticks) in [
            ("count=3", [11, 3]),
            ("count=2", [11, 7]),
            ("timespan=-3", [11, 3]),
        ] {
            let response = fetch_from(
                &datastore,
                &format!(
                    "selector=cpu%7B%7D&start=1&end=12&skip=1&step=2&timestep=2&{count}&dedup&format={format}"
                ),
                &token,
            )?;
            status(&response, 200);
            assert_eq!(response_ticks(&response, format)?, ticks);
        }
    }
    Ok(())
}

#[test]
fn dedup_keeps_metadata_scope_pagination_redaction_and_format_rules() -> TestResult {
    let memory = MemoryDatastore::new();
    memory.update(&[
        series("aaa", "south", 4),
        valued_series("cpu", &[const { Value::Long(7) }; 4]),
        valued_series("ram", &[const { Value::Long(7) }; 4]),
    ])?;
    memory.update_metadata(&[series("ram", "north", 0).metadata], false)?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    for expose in [false, true] {
        let mut read = reader();
        if expose {
            read.attributes = Some([(".expose".into(), "false".into())].into());
        }
        let token = codec()?.encode_read(&read)?;
        for format in ["text", "fulltext", "raw"] {
            let response = fetch_from(
                &datastore,
                &format!(
                    "selector=~.*%7Btenant=south%7D&start=1&end=4&gskip=1&gcount=1&dedup=false&showattr=false&sortmeta=false&format={format}"
                ),
                &token,
            )?;
            status(&response, 200);
            assert_eq!(response_ticks(&response, format)?, [4, 1]);
            let content = body(&response)?;
            assert!(content.contains("ram{"));
            assert!(!content.contains("cpu{"));
            assert!(!content.contains("south"));
            assert_eq!(content.contains(".owner="), expose);
            assert_eq!(content.contains(".producer="), expose);
            assert_eq!(
                content.contains("{unit=a%20%2B%20%27%20%C3%A9}"),
                format != "raw"
            );
            assert_eq!(
                content.matches("ram{").count(),
                if format == "fulltext" { 2 } else { 1 }
            );
            let separate = fetch_from(
                &datastore,
                &format!(
                    "selector=cpu%7B%7D+ram%7B%7D+cpu%7B%7D&start=1&end=4&dedup&format={format}"
                ),
                &token,
            )?;
            status(&separate, 200);
            assert_eq!(response_ticks(&separate, format)?, [4, 1, 4, 1, 4, 1]);
        }
    }
    Ok(())
}

#[test]
fn dedup_resets_per_decoder_and_raw_carries_output_count_with_source_trimming() -> TestResult {
    let memory = MemoryDatastore::new();
    memory.update(&[valued_series(
        "cpu",
        &[
            Value::Long(7),
            Value::Long(7),
            Value::Long(8),
            Value::Long(8),
        ],
    )])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let query = "selector=cpu%7B%7D+cpu%7B%7D+cpu%7B%7D&end=4&count=4&dedup";
    let response = fetch_from(&datastore, &format!("{query}&format=raw"), &token)?;
    status(&response, 200);
    assert_eq!(response_ticks(&response, "raw")?, [4, 2, 1, 2]);
    assert_eq!(body(&response)?.lines().count(), 2);
    for format in ["text", "fulltext"] {
        let response = fetch_from(&datastore, &format!("{query}&format={format}"), &token)?;
        status(&response, 400);
        assert!(body(&response)?.contains("exhausted text count"));
        assert!(
            !body(&response)?.contains("cpu{"),
            "no partial data or synthetic null point"
        );
    }
    for format in ["text", "fulltext", "raw"] {
        let response = fetch_from(
            &datastore,
            &format!("selector=cpu%7B%7D+cpu%7B%7D&start=1&end=4&dedup&format={format}"),
            &token,
        )?;
        status(&response, 200);
        assert_eq!(response_ticks(&response, format)?, [4, 2, 1, 4, 2, 1]);
    }
    Ok(())
}

#[test]
fn dedup_cannot_hide_excess_input_points_candidates_or_expanded_bytes() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for (series_count, points, options, cause) in [
        (1, 1001, "", "series points > 1000"),
        (11, 1000, "&count=1000", "total points > 10000"),
        (
            1,
            10_001,
            "&step=10000&count=2",
            "thinning candidates > 10000",
        ),
        (
            11,
            10_000,
            "&step=10000&count=1",
            "total candidates > 100000",
        ),
    ] {
        let memory = MemoryDatastore::new();
        let values = vec![Value::Long(7); points];
        let records: Vec<_> = (0..series_count)
            .map(|index| valued_series(&format!("s{index:03}"), &values))
            .collect();
        memory.update(&records)?;
        let datastore: Arc<dyn Datastore> = Arc::new(memory);
        for format in ["text", "fulltext", "raw"] {
            let response = fetch_from(
                &datastore,
                &format!("selector=~.*%7B%7D&start=1&end={points}&dedup&format={format}{options}"),
                &token,
            )?;
            status(&response, 413);
            assert!(body(&response)?.contains(cause), "{response}");
            assert!(!body(&response)?.contains("s000{"), "errors must be atomic");
        }
        if points == 1001 {
            for format in ["text", "fulltext", "raw"] {
                let response = fetch_from(
                    &datastore,
                    &format!(
                        "selector=~.*%7B%7D&start=1&end=1001&count=1000&dedup&format={format}"
                    ),
                    &token,
                )?;
                status(&response, 200);
                assert_eq!(response_ticks(&response, format)?, [1001, 2]);
            }
        }
    }
    let memory = MemoryDatastore::new();
    memory.update(&[valued_series(
        "huge",
        &vec![Value::from("a".repeat(1_000_000)); 3],
    )])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    for format in ["text", "fulltext", "raw"] {
        let response = fetch_from(
            &datastore,
            &format!("selector=huge%7B%7D&start=1&end=3&dedup&format={format}"),
            &token,
        )?;
        status(&response, 413);
        assert!(body(&response)?.contains("expanded series > 8 MiB"));
        assert!(!body(&response)?.contains("huge{"));
    }
    Ok(())
}

#[test]
fn text_scopes_before_series_and_point_pagination() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let response = fetch(
        "selector=~.*%7Btenant=south,.owner=forged%7D&end=9&timespan=9&gskip=1&gcount=1&skip=1&step=2&count=2&sortmeta=false",
        &token,
    )?;
    status(&response, 200);
    assert_eq!(
        body(&response)?,
        "8// ram{.app=app,tenant=north} 80\n=6// 60\n",
        "scope must precede series pagination, points must be newest first"
    );
    Ok(())
}

#[test]
fn combined_thinning_advances_timestep_anchor_even_for_step_skipped_points() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for (format, expected) in [
        ("text", "8// cpu{.app=app,tenant=north} 80\n=4// 40\n"),
        (
            "fulltext",
            "8// cpu{.app=app,tenant=north} 80\n4// cpu{.app=app,tenant=north} 40\n",
        ),
    ] {
        let response = fetch(
            &format!(
                "selector=cpu%7B%7D&start=1&end=9&skip=1&step=2&timestep=2&count=2&sortmeta&format={format}"
            ),
            &token,
        )?;
        status(&response, 200);
        assert_eq!(
            body(&response)?,
            expected,
            "{format}: skip first, then advance the anchor for every timestep-eligible point before applying step"
        );
    }
    let raw = fetch(
        "selector=cpu%7B%7D&start=1&end=9&skip=1&step=2&timestep=2&count=2&format=raw",
        &token,
    )?;
    status(&raw, 200);
    let encoded = body(&raw)?
        .split_whitespace()
        .nth(2)
        .ok_or(TestError::MissingEncoder)?;
    let mut decoder = GtsDecoder::new(0, opb64_decode(encoded)?.into());
    for expected_tick in [8, 4] {
        assert!(
            decoder.next()?,
            "raw output must contain both timestep/step selections"
        );
        assert_eq!(
            decoder.timestamp(),
            expected_tick,
            "raw must use the same shared thinning order as text"
        );
    }
    assert!(!decoder.next()?, "count applies after timestep and step");
    Ok(())
}

#[test]
fn fulltext_attributes_and_time_aliases() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for bounds in [
        "start=8&stop=9",
        "start=9&end=8",
        "now=9&timespan=2",
        "start=8&timespan=2",
    ] {
        let response = fetch(
            &format!("selector=cpu%7B%7D&{bounds}&format=fulltext&showattr=false&sortmeta=false"),
            &token,
        )?;
        status(&response, 200);
        assert_eq!(
            body(&response)?,
            "9// cpu{.app=app,tenant=north}{unit=a%20%2B%20%27%20%C3%A9} 90\n8// cpu{.app=app,tenant=north}{unit=a%20%2B%20%27%20%C3%A9} 80\n"
        );
    }
    for bounds in [
        "end=9&timespan=-2",
        "end=9&count=2",
        "end=9&timespan=PT0.000002S",
        "start=1970-01-01T00%3A00%3A00.000008Z&end=1970-01-01T00%3A00%3A00.000009Z",
    ] {
        let response = fetch(&format!("selector=cpu%7B%7D&{bounds}&sortmeta"), &token)?;
        status(&response, 200);
        assert_eq!(
            body(&response)?,
            "9// cpu{.app=app,tenant=north} 90\n=8// 80\n"
        );
    }
    Ok(())
}

#[test]
fn header_precedes_query_and_query_precedes_form() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let response = exchange(
        &configured()?,
        Some(&store()?),
        "POST",
        "?selector=cpu%7B%7D&end=9&count=1&token=invalid",
        &format!(
            "x-warp10-token: {token}\r\nContent-Type: application/x-www-form-urlencoded; charset=utf-8\r\n"
        ),
        b"selector=ram%7B%7D&count=2",
    )?;
    status(&response, 200);
    assert!(body(&response)?.contains("cpu{"), "query must precede form");
    let denied = exchange(
        &configured()?,
        None,
        "GET",
        &format!("?token={token}&gcount=0"),
        "X-Warp10-Token: invalid\r\n",
        b"",
    )?;
    status(&denied, 403);
    let form = exchange(
        &configured()?,
        Some(&store()?),
        "POST",
        "",
        "Content-Type: application/x-www-form-urlencoded\r\n",
        format!(
            "token={}&selector=cpu%7B%7D&end=9&count=1",
            url_encode(&token)
        )
        .as_bytes(),
    )?;
    status(&form, 200);
    Ok(())
}

#[test]
fn invalid_tokens_and_denials_precede_empty_pages_and_selectors() -> TestResult {
    let token_codec = codec()?;
    let mut records = Vec::new();
    let mut expired = reader();
    expired.expiry_timestamp = 0;
    records.push(expired);
    for policy in [".nofetch", ".nofind", ".scope", "accel.nocache"] {
        let mut denied = reader();
        denied.attributes = Some([(policy.into(), "false".into())].into());
        records.push(denied);
    }
    let mut malformed_scope = reader();
    malformed_scope.labels = Some([("private-name".into(), "~[".into())].into());
    records.push(malformed_scope);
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
    let mut credentials = vec![
        "private-invalid-token".into(),
        "exec-only".into(),
        token_codec.encode_write(&writer)?,
    ];
    for record in records {
        credentials.push(token_codec.encode_read(&record)?);
    }
    for credential in credentials {
        let response = exchange(
            &configured()?,
            None,
            "GET",
            "?selector=malformed&gcount=0",
            &format!("X-Warp10-Token: {credential}\r\n"),
            b"",
        )?;
        status(&response, 403);
        assert_eq!(body(&response)?, "Missing or invalid token.");
        assert!(
            !response.contains(&credential),
            "credential must stay private"
        );
        assert!(
            !response.contains("private-name"),
            "token selector cause must stay private"
        );
    }
    let unconfigured = exchange(
        &HostConfig::default(),
        Some(&store()?),
        "GET",
        "?token=anything&gcount=0",
        "",
        b"",
    )?;
    status(&unconfigured, 403);
    let missing = exchange(&configured()?, None, "GET", "", "", b"")?;
    status(&missing, 403);
    Ok(())
}

#[test]
fn expose_is_presence_based_in_text_and_raw_is_native_encoding() -> TestResult {
    let mut exposed = reader();
    exposed.attributes = Some([(".expose".into(), "false".into())].into());
    let response = fetch(
        "selector=cpu%7B%7D&end=9&count=2&format=raw&sortmeta",
        &codec()?.encode_read(&exposed)?,
    )?;
    status(&response, 200);
    let line = body(&response)?.trim_end();
    let fields: Vec<_> = line.split(' ').collect();
    assert_eq!(fields.first(), Some(&"0//2"));
    assert!(line.contains(".owner="), "expose permits identity");
    let encoded = fields.get(2).ok_or(TestError::MissingEncoder)?;
    let bytes = opb64_decode(encoded)?;
    let mut decoder = GtsDecoder::new(0, bytes.into());
    assert!(decoder.next()?);
    assert_eq!(decoder.timestamp(), 9);
    assert!(decoder.next()?);
    assert_eq!(decoder.timestamp(), 8);
    assert!(!decoder.next()?);
    let hidden = fetch(
        "selector=cpu%7B%7D&end=9&count=1&format=raw",
        &codec()?.encode_read(&reader())?,
    )?;
    status(&hidden, 200);
    assert!(!body(&hidden)?.contains(".owner"));
    Ok(())
}

#[test]
fn global_owner_producer_exposure_applies_without_token_flag() -> TestResult {
    let datastore = store()?;
    let host = configured_properties(serde_json::json!({
        "warp10.expose.owner.producer": "true",
    }))?;
    let token = codec()?.encode_read(&reader())?;
    let response = exchange(
        &host,
        Some(&datastore),
        "GET",
        "?selector=cpu%7B%7D&end=9&count=1&format=text",
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )?;
    status(&response, 200);
    assert!(body(&response)?.contains(".owner="));
    assert!(body(&response)?.contains(".producer="));
    Ok(())
}

#[test]
fn tsv_formats_emit_reference_fields_and_always_include_attributes() -> TestResult {
    let mut located = series("cpu", "north", 0);
    let location = warpscript::geoxp::to_geoxp_point(48.0, 2.0);
    located.set_value(1, location, 123, &Value::Long(7), false);
    located.set_value(2, NO_LOCATION, NO_ELEVATION, &Value::Long(8), false);
    let metadata = located.metadata.clone();
    let memory = MemoryDatastore::new();
    memory.update(&[located])?;
    memory.update_metadata(&[metadata], false)?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let (latitude, longitude) = warpscript::geoxp::from_geoxp_point(location);
    let latitude = warpscript::format::double_to_text(latitude);
    let longitude = warpscript::format::double_to_text(longitude);
    let attributes = url_encode("a + ' é");
    let labels = ".app=app,tenant=north";
    let tsv = fetch_from(
        &datastore,
        "selector=cpu%7B%7D&start=1&end=2&format=tsv&sortmeta&showattr=false",
        &token,
    )?;
    status(&tsv, 200);
    assert_eq!(
        body(&tsv)?,
        format!(
            "# cpu{{{labels}}}{{unit={attributes}}}\n2\t\t\t\t8\n1\t{latitude}\t{longitude}\t123\t7\n"
        )
    );
    let fulltsv = fetch_from(
        &datastore,
        "selector=cpu%7B%7D&start=1&end=2&format=fulltsv&sortmeta&showattr=false",
        &token,
    )?;
    status(&fulltsv, 200);
    assert_eq!(
        body(&fulltsv)?,
        format!(
            "cpu\t{labels}\tunit={attributes}\t2\t\t\t\t8\ncpu\t{labels}\tunit={attributes}\t1\t{latitude}\t{longitude}\t123\t7\n"
        )
    );
    assert!(!body(&fulltsv)?.contains(".owner"));
    Ok(())
}

#[test]
fn fulltsv_repeated_metadata_is_charged_to_expanded_output_limit() -> TestResult {
    let mut points = series("cpu", "north", 1000);
    points
        .metadata
        .attributes
        .insert("padding".into(), "x".repeat(3000));
    let metadata = points.metadata.clone();
    let memory = MemoryDatastore::new();
    memory.update(&[points])?;
    memory.update_metadata(&[metadata], false)?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let query = "selector=cpu%7B%7D&start=1&end=1000";
    status(
        &fetch_from(&datastore, &format!("{query}&format=tsv"), &token)?,
        200,
    );
    status(
        &fetch_from(&datastore, &format!("{query}&format=fulltsv"), &token)?,
        413,
    );
    Ok(())
}

#[test]
fn null_format_validates_and_reads_but_returns_no_data() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for extra in ["", "&dedup&count=1", "&showattr&sortmeta"] {
        let response = fetch(
            &format!("selector=cpu%7B%7D&start=1&end=9&format=null{extra}"),
            &token,
        )?;
        status(&response, 200);
        assert_eq!(body(&response)?, "");
    }
    // The null sink still enforces selector validation, authorization and fail-closed limits.
    status(
        &fetch(
            "selector=cpu%7B%7D&start=1&end=9&format=null&count=bad",
            &token,
        )?,
        400,
    );
    status(
        &fetch("selector=cpu%7B%7D&start=1&end=9&format=null", "invalid")?,
        403,
    );
    Ok(())
}

struct PackRecord {
    tick: i64,
    count: i64,
    header: String,
    wrapper_length: usize,
    points: Vec<(i64, i64)>,
    has_metadata: bool,
}

fn pack_records(text: &str) -> Result<Vec<PackRecord>, Box<dyn Error>> {
    let mut records = Vec::new();
    for line in text.split_terminator("\r\n") {
        let (prefix, rest) = line.split_once(' ').ok_or(TestError::MissingEncoder)?;
        let (header, quoted) = rest.split_once(" '").ok_or(TestError::MissingEncoder)?;
        let (tick, count) = prefix.split_once("//").ok_or(TestError::MissingEncoder)?;
        let bytes = opb64_decode(quoted.strip_suffix('\'').ok_or(TestError::MissingEncoder)?)?;
        let wrapper = warpscript::thrift::deserialize_wrapper(&bytes)?;
        let decoded = warpscript::encoder::wrapper_to_gts(&wrapper, false)?;
        let mut points = Vec::new();
        for index in 0..decoded.size() {
            let Value::Long(value) = decoded.value_at(index) else {
                return Err(Box::new(TestError::MissingEncoder));
            };
            points.push((decoded.tick_at(index), value));
        }
        records.push(PackRecord {
            tick: tick.parse()?,
            count: count.parse()?,
            header: header.to_owned(),
            wrapper_length: bytes.len(),
            points,
            has_metadata: wrapper.metadata.is_some(),
        });
    }
    Ok(records)
}

#[test]
fn pack_format_emits_metadata_free_wrappers_with_suffix_and_chunks() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let datastore = store()?;
    let whole = fetch_from(
        &datastore,
        "selector=cpu%7B%7D&start=1&end=9&format=pack&sortmeta",
        &token,
    )?;
    status(&whole, 200);
    let records = pack_records(body(&whole)?)?;
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!((record.tick, record.count), (9, 9));
    assert_eq!(
        record.header,
        format!("{}{{.app=app,tenant=north}}", url_encode("cpu:packed"))
    );
    assert!(!record.has_metadata);
    let expected: Vec<_> = (1..=9).rev().map(|tick| (tick, tick * 10)).collect();
    assert_eq!(record.points, expected);

    let custom = fetch_from(
        &datastore,
        "selector=cpu%7B%7D&start=1&end=9&format=pack&suffix=_x%20y&chunksize=4",
        &token,
    )?;
    status(&custom, 200);
    let records = pack_records(body(&custom)?)?;
    let shape: Vec<_> = records
        .iter()
        .map(|record| (record.tick, record.count))
        .collect();
    assert_eq!(shape, [(9, 2), (7, 4), (3, 3)]);
    assert!(
        records
            .iter()
            .all(|record| record.header.starts_with("cpu_x%20y{"))
    );
    let ticks: Vec<_> = records
        .iter()
        .flat_map(|record| record.points.iter().map(|point| point.0))
        .collect();
    assert_eq!(ticks, (1..=9).rev().collect::<Vec<_>>());
    Ok(())
}

#[test]
fn pack_chunks_floor_negative_ticks_like_the_reference() -> TestResult {
    let mut negative = series("cpu", "north", 0);
    for tick in [-5, -4, -1, 0, 3] {
        negative.set_value(tick, NO_LOCATION, NO_ELEVATION, &Value::Long(tick), false);
    }
    let memory = MemoryDatastore::new();
    memory.update(&[negative])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let response = fetch_from(
        &datastore,
        "selector=cpu%7B%7D&start=-10&end=10&format=pack&chunksize=4",
        &token,
    )?;
    status(&response, 200);
    let shape: Vec<_> = pack_records(body(&response)?)?
        .iter()
        .map(|record| (record.tick, record.count))
        .collect();
    // Negative ticks use (tick + 1) / size - 1, so -1 and -4 share chunk -1 and 0 stays in chunk 0.
    assert_eq!(shape, [(3, 2), (-1, 2), (-5, 1)]);
    Ok(())
}

#[test]
fn pack_splits_large_wrappers_and_refuses_unsplittable_or_oversized_values() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let datastore = store()?;
    let base = "selector=cpu%7B%7D&start=1&end=9&format=pack";
    let whole = pack_records(body(&fetch_from(&datastore, base, &token)?)?)?;
    let size = whole[0].wrapper_length;
    // 0.75 * maxsize == size - 1 forces a split of the single record.
    let maxsize = (size * 4).div_ceil(3);
    let response = fetch_from(&datastore, &format!("{base}&maxsize={maxsize}"), &token)?;
    status(&response, 200);
    let records = pack_records(body(&response)?)?;
    assert!(records.len() > 1, "{size} {maxsize}");
    let ticks: Vec<_> = records
        .iter()
        .flat_map(|record| record.points.iter().map(|point| point.0))
        .collect();
    assert_eq!(ticks, (1..=9).rev().collect::<Vec<_>>());
    assert_eq!(records.iter().map(|record| record.count).sum::<i64>(), 9);
    for record in &records {
        assert_eq!(record.tick, record.points[0].0);
        assert!(record.wrapper_length as f64 <= (0.75 * maxsize as f64).ceil());
    }
    // Two-point records cannot split, so a tiny budget is refused instead of truncated.
    for maxsize in [0, 1, -1] {
        let refused = fetch_from(&datastore, &format!("{base}&maxsize={maxsize}"), &token)?;
        status(&refused, 413);
        assert!(!body(&refused)?.contains("cpu"));
    }
    Ok(())
}

#[test]
fn pack_dedup_and_count_follow_decoder_order() -> TestResult {
    let mut flat = series("cpu", "north", 0);
    for tick in 1..=6 {
        flat.set_value(tick, NO_LOCATION, NO_ELEVATION, &Value::Long(1), false);
    }
    let memory = MemoryDatastore::new();
    memory.update(&[flat])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let response = fetch_from(
        &datastore,
        "selector=cpu%7B%7D&start=1&end=6&format=pack&dedup",
        &token,
    )?;
    status(&response, 200);
    let records = pack_records(body(&response)?)?;
    assert_eq!(records[0].points, [(6, 1), (1, 1)]);
    // The consecutive duplicate selector gets no fresh count budget, and exhausted dedup raw-like
    // decoders have no synthetic tail to refuse.
    let overlap = fetch_from(
        &datastore,
        "selector=cpu%7B%7D+cpu%7B%7D&start=1&end=6&count=2&format=pack&dedup",
        &token,
    )?;
    status(&overlap, 200);
    assert_eq!(pack_records(body(&overlap)?)?.len(), 1);
    // Packing charges repeated metadata per chunk against the expanded-output budget.
    let mut padded = series("cpu", "north", 1000);
    padded
        .metadata
        .labels
        .insert("padding".into(), "x".repeat(3000));
    let memory = MemoryDatastore::new();
    memory.update(&[padded])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let query = "selector=cpu%7B%7D&start=1&end=1000&format=pack";
    status(&fetch_from(&datastore, query, &token)?, 200);
    status(
        &fetch_from(&datastore, &format!("{query}&chunksize=1"), &token)?,
        413,
    );
    Ok(())
}

#[test]
fn unsupported_and_contradictory_options_are_not_ignored() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for extra in [
        "format=json",
        "format=wrapper",
        "format=pack&unpack",
        "maxsize=1000",
        "suffix=x",
        "chunksize=1",
        "format=text&chunksize=1",
        "format=pack&chunksize=0",
        "format=pack&chunksize=-1",
        "format=pack&chunksize=bad",
        "format=pack&maxsize=bad",
        "format=pack&maxsize=2147483648",
        "format=unknown",
        "dedup&format=json",
        "dedup&sample=1",
        "dedup&boundary.pre=1",
        "sample=1",
        "boundary.pre=1",
        "boundary.post=1",
        "activeafter=0",
        "quietafter=0",
        "showerrors",
        "attr.foo=bar",
        "find.attr.foo=bar",
        "nocache",
        "unpack",
        "limit=1",
        "unknown=1",
        "now=9",
        "stop=9",
        "count=bad",
        "gcount=bad",
        "step=0",
        "timestep=0",
        "timespan=-2&count=1",
    ] {
        let response = fetch(&format!("selector=cpu%7B%7D&start=1&end=9&{extra}"), &token)?;
        status(&response, 400);
    }
    for bounds in [
        "",
        "start=1",
        "end=9",
        "end=bad&count=1",
        "end=9&timespan=P1M",
        "start=1&end=9&timespan=1",
    ] {
        status(
            &fetch(&format!("selector=cpu%7B%7D&{bounds}"), &token)?,
            400,
        );
    }
    Ok(())
}

#[test]
fn head_and_empty_authenticated_pages_do_not_need_storage() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    let response = exchange(
        &configured()?,
        Some(&store()?),
        "HEAD",
        "?selector=cpu%7B%7D&end=9&count=1",
        &headers,
        b"",
    )?;
    status(&response, 200);
    assert_eq!(body(&response)?, "");
    let empty = exchange(
        &configured()?,
        None,
        "GET",
        "?selector=cpu%7B%7D&end=9&count=1&gcount=0",
        &headers,
        b"",
    )?;
    status(&empty, 200);
    assert_eq!(body(&empty)?, "");
    let absent = exchange(
        &configured()?,
        None,
        "GET",
        "?selector=cpu%7B%7D&end=9&count=1",
        &headers,
        b"",
    )?;
    status(&absent, 500);
    Ok(())
}

#[test]
fn limits_refuse_instead_of_silently_truncating() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for extra in ["count=1001", "gcount=101", "gskip=1001", "skip=100001"] {
        status(
            &fetch(&format!("selector=cpu%7B%7D&start=1&end=9&{extra}"), &token)?,
            413,
        );
    }
    let memory = MemoryDatastore::new();
    memory.update(&[series("cpu", "north", 1001)])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=cpu%7B%7D&start=1&end=1001",
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )?;
    status(&response, 413);
    assert!(
        !body(&response)?.contains("cpu{"),
        "no partial data on overflow"
    );
    Ok(())
}

#[derive(Debug)]
struct FailingStore;
impl Datastore for FailingStore {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        Err(DatastoreError::Unnamed.into())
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
        Err(DatastoreError::Unnamed.into())
    }
    fn fetch_scoped(
        &self,
        _: &FetchRequest,
        _: &LabelScope,
    ) -> warpscript::Result<Vec<GeoTimeSerie>> {
        Err(DatastoreError::NotConnected {
            function: "private-backend-secret".into(),
        }
        .into())
    }
}

#[test]
fn backend_and_selector_causes_are_private() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let datastore: Arc<dyn Datastore> = Arc::new(FailingStore);
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=cpu%7B%7D&end=9&count=1",
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )?;
    status(&response, 500);
    assert!(!response.contains("private-backend-secret"));
    let malformed = fetch("selector=~%5B%7B%7D&end=9&count=1", &token)?;
    status(&malformed, 400);
    Ok(())
}

#[test]
fn startup_revocations_apply_before_pagination() -> TestResult {
    let token_codec = codec()?;
    let token = token_codec.encode_read(&reader())?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    for (index, contents) in [
        format!("{:016x}\n", token_codec.token_revocation_hash(&token)),
        "+issuer\n".into(),
    ]
    .into_iter()
    .enumerate()
    {
        let directory = std::env::current_dir()?.join("../../target").join(format!(
            "http-fetch-trl-{}-{unique}-{index}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory)?;
        std::fs::write(
            directory.join("host.full.1-0123456789abcdef0123456789abcdef.trl"),
            contents,
        )?;
        let host = configured_properties(
            serde_json::json!({"warp.trl.dir": directory, "warp.trl.startup.delay": "0"}),
        )?;
        let response = exchange(
            &host,
            None,
            "GET",
            "?gcount=0",
            &format!("X-Warp10-Token: {token}\r\n"),
            b"",
        )?;
        status(&response, 403);
        assert_eq!(
            body(&response)?,
            "Missing or invalid token.",
            "both token hashes and issuer revocations must use the shared principal"
        );
    }
    Ok(())
}

#[test]
fn scope_is_label_only_and_absence_considers_attributes() -> TestResult {
    let memory = MemoryDatastore::new();
    let mut attribute_only = series("aaa", "south", 1);
    attribute_only.metadata.labels.shift_remove("tenant");
    attribute_only
        .metadata
        .attributes
        .insert("tenant".into(), "north".into());
    let mut forbidden_attribute = series("bbb", "north", 1);
    forbidden_attribute
        .metadata
        .attributes
        .insert("secret".into(), "present".into());
    memory.update(&[
        attribute_only.clone(),
        forbidden_attribute.clone(),
        series("cpu", "north", 1),
    ])?;
    memory.update_metadata(
        &[attribute_only.metadata, forbidden_attribute.metadata],
        false,
    )?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let mut scoped = reader();
    scoped.labels = Some(
        [
            ("tenant".into(), "=north".into()),
            ("secret".into(), "=".into()),
        ]
        .into(),
    );
    let token = codec()?.encode_read(&scoped)?;
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=~.*%7B%7D&end=1&count=1&gcount=1&sortmeta",
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )?;
    status(&response, 200);
    assert_eq!(
        body(&response)?,
        "1// cpu{.app=app,tenant=north} 10\n",
        "neither attribute-only positive scope nor forbidden attribute absence may consume the page"
    );
    Ok(())
}

#[test]
fn selectors_share_series_budgets_count_empty_series_and_keep_overlap_semantics() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let response = fetch(
        "selector=cpu%7B%7D+ram%7B%7D&end=9&count=1&gskip=1&gcount=1&sortmeta",
        &token,
    )?;
    status(&response, 200);
    assert_eq!(body(&response)?, "9// ram{.app=app,tenant=north} 90\n");
    let overlap = fetch(
        "selector=cpu%7B%7D+cpu%7B%7D&end=9&count=1&sortmeta",
        &token,
    )?;
    status(&overlap, 200);
    assert_eq!(
        body(&overlap)?,
        "9// cpu{.app=app,tenant=north} 90\n",
        "consecutive identical metadata share the reference count budget"
    );
    let repeated = fetch(
        "selector=cpu%7B%7D+ram%7B%7D+cpu%7B%7D&end=9&count=1&sortmeta",
        &token,
    )?;
    status(&repeated, 200);
    assert_eq!(
        body(&repeated)?.lines().count(),
        3,
        "selectors are not globally deduplicated"
    );
    let memory = MemoryDatastore::new();
    memory.update(&[series("bbb", "north", 1)])?;
    memory.update_metadata(&[series("aaa", "north", 0).metadata], false)?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    for (gskip, expected) in [(0, ""), (1, "1// bbb{.app=app,tenant=north} 10\n")] {
        let paged = exchange(
            &configured()?,
            Some(&datastore),
            "GET",
            &format!("?selector=~.*%7B%7D&end=1&count=1&gcount=1&gskip={gskip}&sortmeta"),
            &format!("X-Warp10-Token: {token}\r\n"),
            b"",
        )?;
        status(&paged, 200);
        assert_eq!(
            body(&paged)?,
            expected,
            "series pagination must include empty metadata"
        );
    }
    Ok(())
}

#[test]
fn position_and_scalar_values_use_runtime_encodings_without_execution() -> TestResult {
    let memory = MemoryDatastore::new();
    let mut located = series("cpu", "north", 0);
    let point = warpscript::geoxp::to_geoxp_point(48.0, 2.0);
    located.set_value(1, point, 123, &Value::from("' DROP 123 ' é + %\n"), false);
    let mut boolean = series("boolean", "north", 0);
    boolean.set_value(1, NO_LOCATION, NO_ELEVATION, &Value::Boolean(true), false);
    let mut double = series("double", "north", 0);
    double.set_value(1, NO_LOCATION, NO_ELEVATION, &Value::Double(1.25), false);
    memory.update(&[located, boolean, double])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=~.*%7B%7D&end=1&count=1",
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )?;
    status(&response, 200);
    assert!(body(&response)?.contains("/123 cpu{"));
    assert!(
        body(&response)?.contains("'%27%20DROP%20123%20%27%20%C3%A9%20%2B%20%25%0A'"),
        "strings must use native percent encoding, never executable source"
    );
    assert!(body(&response)?.contains(" T\n"));
    assert!(body(&response)?.contains(" 1.25\n"));
    Ok(())
}

#[test]
fn series_total_points_and_expanded_output_have_hard_limits() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    let many = MemoryDatastore::new();
    let classes: Vec<_> = (0..101)
        .map(|index| series(&format!("s{index:03}"), "north", 1))
        .collect();
    many.update(&classes)?;
    let datastore: Arc<dyn Datastore> = Arc::new(many);
    let too_many = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=~.*%7B%7D&end=1&count=1",
        &headers,
        b"",
    )?;
    status(&too_many, 413);
    let explicit = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=~.*%7B%7D&end=1&count=1&gcount=100",
        &headers,
        b"",
    )?;
    status(&explicit, 200);
    assert_eq!(body(&explicit)?.lines().count(), 100);
    let large = MemoryDatastore::new();
    let records: Vec<_> = (0..11)
        .map(|index| series(&format!("p{index}"), "north", 1000))
        .collect();
    large.update(&records)?;
    let large_store: Arc<dyn Datastore> = Arc::new(large);
    status(
        &exchange(
            &configured()?,
            Some(&large_store),
            "GET",
            "?selector=~.*%7B%7D&end=1000&count=1000",
            &headers,
            b"",
        )?,
        413,
    );
    let huge = MemoryDatastore::new();
    let mut text = series("huge", "north", 0);
    text.set_value(
        1,
        NO_LOCATION,
        NO_ELEVATION,
        &Value::from("é".repeat(2 * 1024 * 1024)),
        false,
    );
    huge.update(&[text])?;
    let huge_store: Arc<dyn Datastore> = Arc::new(huge);
    status(
        &exchange(
            &configured()?,
            Some(&huge_store),
            "GET",
            "?selector=huge%7B%7D&end=1&count=1",
            &headers,
            b"",
        )?,
        413,
    );
    let selectors = std::iter::repeat_n("cpu{}", 17)
        .collect::<Vec<_>>()
        .join(" ");
    status(
        &fetch(
            &format!("selector={}&end=1&count=1", url_encode(&selectors)),
            &token,
        )?,
        413,
    );
    Ok(())
}

#[test]
fn malformed_forms_numbers_aliases_and_backend_headers_are_rejected() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    for query in [
        "?%=x",
        "?selector=%GG",
        "?selector=cpu%7B%7D&end=1&count=x",
        "?selector=cpu%7B%7D&end=1&timespan=-9223372036854775808",
        "?selector=cpu%7B%7D&end=1&timespan=-bad",
        "?selector=cpu%7B%7D&end=9&count=1&timestep=2",
        "?selector=cpu%7B%7D&start=1&end=9&timestep=P1M",
        "?selector=cpu%7B%7D&start=1&end=9&timestep=bad",
        "?selector=cpu%7B%7D&start=1&end=9&gskip=bad",
        "?selector=cpu%7B%7D&start=1&end=9&skip=bad",
        "?selector=cpu%7B%7D&start=1&end=9&step=bad",
        "?selector=cpu%7B%7D&stop=1&now=1&count=1",
        "?selector=broken&end=1&count=1&gcount=0",
        "?end=1&count=1",
        "?selector=&end=1&count=1",
    ] {
        status(
            &exchange(&configured()?, None, "GET", query, &headers, b"")?,
            400,
        );
    }
    let invalid_utf8 = exchange(
        &configured()?,
        None,
        "POST",
        "",
        &format!("{headers}Content-Type: application/x-www-form-urlencoded\r\n"),
        &[0xff],
    )?;
    status(&invalid_utf8, 400);
    for extra in [
        "X-Warp10-Fetch-Signature: 0:0\r\n",
        "X-Warp10-Find-Attr-Foo: x\r\n",
        "X-Warp10-Attr-Foo: x\r\n",
    ] {
        status(
            &exchange(
                &configured()?,
                Some(&store()?),
                "GET",
                "?selector=cpu%7B%7D&end=1&count=1",
                &format!("{headers}{extra}"),
                b"",
            )?,
            400,
        );
    }
    let spaced = fetch(
        "selector=cpu%7B%7D&start=1&end=9&timestep=PT0.000003S&sortmeta",
        &token,
    )?;
    status(&spaced, 200);
    assert_eq!(
        body(&spaced)?,
        "9// cpu{.app=app,tenant=north} 90\n=6// 60\n=3// 30\n"
    );
    Ok(())
}

#[test]
fn malformed_post_forms_and_decoded_selectors_fail_before_storage() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for encoded in ["%=x", "selector=%GG"] {
        let response = exchange(
            &configured()?,
            None,
            "POST",
            "?selector=cpu%7B%7D&end=9&count=1",
            &format!(
                "X-Warp10-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded\r\n"
            ),
            encoded.as_bytes(),
        )?;
        status(&response, 400);
        assert_eq!(body(&response)?, "invalid URL encoding in fetch parameters");
    }
    for selector in [
        "cpu{private-invalid-label}",
        "%GG{}",
        "cpu{%GG=value}",
        "cpu{label=%GG}",
    ] {
        let response = exchange(
            &configured()?,
            None,
            "GET",
            &format!("?selector={}&end=9&count=1&gcount=0", url_encode(selector)),
            &format!("X-Warp10-Token: {token}\r\n"),
            b"",
        )?;
        status(&response, 400);
        assert_eq!(body(&response)?, "invalid fetch selector");
    }
    Ok(())
}

#[test]
fn negative_zero_timespan_is_an_empty_range_not_a_count_alias() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for bounds in [
        "end=9&timespan=-0",
        "start=1&timespan=-0",
        "end=9&timespan=-0&count=1",
    ] {
        for format in ["text", "fulltext", "raw"] {
            let response = fetch(
                &format!("selector=cpu%7B%7D&{bounds}&dedup&format={format}"),
                &token,
            )?;
            status(&response, 200);
            assert_eq!(body(&response)?, "");
        }
    }
    Ok(())
}

#[test]
fn type_probe_points_count_toward_the_total_candidate_limit_atomically() -> TestResult {
    let memory = Arc::new(MemoryDatastore::new());
    let records: Vec<_> = (0..10)
        .map(|index| {
            let points = if index == 9 { 9990 } else { 10_000 };
            series(&format!("s{index:03}"), "north", points)
        })
        .collect();
    memory.update(&records)?;
    let datastore: Arc<dyn Datastore> = memory.clone();
    let token = codec()?.encode_read(&reader())?;
    for format in ["text", "fulltext", "raw"] {
        let response = fetch_from(
            &datastore,
            &format!(
                "selector=~.*%7B%7D&start=1&end=10000&step=10000&count=1&dedup&format={format}"
            ),
            &token,
        )?;
        status(&response, 200);
        let expected: Vec<_> = std::iter::repeat_n(10_000, 9).chain([9990]).collect();
        assert_eq!(response_ticks(&response, format)?, expected);
    }
    // 99990 data points + 10 successful type-probe points exactly fill the work budget.
    // One extra data point reaches 100000 before the last probe, which must then fail.
    let mut extra = series("s009", "north", 0);
    extra.set_value(9991, NO_LOCATION, NO_ELEVATION, &Value::Long(99_910), false);
    memory.update(&[extra])?;
    for format in ["text", "fulltext", "raw"] {
        let response = fetch_from(
            &datastore,
            &format!(
                "selector=~.*%7B%7D&start=1&end=10000&step=10000&count=1&dedup&format={format}"
            ),
            &token,
        )?;
        status(&response, 413);
        assert_eq!(
            body(&response)?,
            "fetch resource limit exceeded: total candidates > 100000"
        );
        assert!(!body(&response)?.contains("s000{"), "no partial response");
    }
    Ok(())
}

#[derive(Debug)]
struct UnscopedStore;
impl Datastore for UnscopedStore {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        Ok(Vec::new())
    }
    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        Ok(Vec::new())
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        Ok(())
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Ok(())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        Ok(Vec::new())
    }
}

#[test]
fn unscoped_backends_fail_closed() -> TestResult {
    let datastore: Arc<dyn Datastore> = Arc::new(UnscopedStore);
    let token = codec()?.encode_read(&reader())?;
    let response = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=cpu%7B%7D&end=1&count=1",
        &format!("X-Warp10-Token: {token}\r\n"),
        b"",
    )?;
    status(&response, 500);
    Ok(())
}

#[derive(Debug)]
struct InvalidDataStore {
    number: f64,
}
impl Datastore for InvalidDataStore {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        Ok(Vec::new())
    }
    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        Ok(Vec::new())
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        Ok(())
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Ok(())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        Ok(Vec::new())
    }
    fn fetch_scoped(
        &self,
        request: &FetchRequest,
        _: &LabelScope,
    ) -> warpscript::Result<Vec<GeoTimeSerie>> {
        if request.series_skip > 0 {
            return Ok(Vec::new());
        }
        let mut result = series("cpu", "north", 0);
        result.set_value(
            1,
            NO_LOCATION,
            NO_ELEVATION,
            &Value::Double(self.number),
            false,
        );
        Ok(vec![result])
    }
}

#[test]
fn all_nonfinite_values_are_refused_before_any_encoding() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let datastore: Arc<dyn Datastore> = Arc::new(InvalidDataStore { number });
        for format in ["text", "fulltext", "raw"] {
            for dedup in ["", "&dedup"] {
                let response = fetch_from(
                    &datastore,
                    &format!("selector=cpu%7B%7D&end=1&count=1&format={format}{dedup}"),
                    &token,
                )?;
                status(&response, 500);
                assert!(
                    !body(&response)?.contains("cpu{"),
                    "no partial data may leave the edge"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn mixed_stored_types_are_explicitly_refused_not_coerced() -> TestResult {
    let memory = MemoryDatastore::new();
    let mut text = series("cpu", "north", 0);
    text.set_value(
        2,
        NO_LOCATION,
        NO_ELEVATION,
        &Value::from("not a number"),
        false,
    );
    memory.update(&[series("cpu", "north", 1), text])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    for format in ["text", "fulltext", "raw"] {
        for dedup in ["", "&dedup"] {
            let response = fetch_from(
                &datastore,
                &format!("selector=cpu%7B%7D&start=1&end=2&count=1&format={format}{dedup}"),
                &token,
            )?;
            status(&response, 400);
            assert!(
                body(&response)?.contains("mixed stored value types"),
                "mixed types must never be a lossy 200 response: {response}"
            );
        }
    }
    Ok(())
}

#[test]
fn thinning_has_candidate_limits_instead_of_unbounded_datastore_requests() -> TestResult {
    let memory = MemoryDatastore::new();
    memory.update(&[series("cpu", "north", 10_001)])?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    let headers = format!("X-Warp10-Token: {token}\r\n");
    let limited = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=cpu%7B%7D&start=1&end=10001&step=10000&count=2",
        &headers,
        b"",
    )?;
    status(&limited, 413);
    assert!(!body(&limited)?.contains("cpu{"));
    let complete = exchange(
        &configured()?,
        Some(&datastore),
        "GET",
        "?selector=cpu%7B%7D&start=1&end=10001&step=10000&count=1",
        &headers,
        b"",
    )?;
    status(&complete, 200);
    assert!(body(&complete)?.starts_with("10001// "));
    let many = MemoryDatastore::new();
    let records: Vec<_> = (0..11)
        .map(|index| series(&format!("s{index}"), "north", 10_000))
        .collect();
    many.update(&records)?;
    let many_store: Arc<dyn Datastore> = Arc::new(many);
    let aggregate = exchange(
        &configured()?,
        Some(&many_store),
        "GET",
        "?selector=~.*%7B%7D&start=1&end=10000&step=10000&count=1",
        &headers,
        b"",
    )?;
    status(&aggregate, 413);
    Ok(())
}

#[derive(Debug)]
struct InfluxQueries;

impl influxftl::influx::transport::Transport for InfluxQueries {
    fn query(
        &self,
        sql: &str,
    ) -> Result<Vec<influxftl::influx::transport::Row>, influxftl::influx::InfluxError> {
        use serde_json::json;
        let response = if sql.contains("information_schema.columns") {
            let mut schema = Vec::new();
            for column in [".app", ".owner", ".producer", "tenant", "host"] {
                schema.push(json!({"table_name": "cpu", "column_name": column, "data_type": "Dictionary(Int32, Utf8)"}));
            }
            for (column, data_type) in [
                ("time", "Timestamp(Nanosecond, None)"),
                ("value_type", "Utf8"),
                ("value_l", "Int64"),
            ] {
                schema.push(
                    json!({"table_name": "cpu", "column_name": column, "data_type": data_type}),
                );
            }
            serde_json::Value::Array(schema)
        } else if sql.starts_with("SELECT DISTINCT") {
            let mut found = Vec::new();
            for (host, tenant) in [("0", "south"), ("a", "north"), ("b", "north")] {
                found.push(json!({".app": "app", ".owner": "03030303-0303-0303-0303-030303030303", ".producer": "03030303-0303-0303-0303-030303030303", "tenant": tenant, "host": host}));
            }
            serde_json::Value::Array(found)
        } else {
            assert!(
                sql.contains("ORDER BY time DESC LIMIT "),
                "all datapoint queries, including thinning, must have SQL row bounds: {sql}"
            );
            assert!(
                !sql.contains("'south'"),
                "unauthorized series must never cause a datapoint request: {sql}"
            );
            if sql.ends_with("LIMIT 0") {
                json!([])
            } else {
                assert!(
                    sql.contains("\"host\" = 'b'"),
                    "gskip must consume the first authorized series before data reads: {sql}"
                );
                if sql.contains("\"value_type\" = 'l'") {
                    json!([{"ts":9000, "value_type":"l", "value_l":90}])
                } else if sql.contains("\"value_type\" = ") {
                    json!([])
                } else {
                    assert!(
                        sql.ends_with("LIMIT 10002"),
                        "bounded candidate query must include skip without SQL thinning: {sql}"
                    );
                    serde_json::Value::Array(
                        (1..=9)
                            .rev()
                            .map(
                                |tick| json!({"ts":tick*1000, "value_type":"l", "value_l":tick*10}),
                            )
                            .collect(),
                    )
                }
            }
        };
        Ok(serde_json::from_value(response)?)
    }
    fn write(&self, _: &str) -> Result<(), influxftl::influx::InfluxError> {
        Err(influxftl::influx::InfluxError::NotRows)
    }
    fn delete_table(&self, _: &str) -> Result<(), influxftl::influx::InfluxError> {
        Err(influxftl::influx::InfluxError::NotRows)
    }
}

#[test]
fn public_fetch_drives_production_influx_scoped_and_bounded_sql_reads() -> TestResult {
    let datastore: Arc<dyn Datastore> = Arc::new(influxftl::influx::InfluxDatastore::new(
        Box::new(InfluxQueries),
    ));
    let token = codec()?.encode_read(&reader())?;
    for dedup in ["", "&dedup=false"] {
        let response = fetch_from(
            &datastore,
            &format!(
                "selector=cpu%7Btenant=south%7D&start=1&end=9&gskip=1&gcount=1&skip=1&step=2&timestep=2&count=2&sortmeta{dedup}"
            ),
            &token,
        )?;
        status(&response, 200);
        assert_eq!(
            body(&response)?,
            "8// cpu{.app=app,host=b,tenant=north} 80\n=4// 40\n",
            "the real Influx adapter must apply authorization before pagination, then skip, timestep anchoring, step, count and dedup"
        );
    }
    Ok(())
}

#[test]
fn accumulated_text_and_raw_byte_limits_never_send_partial_data() -> TestResult {
    let memory = MemoryDatastore::new();
    let mut records = Vec::new();
    for index in 0..100 {
        let mut text = series(&format!("s{index:03}"), "north", 0);
        text.set_value(
            1,
            NO_LOCATION,
            NO_ELEVATION,
            &Value::from("a".repeat(100_000)),
            false,
        );
        records.push(text);
    }
    memory.update(&records)?;
    let datastore: Arc<dyn Datastore> = Arc::new(memory);
    let token = codec()?.encode_read(&reader())?;
    for format in ["text", "fulltext", "raw"] {
        for dedup in ["", "&dedup"] {
            let response = fetch_from(
                &datastore,
                &format!("selector=~.*%7B%7D&end=1&count=1&gcount=100&format={format}{dedup}"),
                &token,
            )?;
            status(&response, 413);
            assert!(
                body(&response)?.contains("response > 8 MiB"),
                "aggregate bytes need their own bound: {response}"
            );
            assert!(
                !body(&response)?.contains("s000{"),
                "no partial series may be written"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Malformation {
    ExtraSeries,
    TooManyPoints,
    NoProbePage,
    ExtraProbeSeries,
    TooManyProbePoints,
    ChangedMetadata,
    WrongType,
    EmptyProbes,
    ProbeFailure,
}

#[derive(Debug)]
struct MalformedStore {
    mode: Malformation,
    memory: MemoryDatastore,
}

impl Datastore for MalformedStore {
    fn find(&self, selectors: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        self.memory.find(selectors)
    }
    fn fetch(&self, request: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        self.memory.fetch(request)
    }
    fn update(&self, input: &[GeoTimeSerie]) -> warpscript::Result<()> {
        self.memory.update(input)
    }
    fn update_metadata(&self, input: &[Metadata], delta: bool) -> warpscript::Result<()> {
        self.memory.update_metadata(input, delta)
    }
    fn delete(&self, request: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        self.memory.delete(request)
    }
    fn fetch_scoped(
        &self,
        request: &FetchRequest,
        scope: &LabelScope,
    ) -> warpscript::Result<Vec<GeoTimeSerie>> {
        let mut found = self.memory.fetch_scoped(request, scope)?;
        if request.value_type.is_some() {
            match self.mode {
                Malformation::NoProbePage => return Ok(Vec::new()),
                Malformation::ExtraProbeSeries => found.extend(found.clone()),
                Malformation::TooManyProbePoints => {
                    for result in &mut found {
                        result.set_value(2, NO_LOCATION, NO_ELEVATION, &Value::Long(2), false);
                    }
                }
                Malformation::ChangedMetadata => {
                    for result in &mut found {
                        result.metadata.name = Some("private-concurrent-name".into());
                    }
                }
                Malformation::WrongType => {
                    for result in &mut found {
                        result.values = warpscript::gts::Values::Double(vec![1.0]);
                    }
                }
                Malformation::EmptyProbes => {
                    for result in &mut found {
                        result.ticks.clear();
                        result.values = warpscript::gts::Values::Undefined;
                    }
                }
                Malformation::ProbeFailure => {
                    return Err(DatastoreError::Backend {
                        operation: "FETCH",
                        message: "private-probe-cause".into(),
                    }
                    .into());
                }
                Malformation::ExtraSeries | Malformation::TooManyPoints => (),
            }
        } else {
            match self.mode {
                Malformation::ExtraSeries => found.extend(found.clone()),
                Malformation::TooManyPoints => {
                    for result in &mut found {
                        result.set_value(2, NO_LOCATION, NO_ELEVATION, &Value::Long(2), false);
                    }
                }
                _ => (),
            }
        }
        Ok(found)
    }
}

#[test]
fn malformed_backend_pages_and_probe_causes_fail_atomically_and_privately() -> TestResult {
    let token = codec()?.encode_read(&reader())?;
    for mode in [
        Malformation::ExtraSeries,
        Malformation::TooManyPoints,
        Malformation::NoProbePage,
        Malformation::ExtraProbeSeries,
        Malformation::TooManyProbePoints,
        Malformation::ChangedMetadata,
        Malformation::WrongType,
        Malformation::EmptyProbes,
        Malformation::ProbeFailure,
    ] {
        let memory = MemoryDatastore::new();
        memory.update(&[series("cpu", "north", 1)])?;
        let datastore: Arc<dyn Datastore> = Arc::new(MalformedStore { mode, memory });
        let response = exchange(
            &configured()?,
            Some(&datastore),
            "GET",
            "?selector=cpu%7B%7D&end=1&count=1",
            &format!("X-Warp10-Token: {token}\r\n"),
            b"",
        )?;
        status(&response, 500);
        assert!(
            !response.contains("private-"),
            "probe/backend details must stay private: {response}"
        );
        assert!(
            !body(&response)?.contains("cpu{"),
            "invalid pages cannot yield a partial success"
        );
    }
    Ok(())
}
