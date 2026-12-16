// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Optional datastore principals, independent of capability grants. Unconfigured stacks retain
//! legacy token-ignoring behavior. Configured stacks refuse unsupported token policies.

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::datastore::{
    BoundedDeleteError, Datastore, DeleteLimits, DeleteRequest, FetchRequest, Selector,
};
use crate::gts::{GeoTimeSerie, Metadata};
use crate::quasar::{QuasarError, ReadToken, StringMap, WriteToken};
use crate::selector::Selector as ValueSelector;
use crate::{Result, Stack};

const RESERVED: [&str; 3] = [".owner", ".producer", ".app"];

/// An authenticated token decoder used exclusively for datastore access.
///
/// Implementations must validate integrity, type, expiry and configured revocations on every
/// call. Returning a token does not bypass runtime policy and identifier validation.
pub trait DatastoreTokenResolver {
    /// Decode a valid read token, retaining typed validation failures.
    ///
    /// # Errors
    /// An invalid, expired, revoked or wrong-kind token.
    fn read_token(&self, token: &str) -> Result<ReadToken>;
    /// Decode a valid write token, retaining typed validation failures.
    ///
    /// # Errors
    /// An invalid, expired, revoked or wrong-kind token.
    fn write_token(&self, token: &str) -> Result<WriteToken>;

    /// Whether the host globally exposes `.owner` and `.producer` labels in authorized results.
    /// Defaults to redacting them unless the token itself carries `.expose`.
    fn expose_owner_producer(&self) -> bool {
        false
    }
}

/// A shared Quasar cause. Equality denotes the same rejection, not formatted error text.
#[derive(Debug, Clone)]
pub struct TokenRejection(Arc<QuasarError>);

impl From<QuasarError> for TokenRejection {
    fn from(source: QuasarError) -> Self {
        Self(Arc::new(source))
    }
}

impl PartialEq for TokenRejection {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Display for TokenRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid datastore token")
    }
}

