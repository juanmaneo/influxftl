// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public MetaSet serialization and FETCH behavior.

use std::sync::Arc;

use indexmap::IndexMap;
use warpscript::datastore::{Datastore, MemoryDatastore};
use warpscript::gts::{GeoTimeSerie, Metadata, NO_ELEVATION, NO_LOCATION};
use warpscript::thrift::{MetaSet, deserialize_metaset, serialize_metaset};
use warpscript::{Stack, Value};

const METASETS_KEY: &str = "hex:000102030405060708090a0b0c0d0e0f";

type FetchedSeries = (Metadata, Vec<i64>);

fn metadata(class: &str, labels: &[(&str, &str)]) -> Metadata {
    let mut label_map = IndexMap::new();
    for (name, value) in labels {
        label_map.insert((*name).to_owned(), (*value).to_owned());
    }
    Metadata {
        name: Some(class.to_owned()),
        labels: label_map,
        ..Metadata::default()
    }
}

fn series(class: &str, labels: &[(&str, &str)], ticks: &[i64]) -> GeoTimeSerie {
    let mut gts = GeoTimeSerie::new();
    gts.metadata = metadata(class, labels);
    for tick in ticks {
        gts.set_value(*tick, NO_LOCATION, NO_ELEVATION, &Value::Long(*tick), false);
    }
    gts
}

fn stack_with_series() -> Result<Stack, Box<dyn std::error::Error>> {
    let datastore = Arc::new(MemoryDatastore::new());
    datastore.update(&[
        series("cpu", &[("a", "decoy"), ("host", "a")], &[1, 2, 3, 4, 5]),
        series("cpu", &[("host", "a")], &[1, 2, 3, 4, 5]),
        series("cpu", &[("host", "b")], &[1, 2, 3, 4, 5]),
        series("~cpu", &[("host", "a")], &[1, 2, 3, 4, 5]),
    ])?;
    let mut stack = Stack::new();
    stack.set_datastore(Some(datastore));
    stack.set_config(IndexMap::from([(
        "warp.aes.metasets".to_owned(),
        METASETS_KEY.to_owned(),
    )]));
    Ok(stack)
}

fn metaset(metadata: Metadata) -> Value {
    Value::bytes(serialize_metaset(&MetaSet {
        expiry: i64::MAX,
        token: "not verified".to_owned(),
        metadatas: vec![metadata],
        maxduration: None,
        notbefore: None,
        notafter: None,
    }))
}

fn fetch_map(metaset_value: Value, params: &[(&str, Value)]) -> Value {
    let mut entries = IndexMap::from([
        (Value::string("token"), Value::string("ignored")),
        (Value::string("metaset"), metaset_value),
    ]);
    for (name, value) in params {
        entries.insert(Value::string(*name), value.clone());
    }
    Value::map(entries)
}

fn fetch(
    stack: &mut Stack,
    metaset_value: Value,
    params: &[(&str, Value)],
) -> warpscript::Result<()> {
    stack.push(fetch_map(metaset_value, params));
    stack.exec_checked("FETCH")
}

fn fetched_series(stack: &mut Stack) -> Result<Vec<FetchedSeries>, Box<dyn std::error::Error>> {
    let output = stack.pop()?;
    let Value::List(values) = output else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "FETCH result should be a list",
        )
        .into());
    };
    let mut result = Vec::new();
    for value in values.borrow().iter() {
        let Value::Gts(gts_handle) = value else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "FETCH list should contain series",
            )
            .into());
        };
        let gts_ref = gts_handle.borrow();
        result.push((gts_ref.metadata.clone(), gts_ref.ticks.clone()));
    }
    Ok(result)
}

#[test]
fn metaset_compact_thrift_round_trips_and_rejects_truncated_data()
-> Result<(), Box<dyn std::error::Error>> {
    let mut input_metadata = metadata("cpu", &[("host", "a")]);
    input_metadata
        .attributes
        .insert("rack".to_owned(), "r1".to_owned());
    input_metadata.class_id = 7;
    input_metadata.labels_id = 11;
    input_metadata.last_activity = 13;
    input_metadata.class_id_set = true;
    input_metadata.labels_id_set = true;
    input_metadata.last_activity_set = true;
    input_metadata.source = Some("source".to_owned());
    let expected = MetaSet {
        expiry: 1_800_000_000_000,
        token: "opaque-token".to_owned(),
        metadatas: vec![input_metadata],
        maxduration: Some(-20),
        notbefore: Some(30),
        notafter: Some(40),
    };

    let encoded = serialize_metaset(&expected);
    assert_eq!(deserialize_metaset(&encoded)?, expected);
    assert!(
        deserialize_metaset(&[0x16]).is_err(),
        "truncated field should be rejected"
    );
    Ok(())
}

