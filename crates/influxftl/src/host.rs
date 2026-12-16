// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Host-provided stack configuration for the CLI and HTTP execution endpoint.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use warpscript::encoding::hex_decode;
use warpscript::processing::codec::base64_payload;
use warpscript::quasar::{QuasarCodec, QuasarError, TokenRevocationList, TrlError};
use warpscript::secure_script::{
    AES_SCRIPTS_PROPERTY, AES_SECURE_SCRIPTS_PROPERTY, SecureScriptKeyError, WarpSecureCodec,
};
use warpscript::stack::{CAPABILITIES_PREFIX, SecureCodec, Stack, TokenResolver};

/// JSON object of initial capability names and their string values.
pub const CAPABILITIES_VARIABLE: &str = "INFLUXFTL_CAPABILITIES";
/// JSON object of arbitrary WarpScript configuration properties and string values.
pub const CONFIG_VARIABLE: &str = "INFLUXFTL_CONFIG";
/// JSON object mapping literal tokens to their `.cap:` token attributes.
pub const CAPADD_TOKENS_VARIABLE: &str = "INFLUXFTL_CAPADD_TOKENS";
/// Bearer credential required by the HTTP execution endpoint and non-loopback listeners.
pub const HTTP_BEARER_TOKEN_VARIABLE: &str = "INFLUXFTL_HTTP_BEARER_TOKEN";
/// `warp.aes.metasets` value, in Warp 10's `hex:` or `base64:` key format.
pub const METASETS_KEY_VARIABLE: &str = "INFLUXFTL_METASETS_KEY";

// Warp 10 3.5.0 Configuration, WarpDist.extractKeys and QuasarConfiguration.
const HASH_TOKEN_PROPERTY: &str = "warp.hash.token";
const AES_TOKEN_PROPERTY: &str = "warp.aes.token";
const HASH_APP_PROPERTY: &str = "warp.hash.app";
const TRL_DIRECTORY_PROPERTY: &str = "warp.trl.dir";
const TRL_SCAN_PERIOD_PROPERTY: &str = "warp.trl.scan.period";
const TRL_STARTUP_DELAY_PROPERTY: &str = "warp.trl.startup.delay";
const UNSUPPORTED_TOKEN_ATTRIBUTE_PROPERTIES: [&str; 3] = [
    "warp.token.banned.attributes",
    "warp.token.read.attributes.default",
    "warp.token.write.attributes.default",
];

