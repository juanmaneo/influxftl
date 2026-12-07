// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Host-provided stack configuration for the CLI and HTTP execution endpoint.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use warpscript::stack::{CAPABILITIES_PREFIX, Stack, TokenResolver};

/// JSON object of initial capability names and their string values.
pub const CAPABILITIES_VARIABLE: &str = "INFLUXFTL_CAPABILITIES";
/// JSON object of arbitrary WarpScript configuration properties and string values.
pub const CONFIG_VARIABLE: &str = "INFLUXFTL_CONFIG";
/// JSON object mapping literal tokens to their `.cap:` token attributes.
pub const CAPADD_TOKENS_VARIABLE: &str = "INFLUXFTL_CAPADD_TOKENS";
/// `warp.aes.metasets` value, in Warp 10's `hex:` or `base64:` key format.
pub const METASETS_KEY_VARIABLE: &str = "INFLUXFTL_METASETS_KEY";

/// A host stack configuration setting could not be read or validated.
#[derive(Debug, thiserror::Error)]
pub enum HostConfigError {
    /// A setting contained bytes that are not valid UTF-8.
    #[error("{name} is not UTF-8")]
    NonUtf8Setting {
        /// Name of the environment setting that was not UTF-8.
        name: &'static str,
    },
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
}

/// Stack settings supplied by the process host.
///
/// Capabilities and configuration values are copied to every new script stack. The token map is
/// an exact-match allowlist used by `CAPADD`; it does not validate or decode tokens.
#[derive(Clone, Default)]
pub struct HostConfig {
    capabilities: IndexMap<String, String>,
    properties: IndexMap<String, String>,
    token_attributes: Arc<BTreeMap<String, IndexMap<String, String>>>,
}

impl fmt::Debug for HostConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostConfig")
            .field("capabilities_count", &self.capabilities.len())
            .field("properties_count", &self.properties.len())
            .field("configured_tokens_count", &self.token_attributes.len())
            .finish()
    }
}

impl HostConfig {
    /// Read stack configuration from an environment-style lookup.
    ///
    /// The JSON variables must be objects whose values are strings. The dedicated metaset-key
    /// variable overrides `warp.aes.metasets` in [`CONFIG_VARIABLE`].
    ///
    /// # Errors
    ///
    /// A non-UTF-8 variable, malformed JSON, or a token entry with an empty token or an
    /// attribute that is not a `.cap:` name with a non-empty capability name.
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<OsString>) -> Result<Self, HostConfigError> {
        let capabilities = string_map(lookup, CAPABILITIES_VARIABLE)?;
        let mut properties = string_map(lookup, CONFIG_VARIABLE)?;
        let metasets_key = text_setting(lookup, METASETS_KEY_VARIABLE)?;
        if let Some(metasets_key_value) = metasets_key {
            properties.insert("warp.aes.metasets".to_owned(), metasets_key_value);
        }
        let token_attributes = token_map(lookup)?;
        Ok(Self {
            capabilities,
            properties,
            token_attributes: Arc::new(token_attributes),
        })
    }

    /// Install these settings on a new interpreter stack.
    pub(crate) fn install(&self, stack: &mut Stack) {
        stack.set_config(self.properties.clone());
        stack.capabilities_mut().extend(self.capabilities.clone());
        stack.set_token_resolver(Some(Rc::new(ConfiguredTokenResolver {
            token_attributes: Arc::clone(&self.token_attributes),
        })));
    }
}

struct ConfiguredTokenResolver {
    token_attributes: Arc<BTreeMap<String, IndexMap<String, String>>>,
}

impl TokenResolver for ConfiguredTokenResolver {
    fn token_attributes(&self, token: &str) -> Option<IndexMap<String, String>> {
        self.token_attributes.get(token).cloned()
    }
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
