// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Warp 10 3.5.0 Quasar read and write token record codec.
//!
//! Decoding verifies the wrapping and keyed checksum, and rejects a token whose expiry is
//! strictly before the current time. `decode_*_unvalidated` performs the same integrity checks
//! without the expiry check, for callers that must inspect expired tokens and then apply
//! `ensure_unexpired_at` themselves. It is **not** token authorization: it does not check
//! revocation, policies, or access rights. The optional `*_with_trl` methods check a
//! caller-managed revocation snapshot, but do not load it automatically. Callers must apply
//! remaining authorization checks separately.
//! Treat keys and token strings as secrets, and avoid
//! exposing detailed decoding errors to untrusted clients. This is the legacy Quasar
//! construction, not a general-purpose AEAD or an independently audited security boundary.
//!
//! The decoder rejects non-canonical OPB64, invalid container types and overflowing
//! integers, and limits unknown-field nesting to 64 levels. These checks can reject
//! malformed inputs that a more permissive reference decoder accepts. Invalid UTF-8 in
//! strings is replaced lossily, duplicate map keys keep the last value, and authenticated
//! bytes after the Thrift struct are ignored. String maps retain wire order; matching another
//! encoder's exact output requires the same iteration order. Callers should limit token text
//! size before decoding: the codec does not impose a practical input or allocation limit.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::{ParseIntError, TryFromIntError};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, SystemTimeError, UNIX_EPOCH};

use indexmap::IndexMap;
use thiserror::Error;

use crate::encoding::{opb64_decode, opb64_encode};
use crate::functions::collections::{siphash24, siphash24_palindromic};
use crate::functions::crypto::{Kek, aes_unwrap, aes_wrap};

/// An insertion-ordered Thrift string map. Its order determines the encoded bytes.
pub type StringMap = IndexMap<String, String>;

/// The contents of a read token. Timestamps are milliseconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadToken {
    /// Issuance timestamp.
    pub issuance_timestamp: i64,
    /// Expiration timestamp, checked against the current time when decoding.
    pub expiry_timestamp: i64,
    /// Optional lookup flag.
    pub lookup: Option<bool>,
    /// Deprecated Groovy flag.
    pub groovy: Option<bool>,
    /// Deprecated maximum fetch size.
    pub max_fetch_size: Option<i64>,
    /// Application issuing the token.
    pub app_name: Option<String>,
    /// Applications accessible to the token.
    pub apps: Vec<String>,
    /// Owner identifiers, as opaque Thrift binary values.
    pub owners: Vec<Vec<u8>>,
    /// Producer identifiers, as opaque Thrift binary values.
    pub producers: Vec<Vec<u8>>,
    /// Billed identifier, as an opaque Thrift binary value.
    pub billed_id: Vec<u8>,
    /// Optional hooks.
    pub hooks: Option<StringMap>,
    /// Optional attributes.
    pub attributes: Option<StringMap>,
    /// Optional label selectors.
    pub labels: Option<StringMap>,
    /// Optional visualization flag.
    pub dataviz: Option<bool>,
}

impl ReadToken {
    /// Reject this token if its expiry is strictly before `now`, in Unix milliseconds.
    ///
    /// # Errors
    /// Returns [`QuasarError::Expired`] when `expiry_timestamp` is before `now`.
    pub fn ensure_unexpired_at(&self, now: i64) -> Result<()> {
        ensure_unexpired(self.expiry_timestamp, now)
    }
}

/// The contents of a write token. Timestamps are milliseconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteToken {
    /// Issuance timestamp.
    pub issuance_timestamp: i64,
    /// Expiration timestamp, checked against the current time when decoding.
    pub expiry_timestamp: i64,
    /// Optional lookup flag.
    pub lookup: Option<bool>,
    /// Producer identifier, as an opaque Thrift binary value.
    pub producer_id: Vec<u8>,
    /// Owner identifier, as an opaque Thrift binary value.
    pub owner_id: Vec<u8>,
    /// Application name.
    pub app_name: String,
    /// Optional indices.
    pub indices: Option<Vec<i64>>,
    /// Optional default labels.
    pub labels: Option<StringMap>,
    /// Optional attributes.
    pub attributes: Option<StringMap>,
}

impl WriteToken {
    /// Reject this token if its expiry is strictly before `now`, in Unix milliseconds.
    ///
    /// # Errors
    /// Returns [`QuasarError::Expired`] when `expiry_timestamp` is before `now`.
    pub fn ensure_unexpired_at(&self, now: i64) -> Result<()> {
        ensure_unexpired(self.expiry_timestamp, now)
    }
}

