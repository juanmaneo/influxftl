// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Warp 10-compatible secure-script encoding for `SECURE`, `UNSECURE` and `EVALSECURE`.

use std::fmt;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::encoding::{hex_decode, opb64_decode, opb64_encode};
use crate::error::{Error, IoFailure, Result};
use crate::functions::compression::{gzip_bytes, ungzip_bytes};
use crate::functions::crypto::{Kek, aes_unwrap, aes_wrap};
use crate::functions::strings::base64_decode;
use crate::stack::{SecureCodec, SecureScript};
use crate::thrift::{SecureScriptPayload, deserialize_secure_script, serialize_secure_script};

/// Warp 10 configuration property containing the AES key used to wrap secure scripts.
pub const AES_SCRIPTS_PROPERTY: &str = "warp.aes.scripts";

/// Legacy influxftl alias for [`AES_SCRIPTS_PROPERTY`].
///
/// Hosts should prefer the Warp 10 property when both are configured.
pub const AES_SECURE_SCRIPTS_PROPERTY: &str = "warp.aes.securescripts";

/// An invalid secure-script AES key configuration value.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SecureScriptKeyError {
    /// The key is not prefixed with `hex:` or `base64:`.
    #[error("secure-script AES key must use a hex: or base64: prefix")]
    UnsupportedEncoding,
    /// The hexadecimal key has invalid digits.
    #[error("secure-script AES key is not valid hexadecimal")]
    Hex(#[source] Error),
    /// The Base64 key has invalid characters or padding.
    #[error("secure-script AES key is not valid Base64")]
    Base64(#[source] Error),
    /// The decoded key is not 16, 24 or 32 bytes long.
    #[error("secure-script AES key must be 128, 192 or 256 bits (got {length} bytes)")]
    InvalidKeyLength {
        /// The number of decoded key bytes.
        length: usize,
    },
}

/// A Warp 10-compatible Compact-Thrift/GZIP/AES/OPB64 secure-script codec.
///
/// The AES key is the wrapping key configured by `warp.aes.scripts`; the logical key in
/// `SECUREKEY` is stored separately in the encrypted payload.
pub struct WarpSecureCodec {
    kek: Kek,
}

impl fmt::Debug for WarpSecureCodec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WarpSecureCodec")
            .field("key_configured", &true)
            .finish()
    }
}

impl WarpSecureCodec {
    /// Build a codec from Warp 10's `hex:` or `base64:` key configuration format.
    ///
    /// # Errors
    ///
    /// The key uses an unsupported encoding, cannot be decoded, or is not 128, 192 or 256 bits.
    pub fn from_config_value(value: &str) -> std::result::Result<Self, SecureScriptKeyError> {
        let decoded_key = if let Some(hex_value) = value.strip_prefix("hex:") {
            hex_decode(hex_value).map_err(SecureScriptKeyError::Hex)?
        } else if let Some(base64_value) = value.strip_prefix("base64:") {
            base64_decode(base64_value, false).map_err(SecureScriptKeyError::Base64)?
        } else {
            return Err(SecureScriptKeyError::UnsupportedEncoding);
        };
        let key_length = decoded_key.len();
        let kek = Kek::new(&decoded_key)
            .ok_or(SecureScriptKeyError::InvalidKeyLength { length: key_length })?;
        Ok(Self { kek })
    }

    /// Build a codec from raw AES key bytes.
    ///
    /// # Errors
    ///
    /// The key is not 16, 24 or 32 bytes long.
    pub fn from_key(key: &[u8]) -> std::result::Result<Self, SecureScriptKeyError> {
        let kek =
            Kek::new(key).ok_or(SecureScriptKeyError::InvalidKeyLength { length: key.len() })?;
        Ok(Self { kek })
    }
}

impl SecureCodec for WarpSecureCodec {
    fn secure(&self, key: &str, script: &str) -> Result<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|source| {
                Error::with_cause(
                    "SECURE could not read the system clock.",
                    Error::from(IoFailure::from(io::Error::other(source))),
                )
            })?;
        let timestamp = i64::try_from(now.as_millis()).map_err(|source| {
            Error::with_cause(
                "SECURE timestamp is outside the supported range.",
                Error::from(IoFailure::from(io::Error::new(
                    io::ErrorKind::InvalidData,
                    source,
                ))),
            )
        })?;
        let script_bytes = script.as_bytes();
        let compressed_script =
            gzip_bytes(script_bytes).map_err(|source| Error::from(IoFailure::from(source)))?;
        let (payload_script, compressed) = if compressed_script.len() < script_bytes.len() {
            (compressed_script, true)
        } else {
            (script_bytes.to_vec(), false)
        };
        let payload = SecureScriptPayload {
            timestamp,
            key: key.to_owned(),
            script: payload_script,
            compressed,
        };
        let thrift = serialize_secure_script(&payload);
        let wrapped = aes_wrap(&self.kek, &thrift);
        Ok(opb64_encode(&wrapped))
    }

    fn unsecure(&self, encoded: &str) -> Result<SecureScript> {
        let wrapped = opb64_decode(encoded)?;
        let thrift = aes_unwrap(&self.kek, &wrapped).ok_or_else(|| {
            Error::usage("UNSECURE", "encountered undecipherable secure-script data.")
        })?;
        let payload = deserialize_secure_script(&thrift)?;
        let script_bytes = if payload.compressed {
            ungzip_bytes(&payload.script).map_err(|source| {
                Error::with_cause(
                    "UNSECURE encountered an error while decompressing the secure script.",
                    Error::from(IoFailure::from(source)),
                )
            })?
        } else {
            payload.script
        };
        let script = String::from_utf8_lossy(&script_bytes).into_owned();
        Ok(SecureScript {
            key: payload.key,
            script,
        })
    }
}
