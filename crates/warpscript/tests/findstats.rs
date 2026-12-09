// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public WarpScript tests for `FINDSTATS` pagination.

use std::error::Error;
use std::io;
use std::sync::Arc;

use warpscript::datastore::MemoryDatastore;
use warpscript::{Stack, Value};

const SETUP: &str = "\
NEWGTS 'cpu' RENAME { 'host' 'a' } RELABEL 1 NaN NaN NaN 10 ADDVALUE 2 NaN NaN NaN 20 ADDVALUE 3 NaN NaN NaN 30 ADDVALUE 'tok' UPDATE \
NEWGTS 'cpu' RENAME { 'host' 'b' } RELABEL 1 NaN NaN NaN 1.5 ADDVALUE 2 NaN NaN NaN 2.5 ADDVALUE 'tok' UPDATE \
NEWGTS 'mem' RENAME { 'host' 'a' 'dc' 'x' } RELABEL 1 NaN NaN NaN 'one' ADDVALUE 2 NaN NaN NaN 'two' ADDVALUE 'tok' UPDATE \
NEWGTS 'up' RENAME { 'host' 'a' } RELABEL 1 NaN NaN NaN T ADDVALUE 'tok' UPDATE ";

#[test]
fn findstats_applies_gskip_and_gcount_before_aggregating() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.set_datastore(Some(Arc::new(MemoryDatastore::new())));
    stack.exec_checked(SETUP)?;
    stack.exec_checked(
        "{ 'token' 'tok' 'selector' '~.*{}' 'gskip' 1 'gcount' 2 } FINDSTATS DEPTH ->LIST REVERSE ->JSON",
    )?;

    let output = stack.pop()?;
    let Value::String(json) = output else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FINDSTATS output should serialize to a JSON string",
        )
        .into());
    };
    assert_eq!(
        json.to_string(),
        r#"[{"gts.estimate":2,"classes.estimate":2,"labelnames.estimate":2,"labelvalues.estimate":3,"per.label.value.estimate":{"host":2,"dc":1},"error.rate":0.0}]"#,
        "FINDSTATS should calculate estimates over the requested metadata page"
    );
    Ok(())
}