/// Failures to construct or use the Quasar record codec.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum QuasarError {
    /// AES keys must be 16, 24, or 32 bytes.
    #[error("invalid AES key length: {0}")]
    InvalidAesKeyLength(usize),
    /// The token is not valid OPB64 text.
    #[error("invalid token text")]
    Text(#[source] crate::Error),
    /// The token text has an incomplete or non-canonical encoding.
    #[error("non-canonical OPB64 token")]
    NonCanonicalText,
    /// AES unwrapping or padding validation failed.
    #[error("invalid token wrapping")]
    InvalidWrap,
    /// The wrapped token does not contain a checksum.
    #[error("truncated token checksum")]
    MissingChecksum,
    /// The token checksum did not match the supplied SipHash key.
    #[error("invalid token checksum")]
    InvalidChecksum,
    /// The token is present in the supplied revocation list.
    #[error("token revoked")]
    Revoked,
    /// The issuing application is revoked.
    #[error("application revoked")]
    ApplicationRevoked,
    /// The token expired or was issued before its application's refresh cutoff.
    #[error("token expired")]
    Expired,
    /// The system clock is before the Unix epoch.
    #[error("system clock is before the Unix epoch")]
    ClockBeforeEpoch(#[source] SystemTimeError),
    /// The current time in milliseconds does not fit in a signed 64-bit integer.
    #[error("current time does not fit in a token timestamp")]
    ClockOutOfRange(#[source] TryFromIntError),
    /// A required Thrift field was missing or had the wrong type.
    #[error("missing required token field: {0}")]
    MissingField(&'static str),
    /// The token type does not match the requested record kind.
    #[error("unexpected token type: {0}")]
    InvalidTokenType(i64),
    /// The compact protocol input is truncated.
    #[error("truncated compact protocol input")]
    Truncated,
    /// A compact protocol integer is too large or malformed.
    #[error("invalid compact protocol integer")]
    InvalidInteger,
    /// A compact protocol field or container has an invalid type.
    #[error("invalid compact protocol type: {0}")]
    InvalidType(u8),
    /// A compact protocol container type does not match the schema.
    #[error("unexpected compact protocol container type")]
    InvalidContainerType,
    /// A serialized field or container exceeds Thrift's signed 32-bit length limit.
    #[error("compact protocol length exceeds the limit")]
    LengthLimit,
    /// An unknown nested value exceeds the decoder's nesting limit.
    #[error("compact protocol nesting limit exceeded")]
    NestingLimit,
}

type Result<T> = std::result::Result<T, QuasarError>;

/// Errors parsing a TRL snapshot.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TrlError {
    /// A token hash must be exactly 16 characters long.
    #[error("line {line}: token hash has {length} characters, expected 16")]
    TokenHashLength {
        /// One-based line number.
        line: usize,
        /// Length of the trimmed entry, in bytes.
        length: usize,
    },
    /// A token hash must contain only hexadecimal digits.
    #[error("line {line}: invalid token hash digits")]
    TokenHashDigits {
        /// One-based line number.
        line: usize,
        /// The underlying integer parse failure.
        #[source]
        source: ParseIntError,
    },
    /// The timestamp of a file named like a TRL file does not fit in a signed 64-bit integer.
    #[error("TRL file name {name}: invalid timestamp")]
    FileTimestamp {
        /// The offending file name.
        name: String,
        /// The underlying integer parse failure.
        #[source]
        source: ParseIntError,
    },
    /// The directory contains no file named like a TRL file.
    #[error("no TRL file in {}", path.display())]
    NoFiles {
        /// The scanned directory.
        path: PathBuf,
    },
    /// A directory or file could not be read.
    #[error("cannot read {}", path.display())]
    Io {
        /// The directory or file path.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },
    /// A selected TRL file has a malformed entry.
    #[error("invalid TRL file {}", path.display())]
    File {
        /// The malformed file.
        path: PathBuf,
        /// The entry error, with a line number relative to that file.
        #[source]
        source: Box<TrlError>,
    },
}

/// Split a raw 16-byte SipHash key into its big-endian words.
fn key_words(key: &[u8; 16]) -> (u64, u64) {
    let (first, second) = key.split_at(8);
    let mut k0 = [0; 8];
    let mut k1 = [0; 8];
    k0.copy_from_slice(first);
    k1.copy_from_slice(second);
    (u64::from_be_bytes(k0), u64::from_be_bytes(k1))
}

/// Split a file name matching the reference pattern
/// `^([a-zA-Z0-9_-]*)\.(read|write|full)\.([0-9]*)-([a-f0-9]{32})\.trl$` into warp, type and
/// timestamp text.
fn split_trl_name(name: &str) -> Option<(&str, &str, &str)> {
    let (head, digest) = name.strip_suffix(".trl")?.rsplit_once('-')?;
    let digest_ok = digest.len() == 32
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let mut parts = head.split('.');
    let (warp, kind, stamp) = (parts.next()?, parts.next()?, parts.next()?);
    let warp_ok = warp
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let valid = digest_ok
        && parts.next().is_none()
        && warp_ok
        && matches!(kind, "read" | "write" | "full")
        && stamp.bytes().all(|b| b.is_ascii_digit());
    valid.then_some((warp, kind, stamp))
}

/// A caller-managed snapshot of revoked tokens, applications and refresh cutoffs.
///
/// Applications are identified, as in Warp 10, by the keyed SipHash-2-4 of their UTF-8 name
/// under the `SIPHASH_APPID` key, with the empty name mapping to zero.
/// [`TokenRevocationList::load_directory`] reads a directory once; callers decide when to reload
/// it and must reapply any caller-managed refresh cutoffs to the new snapshot.
#[derive(Clone)]
pub struct TokenRevocationList {
    app_key: (u64, u64),
    hashes: HashSet<u64>,
    applications: HashSet<u64>,
    refresh_after: HashMap<u64, i64>,
}

// The application key is secret material, so it is kept out of `Debug` output.
impl std::fmt::Debug for TokenRevocationList {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TokenRevocationList")
            .field("hashes", &self.hashes.len())
            .field("applications", &self.applications.len())
            .field("refresh_after", &self.refresh_after.len())
            .finish_non_exhaustive()
    }
}

impl TokenRevocationList {
    /// Create an empty list using the raw, big-endian application SipHash key.
    #[must_use]
    pub fn new(app_key: &[u8; 16]) -> Self {
        Self {
            app_key: key_words(app_key),
            hashes: HashSet::new(),
            applications: HashSet::new(),
            refresh_after: HashMap::new(),
        }
    }

    /// Compute the Warp 10 application id: SipHash-2-4 of the UTF-8 name, or zero if empty.
    #[must_use]
    pub fn application_hash(&self, application: &str) -> u64 {
        if application.is_empty() {
            return 0;
        }
        siphash24(self.app_key.0, self.app_key.1, application.as_bytes())
    }

    /// Parse token hashes and `+application` entries, skipping blank lines and comments.
    /// Application entries are hashed with `app_key`, as the reference loader does.
    ///
    /// # Errors
    /// Rejects malformed hashes; unlike the reference, hashes must be exactly 16 hex digits.
    pub fn parse(text: &str, app_key: &[u8; 16]) -> std::result::Result<Self, TrlError> {
        let mut list = Self::new(app_key);
        list.add_entries(text)?;
        Ok(list)
    }

    /// Load a snapshot from a directory of Warp 10 `<warp>.<read|write|full>.<timestamp>-<md5>.trl`
    /// files, once. As in the Warp 10 3.5.0 loader, only the file with the greatest timestamp
    /// (the first by name on a tie) is read for each `<warp>.<type>` pair, and every selected file
    /// is merged. Other names are ignored.
    ///
    /// Differences from the reference, which logs a failing file and keeps going or keeps the
    /// previous list: any unreadable or malformed selected file, or a directory with no TRL file,
    /// is an error and no partial snapshot is returned. Callers must handle errors and stale
    /// snapshots appropriately. The md5 in the name is not verified, and there is no periodic
    /// reload or change detection.
    ///
    /// # Errors
    /// Returns [`TrlError`] on I/O failure, a file timestamp out of range, a malformed entry, or
    /// when no file matches.
    pub fn load_directory(
        directory: impl AsRef<Path>,
        app_key: &[u8; 16],
    ) -> std::result::Result<Self, TrlError> {
        let directory = directory.as_ref();
        let io_error = |path: &Path| {
            let path = path.to_path_buf();
            move |source| TrlError::Io { path, source }
        };
        let mut names = Vec::new();
        for entry in std::fs::read_dir(directory).map_err(io_error(directory))? {
            let entry = entry.map_err(io_error(directory))?;
            // A name that is not valid UTF-8 cannot match the ASCII pattern, so the lossy form is
            // never used to open a file.
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        let mut latest: BTreeMap<(&str, &str), (i64, &str)> = BTreeMap::new();
        for name in &names {
            let Some((warp, kind, stamp)) = split_trl_name(name) else {
                continue;
            };
            let timestamp = stamp
                .parse::<i64>()
                .map_err(|source| TrlError::FileTimestamp {
                    name: name.clone(),
                    source,
                })?;
            let current = latest.entry((warp, kind)).or_insert((timestamp, name));
            if timestamp > current.0 {
                *current = (timestamp, name);
            }
        }
        if latest.is_empty() {
            return Err(TrlError::NoFiles {
                path: directory.to_path_buf(),
            });
        }
        let mut list = Self::new(app_key);
        for (_, name) in latest.into_values() {
            let path = directory.join(name);
            let text = std::fs::read_to_string(&path).map_err(io_error(&path))?;
            list.add_entries(&text).map_err(|source| TrlError::File {
                path,
                source: Box::new(source),
            })?;
        }
        Ok(list)
    }

    fn add_entries(&mut self, text: &str) -> std::result::Result<(), TrlError> {
        // Java BufferedReader recognizes bare CR as well as LF and CRLF.
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        for (index, raw) in normalized.lines().enumerate() {
            let line = index + 1;
            let entry = raw.trim_matches(|character: char| character <= ' ');
            if entry.is_empty() || entry.starts_with('#') {
                continue;
            }
            if let Some(application) = entry.strip_prefix('+') {
                self.applications.insert(self.application_hash(application));
                continue;
            }
            if entry.len() != 16 {
                return Err(TrlError::TokenHashLength {
                    line,
                    length: entry.len(),
                });
            }
            let hash = u64::from_str_radix(entry, 16)
                .map_err(|source| TrlError::TokenHashDigits { line, source })?;
            self.hashes.insert(hash);
        }
        Ok(())
    }

    /// Set the issuance cutoff in Unix milliseconds for an application, replacing any prior cutoff.
    /// The reference checks cutoffs but does not populate them from TRL files.
    pub fn set_application_refresh(&mut self, application: &str, cutoff: i64) {
        self.refresh_after
            .insert(self.application_hash(application), cutoff);
    }

    fn ensure_issuer_accepted(&self, application: &str, issuance: i64) -> Result<()> {
        let id = self.application_hash(application);
        if self
            .refresh_after
            .get(&id)
            .is_some_and(|&cutoff| issuance < cutoff)
        {
            return Err(QuasarError::Expired);
        }
        if self.applications.contains(&id) {
            return Err(QuasarError::ApplicationRevoked);
        }
        Ok(())
    }
}

/// Codec configured with the token AES key and the 16-byte SipHash key.
///
/// The codec authenticates record bytes and checks expiry, but does not authorize requests.
pub struct QuasarCodec {
    kek: Kek,
    sip_key: (u64, u64),
}

impl std::fmt::Debug for QuasarCodec {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("QuasarCodec")
            .finish_non_exhaustive()
    }
}

impl QuasarCodec {
    /// Construct a codec using the raw AES key and the raw, big-endian SipHash key.
    ///
    /// # Errors
    /// Returns [`QuasarError::InvalidAesKeyLength`] unless the AES key is 16, 24, or 32 bytes.
    pub fn new(aes_key: &[u8], sip_key: &[u8; 16]) -> Result<Self> {
        let kek = Kek::new(aes_key).ok_or(QuasarError::InvalidAesKeyLength(aes_key.len()))?;
        Ok(Self {
            kek,
            sip_key: key_words(sip_key),
        })
    }

    /// Encode a read token as Warp 10 OPB64 text.
    ///
    /// # Errors
    /// Returns an error if a field is too large for compact Thrift.
    pub fn encode_read(&self, token: &ReadToken) -> Result<String> {
        let mut writer = Writer::default();
        writer.i64_field(1, token.issuance_timestamp);
        writer.i64_field(2, token.expiry_timestamp);
        writer.integer_field(3, 5, 1);
        writer.optional_bool(4, token.lookup);
        writer.optional_bool(5, token.groovy);
        if let Some(value) = token.max_fetch_size {
            writer.i64_field(6, value);
        }
        if let Some(value) = &token.app_name {
            writer.binary_field(7, value.as_bytes())?;
        }
        writer.binary_list_field(8, token.apps.iter().map(String::as_bytes), token.apps.len())?;
        writer.binary_list_field(
            9,
            token.owners.iter().map(Vec::as_slice),
            token.owners.len(),
        )?;
        writer.binary_list_field(
            10,
            token.producers.iter().map(Vec::as_slice),
            token.producers.len(),
        )?;
        writer.binary_field(11, &token.billed_id)?;
        writer.optional_map(12, token.hooks.as_ref())?;
        writer.optional_map(13, token.attributes.as_ref())?;
        writer.optional_map(14, token.labels.as_ref())?;
        writer.optional_bool(100, token.dataviz);
        writer.out.push(0);
        Ok(self.wrap(&writer.out))
    }

    /// Encode a write token as Warp 10 OPB64 text.
    ///
    /// # Errors
    /// Returns an error if a field is too large for compact Thrift.
    pub fn encode_write(&self, token: &WriteToken) -> Result<String> {
        let mut writer = Writer::default();
        writer.i64_field(1, token.issuance_timestamp);
        writer.i64_field(2, token.expiry_timestamp);
        writer.integer_field(3, 5, 2);
        writer.optional_bool(4, token.lookup);
        writer.binary_field(5, &token.producer_id)?;
        writer.binary_field(6, &token.owner_id)?;
        writer.binary_field(7, token.app_name.as_bytes())?;
        if let Some(indices) = &token.indices {
            writer.field(8, 9);
            writer.list_header(indices.len(), 6)?;
            for value in indices {
                writer.signed(*value);
            }
        }
        writer.optional_map(9, token.labels.as_ref())?;
        writer.optional_map(10, token.attributes.as_ref())?;
        writer.out.push(0);
        Ok(self.wrap(&writer.out))
    }

    /// Decode and integrity-check a read token without checking its expiry.
    ///
    /// The fields are authenticated, but the token may be expired. Callers must apply
    /// [`ReadToken::ensure_unexpired_at`] before trusting it. This is not authorization.
    ///
    /// # Errors
    /// Returns an error for invalid text, wrapping, checksum, or read-token record.
    pub fn decode_read_unvalidated(&self, text: &str) -> Result<ReadToken> {
        let data = self.unwrap_payload(text)?;
        read_token(&data)
    }

    /// Decode and integrity-check a write token without checking its expiry.
    ///
    /// The fields are authenticated, but the token may be expired. Callers must apply
    /// [`WriteToken::ensure_unexpired_at`] before trusting it. This is not authorization.
    ///
    /// # Errors
    /// Returns an error for invalid text, wrapping, checksum, or write-token record.
    pub fn decode_write_unvalidated(&self, text: &str) -> Result<WriteToken> {
        let data = self.unwrap_payload(text)?;
        write_token(&data)
    }

    /// Decode and integrity-check a read token, then reject it if expired.
    ///
    /// This is not authorization: it does not check issuance, revocation, policies, or rights.
    ///
    /// # Errors
    /// Returns an error for invalid text, wrapping, checksum, or read-token record, an
    /// unavailable or out-of-range system time, or [`QuasarError::Expired`] when expiry
    /// is strictly before the current time.
    pub fn decode_read(&self, text: &str) -> Result<ReadToken> {
        let token = self.decode_read_unvalidated(text)?;
        token.ensure_unexpired_at(now_millis()?)?;
        Ok(token)
    }

    /// Decode and integrity-check a write token, then reject it if expired.
    ///
    /// This is not authorization: it does not check issuance, revocation, policies, or rights.
    ///
    /// # Errors
    /// Returns an error for invalid text, wrapping, checksum, or write-token record, an
    /// unavailable or out-of-range system time, or [`QuasarError::Expired`] when expiry
    /// is strictly before the current time.
    pub fn decode_write(&self, text: &str) -> Result<WriteToken> {
        let token = self.decode_write_unvalidated(text)?;
        token.ensure_unexpired_at(now_millis()?)?;
        Ok(token)
    }

    /// Compute the Warp 10 palindromic SipHash of the token text for a TRL entry.
    #[must_use]
    pub fn token_revocation_hash(&self, text: &str) -> u64 {
        siphash24_palindromic(self.sip_key, text.as_bytes())
    }

    /// Decode a read token and check token revocation, expiry, refresh and application revocation.
    /// This is not authorization; policies and access rights are not checked.
    ///
    /// # Errors
    /// Returns a revocation, expiry, clock, or decoding error.
    pub fn decode_read_with_trl(
        &self,
        text: &str,
        list: &TokenRevocationList,
    ) -> Result<ReadToken> {
        self.ensure_not_revoked(text, list)?;
        let token = self.decode_read(text)?;
        list.ensure_issuer_accepted(
            token.app_name.as_deref().unwrap_or(""),
            token.issuance_timestamp,
        )?;
        Ok(token)
    }

    /// Decode a write token and check token revocation, expiry, refresh and application revocation.
    /// This is not authorization; policies and access rights are not checked.
    ///
    /// # Errors
    /// Returns a revocation, expiry, clock, or decoding error.
    pub fn decode_write_with_trl(
        &self,
        text: &str,
        list: &TokenRevocationList,
    ) -> Result<WriteToken> {
        self.ensure_not_revoked(text, list)?;
        let token = self.decode_write(text)?;
        list.ensure_issuer_accepted(&token.app_name, token.issuance_timestamp)?;
        Ok(token)
    }

    fn ensure_not_revoked(&self, text: &str, list: &TokenRevocationList) -> Result<()> {
        if list.hashes.contains(&self.token_revocation_hash(text)) {
            return Err(QuasarError::Revoked);
        }
        Ok(())
    }

    fn wrap(&self, data: &[u8]) -> String {
        let checksum = siphash24_palindromic(self.sip_key, data);
        let mut payload = Vec::with_capacity(8 + data.len());
        payload.extend_from_slice(&checksum.to_be_bytes());
        payload.extend_from_slice(data);
        opb64_encode(&aes_wrap(&self.kek, &payload))
    }

    fn unwrap_payload(&self, text: &str) -> Result<Vec<u8>> {
        let wrapped = opb64_decode(text).map_err(QuasarError::Text)?;
        if opb64_encode(&wrapped) != text {
            return Err(QuasarError::NonCanonicalText);
        }
        let payload = aes_unwrap(&self.kek, &wrapped).ok_or(QuasarError::InvalidWrap)?;
        let (checksum, data) = payload
            .split_at_checked(8)
            .ok_or(QuasarError::MissingChecksum)?;
        let computed = siphash24_palindromic(self.sip_key, data).to_be_bytes();
        if checksum
            .iter()
            .zip(computed)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b))
            != 0
        {
            return Err(QuasarError::InvalidChecksum);
        }
        Ok(data.to_vec())
    }
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    last_id: i16,
}

