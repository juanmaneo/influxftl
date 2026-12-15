// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public DELETE grants and the atomic bounded storage contract, independent of HTTP/scripts.

#![allow(clippy::expect_used)]

use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use indexmap::IndexMap;
use warpscript::Value;
use warpscript::datastore::{
    BoundedDeleteError, Datastore, DeleteLimits, DeleteRequest, FetchRequest, MemoryDatastore,
    Selector,
};
use warpscript::datastore_auth::{
    AuthorizationError, DatastoreTokenResolver, LabelScope, WriteOperation, WritePrincipal,
};
use warpscript::error::datastore::DatastoreError;
use warpscript::gts::{GeoTimeSerie, Metadata, NO_ELEVATION, NO_LOCATION};
use warpscript::quasar::{QuasarCodec, ReadToken, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;
const LIMITS: DeleteLimits = DeleteLimits {
    max_series: 100,
    max_metadata_bytes: 8 * 1024 * 1024,
};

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

fn record() -> WriteToken {
    WriteToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        producer_id: vec![3; 16],
        owner_id: vec![3; 16],
        app_name: "app".into(),
        indices: None,
        labels: Some([("tenant".into(), "north".into())].into()),
        attributes: None,
    }
}

fn grant(operation: WriteOperation) -> Result<WritePrincipal, Box<dyn Error>> {
    let decoder = Decoder(QuasarCodec::new(&[0; 16], &[1; 16])?);
    Ok(WritePrincipal::authorize(
        &decoder,
        &decoder.0.encode_write(&record())?,
        operation,
    )?)
}

fn request() -> DeleteRequest {
    DeleteRequest {
        selectors: vec![Selector {
            class: "~.*".into(),
            labels: IndexMap::new(),
        }],
        range: None,
    }
}

fn metadata(index: usize) -> Metadata {
    let mut entry = Metadata {
        name: Some(format!("cpu{index:03}")),
        ..Metadata::default()
    };
    grant(WriteOperation::Update)
        .expect("valid public fixture grant")
        .stamp(&mut entry);
    entry
}

#[test]
fn only_delete_grants_can_preview_or_mutate() -> TestResult {
    let store = MemoryDatastore::new();
    store.update_metadata(&[metadata(0)], false)?;
    for operation in [WriteOperation::Update, WriteOperation::Meta] {
        let principal = grant(operation)?;
        assert!(matches!(
            principal.preview_delete(&store, &mut request().selectors, LIMITS),
            Err(BoundedDeleteError::Datastore(
                warpscript::Error::DatastoreAuthorization(AuthorizationError::Forbidden("DELETE"))
            ))
        ));
        assert!(matches!(
            principal.delete_bounded(&store, &mut request(), LIMITS),
            Err(BoundedDeleteError::Datastore(
                warpscript::Error::DatastoreAuthorization(AuthorizationError::Forbidden("DELETE"))
            ))
        ));
    }
    assert_eq!(store.find(&request().selectors)?.len(), 1);
    let principal = grant(WriteOperation::Delete)?;
    let preview = principal.preview_delete(&store, &mut request().selectors, LIMITS)?;
    assert!(!preview[0].labels.contains_key(".owner"));
    assert!(
        store.find(&request().selectors)?[0]
            .labels
            .contains_key(".owner")
    );
    assert_eq!(
        principal
            .delete_bounded(&store, &mut request(), LIMITS)?
            .len(),
        1
    );
    assert_eq!(store.find(&request().selectors)?.len(), 0);
    Ok(())
}

#[test]
fn limits_are_checked_before_any_mutation_and_include_hidden_labels() -> TestResult {
    let store = MemoryDatastore::new();
    let entries: Vec<_> = (0..101).map(metadata).collect();
    store.update_metadata(&entries, false)?;
    let principal = grant(WriteOperation::Delete)?;
    for dryrun in [true, false] {
        let result = if dryrun {
            principal.preview_delete(&store, &mut request().selectors, LIMITS)
        } else {
            principal.delete_bounded(&store, &mut request(), LIMITS)
        };
        assert!(matches!(result, Err(BoundedDeleteError::SeriesLimit)));
        assert_eq!(store.find(&request().selectors)?.len(), 101);
    }
    let tiny = DeleteLimits {
        max_series: 200,
        max_metadata_bytes: 1,
    };
    assert!(matches!(
        principal.delete_bounded(&store, &mut request(), tiny),
        Err(BoundedDeleteError::MetadataLimit)
    ));
    assert_eq!(store.find(&request().selectors)?.len(), 101);
    let mut reversed = request();
    reversed.range = Some((2, 1));
    assert!(matches!(
        principal.delete_bounded(&store, &mut reversed, LIMITS),
        Err(BoundedDeleteError::InvalidRange)
    ));
    assert_eq!(store.find(&request().selectors)?.len(), 101);
    Ok(())
}

