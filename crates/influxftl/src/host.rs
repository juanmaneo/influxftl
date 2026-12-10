// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Host-provided stack configuration for the CLI and HTTP execution endpoint.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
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
}

/// Stack settings supplied by the process host.
///
/// Capabilities and configuration values are copied to every new script stack. The token map is
/// an exact-match allowlist used by `CAPADD`; it does not validate or decode tokens. The
/// optional HTTP bearer credential is for endpoint authentication only and is never installed
/// as a script capability. When `warp.aes.scripts` or its legacy alias is configured, its
/// validated codec is shared by the stacks.
#[derive(Clone, Default)]
pub struct HostConfig {
    capabilities: IndexMap<String, String>,
    properties: IndexMap<String, String>,
    secure_codec: Option<Arc<WarpSecureCodec>>,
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
    /// # Errors
    ///
    /// A non-UTF-8 variable, malformed JSON, malformed secure-script AES key, invalid HTTP bearer
    /// credential, or a token entry with an empty token or an attribute that is not a `.cap:` name
    /// with a non-empty capability name.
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
        stack.set_token_resolver(Some(Rc::new(ConfiguredTokenResolver {
            token_attributes: Arc::clone(&self.token_attributes),
        })));
    }
}

struct ConfiguredTokenResolver {
    token_attributes: Arc<BTreeMap<String, IndexMap<String, String>>>,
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
        self.token_attributes.get(token).cloned()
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