impl Writer {
    fn varint(&mut self, mut value: u64) {
        while value >= 128 {
            self.out.push(value.to_le_bytes()[0] | 0x80);
            value >>= 7;
        }
        self.out.push(value.to_le_bytes()[0]);
    }

    fn signed(&mut self, value: i64) {
        self.varint(u64::from_ne_bytes(
            ((value << 1) ^ (value >> 63)).to_ne_bytes(),
        ));
    }

    fn field(&mut self, id: i16, kind: u8) {
        let delta = id - self.last_id;
        if (1..=15).contains(&delta) {
            self.out.push((delta.to_le_bytes()[0] << 4) | kind);
        } else {
            self.out.push(kind);
            self.signed(i64::from(id));
        }
        self.last_id = id;
    }

    fn integer_field(&mut self, id: i16, kind: u8, value: i64) {
        self.field(id, kind);
        self.signed(value);
    }

    fn i64_field(&mut self, id: i16, value: i64) {
        self.integer_field(id, 6, value);
    }

    fn optional_bool(&mut self, id: i16, value: Option<bool>) {
        if let Some(flag) = value {
            self.field(id, if flag { 1 } else { 2 });
        }
    }

    fn length(&mut self, len: usize) -> Result<()> {
        let size = u32::try_from(len).map_err(|_| QuasarError::LengthLimit)?;
        if size > i32::MAX as u32 {
            return Err(QuasarError::LengthLimit);
        }
        self.varint(u64::from(size));
        Ok(())
    }

