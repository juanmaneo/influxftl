// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Datastore authorization through configured production execution, with public token vectors.

// Test expectations assert simulator invariants and required public error causes.
#![allow(clippy::expect_used)]

use std::error::Error;
use std::ffi::OsString;
use std::sync::Arc;

use influxftl::HostConfig;
use influxftl::exec::{ScriptError, execute, execute_with_config};
use influxftl::host::{CAPADD_TOKENS_VARIABLE, CONFIG_VARIABLE};
use influxftl::influx::transport::{Row, Transport};
use influxftl::influx::{InfluxDatastore, InfluxError};
use warpscript::datastore::{Datastore, MemoryDatastore, Selector};
use warpscript::datastore_auth::{
    AuthorizationError, DatastoreTokenResolver, WriteOperation, WritePrincipal,
};
use warpscript::encoding::hex_encode;
use warpscript::gts::{GeoTimeSerie, Metadata};
use warpscript::quasar::{QuasarCodec, QuasarError, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;

fn config() -> Result<HostConfig, Box<dyn Error>> {
    configured_with_trl_and_exposure(None, None)
}

fn config_with_global_exposure() -> Result<HostConfig, Box<dyn Error>> {
    configured_with_trl_and_exposure(None, Some("true"))
}

fn configured_with_trl(directory: Option<&std::path::Path>) -> Result<HostConfig, Box<dyn Error>> {
    configured_with_trl_and_exposure(directory, None)
}

fn configured_with_trl_and_exposure(
    directory: Option<&std::path::Path>,
    expose_owner_producer: Option<&str>,
) -> Result<HostConfig, Box<dyn Error>> {
    let mut properties = serde_json::json!({
        "warp.aes.token": format!("hex:{}", hex_encode(&[0; 16])),
        "warp.hash.token": format!("hex:{}", hex_encode(&[1; 16])),
        "warp.hash.app": format!("hex:{}", hex_encode(&[2; 16])),
    });
    if let Some(path) = directory {
        properties["warp.trl.dir"] = serde_json::json!(path);
    }
    if let Some(value) = expose_owner_producer {
        properties["warp10.expose.owner.producer"] = serde_json::json!(value);
    }
    let settings = properties.to_string();
    Ok(HostConfig::from_lookup(&|name| match name {
        CONFIG_VARIABLE => Some(OsString::from(&settings)),
        CAPADD_TOKENS_VARIABLE => Some(OsString::from(r#"{"legacy":{}}"#)),
        _ => None,
    })?)
}

fn writer(id: u8, app: &str) -> WriteToken {
    WriteToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        producer_id: vec![id; 16],
        owner_id: vec![id; 16],
        app_name: app.into(),
        indices: None,
        labels: Some([("tenant".into(), "north".into())].into_iter().collect()),
        attributes: None,
    }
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
        labels: Some([("tenant".into(), "=north".into())].into_iter().collect()),
        dataviz: None,
    }
}

fn cause<'a, T: Error + 'static>(failure: &'a (dyn Error + 'static)) -> Option<&'a T> {
    let mut current = Some(failure);
    while let Some(entry) = current {
        if let Some(typed) = entry.downcast_ref::<T>() {
            return Some(typed);
        }
        current = entry.source();
    }
    None
}

fn authorization(failure: &ScriptError) -> &AuthorizationError {
    cause(failure).expect("public execution must retain typed authorization causes")
}

fn all() -> Vec<Selector> {
    vec![Selector {
        class: "~.*".into(),
        labels: indexmap::IndexMap::new(),
    }]
}

#[test]
fn configured_functions_reject_invalid_wrong_kind_expired_and_legacy_tokens() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let read_text = codec.encode_read(&reader())?;
    let write_text = codec.encode_write(&writer(3, "app"))?;
    let mut expired_read = reader();
    expired_read.expiry_timestamp = 0;
    let mut expired_write = writer(3, "app");
    expired_write.expiry_timestamp = 0;
    for token in [
        "invalid".to_owned(),
        "legacy".to_owned(),
        codec.encode_read(&expired_read)?,
        write_text,
    ] {
        for script in [
            format!("'{token}' 'cpu' {{}} FIND"),
            format!("[ '{token}' 'cpu' {{}} 9 9 ] FETCH"),
        ] {
            let failure = execute_with_config(&script, Some(store.clone()), &configured)
                .expect_err("read must reject invalid, legacy, expired and write tokens");
            assert!(
                matches!(authorization(&failure), AuthorizationError::InvalidToken(_)),
                "failure must be token validation, not script syntax"
            );
        }
    }
    for token in [
        "invalid".to_owned(),
        "legacy".to_owned(),
        codec.encode_write(&expired_write)?,
        read_text,
    ] {
        for script in [
            format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE '{token}' UPDATE"),
            format!("NEWGTS 'cpu' RENAME '{token}' META"),
            format!("'{token}' 'cpu{{}}' NULL NULL NULL DELETE"),
            format!("[] '{token}' UPDATE"),
            format!("[] '{token}' META"),
        ] {
            let failure = execute_with_config(&script, Some(store.clone()), &configured)
                .expect_err("write must validate even empty batches and deletion dry runs");
            assert!(
                matches!(authorization(&failure), AuthorizationError::InvalidToken(_)),
                "write failure must retain token validation cause"
            );
        }
    }
    assert!(
        store.find(&all())?.is_empty(),
        "rejected operations must not write data"
    );
    Ok(())
}

