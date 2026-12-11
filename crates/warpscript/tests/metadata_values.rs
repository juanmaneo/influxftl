// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Metadata values through the public datastore contract. Warp 10 3.5.0's directory
//! preserves empty strings on full replacement and removes them only in delta updates.

use warpscript::datastore::{Datastore, MemoryDatastore, Selector};
use warpscript::gts::Metadata;

fn metadata(tenant: &str, attributes: &[(&str, &str)]) -> Metadata {
    Metadata {
        name: Some("cpu".into()),
        labels: [("tenant".into(), tenant.into())].into(),
        attributes: attributes
            .iter()
            .map(|(name, value)| ((*name).into(), (*value).into()))
            .collect(),
        ..Metadata::default()
    }
}

fn selector(tenant: &str) -> [Selector; 1] {
    [Selector {
        class: "cpu".into(),
        labels: [("tenant".into(), tenant.into())].into(),
    }]
}

#[test]
fn new_replacements_preserve_even_an_empty_only_attribute_map() -> warpscript::Result<()> {
    let store = MemoryDatastore::new();
    let created = metadata("north", &[("empty", "")]);
    store.update_metadata(std::slice::from_ref(&created), false)?;
    assert_eq!(
        store.find(&selector("north"))?,
        [created],
        "a stored empty string must not become a missing attribute"
    );
    Ok(())
}

#[test]
fn replacements_keep_empty_values_and_discard_omitted_attributes() -> warpscript::Result<()> {
    let store = MemoryDatastore::new();
    store.update_metadata(
        &[metadata("north", &[("changed", "old"), ("omitted", "old")])],
        false,
    )?;
    let replaced = metadata("north", &[("changed", ""), ("added", ""), ("unit", "C")]);
    store.update_metadata(std::slice::from_ref(&replaced), false)?;
    assert_eq!(
        store.find(&selector("north"))?,
        [replaced],
        "replacement must retain explicit empties, remove omitted keys and keep the identity"
    );
    Ok(())
}

#[test]
fn only_delta_empty_values_remove_named_attributes() -> warpscript::Result<()> {
    let store = MemoryDatastore::new();
    store.update_metadata(
        &[metadata(
            "north",
            &[
                ("keep-empty", ""),
                ("remove-empty", ""),
                ("remove", "old"),
                ("keep", "value"),
            ],
        )],
        false,
    )?;
    store.update_metadata(
        &[metadata(
            "north",
            &[
                ("remove", ""),
                ("remove-empty", ""),
                ("absent", ""),
                ("added", "new"),
            ],
        )],
        true,
    )?;
    assert_eq!(
        store.find(&selector("north"))?,
        [metadata(
            "north",
            &[("keep-empty", ""), ("keep", "value"), ("added", "new")],
        )],
        "delta deletes only named empty entries, not untouched stored empty strings"
    );
    Ok(())
}

#[test]
fn empty_delta_is_a_noop_but_empty_replacement_clears() -> warpscript::Result<()> {
    let store = MemoryDatastore::new();
    let original = metadata("north", &[("empty", ""), ("unit", "C")]);
    store.update_metadata(std::slice::from_ref(&original), false)?;
    store.update_metadata(&[metadata("north", &[])], true)?;
    assert_eq!(
        store.find(&selector("north"))?,
        [original],
        "an empty delta must preserve the entire current attribute map"
    );
    let cleared = metadata("north", &[]);
    store.update_metadata(std::slice::from_ref(&cleared), false)?;
    assert_eq!(
        store.find(&selector("north"))?,
        [cleared],
        "an empty replacement must clear attributes without deleting the series"
    );
    Ok(())
}

#[test]
fn repeated_identities_observe_batch_order_without_affecting_other_labels() -> warpscript::Result<()>
{
    let store = MemoryDatastore::new();
    let foreign = metadata("south", &[("foreign-empty", ""), ("unit", "F")]);
    let final_replacement = metadata("north", &[("final-empty", "")]);
    store.update_metadata(
        &[
            metadata("north", &[("obsolete", "old")]),
            foreign.clone(),
            final_replacement.clone(),
        ],
        false,
    )?;
    assert_eq!(
        store.find(&selector("north"))?,
        [final_replacement],
        "the last replacement wins even when it contains only empty strings"
    );
    store.update_metadata(
        &[
            metadata("north", &[("final-empty", ""), ("added", "value")]),
            metadata("north", &[("added", ""), ("absent", "")]),
            metadata("new", &[("absent", "")]),
        ],
        true,
    )?;
    assert_eq!(
        store.find(&selector("north"))?,
        [metadata("north", &[])],
        "deltas compose in input order and can remove all attributes"
    );
    assert_eq!(
        store.find(&selector("new"))?,
        [metadata("new", &[])],
        "a delta on an unknown identity must not create empty-valued attributes"
    );
    assert_eq!(
        store.find(&selector("south"))?,
        [foreign],
        "updating one label identity must not change another identity's empty values"
    );
    Ok(())
}