/// A host stack configuration setting could not be read or validated.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HostConfigError {
    /// A setting contained bytes that are not valid UTF-8.
    #[error("{name} is not UTF-8")]
    NonUtf8Setting {
        /// Name of the environment setting that was not UTF-8.
        name: &'static str,
    },
    /// The HTTP bearer credential is empty or is not an RFC 6750 bearer token.
    #[error("INFLUXFTL_HTTP_BEARER_TOKEN must be a non-empty bearer token")]
    InvalidHttpBearerToken,
    /// A configuration JSON value was malformed or had values of the wrong type.
    #[error("{name} must be a JSON object of string values")]
    InvalidStringMap {
        /// Name of the JSON setting that could not be parsed as a string map.
        name: &'static str,
        /// The underlying JSON parsing error.
        #[source]
        source: serde_json::Error,
    },
    /// The token configuration was malformed or had values of the wrong shape.
    #[error("INFLUXFTL_CAPADD_TOKENS must map literal tokens to attribute objects")]
    InvalidTokenMap(
        /// The underlying JSON parsing error.
        #[source]
        serde_json::Error,
    ),
    /// An empty token cannot be used as an exact-match allowlist key.
    #[error("INFLUXFTL_CAPADD_TOKENS contains an empty token")]
    EmptyToken,
    /// A token attribute was not a `.cap:` name with a non-empty capability name.
    #[error(
        "INFLUXFTL_CAPADD_TOKENS attributes must have a non-empty .cap: name (got {attribute:?})"
    )]
    InvalidTokenAttribute {
        /// The token attribute that did not have the required form.
        attribute: String,
    },
    /// The secure-script AES key is malformed or has an unsupported length.
    #[error("warp.aes.scripts or legacy warp.aes.securescripts is invalid: {0}")]
    InvalidSecureScriptKey(#[source] SecureScriptKeyError),
    /// A selected token attribute policy cannot be enforced by this host.
    #[error("{property} is unsupported: token attribute policy configuration is not implemented")]
    UnsupportedTokenAttributeSetting {
        /// The unsupported token attribute policy property, without its value.
        property: &'static str,
    },
    /// Selecting Quasar requires all three keys; mandatory TRL loading also needs a directory.
    #[error("Quasar configuration requires {property}")]
    MissingQuasarProperty {
        /// The required property that was not supplied.
        property: &'static str,
    },
    /// A selected Quasar key did not use a supported encoding.
    #[error("{property} must use hex: or base64: key data, not a data URI")]
    UnsupportedQuasarKeyEncoding {
        /// The property containing the invalid key.
        property: &'static str,
    },
    /// A selected Quasar key could not be decoded.
    #[error("{property} is not a valid hex: or base64: key")]
    InvalidQuasarKeyEncoding {
        /// The property containing the invalid key.
        property: &'static str,
        /// The underlying encoding error, without key material.
        #[source]
        source: warpscript::Error,
    },
    /// A selected SipHash key was not exactly 16 bytes.
    #[error("{property} must contain exactly 16 bytes")]
    InvalidQuasarHashKeyLength {
        /// The property containing the invalid key.
        property: &'static str,
        /// The failed conversion to a fixed-size SipHash key.
        #[source]
        source: std::array::TryFromSliceError,
    },
    /// The token AES key was not 16, 24 or 32 bytes.
    #[error("warp.aes.token is invalid")]
    InvalidQuasarAesKey(#[source] QuasarError),
    /// A requested TRL scheduling mode is not implemented by this snapshot-only host.
    #[error(
        "{property} is unsupported: TRLs load once at startup; only startup delay 0 is supported"
    )]
    UnsupportedTrlSetting {
        /// The unsupported scheduling property.
        property: &'static str,
    },
    /// A configured TRL directory did not yield a complete, valid snapshot.
    #[error("cannot load warp.trl.dir snapshot")]
    InvalidQuasarTrl(#[source] TrlError),
}

/// Stack settings supplied by the process host.
///
/// Capabilities and configuration values are copied to every new script stack. `CAPADD` and
/// request capability tokens first consult the explicit legacy map, then validate Quasar read
/// or write tokens when configured. An explicit map entry bypasses Quasar validation, including
/// expiry and revocation for capabilities only. Quasar-configured stacks separately enforce
/// datastore principals; legacy entries never authorize data access. The optional HTTP bearer credential
/// authenticates the endpoint only. Configured codecs and the startup TRL snapshot are shared
/// by stacks; constructing a new configuration is required to reload keys or revocations.
#[derive(Clone, Default)]
pub struct HostConfig {
    capabilities: IndexMap<String, String>,
    properties: IndexMap<String, String>,
    secure_codec: Option<Arc<WarpSecureCodec>>,
    quasar: Option<Arc<QuasarTokenValidator>>,
    token_attributes: Arc<BTreeMap<String, IndexMap<String, String>>>,
    http_bearer_token: Option<String>,
}

impl fmt::Debug for HostConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostConfig")
            .field("capabilities_count", &self.capabilities.len())
            .field("properties_count", &self.properties.len())
            .field(
                "secure_script_codec_configured",
                &self.secure_codec.is_some(),
            )
            .field("quasar_configured", &self.quasar.is_some())
            .field("configured_tokens_count", &self.token_attributes.len())
            .field(
                "http_bearer_auth_configured",
                &self.http_bearer_token.is_some(),
            )
            .finish()
    }
}