    fn binary(&mut self, value: &[u8]) -> Result<()> {
        self.length(value.len())?;
        self.out.extend_from_slice(value);
        Ok(())
    }

    fn binary_field(&mut self, id: i16, value: &[u8]) -> Result<()> {
        self.field(id, 8);
        self.binary(value)
    }

    fn list_header(&mut self, len: usize, kind: u8) -> Result<()> {
        if len < 15 {
            self.out
                .push((u8::try_from(len).map_err(|_| QuasarError::LengthLimit)? << 4) | kind);
        } else {
            self.out.push(0xf0 | kind);
            self.length(len)?;
        }
        Ok(())
    }

    fn binary_list_field<'a>(
        &mut self,
        id: i16,
        items: impl Iterator<Item = &'a [u8]>,
        len: usize,
    ) -> Result<()> {
        self.field(id, 9);
        self.list_header(len, 8)?;
        for item in items {
            self.binary(item)?;
        }
        Ok(())
    }

    fn optional_map(&mut self, id: i16, map: Option<&StringMap>) -> Result<()> {
        if let Some(entries) = map {
            self.field(id, 11);
            self.length(entries.len())?;
            if !entries.is_empty() {
                self.out.push(0x88);
            }
            for (key, value) in entries {
                self.binary(key.as_bytes())?;
                self.binary(value.as_bytes())?;
            }
        }
        Ok(())
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or(QuasarError::LengthLimit)?;
        let value = self
            .bytes
            .get(self.pos..end)
            .ok_or(QuasarError::Truncated)?;
        self.pos = end;
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn varint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = self.byte()?;
            if shift == 63 && byte > 1 {
                return Err(QuasarError::InvalidInteger);
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(QuasarError::InvalidInteger)
    }

    fn signed(&mut self) -> Result<i64> {
        let value = self.varint()?;
        Ok(i64::from_ne_bytes(
            ((value >> 1) ^ (0u64.wrapping_sub(value & 1))).to_ne_bytes(),
        ))
    }

    fn length(&mut self) -> Result<usize> {
        let value = self.varint()?;
        if value > i32::MAX as u64 {
            return Err(QuasarError::LengthLimit);
        }
        usize::try_from(value).map_err(|_| QuasarError::LengthLimit)
    }

    fn binary(&mut self) -> Result<Vec<u8>> {
        let len = self.length()?;
        Ok(self.take(len)?.to_vec())
    }

    fn string(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.binary()?).into_owned())
    }

    fn field(&mut self, last_id: &mut i16) -> Result<Option<(i16, u8)>> {
        let header = self.byte()?;
        if header == 0 {
            return Ok(None);
        }
        let kind = header & 15;
        if !(1..=12).contains(&kind) {
            return Err(QuasarError::InvalidType(kind));
        }
        let delta = header >> 4;
        let id = if delta == 0 {
            i16::try_from(self.signed()?).map_err(|_| QuasarError::InvalidInteger)?
        } else {
            last_id
                .checked_add(i16::from(delta))
                .ok_or(QuasarError::InvalidInteger)?
        };
        *last_id = id;
        Ok(Some((id, kind)))
    }

    fn list_header(&mut self) -> Result<(usize, u8)> {
        let header = self.byte()?;
        let kind = header & 15;
        if !(1..=12).contains(&kind) {
            return Err(QuasarError::InvalidType(kind));
        }
        let len = if header >> 4 == 15 {
            self.length()?
        } else {
            usize::from(header >> 4)
        };
        // Every collection element occupies at least one byte, including an empty struct.
        if len > self.bytes.len() - self.pos {
            return Err(QuasarError::Truncated);
        }
        Ok((len, kind))
    }

    fn map_header(&mut self) -> Result<(usize, u8, u8)> {
        let len = self.length()?;
        if len == 0 {
            return Ok((0, 0, 0));
        }
        let kinds = self.byte()?;
        let key = kinds >> 4;
        let value = kinds & 15;
        if !(1..=12).contains(&key) {
            return Err(QuasarError::InvalidType(key));
        }
        if !(1..=12).contains(&value) {
            return Err(QuasarError::InvalidType(value));
        }
        if len > (self.bytes.len() - self.pos) / 2 {
            return Err(QuasarError::Truncated);
        }
        Ok((len, key, value))
    }

    fn binaries(&mut self) -> Result<Vec<Vec<u8>>> {
        let (len, kind) = self.list_header()?;
        if kind != 8 {
            return Err(QuasarError::InvalidContainerType);
        }
        let mut result = Vec::new();
        for _ in 0..len {
            result.push(self.binary()?);
        }
        Ok(result)
    }

    fn strings(&mut self) -> Result<Vec<String>> {
        let (len, kind) = self.list_header()?;
        if kind != 8 {
            return Err(QuasarError::InvalidContainerType);
        }
        let mut result = Vec::new();
        for _ in 0..len {
            result.push(self.string()?);
        }
        Ok(result)
    }

    fn integers(&mut self) -> Result<Vec<i64>> {
        let (len, kind) = self.list_header()?;
        if kind != 6 {
            return Err(QuasarError::InvalidContainerType);
        }
        let mut result = Vec::new();
        for _ in 0..len {
            result.push(self.signed()?);
        }
        Ok(result)
    }

    fn map(&mut self) -> Result<StringMap> {
        let (len, key, value) = self.map_header()?;
        if len != 0 && (key != 8 || value != 8) {
            return Err(QuasarError::InvalidContainerType);
        }
        let mut result = StringMap::new();
        for _ in 0..len {
            result.insert(self.string()?, self.string()?);
        }
        Ok(result)
    }

    fn skip(&mut self, kind: u8, in_field: bool, depth: usize) -> Result<()> {
        if depth > 64 {
            return Err(QuasarError::NestingLimit);
        }
        match kind {
            1 | 2 if in_field => (),
            1..=3 => {
                self.byte()?;
            }
            4..=6 => {
                self.varint()?;
            }
            7 => {
                self.take(8)?;
            }
            8 => {
                let len = self.length()?;
                self.take(len)?;
            }
            9 | 10 => {
                let (len, element) = self.list_header()?;
                for _ in 0..len {
                    self.skip(element, false, depth + 1)?;
                }
            }
            11 => {
                let (len, key, value) = self.map_header()?;
                for _ in 0..len {
                    self.skip(key, false, depth + 1)?;
                    self.skip(value, false, depth + 1)?;
                }
            }
            12 => {
                let mut last_id = 0;
                while let Some((_, field_kind)) = self.field(&mut last_id)? {
                    self.skip(field_kind, true, depth + 1)?;
                }
            }
            _ => return Err(QuasarError::InvalidType(kind)),
        }
        Ok(())
    }
}