#[test]
fn writes_stamp_identity_and_reads_replace_untrusted_selectors_before_pagination() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    for record in [writer(3, "app"), writer(4, "app"), writer(3, "other")] {
        let token = codec.encode_write(&record)?;
        execute_with_config(
            &format!(
                "NEWGTS 'cpu' RENAME {{ '.owner' 'forged' '.producer' 'forged' '.app' 'forged' 'tenant' 'south' }} RELABEL 1 NaN NaN NaN 5 ADDVALUE '{token}' UPDATE"
            ),
            Some(store.clone()),
            &configured,
        )?;
    }
    let stored = store.find(&all())?;
    assert_eq!(
        stored.len(),
        3,
        "distinct principals must have distinct stored identities"
    );
    assert!(
        stored
            .iter()
            .all(|meta| meta.labels.get("tenant").map(String::as_str) == Some("north")),
        "literal token labels must replace script labels"
    );
    assert!(
        stored
            .iter()
            .all(|meta| meta.labels.get(".owner").map(String::as_str) != Some("forged")),
        "reserved labels must come from token UUIDs"
    );
    let read_text = codec.encode_read(&reader())?;
    for script in [
        format!("[ '{read_text}' 'cpu' {{ '.owner' '~.*' 'tenant' '=south' }} ] FIND SIZE"),
        format!(
            "{{ 'token' '{read_text}' 'selectors' [ 'cpu{{}}' '~.*{{}}' ] 'gcount' 1 }} FIND SIZE"
        ),
        format!("[ '{read_text}' 'cpu' {{}} 9 9 ] FETCH SIZE"),
    ] {
        assert_eq!(
            execute_with_config(&script, Some(store.clone()), &configured)?.json,
            "[1]",
            "read must return only the authorized identity"
        );
    }
    let visible = execute_with_config(
        &format!("[ '{read_text}' 'cpu' {{}} ] FIND 0 GET LABELS"),
        Some(store),
        &configured,
    )?
    .json;
    assert!(
        !visible.contains(".owner") && !visible.contains(".producer"),
        "owner and producer must be hidden without .expose"
    );
    Ok(())
}

#[test]
fn global_owner_producer_exposure_applies_to_script_find_and_fetch() -> TestResult {
    let configured = config()?;
    let globally_exposed = config_with_global_exposure()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let write_text = codec.encode_write(&writer(3, "app"))?;
    execute_with_config(
        &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 7 ADDVALUE '{write_text}' UPDATE"),
        Some(store.clone()),
        &configured,
    )?;
    let read_text = codec.encode_read(&reader())?;
    let hidden = execute_with_config(
        &format!("[ '{read_text}' 'cpu' {{}} ] FIND 0 GET LABELS"),
        Some(store.clone()),
        &configured,
    )?
    .json;
    assert!(!hidden.contains(".owner") && !hidden.contains(".producer"));

    let find = execute_with_config(
        &format!("[ '{read_text}' 'cpu' {{}} ] FIND 0 GET LABELS"),
        Some(store.clone()),
        &globally_exposed,
    )?
    .json;
    assert!(find.contains(".owner") && find.contains(".producer"));
    let fetch = execute_with_config(
        &format!("[ '{read_text}' 'cpu' {{}} 9 9 ] FETCH 0 GET LABELS"),
        Some(store),
        &globally_exposed,
    )?
    .json;
    assert!(fetch.contains(".owner") && fetch.contains(".producer"));
    Ok(())
}

#[test]
fn metadata_and_delete_are_scoped_and_denials_do_not_mutate_other_tenants() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let own_token = codec.encode_write(&writer(3, "app"))?;
    let other_token = codec.encode_write(&writer(4, "app"))?;
    for token in [&own_token, &other_token] {
        execute_with_config(
            &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE '{token}' UPDATE"),
            Some(store.clone()),
            &configured,
        )?;
    }
    execute_with_config(
        &format!("NEWGTS 'cpu' RENAME {{ 'note' 'own' }} SETATTRIBUTES '{own_token}' META"),
        Some(store.clone()),
        &configured,
    )?;
    let metadatas = store.find(&all())?;
    assert_eq!(
        metadatas
            .iter()
            .filter(|meta| meta.attributes.contains_key("note"))
            .count(),
        1,
        "META must affect only the token identity"
    );
    let dry_run = execute_with_config(
        &format!("'{own_token}' 'cpu{{}}' NULL NULL NULL DELETE SIZE"),
        Some(store.clone()),
        &configured,
    )?;
    assert_eq!(dry_run.json, "[1]", "DELETE dry run must be scoped");
    assert_eq!(
        execute_with_config(
            &format!("'{own_token}' 'cpu{{}}' NULL NULL 1 DELETE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[1]",
        "DELETE must remove only its owner/app/labels scope"
    );
    assert_eq!(
        store.find(&all())?.len(),
        1,
        "other tenant must survive deletion"
    );
    Ok(())
}

#[test]
fn unsupported_policy_and_operation_denials_fail_closed() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    for attribute in [
        ".nofind",
        ".nofetch",
        ".scope",
        ".start",
        ".count",
        ".unknown",
        "accel.nocache",
        "accel.nopersist",
    ] {
        let mut restricted_read = reader();
        restricted_read.attributes =
            Some([(attribute.into(), "false".into())].into_iter().collect());
        let token = codec.encode_read(&restricted_read)?;
        let script = format!("[ '{token}' 'cpu' {{}} 9 9 ] FETCH");
        assert!(
            execute_with_config(&script, Some(store.clone()), &configured).is_err(),
            "unsupported or denying read policy must not be ignored: {attribute}"
        );
    }
    for (attribute, operation) in [
        (".noupdate", "UPDATE"),
        (".nometa", "META"),
        (".maxsize", "UPDATE"),
        (".nodelete", "DELETE"),
    ] {
        let mut restricted_write = writer(3, "app");
        restricted_write.attributes =
            Some([(attribute.into(), "false".into())].into_iter().collect());
        let token = codec.encode_write(&restricted_write)?;
        let script = if operation == "DELETE" {
            format!("'{token}' 'cpu{{}}' NULL NULL NULL DELETE")
        } else {
            format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE '{token}' {operation}")
        };
        assert!(
            execute_with_config(&script, Some(store.clone()), &configured).is_err(),
            "write policy must fail closed: {attribute}"
        );
    }
    let mut delegated = writer(3, "app");
    delegated.producer_id = vec![4; 16];
    let delegated_text = codec.encode_write(&delegated)?;
    assert!(
        execute_with_config(
            &format!("'{delegated_text}' 'cpu{{}}' NULL NULL NULL DELETE"),
            Some(store),
            &configured
        )
        .is_err(),
        "DELETE requires producer == owner"
    );
    Ok(())
}