impl HostConfig {
    /// Read stack configuration from an environment-style lookup.
    ///
    /// The JSON variables must be objects whose values are strings. The dedicated metaset-key
    /// variable overrides `warp.aes.metasets` in [`CONFIG_VARIABLE`]. When
    /// `warp.aes.scripts` is present in [`CONFIG_VARIABLE`], its `hex:` or `base64:` AES key is
    /// validated and a secure-script codec is installed on each stack. The legacy
    /// `warp.aes.securescripts` alias is used only when `warp.aes.scripts` is absent; an invalid
    /// canonical value is rejected rather than falling back to the alias.
    ///
    /// Any Quasar key or TRL property selects Quasar validation and requires `warp.hash.token`,
    /// `warp.aes.token` and `warp.hash.app`. Keys accept `hex:` or `base64:` encoding. A configured
    /// `warp.trl.dir` is loaded synchronously once, without a fail-open grace period. Explicit
    /// `warp.trl.scan.period` is unsupported; `warp.trl.startup.delay` accepts only `0`, which
    /// requires a TRL directory. No TRL properties means integrity and expiry checks only.
    /// `warp.token.banned.attributes`, `warp.token.read.attributes.default` and
    /// `warp.token.write.attributes.default` are unsupported and rejected whenever present,
    /// even with empty values or without Quasar keys.
    ///
    /// # Errors
    ///
    /// A non-UTF-8 variable, malformed JSON, malformed secure-script AES key, invalid HTTP bearer
    /// credential, or a token entry with an empty token or an attribute that is not a `.cap:` name
    /// with a non-empty capability name. Also rejects missing or invalid selected Quasar keys,
    /// unsupported token attribute policies or TRL settings and any failure to load a configured
    /// TRL snapshot.
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<OsString>) -> Result<Self, HostConfigError> {
        let capabilities = string_map(lookup, CAPABILITIES_VARIABLE)?;
        let mut properties = string_map(lookup, CONFIG_VARIABLE)?;
        let metasets_key = text_setting(lookup, METASETS_KEY_VARIABLE)?;
        if let Some(metasets_key_value) = metasets_key {
            properties.insert("warp.aes.metasets".to_owned(), metasets_key_value);
        }
        let secure_codec = match properties
            .get(AES_SCRIPTS_PROPERTY)
            .or_else(|| properties.get(AES_SECURE_SCRIPTS_PROPERTY))
        {
            Some(configured_key) => {
                let codec = WarpSecureCodec::from_config_value(configured_key)
                    .map_err(HostConfigError::InvalidSecureScriptKey)?;
                Some(Arc::new(codec))
            }
            None => None,
        };
        let quasar = QuasarTokenValidator::from_properties(&properties)?.map(Arc::new);
        let token_attributes = token_map(lookup)?;
        let http_bearer_token = text_setting(lookup, HTTP_BEARER_TOKEN_VARIABLE)?;
        if http_bearer_token
            .as_deref()
            .is_some_and(|token| !valid_bearer_token(token))
        {
            return Err(HostConfigError::InvalidHttpBearerToken);
        }
        Ok(Self {
            capabilities,
            properties,
            secure_codec,
            quasar,
            token_attributes: Arc::new(token_attributes),
            http_bearer_token,
        })
    }

    /// The configured HTTP endpoint bearer credential, if any.
    pub(crate) fn http_bearer_token(&self) -> Option<&str> {
        self.http_bearer_token.as_deref()
    }

    /// Install these settings on a new interpreter stack.
    pub(crate) fn install(&self, stack: &mut Stack) {
        stack.set_config(self.properties.clone());
        stack.install_default_capabilities(self.capabilities.clone());
        stack.set_secure_codec(
            self.secure_codec
                .as_ref()
                .map(|codec| Rc::new(SharedSecureCodec(Arc::clone(codec))) as Rc<dyn SecureCodec>),
        );
        stack.set_datastore_token_resolver(self.quasar.as_ref().map(|validator| {
            Rc::new(SharedDatastoreTokenResolver(Arc::clone(validator)))
                as Rc<dyn warpscript::datastore_auth::DatastoreTokenResolver>
        }));
        stack.set_token_resolver(Some(Rc::new(ConfiguredTokenResolver {
            token_attributes: Arc::clone(&self.token_attributes),
            quasar: self.quasar.as_ref().map(Arc::clone),
        })));
    }
}

struct SharedDatastoreTokenResolver(Arc<QuasarTokenValidator>);

impl warpscript::datastore_auth::DatastoreTokenResolver for SharedDatastoreTokenResolver {
    fn expose_owner_producer(&self) -> bool {
        self.0.expose_owner_producer
    }

