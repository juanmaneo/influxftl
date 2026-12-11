// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Bounded metadata reads through the public InfluxDB datastore and transport APIs.

// Simulator invariants and successful public calls are test assertions.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use influxftl::influx::lineprotocol::meta_line;
use influxftl::influx::transport::{Row, Transport};
use influxftl::influx::{InfluxDatastore, InfluxError};
use serde_json::{Value as Json, json};
use warpscript::datastore::Datastore;
use warpscript::error::datastore::DatastoreError;
use warpscript::gts::Metadata;

type MetadataKey = (String, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Schema,
    Latest,
    Write,
}

#[derive(Debug, Default)]
struct State {
    has_metadata: bool,
    history: BTreeMap<MetadataKey, Vec<(i64, Row)>>,
    queries: Vec<String>,
    returned: Vec<usize>,
    writes: Vec<String>,
    failure: Option<Failure>,
}

#[derive(Clone, Debug, Default)]
struct Simulator(Arc<Mutex<State>>);

impl Simulator {
    fn new(has_metadata: bool) -> Self {
        Self(Arc::new(Mutex::new(State {
            has_metadata,
            ..State::default()
        })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().expect("simulator lock must not be poisoned")
    }

    fn seed(&self, metadata: &Metadata, history: Vec<(i64, Row)>) {
        self.state().history.insert(key(metadata), history);
    }

    fn store(&self) -> InfluxDatastore {
        InfluxDatastore::with_clock(Box::new(self.clone()), || 1)
    }
}

fn unavailable() -> InfluxError {
    InfluxError::Io {
        context: "metadata simulator",
        source: io::Error::new(io::ErrorKind::TimedOut, "fixture timeout"),
    }
}

fn sql_text(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn exact_read_suffix(class: &str, labels: &str) -> String {
    format!(
        " FROM \"_influxftl_series\" WHERE \"class\" = {} AND \"labels\" = {} ORDER BY time DESC LIMIT 1",
        sql_text(class),
        sql_text(labels)
    )
}

impl Transport for Simulator {
    fn query(&self, sql: &str) -> Result<Vec<Row>, InfluxError> {
        let mut state = self.state();
        state.queries.push(sql.to_owned());
        if sql.contains("information_schema.columns") {
            if state.failure == Some(Failure::Schema) {
                return Err(unavailable());
            }
            return Ok(if state.has_metadata {
                vec![
                    json!({"table_name":"_influxftl_series", "column_name":"attributes", "data_type":"Utf8"})
                        .as_object()
                        .expect("schema fixture must be an object")
                        .clone(),
                ]
            } else {
                Vec::new()
            });
        }
        assert!(
            sql.ends_with(" ORDER BY time DESC LIMIT 1"),
            "metadata writes must read only the latest row, not class-wide history: {sql}"
        );
        let requested = state
            .history
            .keys()
            .find(|(class, labels)| sql.ends_with(&exact_read_suffix(class, labels)))
            .expect("metadata SQL must filter both the exact class and the entire canonical labels JSON");
        if state.failure == Some(Failure::Latest) {
            return Err(unavailable());
        }
        let rows: Vec<Row> = state.history[requested]
            .iter()
            .max_by_key(|(time, _)| *time)
            .map(|(_, row)| row.clone())
            .into_iter()
            .collect();
        state.returned.push(rows.len());
        Ok(rows)
    }

    fn write(&self, line_protocol: &str) -> Result<(), InfluxError> {
        let mut state = self.state();
        if state.failure == Some(Failure::Write) {
            return Err(unavailable());
        }
        state.writes.push(line_protocol.to_owned());
        Ok(())
    }

    fn delete_table(&self, _table: &str) -> Result<(), InfluxError> {
        Err(InfluxError::Status {
            status: 500,
            message: "metadata writes must not delete tables".into(),
        })
    }
}

fn metadata(class: &str, tenant: &str, attributes: &[(&str, &str)]) -> Metadata {
    Metadata {
        name: Some(class.into()),
        labels: [
            ("tenant".into(), tenant.into()),
            (".producer".into(), "producer".into()),
            ("host".into(), "node'\\\"".into()),
            (".owner".into(), "owner".into()),
            (".app".into(), "app".into()),
        ]
        .into(),
        attributes: attributes
            .iter()
            .map(|(name, value)| ((*name).into(), (*value).into()))
            .collect(),
        ..Metadata::default()
    }
}

fn key(metadata: &Metadata) -> MetadataKey {
    let labels: BTreeMap<_, _> = metadata.labels.iter().collect();
    (
        metadata.name.clone().expect("fixture must have a class"),
        serde_json::to_string(&labels).expect("fixture labels must serialize"),
    )
}

fn snapshot(metadata: &Metadata, attributes: &Json, deleted: bool, time: i64) -> (i64, Row) {
    let (class, labels) = key(metadata);
    (
        time,
        json!({
            "class": class,
            "labels": labels,
            "attributes": attributes.to_string(),
            "deleted": deleted,
            "ts": time,
        })
        .as_object()
        .expect("metadata fixture must be an object")
        .clone(),
    )
}

fn line(metadata: &Metadata, attributes: &Json, time: i64) -> String {
    let (class, labels) = key(metadata);
    meta_line(&class, &labels, &attributes.to_string(), false, time)
        .expect("expected metadata must be encodable")
}

fn assert_backend(error: &warpscript::Error, reason: &str) {
    assert!(
        matches!(
            error,
            warpscript::Error::Datastore(DatastoreError::Backend { operation: "update metadata", message })
                if message.contains(reason)
        ),
        "metadata failures must retain their typed datastore boundary and cause: {error:?}"
    );
}

#[test]
fn replacements_read_only_the_latest_row_of_each_exact_stamped_identity() {
    let simulator = Simulator::new(true);
    let first = metadata("cpu's", "north", &[("unit", "C")]);
    let mut second = metadata("cpu's", "north", &[("unit", "F")]);
    second.labels.insert(".owner".into(), "other-owner".into());
    let other_class = metadata("ram", "north", &[("unit", "B")]);
    let foreign = metadata("cpu's", "south", &[]);
    let mut history: Vec<_> = (1..=10_000)
        .map(|time| snapshot(&first, &json!({"obsolete":"history"}), false, time))
        .collect();
    // Obsolete corrupt history must not be decoded by a write of the latest state.
    history[0].1.insert("attributes".into(), json!("not JSON"));
    simulator.seed(&first, history);
    simulator.seed(
        &second,
        vec![snapshot(&second, &json!({"old":"second"}), false, 20_000)],
    );
    simulator.seed(&other_class, Vec::new());
    simulator.seed(
        &foreign,
        vec![snapshot(
            &foreign,
            &json!({"private":"other tenant"}),
            false,
            i64::MAX,
        )],
    );

    simulator
        .store()
        .update_metadata(&[first.clone(), second.clone(), other_class.clone()], false)
        .expect("bounded exact-identity replacements must succeed");

    let state = simulator.state();
    assert_eq!(
        state.queries.len(),
        4,
        "one schema read and one read per key"
    );
    assert_eq!(
        state.returned,
        [1, 1, 0],
        "history and other tenants stay in storage"
    );
    assert_eq!(
        state.writes,
        [[
            line(&first, &json!({"unit":"C"}), 10_001),
            line(&second, &json!({"unit":"F"}), 20_001),
            line(&other_class, &json!({"unit":"B"}), 20_002),
        ]
        .join("\n")],
        "replacement drops old attributes but preserves the complete stamped identity and latest time"
    );
}

#[test]
fn repeated_delta_identities_share_one_read_and_preserve_batch_order() {
    let simulator = Simulator::new(true);
    let first = metadata("cpu", "north", &[("remove", ""), ("step", "one")]);
    let second = metadata("cpu", "south", &[("step", "middle")]);
    let mut repeated = metadata("cpu", "north", &[("keep", ""), ("step", "two")]);
    repeated.labels.reverse();
    let last = metadata("cpu", "south", &[("step", ""), ("last", "yes")]);
    simulator.seed(
        &first,
        vec![
            snapshot(&first, &json!({"keep":"k", "remove":"old"}), false, 2_000),
            snapshot(&first, &json!({"wrong":"older"}), false, 1_500),
        ],
    );
    simulator.seed(
        &second,
        vec![snapshot(&second, &json!({"other":"b"}), false, 5_000)],
    );

    simulator
        .store()
        .update_metadata(
            &[
                first.clone(),
                second.clone(),
                repeated.clone(),
                last.clone(),
            ],
            true,
        )
        .expect("interleaved deltas must share the latest state for each canonical key");

    let state = simulator.state();
    assert_eq!(
        state.queries.len(),
        3,
        "reordered labels must not trigger another read"
    );
    assert_eq!(state.returned, [1, 1]);
    assert_eq!(
        state.writes,
        [[
            line(&first, &json!({"keep":"k", "step":"one"}), 2_001),
            line(&second, &json!({"other":"b", "step":"middle"}), 5_001),
            line(&repeated, &json!({"step":"two"}), 5_002),
            line(&last, &json!({"last":"yes", "other":"b"}), 5_003),
        ]
        .join("\n")],
        "deltas compose in input order and timestamps advance across interleaved identities"
    );
}

#[test]
fn repeated_replacements_discard_the_previous_batch_attributes_without_rereading() {
    let simulator = Simulator::new(true);
    let first = metadata("cpu", "north", &[("first", "one")]);
    let second = metadata("cpu", "north", &[("second", "two"), ("absent", "")]);
    simulator.seed(
        &first,
        vec![snapshot(&first, &json!({"old":"discard"}), false, 2_000)],
    );

    simulator
        .store()
        .update_metadata(&[first.clone(), second.clone()], false)
        .expect("each replacement in a batch must replace, not merge");

    let state = simulator.state();
    assert_eq!(
        state.queries.len(),
        2,
        "replacement still deduplicates exact identities"
    );
    assert_eq!(state.returned, [1]);
    assert_eq!(
        state.writes,
        [[
            line(&first, &json!({"first":"one"}), 2_001),
            line(&second, &json!({"absent":"", "second":"two"}), 2_002),
        ]
        .join("\n")]
    );
}

#[test]
fn replacements_preserve_empty_values_and_an_empty_map_still_clears() {
    for has_metadata in [false, true] {
        let simulator = Simulator::new(has_metadata);
        let first = metadata("cpu", "north", &[("empty", "")]);
        let second = metadata("cpu", "north", &[("changed", ""), ("unit", "C")]);
        let cleared = metadata("cpu", "north", &[]);
        simulator.seed(
            &first,
            vec![snapshot(&first, &json!({"old":"discard"}), false, 2_000)],
        );

        simulator
            .store()
            .update_metadata(&[first.clone(), second.clone(), cleared.clone()], false)
            .expect("replacement must preserve empty strings for new and existing identities");

        let start = if has_metadata { 2_001 } else { 1_000 };
        let state = simulator.state();
        assert_eq!(state.queries.len(), 1 + usize::from(has_metadata));
        assert_eq!(
            state.writes,
            [[
                line(&first, &json!({"empty":""}), start),
                line(&second, &json!({"changed":"", "unit":"C"}), start + 1),
                line(&cleared, &json!({}), start + 2),
            ]
            .join("\n")],
            "each replacement must serialize its supplied map, including empty values and full clear"
        );
    }
}

#[test]
fn deltas_preserve_untouched_empty_values_and_remove_only_named_empty_entries() {
    let simulator = Simulator::new(true);
    let patch = metadata(
        "cpu",
        "north",
        &[
            ("remove", ""),
            ("remove-empty", ""),
            ("absent", ""),
            ("added", "new"),
        ],
    );
    let unchanged = metadata("cpu", "north", &[]);
    let last = metadata("cpu", "north", &[("keep-empty", "")]);
    simulator.seed(
        &patch,
        vec![snapshot(
            &patch,
            &json!({"keep-empty":"", "remove-empty":"", "remove":"old", "keep":"value"}),
            false,
            2_000,
        )],
    );

    simulator
        .store()
        .update_metadata(&[patch.clone(), unchanged.clone(), last.clone()], true)
        .expect("deltas must merge without discarding untouched empty strings");

    let state = simulator.state();
    assert_eq!(
        state.queries.len(),
        2,
        "one latest read for repeated identity"
    );
    assert_eq!(
        state.writes,
        [[
            line(
                &patch,
                &json!({"added":"new", "keep":"value", "keep-empty":""}),
                2_001
            ),
            line(
                &unchanged,
                &json!({"added":"new", "keep":"value", "keep-empty":""}),
                2_002
            ),
            line(&last, &json!({"added":"new", "keep":"value"}), 2_003),
        ]
        .join("\n")],
        "empty deltas preserve state, but explicitly named empty values remove their keys"
    );
}

#[test]
fn new_delta_identities_do_not_store_empty_values() {
    for has_metadata in [false, true] {
        let simulator = Simulator::new(has_metadata);
        let first = metadata("cpu", "north", &[("absent", ""), ("unit", "C")]);
        let cleared = metadata("cpu", "north", &[("unit", "")]);
        simulator.seed(&first, Vec::new());

        simulator
            .store()
            .update_metadata(&[first.clone(), cleared.clone()], true)
            .expect("a delta on a missing identity must remove, not store, empty values");

        assert_eq!(
            simulator.state().writes,
            [[
                line(&first, &json!({"unit":"C"}), 1_000),
                line(&cleared, &json!({}), 1_001),
            ]
            .join("\n")],
            "new identities share the same delta removal semantics as existing identities"
        );
    }
}

#[test]
fn a_latest_tombstone_resets_delta_attributes_but_preserves_its_time() {
    let simulator = Simulator::new(true);
    let changed = metadata("cpu", "north", &[("new", "value")]);
    simulator.seed(
        &changed,
        vec![
            snapshot(&changed, &json!({"old":"live"}), false, 7_000),
            snapshot(&changed, &json!({"ghost":"discard"}), true, 8_000),
        ],
    );

    simulator
        .store()
        .update_metadata(std::slice::from_ref(&changed), true)
        .expect("a delta after a tombstone must start fresh");

    assert_eq!(
        simulator.state().writes,
        [line(&changed, &json!({"new":"value"}), 8_001)]
    );
}

#[test]
fn missing_history_starts_at_the_clock_and_keeps_repeated_deltas() {
    for has_metadata in [false, true] {
        let simulator = Simulator::new(has_metadata);
        let first = metadata("cpu", "north", &[("first", "one")]);
        let second = metadata("cpu", "north", &[("second", "two")]);
        simulator.seed(&first, Vec::new());

        simulator
            .store()
            .update_metadata(&[first.clone(), second.clone()], true)
            .expect("new metadata identities must not require existing history");

        let state = simulator.state();
        assert_eq!(state.queries.len(), 1 + usize::from(has_metadata));
        assert!(state.returned.iter().all(|count| *count == 0));
        assert_eq!(
            state.writes,
            [[
                line(&first, &json!({"first":"one"}), 1_000),
                line(&second, &json!({"first":"one", "second":"two"}), 1_001),
            ]
            .join("\n")]
        );
    }
}

#[test]
fn malformed_latest_rows_fail_before_any_batch_write() {
    for delta in [false, true] {
        for (column, value, reason) in [
            ("class", None, "the column 'class'"),
            ("class", Some(json!(42)), "the column 'class'"),
            (
                "class",
                Some(json!("wrong class")),
                "the requested series identity",
            ),
            ("labels", None, "the column 'labels'"),
            ("labels", Some(json!(42)), "the column 'labels'"),
            ("labels", Some(json!("{}")), "the requested series identity"),
            ("attributes", None, "the column 'attributes'"),
            ("attributes", Some(json!(42)), "the column 'attributes'"),
            ("attributes", Some(json!("not JSON")), "invalid JSON"),
            ("attributes", Some(json!("{\"bad\":42}")), "invalid JSON"),
            ("ts", None, "the column 'ts'"),
            ("ts", Some(json!("bad")), "the column 'ts'"),
            ("deleted", Some(json!("false")), "the column 'deleted'"),
        ] {
            let simulator = Simulator::new(true);
            let first = metadata("cpu", "north", &[("new", "one")]);
            let second = metadata("cpu", "south", &[("new", "two")]);
            simulator.seed(&first, vec![snapshot(&first, &json!({}), false, 2_000)]);
            let (time, mut broken) = snapshot(&second, &json!({}), false, 3_000);
            match value {
                Some(replacement) => {
                    broken.insert(column.into(), replacement);
                }
                None => {
                    broken.remove(column);
                }
            }
            simulator.seed(&second, vec![(time, broken)]);

            let error = simulator
                .store()
                .update_metadata(&[first, second], delta)
                .expect_err("a malformed latest row must abort the whole pending batch");

            assert_backend(&error, reason);
            assert!(
                simulator.state().writes.is_empty(),
                "no prefix may be written after malformed {column}"
            );
        }
    }
}

#[test]
fn schema_latest_read_and_write_transport_failures_keep_the_typed_boundary() {
    for delta in [false, true] {
        for failure in [Failure::Schema, Failure::Latest, Failure::Write] {
            let simulator = Simulator::new(true);
            let changed = metadata("cpu", "north", &[("new", "value")]);
            simulator.seed(&changed, vec![snapshot(&changed, &json!({}), false, 2_000)]);
            simulator.state().failure = Some(failure);

            let error = simulator
                .store()
                .update_metadata(&[changed], delta)
                .expect_err("metadata transport errors must not be swallowed");

            assert_backend(&error, "metadata simulator: fixture timeout");
            assert!(
                simulator.state().writes.is_empty(),
                "failed metadata calls must not report a successful write"
            );
        }
    }
}