#[test]
fn revocation_and_validation_causes_survive_public_execution_without_token_text() -> TestResult {
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let read_text = codec.encode_read(&reader())?;
    let write_text = codec.encode_write(&writer(3, "app"))?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    for (index, contents) in [
        format!(
            "{:016x}\n{:016x}\n",
            codec.token_revocation_hash(&read_text),
            codec.token_revocation_hash(&write_text)
        ),
        "+issuer\n+app\n".into(),
    ]
    .into_iter()
    .enumerate()
    {
        let directory = std::env::temp_dir().join(format!(
            "principal-trl-{}-{unique}-{index}",
            std::process::id()
        ));
        std::fs::create_dir(&directory)?;
        std::fs::write(
            directory.join("host.full.1-0123456789abcdef0123456789abcdef.trl"),
            contents,
        )?;
        let configured = configured_with_trl(Some(&directory))?;
        for script in [
            format!("[ '{read_text}' 'cpu' {{}} ] FIND"),
            format!("NEWGTS 'cpu' RENAME '{write_text}' META"),
            format!("'{write_text}' 'cpu{{}}' NULL NULL 0 DELETE"),
        ] {
            let failure =
                execute_with_config(&script, Some(Arc::new(MemoryDatastore::new())), &configured)
                    .expect_err("revoked datastore token must fail");
            let rejection = cause::<QuasarError>(&failure)
                .expect("typed Quasar cause must survive host execution");
            assert!(
                matches!(
                    rejection,
                    QuasarError::Revoked | QuasarError::ApplicationRevoked
                ),
                "revocation must be the cause"
            );
            assert!(
                !failure.message.contains(&read_text) && !failure.message.contains(&write_text),
                "public messages must redact token text"
            );
        }
    }
    let configured = config()?;
    let mut expired = reader();
    expired.expiry_timestamp = 0;
    let expired_text = codec.encode_read(&expired)?;
    let failure = execute_with_config(
        &format!("[ '{expired_text}' 'cpu' {{}} ] FIND"),
        Some(Arc::new(MemoryDatastore::new())),
        &configured,
    )
    .expect_err("expired read token must fail");
    assert!(
        matches!(cause::<QuasarError>(&failure), Some(QuasarError::Expired)),
        "expiry cause must stay typed"
    );
    Ok(())
}

