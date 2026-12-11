// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public datastore queries at and beyond the signed nanosecond storage domain.

// Invalid SQL in this simulator is a failed assertion about production query construction.
#![allow(clippy::expect_used)]

use influxftl::influx::transport::{Row, Transport};
use influxftl::influx::{InfluxDatastore, InfluxError};
use warpscript::Value;
use warpscript::datastore::{Datastore, FetchRequest, Selector};
use warpscript::datastore_auth::{
    AuthorizationError, DatastoreTokenResolver, ReadOperation, ReadPrincipal,
};
use warpscript::error::datastore::DatastoreError;
use warpscript::error::text::TextError;
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};

const FIRST_TICK: i64 = -9_223_372_036_854_776;
const LAST_TICK: i64 = 9_223_372_036_854_775;

#[derive(Debug)]
struct NanosecondStore;

fn bound(sql: &str, prefix: &str) -> Option<i128> {
    let (_, suffix) = sql.split_once(prefix)?;
    let (number, _) = suffix
        .split_once(',')
        .expect("timestamp SQL must contain its cast type");
    Some(
        number
            .parse()
            .expect("timestamp SQL must use integer literals"),
    )
}

impl Transport for NanosecondStore {
    fn query(&self, sql: &str) -> Result<Vec<Row>, InfluxError> {
        let answer = if sql.contains("information_schema") {
            serde_json::json!([
                {"table_name":"edge", "column_name":"time", "data_type":"Timestamp(Nanosecond, None)"},
                {"table_name":"edge", "column_name":"host", "data_type":"Dictionary(Int32, Utf8)"},
                {"table_name":"edge", "column_name":"value_type", "data_type":"Utf8"},
                {"table_name":"edge", "column_name":"value_l", "data_type":"Int64"}
            ])
        } else if sql.contains("SELECT DISTINCT") {
            serde_json::json!([{"host":"fixture"}])
        } else {
            let mut points = vec![
                (i64::MIN + 2, 1),
                (-9_223_372_036_854_775_000, 2),
                (0, 3),
                (i64::MAX - 1, 4),
            ];
            let at_least = bound(sql, "time >= arrow_cast(");
            let at_most = bound(sql, "time <= arrow_cast(");
            let after = bound(sql, "time > arrow_cast(");
            let before = bound(sql, "time < arrow_cast(");
            points.retain(|(time, _)| {
                let nanos = i128::from(*time);
                at_least.is_none_or(|start| nanos >= start)
                    && at_most.is_none_or(|end| nanos <= end)
                    && after.is_none_or(|end| nanos > end)
                    && before.is_none_or(|start| nanos < start)
            });
            points.sort_by_key(|(time, _)| *time);
            if sql.contains("ORDER BY time DESC") {
                points.reverse();
            }
            let limit = sql.rsplit_once(" LIMIT ").map_or(usize::MAX, |(_, value)| {
                value
                    .parse()
                    .expect("SQL LIMIT must be a nonnegative integer")
            });
            serde_json::Value::Array(points.into_iter().take(limit).map(|(time, value)| {
                serde_json::json!({"ts":time, "value_type":"l", "value_l":value})
            }).collect())
        };
        Ok(answer
            .as_array()
            .expect("simulated results must be arrays")
            .iter()
            .map(|row| {
                row.as_object()
                    .expect("simulated rows must be objects")
                    .clone()
            })
            .collect())
    }

    fn write(&self, _line_protocol: &str) -> Result<(), InfluxError> {
        Err(InfluxError::Status {
            status: 500,
            message: "unexpected write to read-only fixture".into(),
        })
    }

    fn delete_table(&self, _table: &str) -> Result<(), InfluxError> {
        Err(InfluxError::Status {
            status: 500,
            message: "unexpected delete from read-only fixture".into(),
        })
    }
}

fn request(start: i64, end: i64, pre: i64, post: i64) -> FetchRequest {
    FetchRequest {
        selectors: vec![Selector {
            class: "edge".into(),
            labels: indexmap::IndexMap::new(),
        }],
        start,
        end,
        count: None,
        value_type: None,
        boundary_pre: pre,
        boundary_post: post,
        keep_empty: false,
        skip: 0,
        step: 1,
        timestep: None,
        series_skip: 0,
        series_count: i64::MAX,
    }
}

