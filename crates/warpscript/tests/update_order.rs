// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public UPDATE ordering regressions. Warp 10 3.5.0's UPDATE calls GTSHelper.dump,
//! which emits encoder points in decoder order, not grouped by value type.

use std::sync::Arc;

use warpscript::datastore::{Datastore, FetchRequest, MemoryDatastore, Selector};
use warpscript::gts::Type;
use warpscript::{Stack, Value};

fn stack() -> (Stack, Arc<MemoryDatastore>) {
    let store = Arc::new(MemoryDatastore::new());
    let mut stack = Stack::new();
    stack.set_datastore(Some(store.clone()));
    (stack, store)
}

fn request(value_type: Option<Type>) -> FetchRequest {
    FetchRequest {
        selectors: vec![Selector {
            class: "ordered".to_owned(),
            labels: [("host".to_owned(), "a".to_owned())].into(),
        }],
        start: 0,
        end: 10,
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

#[test]
fn same_tick_replacement_follows_encoder_order_for_every_type_pair() -> warpscript::Result<()> {
    let cases = [
        ("7", "42", Type::Long, Value::Long(42)),
        ("1.25", "2.5", Type::Double, Value::Double(2.5)),
        ("F", "T", Type::Boolean, Value::Boolean(true)),
        ("'first'", "'last'", Type::String, Value::from("last")),
    ];
    for (first, last, final_type, expected) in &cases {
        for (middle, _, _, _) in &cases {
            let (mut stack, store) = stack();
            stack.exec_checked(&format!(
                "NEWENCODER 'ordered' RENAME {{ 'host' 'a' }} RELABEL \
                 7 NaN NaN 10 {first} ADDVALUE \
                 7 NaN NaN 20 {middle} ADDVALUE \
                 7 48.0 2.0 30 {last} ADDVALUE 'token' UPDATE"
            ))?;
            let fetched = store.fetch(&request(None))?;
            assert_eq!(fetched.len(), 1);
            let gts = &fetched[0];
            assert_eq!(gts.ticks, [7]);
            assert_eq!(gts.type_of(), *final_type, "{first} -> {middle} -> {last}");
            assert_eq!(gts.value_at(0), *expected, "{first} -> {middle} -> {last}");
            assert_eq!(
                gts.location_at(0),
                warpscript::geoxp::to_geoxp_point(48.0, 2.0)
            );
            assert_eq!(gts.elevation_at(0), 30);
            assert_eq!(gts.metadata.name.as_deref(), Some("ordered"));
            assert_eq!(
                gts.metadata.labels.get("host").map(String::as_str),
                Some("a")
            );
            // A type-filtered fetch must not resurrect an overwritten value.
            for (_, _, value_type, _) in &cases {
                let typed = store.fetch(&request(Some(*value_type)))?;
                assert_eq!(typed.len(), usize::from(value_type == final_type));
            }
        }
    }
    Ok(())
}

#[test]
fn interleaved_ticks_keep_the_last_value_and_fetch_still_sorts_by_tick() -> warpscript::Result<()> {
    let (mut stack, store) = stack();
    stack.exec_checked(
        "NEWENCODER 'ordered' RENAME { 'host' 'a' } RELABEL \
         3 NaN NaN NaN 30 ADDVALUE \
         1 NaN NaN NaN 'obsolete' ADDVALUE \
         2 NaN NaN NaN T ADDVALUE \
         1 NaN NaN NaN 42 ADDVALUE 'token' UPDATE",
    )?;
    let fetched = store.fetch(&request(None))?;
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0].ticks, [3, 2, 1]);
    // An untyped fetch retains its existing newest-point type coercion.
    assert_eq!(fetched[0].value_at(0), Value::Long(30));
    assert_eq!(fetched[0].value_at(1), Value::Long(1));
    assert_eq!(fetched[0].value_at(2), Value::Long(42));
    let longs = store.fetch(&request(Some(Type::Long)))?;
    assert_eq!(longs[0].ticks, [3, 1]);
    assert!(store.fetch(&request(Some(Type::String)))?.is_empty());
    stack.exec_checked("[ 'token' 'ordered' { 'host' 'a' } 3 3 ] FETCH 0 GET VALUES")?;
    assert_eq!(
        stack.pop()?,
        Value::list(vec![Value::Long(30), Value::Long(1), Value::Long(42)])
    );
    Ok(())
}

#[test]
fn replacement_order_is_preserved_across_encoders_and_update_calls() -> warpscript::Result<()> {
    let (mut stack, store) = stack();
    stack.exec_checked(
        "[ NEWENCODER 'ordered' RENAME { 'host' 'a' } RELABEL \
           7 NaN NaN NaN 1 ADDVALUE \
           7 NaN NaN NaN 'obsolete' ADDVALUE \
           7 NaN NaN NaN 2 ADDVALUE \
           NEWENCODER 'ordered' RENAME { 'host' 'a' } RELABEL \
           7 NaN NaN NaN 3 ADDVALUE \
           7 NaN NaN NaN 'also obsolete' ADDVALUE \
           7 NaN NaN NaN 4 ADDVALUE ] 'token' UPDATE",
    )?;
    let fetched = store.fetch(&request(None))?;
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0].value_at(0), Value::Long(4));
    stack.exec_checked(
        "NEWENCODER 'ordered' RENAME { 'host' 'a' } RELABEL \
         7 NaN NaN NaN 'last' ADDVALUE 'token' UPDATE",
    )?;
    let fetched = store.fetch(&request(None))?;
    assert_eq!(fetched[0].ticks, [7]);
    assert_eq!(fetched[0].value_at(0), Value::from("last"));
    assert!(store.fetch(&request(Some(Type::Long)))?.is_empty());
    Ok(())
}