#[test]
fn metadata_validation_and_zero_limits_fail_closed() {
    assert!(matches!(
        LIMITS.check(&[Metadata::default()]),
        Err(BoundedDeleteError::InvalidMetadata)
    ));
    assert!(matches!(
        LIMITS.check(&[Metadata {
            name: Some(String::new()),
            ..Metadata::default()
        }]),
        Err(BoundedDeleteError::InvalidMetadata)
    ));
    let limits = DeleteLimits {
        max_series: 0,
        max_metadata_bytes: 0,
    };
    assert!(matches!(limits.check(&[]), Ok(())));
    assert!(matches!(
        limits.check(&[metadata(0)]),
        Err(BoundedDeleteError::SeriesLimit)
    ));
}

#[derive(Debug, Default)]
struct LegacyBackend {
    calls: AtomicUsize,
}
impl Datastore for LegacyBackend {
    fn find(&self, _: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
    fn find_scoped(&self, _: &[Selector], _: &LabelScope) -> warpscript::Result<Vec<Metadata>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
    fn fetch(&self, _: &FetchRequest) -> warpscript::Result<Vec<warpscript::gts::GeoTimeSerie>> {
        Err(DatastoreError::Unnamed.into())
    }
    fn update(&self, _: &[warpscript::gts::GeoTimeSerie]) -> warpscript::Result<()> {
        Err(DatastoreError::Unnamed.into())
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Err(DatastoreError::Unnamed.into())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
    fn delete_scoped(
        &self,
        _: &DeleteRequest,
        _: &LabelScope,
    ) -> warpscript::Result<Vec<Metadata>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
}

#[test]
fn legacy_scoped_delete_is_not_a_bounded_fallback_even_for_an_empty_selection() -> TestResult {
    let store = LegacyBackend::default();
    assert!(matches!(
        grant(WriteOperation::Delete)?.delete_bounded(&store, &mut request(), LIMITS),
        Err(BoundedDeleteError::Datastore(
            warpscript::Error::DatastoreAuthorization(AuthorizationError::UnsupportedBackend(
                "bounded DELETE"
            ))
        ))
    ));
    assert_eq!(
        store.calls.load(Ordering::SeqCst),
        0,
        "no lookup or legacy delete may run"
    );
    Ok(())
}

#[test]
fn logical_metadata_budget_has_an_inclusive_boundary_and_counts_source() -> TestResult {
    let entry = Metadata {
        name: Some("x".into()),
        ..Metadata::default()
    };
    let exact = DeleteLimits {
        max_series: 1,
        max_metadata_bytes: 6 + std::mem::size_of::<Metadata>() + 3,
    };
    exact.check(std::slice::from_ref(&entry))?;
    let below = DeleteLimits {
        max_metadata_bytes: exact.max_metadata_bytes - 1,
        ..exact
    };
    assert!(matches!(
        below.check(std::slice::from_ref(&entry)),
        Err(BoundedDeleteError::MetadataLimit)
    ));
    let sourced = Metadata {
        source: Some("non-rendered-but-owned".into()),
        ..entry
    };
    assert!(matches!(
        exact.check(&[sourced]),
        Err(BoundedDeleteError::MetadataLimit)
    ));
    Ok(())
}

fn seeded_memory() -> warpscript::Result<MemoryDatastore> {
    let store = MemoryDatastore::new();
    let mut series = GeoTimeSerie::new();
    series.metadata = metadata(0);
    for tick in 1..=3 {
        series.set_value(tick, NO_LOCATION, NO_ELEVATION, &Value::Long(tick), false);
    }
    store.update(&[series])?;
    Ok(store)
}

fn points(store: &dyn Datastore) -> warpscript::Result<Vec<(i64, Value)>> {
    let fetch = FetchRequest {
        selectors: request().selectors,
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
    };
    Ok(store
        .fetch(&fetch)?
        .iter()
        .flat_map(|series| {
            (0..series.size()).map(|index| (series.tick_at(index), series.value_at(index)))
        })
        .collect())
}

#[derive(Debug)]
enum DeleteFault {
    ReversedBackendRange,
    ReturnedMetadata(Vec<Metadata>),
}

#[derive(Debug)]
struct FaultBackend {
    memory: MemoryDatastore,
    calls: AtomicUsize,
    fault: DeleteFault,
}

impl Datastore for FaultBackend {
    fn find(&self, selectors: &[Selector]) -> warpscript::Result<Vec<Metadata>> {
        self.memory.find(selectors)
    }
    fn fetch(&self, request: &FetchRequest) -> warpscript::Result<Vec<GeoTimeSerie>> {
        self.memory.fetch(request)
    }
    fn update(&self, _: &[GeoTimeSerie]) -> warpscript::Result<()> {
        Err(DatastoreError::Unnamed.into())
    }
    fn update_metadata(&self, _: &[Metadata], _: bool) -> warpscript::Result<()> {
        Err(DatastoreError::Unnamed.into())
    }
    fn delete(&self, _: &DeleteRequest) -> warpscript::Result<Vec<Metadata>> {
        Err(DatastoreError::Unnamed.into())
    }
    fn delete_scoped_bounded(
        &self,
        request: &DeleteRequest,
        scope: &LabelScope,
        limits: DeleteLimits,
    ) -> Result<Vec<Metadata>, BoundedDeleteError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.fault {
            DeleteFault::ReversedBackendRange => {
                // The grant supplies a legitimate scope, but cannot prevalidate this reversal.
                let mut reversed = request.clone();
                reversed.range = Some((3, 1));
                Datastore::delete_scoped_bounded(&self.memory, &reversed, scope, limits)
            }
            // Deliberately violate the result contract without mutating: the principal must
            // independently validate output, even when a backend reports success.
            DeleteFault::ReturnedMetadata(metadata) => Ok(metadata.clone()),
        }
    }
}

#[test]
fn memory_backend_itself_rejects_a_direct_trait_call_with_reversed_bounds() -> TestResult {
    let backend = FaultBackend {
        memory: seeded_memory()?,
        calls: AtomicUsize::new(0),
        fault: DeleteFault::ReversedBackendRange,
    };
    let before_metadata = backend.find(&request().selectors)?;
    let before_points = points(&backend)?;
    let mut valid_request = request();
    valid_request.range = Some((1, 3));
    assert!(matches!(
        grant(WriteOperation::Delete)?.delete_bounded(&backend, &mut valid_request, LIMITS),
        Err(BoundedDeleteError::InvalidRange)
    ));
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.find(&request().selectors)?, before_metadata);
    assert_eq!(points(&backend)?, before_points);
    Ok(())
}