    fn read_token(&self, token: &str) -> warpscript::Result<warpscript::quasar::ReadToken> {
        self.0
            .codec
            .decode_read_with_trl(token, &self.0.revocations)
            .map_err(|source| {
                warpscript::datastore_auth::AuthorizationError::InvalidToken(source.into()).into()
            })
    }

    fn write_token(&self, token: &str) -> warpscript::Result<warpscript::quasar::WriteToken> {
        self.0
            .codec
            .decode_write_with_trl(token, &self.0.revocations)
            .map_err(|source| {
                warpscript::datastore_auth::AuthorizationError::InvalidToken(source.into()).into()
            })
    }
}

struct ConfiguredTokenResolver {
    token_attributes: Arc<BTreeMap<String, IndexMap<String, String>>>,
    quasar: Option<Arc<QuasarTokenValidator>>,
}

struct QuasarTokenValidator {
    codec: QuasarCodec,
    revocations: TokenRevocationList,
    expose_owner_producer: bool,
}

impl QuasarTokenValidator {
    fn from_properties(
        properties: &IndexMap<String, String>,
    ) -> Result<Option<Self>, HostConfigError> {
        for property in UNSUPPORTED_TOKEN_ATTRIBUTE_PROPERTIES {
            if properties.contains_key(property) {
                return Err(HostConfigError::UnsupportedTokenAttributeSetting { property });
            }
        }
        let selected = [
            HASH_TOKEN_PROPERTY,
            AES_TOKEN_PROPERTY,
            HASH_APP_PROPERTY,
            TRL_DIRECTORY_PROPERTY,
            TRL_SCAN_PERIOD_PROPERTY,
            TRL_STARTUP_DELAY_PROPERTY,
        ]
        .iter()
        .any(|property| properties.contains_key(*property));
        if !selected {
            return Ok(None);
        }
        let token_key = quasar_hash_key(properties, HASH_TOKEN_PROPERTY)?;
        let aes_key = quasar_key(properties, AES_TOKEN_PROPERTY)?;
        let codec =
            QuasarCodec::new(&aes_key, &token_key).map_err(HostConfigError::InvalidQuasarAesKey)?;
        let app_key = quasar_hash_key(properties, HASH_APP_PROPERTY)?;
        if properties.contains_key(TRL_SCAN_PERIOD_PROPERTY) {
            return Err(HostConfigError::UnsupportedTrlSetting {
                property: TRL_SCAN_PERIOD_PROPERTY,
            });
        }
        if let Some(delay) = properties.get(TRL_STARTUP_DELAY_PROPERTY) {
            if delay != "0" {
                return Err(HostConfigError::UnsupportedTrlSetting {
                    property: TRL_STARTUP_DELAY_PROPERTY,
                });
            }
            if !properties.contains_key(TRL_DIRECTORY_PROPERTY) {
                return Err(HostConfigError::MissingQuasarProperty {
                    property: TRL_DIRECTORY_PROPERTY,
                });
            }
        }
        let revocations = match properties.get(TRL_DIRECTORY_PROPERTY) {
            Some(directory) => TokenRevocationList::load_directory(directory, &app_key)
                .map_err(HostConfigError::InvalidQuasarTrl)?,
            None => TokenRevocationList::new(&app_key),
        };
        let expose_owner_producer = properties
            .get("warp10.expose.owner.producer")
            .is_some_and(|value| value == "true");
        Ok(Some(Self {
            codec,
            revocations,
            expose_owner_producer,
        }))
    }
}

fn quasar_key(
    properties: &IndexMap<String, String>,
    property: &'static str,
) -> Result<Vec<u8>, HostConfigError> {
    let value = properties
        .get(property)
        .ok_or(HostConfigError::MissingQuasarProperty { property })?;
    let decoded = if let Some(hex) = value.strip_prefix("hex:") {
        hex_decode(hex)
    } else if let Some(base64) = value
        .strip_prefix("base64:")
        .filter(|text| !text.contains(','))
    {
        // This public decoder also supports data URIs; configuration keys accept raw data only.
        base64_payload(base64)
    } else {
        return Err(HostConfigError::UnsupportedQuasarKeyEncoding { property });
    };
    decoded.map_err(|source| HostConfigError::InvalidQuasarKeyEncoding { property, source })
}