fn values(request: &FetchRequest) -> warpscript::Result<Vec<Value>> {
    let store = InfluxDatastore::new(Box::new(NanosecondStore));
    Ok(store
        .fetch(request)?
        .iter()
        .flat_map(|series| {
            (0..series.size())
                .map(|index| series.value_at(index))
                .collect::<Vec<_>>()
        })
        .collect())
}

#[test]
fn ranges_outside_the_storage_domain_are_empty() -> Result<(), Box<dyn std::error::Error>> {
    for (start, end) in [
        (i64::MIN, FIRST_TICK - 1),
        (FIRST_TICK - 1, FIRST_TICK - 1),
        (LAST_TICK + 1, i64::MAX),
        (10, 9),
    ] {
        assert!(
            values(&request(start, end, 0, 0))?.is_empty(),
            "an unrepresentable or reversed tick range must not return a saturated-edge point: {start}..{end}"
        );
    }
    Ok(())
}

#[test]
fn partial_edge_ticks_do_not_widen_the_requested_bucket() -> Result<(), Box<dyn std::error::Error>>
{
    for (start, end, expected) in [
        (FIRST_TICK, FIRST_TICK, vec![Value::Long(1)]),
        (FIRST_TICK + 1, FIRST_TICK + 1, vec![Value::Long(2)]),
        (LAST_TICK, LAST_TICK, vec![Value::Long(4)]),
        (
            i64::MIN,
            i64::MAX,
            vec![
                Value::Long(4),
                Value::Long(3),
                Value::Long(2),
                Value::Long(1),
            ],
        ),
    ] {
        assert_eq!(
            values(&request(start, end, 0, 0))?,
            expected,
            "bucket arithmetic must happen before intersection with the nanosecond domain: {start}..{end}"
        );
    }
    Ok(())
}