fn now_millis() -> Result<i64> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(QuasarError::ClockBeforeEpoch)?;
    i64::try_from(elapsed.as_millis()).map_err(QuasarError::ClockOutOfRange)
}

fn ensure_unexpired(expiry: i64, now: i64) -> Result<()> {
    if expiry < now {
        return Err(QuasarError::Expired);
    }
    Ok(())
}

fn required<T>(value: Option<T>, name: &'static str) -> Result<T> {
    value.ok_or(QuasarError::MissingField(name))
}

fn check_type(value: Option<i64>, expected: i64) -> Result<()> {
    let actual = required(value, "tokenType")?;
    if actual != expected {
        return Err(QuasarError::InvalidTokenType(actual));
    }
    Ok(())
}

fn read_token(data: &[u8]) -> Result<ReadToken> {
    let mut reader = Reader::new(data);
    let mut last_id = 0;
    let (mut issuance, mut expiry, mut token_type) = (None, None, None);
    let (mut lookup, mut groovy, mut max_fetch, mut app_name) = (None, None, None, None);
    let (mut apps, mut owners, mut producers, mut billed) = (None, None, None, None);
    let (mut hooks, mut attributes, mut labels, mut dataviz) = (None, None, None, None);
    while let Some((id, kind)) = reader.field(&mut last_id)? {
        match (id, kind) {
            (1, 6) => issuance = Some(reader.signed()?),
            (2, 6) => expiry = Some(reader.signed()?),
            (3, 5) => token_type = Some(reader.signed()?),
            (4, 1 | 2) => lookup = Some(kind == 1),
            (5, 1 | 2) => groovy = Some(kind == 1),
            (6, 6) => max_fetch = Some(reader.signed()?),
            (7, 8) => app_name = Some(reader.string()?),
            (8, 9) => apps = Some(reader.strings()?),
            (9, 9) => owners = Some(reader.binaries()?),
            (10, 9) => producers = Some(reader.binaries()?),
            (11, 8) => billed = Some(reader.binary()?),
            (12, 11) => hooks = Some(reader.map()?),
            (13, 11) => attributes = Some(reader.map()?),
            (14, 11) => labels = Some(reader.map()?),
            (100, 1 | 2) => dataviz = Some(kind == 1),
            _ => reader.skip(kind, true, 0)?,
        }
    }
    check_type(token_type, 1)?;
    Ok(ReadToken {
        issuance_timestamp: required(issuance, "issuanceTimestamp")?,
        expiry_timestamp: required(expiry, "expiryTimestamp")?,
        lookup,
        groovy,
        max_fetch_size: max_fetch,
        app_name,
        apps: required(apps, "apps")?,
        owners: required(owners, "owners")?,
        producers: required(producers, "producers")?,
        billed_id: required(billed, "billedId")?,
        hooks,
        attributes,
        labels,
        dataviz,
    })
}