#[test]
fn token_constraints_never_fall_back_to_attributes_and_support_regex_absence_and_lists()
-> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let own_token = codec.encode_write(&writer(3, "app"))?;
    execute_with_config(
        &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 7 ADDVALUE '{own_token}' UPDATE"),
        Some(store.clone()),
        &configured,
    )?;
    let mut spoofed = store.find(&all())?.remove(0);
    spoofed.attributes = spoofed.labels.clone();
    spoofed.labels.clear();
    store.update_metadata(&[spoofed], false)?;
    for (constraint, expected) in [
        ("~n.*", 1),
        ("north", 1),
        ("=north", 1),
        ("=south", 0),
        ("=", 0),
    ] {
        let mut constrained = reader();
        constrained.labels = Some([("tenant".into(), constraint.into())].into_iter().collect());
        let text = codec.encode_read(&constrained)?;
        let found = execute_with_config(
            &format!("{{ 'token' '{text}' 'selector' 'cpu{{}}' 'gcount' 1 }} FIND SIZE"),
            Some(store.clone()),
            &configured,
        )?;
        assert_eq!(
            found.json,
            format!("[{expected}]"),
            "token label constraint must apply only to actual labels: {constraint}"
        );
    }
    let mut absent = reader();
    absent.labels = Some([("missing".into(), "=".into())].into_iter().collect());
    let absent_text = codec.encode_read(&absent)?;
    assert_eq!(
        execute_with_config(
            &format!("[ '{absent_text}' 'cpu' {{}} ] FIND SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[1]",
        "absent-label token selector must work without attribute fallback"
    );
    let mut alternate = writer(4, "a.b");
    alternate.producer_id = vec![5; 16];
    let alternate_text = codec.encode_write(&alternate)?;
    execute_with_config(
        &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 8 ADDVALUE '{alternate_text}' UPDATE"),
        Some(store.clone()),
        &configured,
    )?;
    let mut multiple = reader();
    multiple.owners.push(vec![4; 16]);
    multiple.producers.push(vec![5; 16]);
    multiple.apps.push("a.b".into());
    let multiple_text = codec.encode_read(&multiple)?;
    assert_eq!(
        execute_with_config(
            &format!("[ '{multiple_text}' 'cpu' {{}} ] FIND SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[2]",
        "multiple UUID and application restrictions must be unions within each field"
    );
    multiple.apps = vec!["a.b|app".into()];
    let literal_text = codec.encode_read(&multiple)?;
    assert_eq!(
        execute_with_config(
            &format!("[ '{literal_text}' 'cpu' {{}} ] FIND SIZE"),
            Some(store),
            &configured
        )?
        .json,
        "[0]",
        "applications are literals, never regular expressions"
    );
    Ok(())
}

#[test]
fn absent_token_selectors_exclude_attributes_and_empty_label_values() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    for name in ["absent", "label", "attribute", "empty-label"] {
        let mut write_record = writer(3, "app");
        if matches!(name, "label" | "empty-label") {
            write_record.labels = Some(
                [
                    ("tenant".into(), "north".into()),
                    (
                        "confidential".into(),
                        if name == "label" { "yes" } else { "" }.into(),
                    ),
                ]
                .into_iter()
                .collect(),
            );
        }
        let write_text = codec.encode_write(&write_record)?;
        execute_with_config(
            &format!("NEWGTS '{name}' RENAME 1 NaN NaN NaN 7 ADDVALUE '{write_text}' UPDATE"),
            Some(store.clone()),
            &configured,
        )?;
    }
    let mut attribute_metadata = store
        .find(&all())?
        .into_iter()
        .find(|metadata| metadata.name.as_deref() == Some("attribute"))
        .expect("the attribute fixture must retain valid identity labels");
    attribute_metadata
        .attributes
        .insert("confidential".into(), "yes".into());
    store.update_metadata(&[attribute_metadata], false)?;
    for selector in ["", "="] {
        let mut read_record = reader();
        read_record.labels = Some(
            [("confidential".into(), selector.into())]
                .into_iter()
                .collect(),
        );
        let read_text = codec.encode_read(&read_record)?;
        for operation in ["FIND", "FETCH"] {
            let parameters = if operation == "FETCH" { " 9 9" } else { "" };
            let result = execute_with_config(
                &format!(
                    "[ '{read_text}' '~.*' {{}}{parameters} ] {operation} DUP SIZE SWAP 0 GET NAME"
                ),
                Some(store.clone()),
                &configured,
            )?;
            assert_eq!(
                result.json, r#"["absent",1]"#,
                "{operation} absence {selector:?} must exclude both labels and attributes, including empty values"
            );
        }
    }
    Ok(())
}

#[test]
fn deletion_preserves_caller_producer_restrictions() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let own_text = codec.encode_write(&writer(3, "app"))?;
    let mut delegated = writer(3, "app");
    delegated.producer_id = vec![4; 16];
    for write_record in [writer(3, "app"), delegated] {
        let write_text = codec.encode_write(&write_record)?;
        execute_with_config(
            &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 7 ADDVALUE '{write_text}' UPDATE"),
            Some(store.clone()),
            &configured,
        )?;
    }
    let selector = "cpu{.producer=04040404-0404-0404-0404-040404040404}";
    for (range, expected_result) in [
        ("NULL NULL NULL", "[1]"),
        ("0 9 100", "[1]"),
        ("NULL NULL 100", "[1]"),
    ] {
        let suffix = if range.ends_with("NULL") { " SIZE" } else { "" };
        let result = execute_with_config(
            &format!("'{own_text}' '{selector}' {range} DELETE{suffix}"),
            Some(store.clone()),
            &configured,
        )?;
        assert_eq!(
            result.json, expected_result,
            "dry run, range deletion and whole-series deletion must retain the caller producer filter"
        );
        let own_read = codec.encode_read(&reader())?;
        assert_eq!(
            execute_with_config(
                &format!("[ '{own_read}' 'cpu' {{}} 9 9 ] FETCH 0 GET VALUES"),
                Some(store.clone()),
                &configured,
            )?
            .json,
            "[[7]]",
            "the other producer's datapoint must survive every deletion phase"
        );
    }
    assert_eq!(
        store.find(&all())?.len(),
        1,
        "only the selected producer's metadata must be removed"
    );
    Ok(())
}

#[test]
fn each_identity_dimension_is_independently_enforced_and_empty_lists_are_unrestricted() -> TestResult
{
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let mut other_owner = writer(3, "app");
    other_owner.owner_id = vec![4; 16];
    let mut other_producer = writer(3, "app");
    other_producer.producer_id = vec![4; 16];
    for record in [
        writer(3, "app"),
        other_owner,
        other_producer,
        writer(3, "other"),
    ] {
        let text = codec.encode_write(&record)?;
        execute_with_config(
            &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 7 ADDVALUE '{text}' UPDATE"),
            Some(store.clone()),
            &configured,
        )?;
    }
    let exact = codec.encode_read(&reader())?;
    assert_eq!(
        execute_with_config(
            &format!("[ '{exact}' 'cpu' {{}} 9 9 ] FETCH SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[1]",
        "owner, producer and application must all be enforced"
    );
    let mut unrestricted = reader();
    unrestricted.owners.clear();
    unrestricted.producers.clear();
    unrestricted.apps.clear();
    unrestricted.labels = None;
    let unrestricted_text = codec.encode_read(&unrestricted)?;
    assert_eq!(
        execute_with_config(
            &format!("[ '{unrestricted_text}' 'cpu' {{}} ] FIND SIZE"),
            Some(store),
            &configured
        )?
        .json,
        "[4]",
        "empty principal lists deliberately mean unrestricted access as in 3.5.0"
    );
    Ok(())
}

#[test]
fn malformed_identifiers_and_unsupported_token_fields_fail_before_storage() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    for field in ["owner", "producer"] {
        let mut invalid_write = writer(3, "app");
        if field == "owner" {
            invalid_write.owner_id.pop();
        } else {
            invalid_write.producer_id.clear();
        }
        let text = codec.encode_write(&invalid_write)?;
        let failure = execute_with_config(
            &format!("[] '{text}' UPDATE"),
            Some(store.clone()),
            &configured,
        )
        .expect_err("malformed write identifier must fail even for empty writes");
        assert!(
            matches!(
                authorization(&failure),
                AuthorizationError::InvalidIdentifier(_)
            ),
            "UUID failure must stay typed"
        );
        let mut invalid_read = reader();
        if field == "owner" {
            invalid_read.owners = vec![vec![0; 17]];
        } else {
            invalid_read.producers = vec![vec![]];
        }
        let read_text = codec.encode_read(&invalid_read)?;
        let read_failure = execute_with_config(
            &format!("[ '{read_text}' 'cpu' {{}} ] FIND"),
            Some(store.clone()),
            &configured,
        )
        .expect_err("malformed read identifier must fail");
        assert!(
            matches!(
                authorization(&read_failure),
                AuthorizationError::InvalidIdentifier(_)
            ),
            "read UUID failure must stay typed"
        );
    }
    for field in ["lookup", "groovy", "dataviz", "hooks", "maxFetchSize"] {
        let mut unsupported_read = reader();
        match field {
            "lookup" => unsupported_read.lookup = Some(true),
            "groovy" => unsupported_read.groovy = Some(true),
            "dataviz" => unsupported_read.dataviz = Some(true),
            "hooks" => {
                unsupported_read.hooks =
                    Some([("postfetch".into(), "1".into())].into_iter().collect());
            }
            _ => unsupported_read.max_fetch_size = Some(1),
        }
        let text = codec.encode_read(&unsupported_read)?;
        let failure = execute_with_config(
            &format!("[ '{text}' 'cpu' {{}} ] FIND"),
            Some(store.clone()),
            &configured,
        )
        .expect_err("unsupported read token field must fail");
        assert!(
            matches!(
                authorization(&failure),
                AuthorizationError::UnsupportedPolicy(_)
            ),
            "unsupported policy must stay typed"
        );
    }
    for field in ["lookup", "indices", "application"] {
        let mut unsupported_write = writer(3, "app");
        match field {
            "lookup" => unsupported_write.lookup = Some(true),
            "indices" => unsupported_write.indices = Some(vec![1]),
            _ => unsupported_write.app_name.clear(),
        }
        let text = codec.encode_write(&unsupported_write)?;
        let failure = execute_with_config(
            &format!("[] '{text}' META"),
            Some(store.clone()),
            &configured,
        )
        .expect_err("unsupported write token field must fail");
        assert!(
            matches!(
                authorization(&failure),
                AuthorizationError::UnsupportedPolicy(_)
            ),
            "unsupported write policy must stay typed"
        );
    }
    assert!(
        store.find(&all())?.is_empty(),
        "denials must not create metadata"
    );
    Ok(())
}

#[test]
fn aliases_encoders_pagination_and_expose_cannot_bypass_principals() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let own_token = codec.encode_write(&writer(3, "app"))?;
    for host in ["a", "b"] {
        execute_with_config(
            &format!(
                "NEWGTS 'cpu' RENAME {{ 'host' '{host}' }} RELABEL 1 NaN NaN NaN 7 ADDVALUE '{own_token}' UPDATE"
            ),
            Some(store.clone()),
            &configured,
        )?;
    }
    let mut exposed = reader();
    exposed.attributes = Some(
        [
            (".expose".into(), "false".into()),
            ("ordinary".into(), "value".into()),
            (".cap:harmless".into(), "yes".into()),
        ]
        .into_iter()
        .collect(),
    );
    let text = codec.encode_read(&exposed)?;
    let labels = execute_with_config(
        &format!("[ '{text}' 'cpu' {{}} ] FIND 0 GET LABELS"),
        Some(store.clone()),
        &configured,
    )?
    .json;
    assert!(
        labels.contains(".owner") && labels.contains(".producer"),
        ".expose is presence-based, even when its text says false"
    );
    assert_eq!(
        execute_with_config(
            &format!("[ '{text}' 'cpu' {{}} ] FINDSTATS 'gts.estimate' GET"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[2]",
        "FINDSTATS must share the principal path"
    );
    execute_with_config(
        &format!("[ '{text}' 'cpu' {{}} ] FINDSETS"),
        Some(store.clone()),
        &configured,
    )?;
    for operation in [
        "FETCH",
        "FETCHLONG",
        "FETCHDOUBLE",
        "FETCHBOOLEAN",
        "FETCHSTRING",
    ] {
        execute_with_config(
            &format!("[ '{text}' 'cpu' {{}} 9 9 ] {operation}"),
            Some(store.clone()),
            &configured,
        )?;
    }
    assert_eq!(execute_with_config(&format!("{{ 'token' '{text}' 'class' 'cpu' 'labels' {{}} 'end' 9 'timespan' 9 'gskip' 1 'gcount' 1 'encoders' true }} FETCH SIZE"), Some(store.clone()), &configured)?.json, "[1]", "encoder FETCH pagination must run after authorization");
    execute_with_config(
        &format!("NEWENCODER 'cpu' RENAME 2 NaN NaN NaN 9 ADDVALUE '{own_token}' UPDATE"),
        Some(store.clone()),
        &configured,
    )?;
    execute_with_config(
        &format!("NEWGTS 'cpu' RENAME {{ 'note' 'delta' }} SETATTRIBUTES '{own_token}' METADIFF"),
        Some(store.clone()),
        &configured,
    )?;
    let denied = execute_with_config("{ 'metaset' 0 } FETCH", Some(store.clone()), &configured)
        .expect_err("configured FETCH must fail closed on MetaSets");
    assert!(
        matches!(
            authorization(&denied),
            AuthorizationError::UnsupportedPolicy(_)
        ),
        "MetaSet denial must precede decoding or storage"
    );
    let creation_denied = execute_with_config("[] METASET", Some(store), &configured)
        .expect_err("configured METASET must be explicitly unsupported");
    assert!(
        matches!(
            authorization(&creation_denied),
            AuthorizationError::UnsupportedPolicy(_)
        ),
        "MetaSet construction must not become an unscoped FIND"
    );
    Ok(())
}

#[test]
fn delete_enforces_literal_labels_across_producers() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let own_token = codec.encode_write(&writer(3, "app"))?;
    let mut delegated = writer(3, "app");
    delegated.producer_id = vec![4; 16];
    let mut other_label = writer(3, "app");
    other_label.labels = Some([("tenant".into(), "south".into())].into_iter().collect());
    for record in [writer(3, "app"), delegated, other_label] {
        let text = codec.encode_write(&record)?;
        execute_with_config(
            &format!("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 7 ADDVALUE '{text}' UPDATE"),
            Some(store.clone()),
            &configured,
        )?;
    }
    assert_eq!(
        execute_with_config(
            &format!("'{own_token}' 'cpu{{tenant=south}}' 0 9 NULL DELETE SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[2]",
        "DELETE token labels replace caller labels and producer is not constrained"
    );
    assert!(
        execute_with_config(
            &format!("'{own_token}' 'cpu{{}}' NULL NULL 1 DELETE"),
            Some(store.clone()),
            &configured
        )
        .is_err(),
        "expected-count refusal must not mutate"
    );
    assert_eq!(
        store.find(&all())?.len(),
        3,
        "failed count check must leave all tenants intact"
    );
    assert_eq!(
        execute_with_config(
            &format!("'{own_token}' 'cpu{{}}' 0 9 2 DELETE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[2]",
        "range delete must affect only scoped owners/apps/labels"
    );
    assert_eq!(
        store.find(&all())?.len(),
        3,
        "range delete preserves metadata identities"
    );
    Ok(())
}

#[test]
fn denial_flags_are_operation_specific_and_unsupported_policies_never_grant_access() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    for (attribute, denied_operation) in [
        (".nofind", "FIND"),
        (".nofetch", "FETCH"),
        (".noupdate", "UPDATE"),
        (".nometa", "META"),
        (".nodelete", "DELETE"),
    ] {
        let mut restricted_read = reader();
        restricted_read.attributes =
            Some([(attribute.into(), "false".into())].into_iter().collect());
        let read_text = codec.encode_read(&restricted_read)?;
        for (operation, parameters) in [
            ("FIND", format!("[ '{read_text}' 'cpu' {{}} ]")),
            ("FETCH", format!("[ '{read_text}' 'cpu' {{}} 9 9 ]")),
        ] {
            let outcome = execute_with_config(
                &format!("{parameters} {operation}"),
                Some(store.clone()),
                &configured,
            );
            if operation == denied_operation || (attribute == ".nofind" && operation == "FETCH") {
                let failure = outcome
                    .expect_err("presence of operation denial must reject regardless of value");
                assert!(
                    matches!(authorization(&failure), AuthorizationError::Forbidden(_)),
                    "denial flags must have typed failures"
                );
            } else {
                outcome?;
            }
        }
        let mut restricted_write = writer(3, "app");
        restricted_write.attributes =
            Some([(attribute.into(), "false".into())].into_iter().collect());
        let write_text = codec.encode_write(&restricted_write)?;
        for operation in ["UPDATE", "META", "DELETE"] {
            let script = if operation == "DELETE" {
                format!("'{write_text}' 'cpu{{}}' NULL NULL NULL DELETE")
            } else {
                format!("[] '{write_text}' {operation}")
            };
            let outcome = execute_with_config(&script, Some(store.clone()), &configured);
            if operation == denied_operation {
                let failure = outcome
                    .expect_err("write denial must apply even to no-op or dry-run operations");
                assert!(
                    matches!(authorization(&failure), AuthorizationError::Forbidden(_)),
                    "write denial must remain typed"
                );
            } else {
                outcome?;
            }
        }
    }
    for attribute in [
        ".scope",
        ".end",
        ".start",
        ".quietafter",
        ".activeafter",
        ".count",
        ".pre",
        ".post",
        ".maxsize",
        ".maxfuture",
        ".maxpast",
        ".ignoor",
        ".fdbtp",
        ".future-policy",
        "accel.nocache",
        "accel.nopersist",
    ] {
        let mut unsupported_write = writer(3, "app");
        unsupported_write.attributes =
            Some([(attribute.into(), String::new())].into_iter().collect());
        let text = codec.encode_write(&unsupported_write)?;
        let failure = execute_with_config(
            &format!("[] '{text}' UPDATE"),
            Some(store.clone()),
            &configured,
        )
        .expect_err("unsupported policy must not be silently ignored");
        assert!(
            matches!(
                authorization(&failure),
                AuthorizationError::UnsupportedPolicy(_)
            ),
            "unsupported policy must remain typed"
        );
    }
    Ok(())
}

struct CodecResolver(QuasarCodec);

impl DatastoreTokenResolver for CodecResolver {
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

#[test]
fn public_write_principal_diagnostics_never_reveal_token_identity_or_labels() -> TestResult {
    let resolver = CodecResolver(QuasarCodec::new(&[0; 16], &[1; 16])?);
    let token = resolver.0.encode_write(&writer(3, "private-application"))?;
    let principal = WritePrincipal::authorize(&resolver, &token, WriteOperation::Update)?;
    assert_eq!(
        format!("{principal:?}"),
        "WritePrincipal { .. }",
        "public diagnostics must redact identity and token labels"
    );
    Ok(())
}

#[test]
fn legacy_noop_fields_reserved_token_labels_and_unconfigured_library_remain_deliberate()
-> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let store = Arc::new(MemoryDatastore::new());
    let mut no_labels = writer(3, "app");
    no_labels.labels = None;
    no_labels.indices = Some(vec![]);
    no_labels.lookup = Some(false);
    let write_text = codec.encode_write(&no_labels)?;
    let script = format!(
        "NEWGTS 'cpu' RENAME {{ 'host' 'a' }} RELABEL 1 NaN NaN NaN 5 ADDVALUE DUP 'source' STORE '{write_text}' UPDATE $source LABELS"
    );
    assert_eq!(
        execute_with_config(&script, Some(store.clone()), &configured)?.json,
        r#"[{"host":"a"}]"#,
        "stamping must not mutate the caller's GTS"
    );
    let mut no_op_read = reader();
    no_op_read.lookup = Some(false);
    no_op_read.groovy = Some(false);
    no_op_read.dataviz = Some(false);
    no_op_read.hooks = Some(indexmap::IndexMap::new());
    no_op_read.labels = Some(
        [
            (".owner".into(), "~.*".into()),
            (".producer".into(), "forged".into()),
            (".app".into(), "other".into()),
        ]
        .into_iter()
        .collect(),
    );
    let read_text = codec.encode_read(&no_op_read)?;
    assert_eq!(
        execute_with_config(
            &format!("[ '{read_text}' 'cpu' {{}} ] FIND SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[1]",
        "reserved token label selectors cannot replace principal fields"
    );
    no_op_read.labels = Some([("host".into(), "[".into())].into_iter().collect());
    let exact_text = codec.encode_read(&no_op_read)?;
    assert_eq!(
        execute_with_config(
            &format!("[ '{exact_text}' 'cpu' {{}} ] FIND SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[0]",
        "unprefixed token label values are exact strings"
    );
    no_op_read.labels = Some([("host".into(), "~[".into())].into_iter().collect());
    let invalid_regex = codec.encode_read(&no_op_read)?;
    assert!(
        execute_with_config(
            &format!("[ '{invalid_regex}' 'cpu' {{}} ] FIND"),
            Some(store.clone()),
            &configured
        )
        .is_err(),
        "malformed token regex must fail closed before discovery"
    );
    let repeated = "a".repeat(46);
    execute_with_config(
        &format!(
            "NEWGTS 'cpu' RENAME {{ 'host' '{repeated}' }} RELABEL 1 NaN NaN NaN 5 ADDVALUE '{write_text}' UPDATE"
        ),
        Some(store.clone()),
        &configured,
    )?;
    no_op_read.labels = Some(
        [("host".into(), r"~(a|a)*\1b".into())]
            .into_iter()
            .collect(),
    );
    let expensive_regex = codec.encode_read(&no_op_read)?;
    let evaluation_failure = execute_with_config(
        &format!("[ '{expensive_regex}' 'cpu' {{}} ] FIND"),
        Some(store.clone()),
        &configured,
    )
    .expect_err("regex evaluation failure must fail closed rather than skip scope checks");
    let AuthorizationError::InvalidSelector(selector_cause) = authorization(&evaluation_failure)
    else {
        return Err("scope evaluation must retain the typed authorization boundary".into());
    };
    let warpscript::Error::Text(warpscript::error::text::TextError::Regex(regex_cause)) =
        selector_cause.as_ref()
    else {
        return Err("scope evaluation must preserve the typed regex engine failure".into());
    };
    assert!(
        regex_cause.to_string().contains("backtracking"),
        "the retained regex cause must identify the evaluation limit"
    );
    let failure = execute_with_config(
        "[ 'legacy' 'cpu' {} ] FIND",
        Some(store.clone()),
        &configured,
    )
    .expect_err("legacy capability entries do not authenticate datastore reads");
    let copied_cause = failure.cause.clone();
    assert_eq!(
        copied_cause, failure.cause,
        "cloning execution errors must preserve shared typed rejection identity"
    );
    let rejection = match authorization(&failure) {
        AuthorizationError::InvalidToken(source) => source,
        unexpected => return Err(format!("expected token rejection, got {unexpected:?}").into()),
    };
    assert_eq!(
        rejection.to_string(),
        "invalid datastore token",
        "standalone typed rejection rendering must stay generic"
    );
    let legacy_only = HostConfig::from_lookup(&|name| {
        (name == CAPADD_TOKENS_VARIABLE).then(|| OsString::from(r#"{"legacy":{}}"#))
    })?;
    execute_with_config(
        "[ 'not-valid' 'cpu' {} ] FIND",
        Some(store.clone()),
        &legacy_only,
    )?;
    let mut embedded = warpscript::Stack::new();
    embedded.set_datastore(Some(store));
    embedded.exec("[ 'not-valid' 'cpu' {} ] FIND")?;
    assert!(
        embedded.datastore_token_resolver().is_none(),
        "default library stacks deliberately have no authorization resolver"
    );
    Ok(())
}

#[derive(Debug, Default)]
struct Calls {
    queries: Vec<String>,
    writes: Vec<String>,
    deletions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct SimulatedInflux(Arc<std::sync::Mutex<Calls>>);

impl Transport for SimulatedInflux {
    fn query(&self, sql: &str) -> Result<Vec<Row>, InfluxError> {
        self.0
            .lock()
            .expect("simulator lock must not be poisoned")
            .queries
            .push(sql.into());
        let answer = if sql.contains("information_schema") {
            let mut schema = vec![];
            for (column, data_type) in [
                (".owner", "Dictionary(Int32, Utf8)"),
                (".producer", "Dictionary(Int32, Utf8)"),
                (".app", "Dictionary(Int32, Utf8)"),
                ("tenant", "Dictionary(Int32, Utf8)"),
                ("value_type", "Utf8"),
                ("value_l", "Int64"),
            ] {
                schema.push(serde_json::json!({"table_name":"cpu", "column_name":column, "data_type":data_type}));
            }
            schema.push(serde_json::json!({"table_name":"_influxftl_series", "column_name":"attributes", "data_type":"Utf8"}));
            serde_json::Value::Array(schema)
        } else if sql.contains("SELECT DISTINCT") {
            serde_json::json!([
                {".owner":"04040404-0404-0404-0404-040404040404", ".producer":"03030303-0303-0303-0303-030303030303", ".app":"app", "tenant":"north"},
                {".owner":"03030303-0303-0303-0303-030303030303", ".producer":"03030303-0303-0303-0303-030303030303", ".app":"app", "tenant":"north"},
                {".owner":"03030303-0303-0303-0303-030303030303", ".producer":"03030303-0303-0303-0303-030303030303", ".app":"other", "tenant":"north"}
            ])
        } else if sql.contains("FROM \"_influxftl_series\"") {
            serde_json::json!([])
        } else {
            serde_json::json!([{"ts":1000, "value_type":"l", "value_l":7}])
        };
        Ok(answer
            .as_array()
            .expect("simulated answer must be an array")
            .iter()
            .map(|row| {
                row.as_object()
                    .expect("simulated row must be an object")
                    .clone()
            })
            .collect())
    }

    fn write(&self, line_protocol: &str) -> Result<(), InfluxError> {
        self.0
            .lock()
            .expect("simulator lock must not be poisoned")
            .writes
            .push(line_protocol.into());
        Ok(())
    }

    fn delete_table(&self, table: &str) -> Result<(), InfluxError> {
        self.0
            .lock()
            .expect("simulator lock must not be poisoned")
            .deletions
            .push(table.into());
        Ok(())
    }
}

#[test]
fn influx_reads_and_writes_enforce_scope_and_coarse_deletion_fails_closed() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let read_text = codec.encode_read(&reader())?;
    let write_text = codec.encode_write(&writer(3, "app"))?;
    let transport = SimulatedInflux::default();
    let store = Arc::new(InfluxDatastore::new(Box::new(transport.clone())));
    assert_eq!(
        execute_with_config(
            &format!("[ '{read_text}' 'cpu' {{}} ] FIND SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[1]",
        "Influx FIND must enforce actual principal labels"
    );
    assert_eq!(execute_with_config(&format!("{{ 'token' '{read_text}' 'class' 'cpu' 'labels' {{}} 'end' 9 'timespan' 9 'gcount' 1 }} FETCH SIZE"), Some(store.clone()), &configured)?.json, "[1]", "Influx FETCH must paginate after scoping");
    execute_with_config(
        &format!(
            "NEWGTS 'cpu' RENAME {{ '.owner' 'forged' }} RELABEL 1 NaN NaN NaN 5 ADDVALUE '{write_text}' UPDATE NEWGTS 'cpu' RENAME {{ 'unit' 'C' }} SETATTRIBUTES '{write_text}' META"
        ),
        Some(store.clone()),
        &configured,
    )?;
    assert_eq!(
        execute_with_config(
            &format!("'{write_text}' 'cpu{{}}' NULL NULL NULL DELETE SIZE"),
            Some(store.clone()),
            &configured
        )?
        .json,
        "[1]",
        "Influx DELETE dry run must be authorized"
    );
    let failure = execute_with_config(
        &format!("'{write_text}' 'cpu{{}}' NULL NULL 1 DELETE"),
        Some(store),
        &configured,
    )
    .expect_err("Influx table-drop deletion must fail closed");
    assert!(
        matches!(
            authorization(&failure),
            AuthorizationError::UnsupportedBackend("DELETE")
        ),
        "unsupported deletion must remain typed"
    );
    let calls = transport
        .0
        .lock()
        .expect("simulator lock must not be poisoned");
    let datapoint_queries: Vec<&String> = calls
        .queries
        .iter()
        .filter(|query| query.contains("FROM \"cpu\"") && query.contains("ORDER BY time DESC"))
        .collect();
    assert_eq!(
        datapoint_queries.len(),
        1,
        "only the authorized series may have datapoints read"
    );
    assert!(
        datapoint_queries[0].contains("\".owner\" = '03030303-0303-0303-0303-030303030303'"),
        "SQL must target authorized identity exactly"
    );
    assert!(
        calls.writes.iter().all(|line| !line.contains("forged")
            && line.contains("03030303-0303-0303-0303-030303030303")),
        "line protocol and metadata writes must be stamped"
    );
    assert!(
        calls.deletions.is_empty(),
        "configured deletion must never reach table drop"
    );
    Ok(())
}

#[derive(Debug, Default)]
struct LegacyStore(MemoryDatastore);

impl Datastore for LegacyStore {
    fn find(&self, selectors: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        self.0.find(selectors)
    }
    fn fetch(
        &self,
        request: &warpscript::datastore::FetchRequest,
    ) -> warpscript::Result<Vec<GeoTimeSerie>> {
        self.0.fetch(request)
    }
    fn update(&self, series: &[GeoTimeSerie]) -> warpscript::Result<()> {
        self.0.update(series)
    }
    fn update_metadata(&self, metadata: &[Metadata], delta: bool) -> warpscript::Result<()> {
        self.0.update_metadata(metadata, delta)
    }
    fn delete(
        &self,
        request: &warpscript::datastore::DeleteRequest,
    ) -> warpscript::Result<Vec<Metadata>> {
        self.0.delete(request)
    }
}

#[test]
fn backends_without_scoped_operations_refuse_instead_of_falling_back() -> TestResult {
    let configured = config()?;
    let codec = QuasarCodec::new(&[0; 16], &[1; 16])?;
    let read_text = codec.encode_read(&reader())?;
    let write_text = codec.encode_write(&writer(3, "app"))?;
    let store = Arc::new(LegacyStore::default());
    for script in [
        format!("[ '{read_text}' 'cpu' {{}} ] FIND"),
        format!("[ '{read_text}' 'cpu' {{}} 9 9 ] FETCH"),
        format!("'{write_text}' 'cpu{{}}' NULL NULL NULL DELETE"),
    ] {
        let failure = execute_with_config(&script, Some(store.clone()), &configured)
            .expect_err("unimplemented scope enforcement must fail closed");
        assert!(
            matches!(
                authorization(&failure),
                AuthorizationError::UnsupportedBackend(_)
            ),
            "backend refusal must remain typed"
        );
    }
    Ok(())
}

#[test]
fn unconfigured_execution_deliberately_retains_legacy_token_behavior() -> TestResult {
    let store = Arc::new(MemoryDatastore::new());
    assert_eq!(execute("NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE 'anything' UPDATE [ 'ignored' 'cpu' {} 9 9 ] FETCH SIZE", Some(store))?.json, "[1]", "unconfigured embeddings must remain explicitly permissive");
    Ok(())
}