#[test]
fn boundaries_use_mathematical_edges_even_outside_storage() -> Result<(), Box<dyn std::error::Error>>
{
    for (start, end, pre, post, expected) in [
        (i64::MIN, FIRST_TICK - 1, 1, 0, vec![]),
        (i64::MIN, FIRST_TICK - 1, 0, 1, vec![Value::Long(1)]),
        (LAST_TICK + 1, i64::MAX, 0, 1, vec![]),
        (LAST_TICK + 1, i64::MAX, 1, 0, vec![Value::Long(4)]),
        (
            FIRST_TICK,
            FIRST_TICK,
            0,
            1,
            vec![Value::Long(2), Value::Long(1)],
        ),
        (
            LAST_TICK,
            LAST_TICK,
            1,
            0,
            vec![Value::Long(4), Value::Long(3)],
        ),
    ] {
        assert_eq!(
            values(&request(start, end, pre, post))?,
            expected,
            "boundary reads must not be shifted by saturation: {start}..{end} pre={pre} post={post}"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadFault {
    Schema,
    Directory,
    Points,
    Scope,
}

#[derive(Debug)]
struct FaultyStore(ReadFault);

impl Transport for FaultyStore {
    fn query(&self, sql: &str) -> Result<Vec<Row>, InfluxError> {
        let fails = match self.0 {
            ReadFault::Schema => sql.contains("information_schema.columns"),
            ReadFault::Directory => sql.starts_with("SELECT DISTINCT"),
            ReadFault::Points => sql.contains("FROM \"edge\" WHERE"),
            ReadFault::Scope => false,
        };
        if fails {
            return Err(InfluxError::Status {
                status: 503,
                message: "scoped read fixture unavailable".into(),
            });
        }
        if self.0 == ReadFault::Scope && sql.starts_with("SELECT DISTINCT") {
            return Ok(vec![
                serde_json::json!({"host": "a".repeat(46)})
                    .as_object()
                    .expect("directory fixture must be an object")
                    .clone(),
            ]);
        }
        NanosecondStore.query(sql)
    }

    fn write(&self, line_protocol: &str) -> Result<(), InfluxError> {
        NanosecondStore.write(line_protocol)
    }

    fn delete_table(&self, table: &str) -> Result<(), InfluxError> {
        NanosecondStore.delete_table(table)
    }
}

struct Decoder(QuasarCodec);

impl DatastoreTokenResolver for Decoder {
    fn read_token(&self, token: &str) -> warpscript::Result<ReadToken> {
        self.0
            .decode_read(token)
            .map_err(|source| AuthorizationError::InvalidToken(source.into()).into())
    }

    fn write_token(&self, token: &str) -> warpscript::Result<WriteToken> {
        self.0
            .decode_write(token)
            .map_err(|source| AuthorizationError::InvalidToken(source.into()).into())
    }
}

fn read_access(operation: ReadOperation, host: &str) -> ReadPrincipal {
    // Public deterministic codec fixtures, not deployment secrets.
    let decoder =
        Decoder(QuasarCodec::new(&[0; 16], &[1; 16]).expect("fixture keys must be valid"));
    let token = decoder
        .0
        .encode_read(&ReadToken {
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
            labels: Some([("host".into(), host.into())].into()),
            dataviz: None,
        })
        .expect("read fixture must encode");
    ReadPrincipal::authorize(&decoder, &token, operation)
        .expect("the real codec must authorize the scoped read fixture")
}

#[test]
fn scoped_find_preserves_schema_and_directory_transport_failures() {
    let access = read_access(ReadOperation::Find, "=fixture");
    for fault in [ReadFault::Schema, ReadFault::Directory] {
        let datastore = InfluxDatastore::new(Box::new(FaultyStore(fault)));
        let error = access
            .find(&datastore, &mut request(0, 0, 0, 0).selectors)
            .expect_err("an authorized FIND must not hide backend discovery failures");
        assert!(
            matches!(
                &error,
                warpscript::Error::Datastore(DatastoreError::Backend { operation: "find", message })
                    if message == "InfluxDB 3 answered HTTP 503: scoped read fixture unavailable"
            ),
            "scoped FIND must retain the typed backend boundary and cause for {fault:?}: {error:?}"
        );
    }
}

#[test]
fn scoped_fetch_preserves_schema_directory_and_datapoint_transport_failures() {
    let access = read_access(ReadOperation::Fetch, "=fixture");
    for fault in [ReadFault::Schema, ReadFault::Directory, ReadFault::Points] {
        let datastore = InfluxDatastore::new(Box::new(FaultyStore(fault)));
        let error = access
            .fetch(&datastore, &mut request(0, 0, 0, 0))
            .expect_err("an authorized FETCH must not turn backend failures into empty results");
        assert!(
            matches!(
                &error,
                warpscript::Error::Datastore(DatastoreError::Backend { operation: "fetch", message })
                    if message == "InfluxDB 3 answered HTTP 503: scoped read fixture unavailable"
            ),
            "scoped FETCH must retain the typed backend boundary and cause for {fault:?}: {error:?}"
        );
    }
}

#[test]
fn scoped_reads_fail_closed_with_typed_token_selector_evaluation_errors() {
    let datastore = InfluxDatastore::new(Box::new(FaultyStore(ReadFault::Scope)));
    for operation in [ReadOperation::Find, ReadOperation::Fetch] {
        let access = read_access(operation, r"~(a|a)*\1b");
        let error = if operation == ReadOperation::Find {
            access
                .find(&datastore, &mut request(0, 0, 0, 0).selectors)
                .expect_err("a token selector evaluation failure must abort scoped FIND")
        } else {
            access
                .fetch(&datastore, &mut request(0, 0, 0, 0))
                .expect_err("a token selector evaluation failure must abort scoped FETCH")
        };
        assert!(
            matches!(
                &error,
                warpscript::Error::DatastoreAuthorization(AuthorizationError::InvalidSelector(source))
                    if matches!(
                        source.as_ref(),
                        warpscript::Error::Text(TextError::Regex(cause))
                            if cause.to_string().contains("backtracking")
                    )
            ),
            "scope evaluation must retain its typed authorization and regex causes for {operation:?}: {error:?}"
        );
    }
}