impl std::error::Error for TokenRejection {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// Typed failures of datastore principal validation and enforcement. Token values are redacted.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum AuthorizationError {
    /// Integrity, type, lifetime or revocation validation failed.
    #[error("{0}")]
    InvalidToken(#[source] TokenRejection),
    /// A token selector could not be parsed or evaluated; details remain in the typed source.
    #[error("invalid datastore token selector")]
    InvalidSelector(#[source] Box<crate::Error>),
    /// A UUID field was not exactly 16 bytes.
    #[error("invalid datastore token identifier: {0}")]
    InvalidIdentifier(&'static str),
    /// A flag or policy this slice cannot safely implement.
    #[error("unsupported datastore token policy: {0}")]
    UnsupportedPolicy(String),
    /// The token explicitly forbids the operation (attribute presence, regardless of value).
    #[error("datastore token forbids {0}")]
    Forbidden(&'static str),
    /// Deletion requires a write token whose producer is its owner.
    #[error("datastore deletion requires producer and owner to be equal")]
    DelegatedDelete,
    /// The backend has not implemented label-only access constraints for this operation.
    #[error("datastore does not support authorized {0}")]
    UnsupportedBackend(&'static str),
}

#[derive(Debug)]
enum Constraint {
    Values(Vec<String>),
    Selector(String),
}

/// A conjunction of token constraints on labels. Positive matches never fall back to
/// attributes; absence requires a name to be absent from both labels and attributes.
///
/// Backends must apply this in addition to the caller selectors, before pagination, data
/// reads or mutation. An empty scope intentionally grants unrestricted label access, matching
/// a read token with empty owner/producer/application lists and no label selectors.
#[derive(Debug)]
pub struct LabelScope {
    constraints: IndexMap<String, Constraint>,
}

impl LabelScope {
    /// Whether metadata satisfies every constraint. Attributes cannot supply missing labels,
    /// but a present attribute prevents an absence selector from matching.
    ///
    /// # Errors
    /// Invalid token selector syntax or a regular-expression evaluation failure.
    pub fn matches(&self, metadata: &Metadata) -> Result<bool> {
        for (name, constraint) in &self.constraints {
            let actual = metadata.labels.get(name);
            let matched = match constraint {
                Constraint::Values(values) => actual.is_some_and(|value| values.contains(value)),
                Constraint::Selector(text) if text.is_empty() || text == "=" => {
                    actual.is_none() && !metadata.attributes.contains_key(name)
                }
                Constraint::Selector(text) => match actual {
                    Some(value) => ValueSelector::parse(text)
                        .and_then(|selector| selector.matches(value))
                        .map_err(|source| AuthorizationError::InvalidSelector(Box::new(source)))?,
                    None => false,
                },
            };
            if !matched {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn constrain_read_selectors(&self, selectors: &mut [Selector]) {
        for selector in selectors.iter_mut() {
            // Read tokens override even unrestricted identity dimensions, as in
            // Tokens.labelSelectorsFromReadToken. DELETE retains caller producer filters.
            selector
                .labels
                .retain(|name, _| !RESERVED.contains(&name.as_str()));
        }
        self.constrain_selectors(selectors);
    }

    pub(crate) fn constrain_selectors(&self, selectors: &mut [Selector]) {
        for selector in selectors {
            // Enforce token constraints separately to prevent positive attribute fallback.
            selector
                .labels
                .retain(|name, _| !self.constraints.contains_key(name));
        }
    }
}

/// A read operation whose token policies must be validated before accessing storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReadOperation {
    /// Directory metadata lookup, including FIND aliases.
    Find,
    /// Datapoint lookup, including typed and encoder FETCH variants.
    Fetch,
}

impl ReadOperation {
    fn name(self) -> &'static str {
        match self {
            Self::Find => "FIND",
            Self::Fetch => "FETCH",
        }
    }
}

/// An authenticated, operation-bound read grant. Construction validates all supported token
/// policies; scoped reads retain original metadata so callers can choose their output encoding.
/// Create a fresh grant for each request: validation occurs at authorization, not on each read.
/// Redact metadata with [`Self::redact_metadata`] before exposing it to untrusted callers.
pub struct ReadPrincipal {
    scope: LabelScope,
    expose: bool,
    operation: ReadOperation,
}

impl fmt::Debug for ReadPrincipal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Token label constraints can contain private names and regular expressions.
        formatter
            .debug_struct("ReadPrincipal")
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

impl ReadPrincipal {
    /// Read metadata under this principal, applying token constraints before directory selection.
    /// Caller identity constraints and constraints overridden by the token are removed in place.
    /// Returned metadata is unredacted and belongs to the caller, not the backend.
    ///
    /// # Errors
    /// A grant for a different operation, unsupported scoped storage, or a selection/backend error.
    pub fn find(
        &self,
        datastore: &dyn Datastore,
        selectors: &mut [Selector],
    ) -> Result<Vec<Metadata>> {
        self.require_operation(ReadOperation::Find)?;
        self.scope.constrain_read_selectors(selectors);
        datastore.find_scoped(selectors, &self.scope)
    }

    /// Read datapoints under this principal, applying token constraints before pagination and reads.
    /// Caller selectors are constrained in place; returned series have unredacted metadata.
    ///
    /// # Errors
    /// A grant for a different operation, unsupported scoped storage, or a selection/backend error.
    pub fn fetch(
        &self,
        datastore: &dyn Datastore,
        request: &mut FetchRequest,
    ) -> Result<Vec<GeoTimeSerie>> {
        self.require_operation(ReadOperation::Fetch)?;
        self.scope.constrain_read_selectors(&mut request.selectors);
        datastore.fetch_scoped(request, &self.scope)
    }

    /// Hide owner/producer identities on an owned output unless the token carries `.expose` or
    /// the configured resolver globally exposes them. Callers needing original label-block
    /// presence must record it before this operation.
    pub fn redact_metadata(&self, metadata: &mut Metadata) {
        hide_identity(metadata, self.expose);
    }

    fn require_operation(&self, expected: ReadOperation) -> Result<()> {
        if self.operation != expected {
            return Err(AuthorizationError::Forbidden(expected.name()).into());
        }
        Ok(())
    }
}

/// A write operation whose denial flags are checked before any mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteOperation {
    /// Datapoint ingress.
    Update,
    /// Attribute replacement or delta updates.
    Meta,
    /// Scoped deletion, requiring equal owner and producer.
    Delete,
}

impl WriteOperation {
    fn name(self) -> &'static str {
        match self {
            Self::Update => "UPDATE",
            Self::Meta => "META",
            Self::Delete => "DELETE",
        }
    }
}

/// An authenticated write identity. Create a fresh principal for every request; construction
/// validates token integrity, lifetime, revocation, identifiers and operation-specific policies.
pub struct WritePrincipal {
    labels: StringMap,
    owner: String,
    producer: String,
    application: String,
    pub(crate) expose: bool,
    operation: WriteOperation,
}

fn uuid(bytes: &[u8], field: &'static str) -> Result<String> {
    if bytes.len() != 16 {
        return Err(AuthorizationError::InvalidIdentifier(field).into());
    }
    let hex = crate::encoding::hex_encode(bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn policies(attributes: Option<&StringMap>, operation: &'static str) -> Result<bool> {
    let mut expose = false;
    if let Some(entries) = attributes {
        for (name, _) in entries {
            let denied = match name.as_str() {
                ".nofind" => matches!(operation, "FIND" | "FETCH"),
                ".nofetch" => operation == "FETCH",
                ".noupdate" => operation == "UPDATE",
                ".nometa" => operation == "META",
                ".nodelete" => operation == "DELETE",
                ".expose" => {
                    expose = true;
                    false
                }
                // Accelerator policies affect persistence even though they have no leading dot.
                "accel.nocache" | "accel.nopersist" => {
                    return Err(AuthorizationError::UnsupportedPolicy(name.clone()).into());
                }
                _ if name.starts_with(".cap:") || !name.starts_with('.') => false,
                _ => return Err(AuthorizationError::UnsupportedPolicy(name.clone()).into()),
            };
            if denied {
                return Err(AuthorizationError::Forbidden(operation).into());
            }
        }
    }
    Ok(expose)
}

impl ReadPrincipal {
    /// Authenticate a read token and validate its policies, identifiers and label selectors for
    /// one operation, without inspecting caller selectors or contacting a datastore.
    ///
    /// # Errors
    /// Invalid/expired/revoked/wrong-kind tokens, denied operations, unsupported policies,
    /// malformed identifiers or invalid token selectors. Decoder causes remain typed.
    pub fn authorize(
        resolver: &dyn DatastoreTokenResolver,
        token: &str,
        operation: ReadOperation,
    ) -> Result<Self> {
        let record = resolver.read_token(token)?;
        let token_exposes = policies(record.attributes.as_ref(), operation.name())?;
        let global_exposes = resolver.expose_owner_producer();
        let expose = token_exposes || global_exposes;
        for (unsupported, selected) in [
            ("lookup", record.lookup == Some(true)),
            ("groovy", record.groovy == Some(true)),
            ("maxFetchSize", record.max_fetch_size.is_some()),
            ("dataviz", record.dataviz == Some(true)),
            (
                "hooks",
                record.hooks.as_ref().is_some_and(|hooks| !hooks.is_empty()),
            ),
        ] {
            if selected {
                return Err(AuthorizationError::UnsupportedPolicy(unsupported.into()).into());
            }
        }
        let mut constraints = IndexMap::new();
        for (name, text) in record.labels.into_iter().flatten() {
            if !RESERVED.contains(&name.as_str()) {
                ValueSelector::parse(&text)
                    .map_err(|source| AuthorizationError::InvalidSelector(Box::new(source)))?;
                constraints.insert(name, Constraint::Selector(text));
            }
        }
        for (name, identifiers, field) in [
            (".owner", &record.owners, "owner"),
            (".producer", &record.producers, "producer"),
        ] {
            if !identifiers.is_empty() {
                let values = identifiers
                    .iter()
                    .map(|bytes| uuid(bytes, field))
                    .collect::<Result<Vec<_>>>()?;
                constraints.insert(name.into(), Constraint::Values(values));
            }
        }
        if !record.apps.is_empty() {
            constraints.insert(".app".into(), Constraint::Values(record.apps));
        }
        Ok(Self {
            scope: LabelScope { constraints },
            expose,
            operation,
        })
    }
}

pub(crate) fn write_principal(
    stack: &Stack,
    token: &str,
    operation: WriteOperation,
) -> Result<Option<WritePrincipal>> {
    stack
        .datastore_token_resolver()
        .map(|resolver| WritePrincipal::authorize(resolver.as_ref(), token, operation))
        .transpose()
}

impl fmt::Debug for WritePrincipal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Identifiers and token label values are private, including in diagnostic formatting.
        formatter
            .debug_struct("WritePrincipal")
            .finish_non_exhaustive()
    }
}

impl WritePrincipal {
    /// Authenticate a write token for an operation without inspecting input or contacting storage.
    /// Unsupported policies fail closed; decoder and policy failures retain typed causes.
    ///
    /// # Errors
    /// Invalid, expired, revoked or wrong-kind tokens, denied operations, unsupported policies,
    /// malformed identifiers, or delegated deletion.
    pub fn authorize(
        resolver: &dyn DatastoreTokenResolver,
        token: &str,
        operation: WriteOperation,
    ) -> Result<Self> {
        let record = resolver.write_token(token)?;
        let token_exposes = policies(record.attributes.as_ref(), operation.name())?;
        let global_exposes = resolver.expose_owner_producer();
        let expose = token_exposes || global_exposes;
        if record.lookup == Some(true)
            || record
                .indices
                .as_ref()
                .is_some_and(|indices| !indices.is_empty())
            || record.app_name.is_empty()
        {
            return Err(AuthorizationError::UnsupportedPolicy(
                "lookup, indices or empty application".into(),
            )
            .into());
        }
        let owner = uuid(&record.owner_id, "owner")?;
        let producer = uuid(&record.producer_id, "producer")?;
        if operation == WriteOperation::Delete && owner != producer {
            return Err(AuthorizationError::DelegatedDelete.into());
        }
        let mut labels = record.labels.unwrap_or_else(IndexMap::new);
        labels.retain(|name, _| !RESERVED.contains(&name.as_str()));
        if operation == WriteOperation::Delete
            && labels
                .values()
                .chain(std::iter::once(&record.app_name))
                .any(|value| value.is_empty() || value.starts_with(['=', '~']))
        {
            // Java DELETE treats these token values as selectors, unlike literal write stamping.
            return Err(
                AuthorizationError::UnsupportedPolicy("delete token selectors".into()).into(),
            );
        }
        Ok(Self {
            labels,
            owner,
            producer,
            application: record.app_name,
            expose,
            operation,
        })
    }

    /// Override caller labels with literal token labels, then force the validated identity.
    /// This mutates only the metadata supplied by the caller, never a stored token record.
    pub fn stamp(&self, metadata: &mut Metadata) {
        metadata.labels.extend(self.labels.clone());
        metadata.labels.insert(".owner".into(), self.owner.clone());
        metadata
            .labels
            .insert(".producer".into(), self.producer.clone());
        metadata
            .labels
            .insert(".app".into(), self.application.clone());
    }

    fn require_delete(&self) -> Result<()> {
        if self.operation != WriteOperation::Delete {
            return Err(AuthorizationError::Forbidden("DELETE").into());
        }
        Ok(())
    }

    /// Preview a deletion under this DELETE grant and redact the owned result. Limits apply to
    /// the full unredacted metadata, not just output. Directory lookup allocation/work may be
    /// unbounded: the datastore's scoped directory API returns a complete vector.
    pub fn preview_delete(
        &self,
        datastore: &dyn Datastore,
        selectors: &mut [Selector],
        limits: DeleteLimits,
    ) -> std::result::Result<Vec<Metadata>, BoundedDeleteError> {
        self.require_delete()?;
        let scope = self.delete_scope();
        scope.constrain_selectors(selectors);
        let mut metadata = datastore.find_scoped(selectors, &scope)?;
        limits.check(&metadata)?;
        for entry in &mut metadata {
            hide_identity(entry, self.expose);
        }
        Ok(metadata)
    }

    /// Delete a bounded, scoped selection, returning redacted owned metadata. The backend MUST
    /// enforce limits before mutation against the same selection under a lock/transaction;
    /// unsupported backends refuse, even when an earlier lookup might have found no matches.
    pub fn delete_bounded(
        &self,
        datastore: &dyn Datastore,
        request: &mut DeleteRequest,
        limits: DeleteLimits,
    ) -> std::result::Result<Vec<Metadata>, BoundedDeleteError> {
        self.require_delete()?;
        if request.range.is_some_and(|(start, end)| start > end) {
            return Err(BoundedDeleteError::InvalidRange);
        }
        let scope = self.delete_scope();
        scope.constrain_selectors(&mut request.selectors);
        let mut metadata = datastore.delete_scoped_bounded(request, &scope, limits)?;
        // Defend the output boundary too. A backend violating the pre-mutation contract cannot
        // be rolled back here; like the other storage APIs, implementations are trusted.
        limits.check(&metadata)?;
        for entry in &mut metadata {
            hide_identity(entry, self.expose);
        }
        Ok(metadata)
    }

    pub(crate) fn delete_scope(&self) -> LabelScope {
        let mut constraints: IndexMap<String, Constraint> = self
            .labels
            .iter()
            .map(|(name, value)| (name.clone(), Constraint::Values(vec![value.clone()])))
            .collect();
        constraints.insert(
            ".owner".into(),
            Constraint::Values(vec![self.owner.clone()]),
        );
        constraints.insert(
            ".app".into(),
            Constraint::Values(vec![self.application.clone()]),
        );
        LabelScope { constraints }
    }
}

pub(crate) fn hide_identity(metadata: &mut Metadata, expose: bool) {
    if !expose {
        metadata.labels.shift_remove(".owner");
        metadata.labels.shift_remove(".producer");
    }
}
