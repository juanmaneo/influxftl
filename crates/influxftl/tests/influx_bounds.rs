// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public datastore queries at and beyond the signed nanosecond storage domain.

// Invalid SQL in this simulator is a failed assertion about production query construction.
#![allow(clippy::expect_used)]

use influxftl::influx::transport::{Row, Transport};
use influxftl::influx::{InfluxDatastore, InfluxError};
use warpscript::Value;
use warpscript::datastore::{Datastore, FetchRequest, Selector};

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