fn write_token(data: &[u8]) -> Result<WriteToken> {
    let mut reader = Reader::new(data);
    let mut last_id = 0;
    let (mut issuance, mut expiry, mut token_type, mut lookup) = (None, None, None, None);
    let (mut producer, mut owner, mut app_name) = (None, None, None);
    let (mut indices, mut labels, mut attributes) = (None, None, None);
    while let Some((id, kind)) = reader.field(&mut last_id)? {
        match (id, kind) {
            (1, 6) => issuance = Some(reader.signed()?),
            (2, 6) => expiry = Some(reader.signed()?),
            (3, 5) => token_type = Some(reader.signed()?),
            (4, 1 | 2) => lookup = Some(kind == 1),
            (5, 8) => producer = Some(reader.binary()?),
            (6, 8) => owner = Some(reader.binary()?),
            (7, 8) => app_name = Some(reader.string()?),
            (8, 9) => indices = Some(reader.integers()?),
            (9, 11) => labels = Some(reader.map()?),
            (10, 11) => attributes = Some(reader.map()?),
            _ => reader.skip(kind, true, 0)?,
        }
    }
    check_type(token_type, 2)?;
    Ok(WriteToken {
        issuance_timestamp: required(issuance, "issuanceTimestamp")?,
        expiry_timestamp: required(expiry, "expiryTimestamp")?,
        lookup,
        producer_id: required(producer, "producerId")?,
        owner_id: required(owner, "ownerId")?,
        app_name: required(app_name, "appName")?,
        indices,
        labels,
        attributes,
    })
}
