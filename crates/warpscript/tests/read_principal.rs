// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public operation-bound read principals, using real Quasar decoding and scoped storage.

use std::error::Error;

use warpscript::datastore::{Datastore, FetchRequest, MemoryDatastore, Selector};
use warpscript::datastore_auth::{
    AuthorizationError, DatastoreTokenResolver, ReadOperation, ReadPrincipal,
};
use warpscript::gts::Metadata;
use warpscript::quasar::{QuasarCodec, QuasarError, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;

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

fn record() -> ReadToken {
    ReadToken {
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
        labels: Some([("tenant".into(), "=north".into())].into()),
        dataviz: None,
    }
}

fn selector() -> Selector {
    Selector {
        class: "cpu".into(),
        labels: [
            ("tenant".into(), "=south".into()),
            (".owner".into(), "=forged".into()),
        ]
        .into(),
    }
}

fn request() -> FetchRequest {
    FetchRequest {
        selectors: vec![selector()],
        start: i64::MIN,
        end: i64::MAX,
        count: None,
        value_type: None,
        boundary_pre: 0,
        boundary_post: 0,
        keep_empty: true,
        skip: 0,
        step: 1,
        timestep: None,
        series_skip: 0,
        series_count: i64::MAX,
    }
}

fn store() -> warpscript::Result<MemoryDatastore> {
    let datastore = MemoryDatastore::new();
    datastore.update_metadata(
        &[
            Metadata {
                name: Some("cpu".into()),
                labels: [
                    ("tenant".into(), "north".into()),
                    (".owner".into(), "private-owner".into()),
                    (".producer".into(), "private-producer".into()),
                ]
                .into(),
                ..Metadata::default()
            },
            Metadata {
                name: Some("cpu".into()),
                labels: [("tenant".into(), "south".into())].into(),
                attributes: [("tenant".into(), "north".into())].into(),
                ..Metadata::default()
            },
            Metadata {
                name: Some("cpu".into()),
                attributes: [("tenant".into(), "north".into())].into(),
                ..Metadata::default()
            },
        ],
        false,
    )?;
    Ok(datastore)
}

#[test]
fn authorized_reads_preserve_metadata_until_the_caller_redacts_it() -> TestResult {
    // Public deterministic codec fixtures, not deployment secrets.
    let decoder = Decoder(QuasarCodec::new(&[0; 16], &[1; 16])?);
    let token = decoder.0.encode_read(&record())?;
    let datastore = store()?;
    let find_access = ReadPrincipal::authorize(&decoder, &token, ReadOperation::Find)?;
    assert_eq!(
        format!("{find_access:?}"),
        "ReadPrincipal { operation: Find, .. }",
        "debug output must not expose token constraints"
    );
    let mut selectors = [selector()];
    let found = find_access.find(&datastore, &mut selectors)?;
    assert_eq!(
        found.len(),
        1,
        "read constraints must override caller values without attribute fallback"
    );
    assert_eq!(
        found[0].labels[".owner"], "private-owner",
        "authorized directory results retain original identity labels"
    );
    let mut rendered = found[0].clone();
    find_access.redact_metadata(&mut rendered);
    assert!(!rendered.labels.contains_key(".owner"));
    assert!(!rendered.labels.contains_key(".producer"));
    assert_eq!(
        found[0].labels[".owner"], "private-owner",
        "redaction changes only its owned output"
    );

    let fetch_access = ReadPrincipal::authorize(&decoder, &token, ReadOperation::Fetch)?;
    let fetched = fetch_access.fetch(&datastore, &mut request())?;
    assert_eq!(
        fetched.len(),
        1,
        "FETCH must apply the same positive-label-only scope"
    );
    assert_eq!(fetched[0].metadata.labels[".owner"], "private-owner");
    Ok(())
}

#[test]
fn operation_grants_cannot_be_reused_for_other_reads() -> TestResult {
    let decoder = Decoder(QuasarCodec::new(&[0; 16], &[1; 16])?);
    let token = decoder.0.encode_read(&record())?;
    let datastore = store()?;
    let find_access = ReadPrincipal::authorize(&decoder, &token, ReadOperation::Find)?;
    assert!(
        matches!(
            find_access.fetch(&datastore, &mut request()),
            Err(warpscript::Error::DatastoreAuthorization(
                AuthorizationError::Forbidden("FETCH")
            ))
        ),
        "FIND authorization must not grant FETCH"
    );
    let fetch_access = ReadPrincipal::authorize(&decoder, &token, ReadOperation::Fetch)?;
    assert!(
        matches!(
            fetch_access.find(&datastore, &mut [selector()]),
            Err(warpscript::Error::DatastoreAuthorization(
                AuthorizationError::Forbidden("FIND")
            ))
        ),
        "a principal is bound to its authorized operation"
    );
    Ok(())
}

#[test]
fn typed_operation_policies_and_decoder_causes_are_retained() -> TestResult {
    let decoder = Decoder(QuasarCodec::new(&[0; 16], &[1; 16])?);
    let mut restricted = record();
    restricted.attributes = Some([(".nofetch".into(), "false".into())].into());
    let token = decoder.0.encode_read(&restricted)?;
    let principal = ReadPrincipal::authorize(&decoder, &token, ReadOperation::Find)?;
    assert_eq!(principal.find(&store()?, &mut [selector()])?.len(), 1);
    assert!(
        matches!(
            ReadPrincipal::authorize(&decoder, &token, ReadOperation::Fetch),
            Err(warpscript::Error::DatastoreAuthorization(
                AuthorizationError::Forbidden("FETCH")
            ))
        ),
        "the typed operation must select the existing presence-based policy"
    );
    let rejected = ReadPrincipal::authorize(&decoder, "invalid", ReadOperation::Find);
    let Err(failure) = rejected else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid read token was accepted",
        )
        .into());
    };
    assert!(matches!(
        &failure,
        warpscript::Error::DatastoreAuthorization(AuthorizationError::InvalidToken(_))
    ));
    let mut source: &(dyn Error + 'static) = &failure;
    while !source.is::<QuasarError>() {
        source = source.source().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "principal lost the typed Quasar decoding cause",
            )
        })?;
    }
    Ok(())
}