#[test]
fn invalid_backend_selector_leaves_metadata_and_points_unchanged() -> TestResult {
    let store = seeded_memory()?;
    let before_metadata = store.find(&request().selectors)?;
    let before_points = points(&store)?;
    let mut invalid = request();
    invalid.selectors[0].class = "~[".into();
    assert!(matches!(
        grant(WriteOperation::Delete)?.delete_bounded(&store, &mut invalid, LIMITS),
        Err(BoundedDeleteError::Datastore(_))
    ));
    assert_eq!(store.find(&request().selectors)?, before_metadata);
    assert_eq!(points(&store)?, before_points);
    Ok(())
}

#[test]
fn principal_rechecks_successful_backend_results_before_redaction() -> TestResult {
    let principal = grant(WriteOperation::Delete)?;
    let limits = DeleteLimits {
        max_series: 1,
        max_metadata_bytes: 1024,
    };
    let mut hidden_oversize = metadata(0);
    hidden_oversize
        .labels
        .insert(".producer".into(), "x".repeat(1024));
    for (returned, expected) in [
        (
            vec![Metadata::default()],
            BoundedDeleteError::InvalidMetadata,
        ),
        (
            vec![Metadata {
                name: Some(String::new()),
                ..Metadata::default()
            }],
            BoundedDeleteError::InvalidMetadata,
        ),
        (
            vec![metadata(0), metadata(1)],
            BoundedDeleteError::SeriesLimit,
        ),
        (vec![hidden_oversize], BoundedDeleteError::MetadataLimit),
    ] {
        let backend = FaultBackend {
            memory: seeded_memory()?,
            calls: AtomicUsize::new(0),
            fault: DeleteFault::ReturnedMetadata(returned),
        };
        let before_metadata = backend.find(&request().selectors)?;
        let before_points = points(&backend)?;
        let error = principal
            .delete_bounded(&backend, &mut request(), limits)
            .expect_err("a successful backend cannot bypass the principal output boundary");
        assert_eq!(
            std::mem::discriminant(&error),
            std::mem::discriminant(&expected),
            "expected {expected:?}, got {error:?}"
        );
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.find(&request().selectors)?, before_metadata);
        assert_eq!(points(&backend)?, before_points);
    }
    Ok(())
}

#[test]
fn concurrent_additions_cannot_make_a_capped_mutation_expand() -> TestResult {
    // The writer either wins (101 => refusal) or loses (100 deleted, one left). There is no
    // permissible outcome in which a 101-series selection is mutated by a 100-series grant.
    for _ in 0..20 {
        let store = Arc::new(MemoryDatastore::new());
        store.update_metadata(&(0..100).map(metadata).collect::<Vec<_>>(), false)?;
        let barrier = Arc::new(Barrier::new(2));
        let writing = Arc::clone(&store);
        let start = Arc::clone(&barrier);
        let writer = thread::spawn(move || {
            start.wait();
            writing.update_metadata(&[metadata(100)], false)
        });
        let principal = grant(WriteOperation::Delete)?;
        barrier.wait();
        let result = principal.delete_bounded(store.as_ref(), &mut request(), LIMITS);
        writer.join().expect("metadata writer completed")?;
        match result {
            Ok(deleted) => {
                assert_eq!(deleted.len(), 100);
                assert_eq!(store.find(&request().selectors)?.len(), 1);
            }
            Err(BoundedDeleteError::SeriesLimit) => {
                assert_eq!(store.find(&request().selectors)?.len(), 101);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