#[test]
fn fetch_reads_opb64_metasets_written_by_metaset() -> Result<(), Box<dyn std::error::Error>> {
    let mut stack = stack_with_series()?;
    stack.exec_checked("[ 'token' 'cpu' { 'host' 'a' } NaN NaN NaN 86400000000 ] METASET")?;
    let output = stack.pop()?;
    let Value::String(encoded) = output else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "METASET should return an OPB64 string",
        )
        .into());
    };

    fetch(
        &mut stack,
        Value::String(encoded),
        &[("end", Value::Long(5)), ("count", Value::Long(10))],
    )?;
    let result = fetched_series(&mut stack)?;
    assert_eq!(
        result.len(),
        2,
        "MetaSet should return its selected identities"
    );
    assert!(result.iter().any(
        |(metadata_value, _)| metadata_value.labels == metadata("cpu", &[("host", "a")]).labels
    ));
    assert!(
        result
            .iter()
            .any(|(metadata_value, _)| metadata_value.labels
                == metadata("cpu", &[("a", "decoy"), ("host", "a")]).labels)
    );
    Ok(())
}

#[test]
fn fetch_filters_exact_metadata_before_applying_gskip_and_gcount()
-> Result<(), Box<dyn std::error::Error>> {
    let mut stack = stack_with_series()?;
    fetch(
        &mut stack,
        metaset(metadata("cpu", &[("host", "a")])),
        &[
            ("start", Value::Long(1)),
            ("end", Value::Long(5)),
            ("gcount", Value::Long(1)),
        ],
    )?;
    let result = fetched_series(&mut stack)?;
    assert_eq!(
        result.len(),
        1,
        "gcount should apply after exact identity filtering"
    );
    assert_eq!(result[0].0.labels, metadata("cpu", &[("host", "a")]).labels);
    assert_eq!(result[0].1, vec![5, 4, 3, 2, 1]);

    let mut regex_class_stack = stack_with_series()?;
    fetch(
        &mut regex_class_stack,
        metaset(metadata("~cpu", &[("host", "a")])),
        &[("start", Value::Long(1)), ("end", Value::Long(5))],
    )?;
    let regex_class_result = fetched_series(&mut regex_class_stack)?;
    assert_eq!(
        regex_class_result.len(),
        1,
        "regex-prefixed class names should remain literal identities"
    );
    assert_eq!(regex_class_result[0].0.name.as_deref(), Some("~cpu"));
    Ok(())
}

#[test]
fn fetch_applies_metaset_time_bounds_and_duration_or_count_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let mut stack = stack_with_series()?;
    let mut bounded = MetaSet {
        expiry: i64::MAX,
        token: String::new(),
        metadatas: vec![metadata("cpu", &[("host", "a")])],
        maxduration: None,
        notbefore: Some(3),
        notafter: Some(4),
    };
    fetch(
        &mut stack,
        Value::bytes(serialize_metaset(&bounded)),
        &[("start", Value::Long(1)), ("end", Value::Long(5))],
    )?;
    let bounded_result = fetched_series(&mut stack)?;
    assert_eq!(
        bounded_result[0].1,
        vec![4, 3],
        "bounds should intersect the requested range"
    );

    bounded.notbefore = None;
    bounded.notafter = None;
    bounded.maxduration = Some(2);
    fetch(
        &mut stack,
        Value::bytes(serialize_metaset(&bounded)),
        &[("start", Value::Long(1)), ("end", Value::Long(5))],
    )?;
    let duration_result = fetched_series(&mut stack)?;
    assert_eq!(
        duration_result[0].1,
        vec![5, 4],
        "positive maxduration should cap the time span"
    );

    bounded.maxduration = Some(-2);
    fetch(
        &mut stack,
        Value::bytes(serialize_metaset(&bounded)),
        &[("end", Value::Long(5)), ("count", Value::Long(4))],
    )?;
    let count_result = fetched_series(&mut stack)?;
    assert_eq!(
        count_result[0].1,
        vec![5, 4],
        "negative maxduration should cap the point count"
    );
    Ok(())
}

#[test]
fn fetch_refuses_expired_malformed_and_boundary_limited_metasets()
-> Result<(), Box<dyn std::error::Error>> {
    let mut stack = stack_with_series()?;
    let mut expired = MetaSet {
        expiry: 0,
        token: String::new(),
        metadatas: vec![metadata("cpu", &[("host", "a")])],
        ..MetaSet::default()
    };
    let expired_error = fetch(
        &mut stack,
        Value::bytes(serialize_metaset(&expired)),
        &[("end", Value::Long(5)), ("count", Value::Long(1))],
    )
    .expect_err("expired MetaSet should fail");
    assert!(expired_error.to_string().contains("MetaSet has expired"));

    expired.expiry = i64::MAX;
    let malformed_error = fetch(
        &mut stack,
        Value::bytes([0x16]),
        &[("end", Value::Long(5)), ("count", Value::Long(1))],
    )
    .expect_err("malformed MetaSet should fail");
    assert!(
        malformed_error
            .to_string()
            .contains("error while reading MetaSet data")
    );

    for boundary in ["boundary.pre", "boundary.post"] {
        let boundary_error = fetch(
            &mut stack,
            Value::bytes(serialize_metaset(&expired)),
            &[
                ("end", Value::Long(5)),
                ("count", Value::Long(1)),
                (boundary, Value::Long(1)),
            ],
        )
        .expect_err("explicit MetaSet boundary should fail");
        assert!(boundary_error.to_string().contains("cannot be used with"));
    }
    Ok(())
}
