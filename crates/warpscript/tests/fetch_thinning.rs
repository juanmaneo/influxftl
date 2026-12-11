// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public datastore and script regressions for Warp 10 3.5.0 store thinning order.
//! StandaloneStoreClient and MultiScanGTSDecoderIterator advance the timestep anchor
//! before step, including when step discards that eligible point. Script FETCH delegates
//! both options to the store, so this contract also applies outside the HTTP endpoint.

use std::sync::Arc;

use warpscript::datastore::{Datastore, FetchRequest, MemoryDatastore, Selector};
use warpscript::gts::{GeoTimeSerie, NO_ELEVATION, NO_LOCATION};
use warpscript::{Stack, Value};

fn store(ticks: impl IntoIterator<Item = i64>) -> warpscript::Result<MemoryDatastore> {
    let memory = MemoryDatastore::new();
    let mut series = GeoTimeSerie::new();
    series.metadata.name = Some("cpu".into());
    for tick in ticks {
        series.set_value(
            tick,
            NO_LOCATION,
            NO_ELEVATION,
            &Value::Long(tick * 10),
            false,
        );
    }
    memory.update(&[series])?;
    Ok(memory)
}

fn request() -> FetchRequest {
    FetchRequest {
        selectors: vec![Selector {
            class: "cpu".into(),
            labels: indexmap::IndexMap::new(),
        }],
        start: 1,
        end: 9,
        count: Some(2),
        value_type: None,
        boundary_pre: 0,
        boundary_post: 0,
        keep_empty: true,
        skip: 1,
        step: 2,
        timestep: Some(2),
        series_skip: 0,
        series_count: 1,
    }
}

#[test]
fn public_fetch_applies_skip_then_timestep_anchor_then_step_then_count() -> warpscript::Result<()> {
    let memory = store(1..=9)?;
    for (skip, step, timestep, count, expected) in [
        (1, 2, Some(2), Some(2), &[8, 4][..]),
        (0, 2, Some(2), Some(2), &[9, 5][..]),
        (1, 2, None, Some(2), &[8, 6][..]),
        (1, 1, Some(2), Some(2), &[8, 6][..]),
        (1, 2, Some(2), None, &[8, 4][..]),
        (1, 2, Some(2), Some(1), &[8][..]),
        (1, 2, Some(2), Some(0), &[][..]),
    ] {
        let selected = FetchRequest {
            skip,
            step,
            timestep,
            count,
            ..request()
        };
        let fetched = memory.fetch(&selected)?;
        assert_eq!(
            fetched.len(),
            1,
            "keep_empty must retain the selected series, including count zero"
        );
        assert_eq!(
            fetched[0].ticks, expected,
            "skip={skip}, step={step}, timestep={timestep:?}, count={count:?}: timestep-ineligible points cannot consume step and step-skipped eligible points must advance the anchor"
        );
    }
    Ok(())
}

#[test]
fn irregular_ticks_anchor_on_timestep_eligible_points_not_output_points() -> warpscript::Result<()>
{
    let memory = store([20, 19, 17, 16, 14, 13, 11, 10, 8, 7, 5, 4, 2, 1])?;
    let fetched = memory.fetch(&FetchRequest {
        end: 20,
        count: Some(3),
        timestep: Some(3),
        ..request()
    })?;
    assert_eq!(fetched.len(), 1, "the cpu series must be selected");
    assert_eq!(
        fetched[0].ticks,
        [19, 13, 7],
        "eligible step-skipped ticks 16 and 10 must move the anchor even though they are not output; ineligible ticks must not consume step"
    );
    Ok(())
}

#[test]
fn pre_and_post_boundary_points_remain_outside_range_thinning() -> warpscript::Result<()> {
    let memory = store(1..=9)?;
    let fetched = memory.fetch(&FetchRequest {
        start: 2,
        end: 8,
        skip: 0,
        boundary_pre: 1,
        boundary_post: 1,
        ..request()
    })?;
    assert_eq!(fetched.len(), 1, "the cpu series must be selected");
    assert_eq!(
        fetched[0].ticks,
        [9, 8, 4, 1],
        "boundary samples must not move the in-range timestep anchor or consume its step/count budgets"
    );
    Ok(())
}

#[test]
fn script_fetch_and_fetchlong_use_the_same_store_thinning_order() -> warpscript::Result<()> {
    let memory = Arc::new(store(1..=9)?);
    for function in ["FETCH", "FETCHLONG"] {
        let mut stack = Stack::new();
        stack.set_datastore(Some(memory.clone()));
        stack.exec_checked(&format!("{{ 'token' 'unused-in-unconfigured-runtime' 'selector' 'cpu{{}}' 'start' 1 'end' 9 'skip' 1 'step' 2 'timestep' 2 'count' 2 }} {function} 0 GET VALUES"))?;
        assert_eq!(
            stack.pop()?,
            Value::list(vec![Value::Long(80), Value::Long(40)]),
            "{function} must delegate skip/timestep/step/count with the same 3.5.0 store semantics as HTTP"
        );
    }
    Ok(())
}