fn quasar_hash_key(
    properties: &IndexMap<String, String>,
    property: &'static str,
) -> Result<[u8; 16], HostConfigError> {
    let bytes = quasar_key(properties, property)?;
    bytes
        .as_slice()
        .try_into()
        .map_err(|source| HostConfigError::InvalidQuasarHashKeyLength { property, source })
}

struct SharedSecureCodec(Arc<WarpSecureCodec>);

impl SecureCodec for SharedSecureCodec {
    fn secure(&self, key: &str, script: &str) -> warpscript::Result<String> {
        self.0.secure(key, script)
    }

    fn unsecure(&self, encoded: &str) -> warpscript::Result<warpscript::stack::SecureScript> {
        self.0.unsecure(encoded)
    }
}

impl TokenResolver for ConfiguredTokenResolver {
    fn token_attributes(&self, token: &str) -> Option<IndexMap<String, String>> {
        if let Some(attributes) = self.token_attributes.get(token) {
            return Some(attributes.clone());
        }
        let validator = self.quasar.as_ref()?;
        let attributes = match validator
            .codec
            .decode_read_with_trl(token, &validator.revocations)
        {
            Ok(read) => read.attributes,
            Err(_read_rejection) => match validator
                .codec
                .decode_write_with_trl(token, &validator.revocations)
            {
                Ok(write) => write.attributes,
                // TokenResolver is the denial boundary: both typed failures deliberately become
                // one generic invalid-token response, as in Warp 10 Capabilities.add.
                Err(_write_rejection) => return None,
            },
        };
        Some(attributes.unwrap_or_else(IndexMap::new))
    }
}

pub(crate) fn valid_bearer_token(token: &str) -> bool {
    let mut saw_token_character = false;
    let mut saw_padding = false;
    for byte in token.bytes() {
        if byte == b'=' {
            if !saw_token_character {
                return false;
            }
            saw_padding = true;
            continue;
        }
        if saw_padding
            || !(byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/'))
        {
            return false;
        }
        saw_token_character = true;
    }
    saw_token_character
}

fn text_setting(
    lookup: &dyn Fn(&str) -> Option<OsString>,
    name: &'static str,
) -> Result<Option<String>, HostConfigError> {
    lookup(name)
        .map(|setting| {
            setting
                .into_string()
                .map_err(|_| HostConfigError::NonUtf8Setting { name })
        })
        .transpose()
}

fn string_map(
    lookup: &dyn Fn(&str) -> Option<OsString>,
    name: &'static str,
) -> Result<IndexMap<String, String>, HostConfigError> {
    let Some(json_text) = text_setting(lookup, name)? else {
        return Ok(IndexMap::new());
    };
    let entries = serde_json::from_str::<BTreeMap<String, String>>(&json_text)
        .map_err(|source| HostConfigError::InvalidStringMap { name, source })?;
    Ok(IndexMap::from_iter(entries))
}

fn token_map(
    lookup: &dyn Fn(&str) -> Option<OsString>,
) -> Result<BTreeMap<String, IndexMap<String, String>>, HostConfigError> {
    let Some(json_text) = text_setting(lookup, CAPADD_TOKENS_VARIABLE)? else {
        return Ok(BTreeMap::new());
    };
    let entries = serde_json::from_str::<BTreeMap<String, BTreeMap<String, String>>>(&json_text)
        .map_err(HostConfigError::InvalidTokenMap)?;
    let mut token_attributes = BTreeMap::new();
    for (token, attributes) in entries {
        if token.is_empty() {
            return Err(HostConfigError::EmptyToken);
        }
        let mut capability_attributes = IndexMap::new();
        for (attribute, value) in attributes {
            match attribute.strip_prefix(CAPABILITIES_PREFIX) {
                Some(name) if !name.is_empty() => {
                    capability_attributes.insert(attribute, value);
                }
                _ => {
                    return Err(HostConfigError::InvalidTokenAttribute { attribute });
                }
            }
        }
        token_attributes.insert(token, capability_attributes);
    }
    Ok(token_attributes)
}
