// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Running a script and reporting the stack it leaves, like the `/api/v0/exec` endpoint of
//! Warp 10 does.

use std::sync::Arc;

use indexmap::IndexMap;
use warpscript::datastore::Datastore;
use warpscript::datastore_auth::AuthorizationError;
use warpscript::error::platform::PlatformError;
use warpscript::functions::json::{JsonError, JsonOptions, to_json};
use warpscript::stack::CAPABILITIES_PREFIX;
use warpscript::{Error, Stack, Value};

use crate::HostConfig;

/// A script that ran.
#[derive(Debug, PartialEq, Eq)]
pub struct Execution {
    /// The stack, top first, as a JSON array.
    pub json: String,
    /// The number of operations the script took.
    pub ops: u64,
    /// The number of datapoints returned by datastore fetches.
    pub fetched: u64,
    /// The response headers set by the script, when `HEADER` was used.
    pub response_headers: Option<Vec<(String, String)>>,
}

/// A script that failed.
#[derive(Debug, PartialEq, thiserror::Error)]
#[error("{}", self.report())]
pub struct ScriptError {
    /// The typed interpreter failure, when one caused this error. Host-only validation and
    /// serialization failures may have no interpreter cause. HTTP rendering uses `message`,
    /// not this cause chain, to avoid disclosing token decoding details.
    #[source]
    pub cause: Option<Box<Error>>,
    /// The line of the script that failed, when known.
    pub line: Option<usize>,
    /// A safe authorization message, or interpreter context (`Exception at '…' in section […] (…)`).
    pub message: String,
    /// The number of operations completed before the failure.
    pub ops: u64,
    /// The number of datapoints returned by datastore fetches before the failure.
    pub fetched: u64,
    /// The response headers set by the script before the failure, when `HEADER` was used.
    pub response_headers: Option<Vec<(String, String)>>,
}

/// A script-valued symbol definition from the `/api/v0/exec` path.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PathParameter {
    pub(crate) symbol: String,
    pub(crate) script: String,
}

/// Whether the execution JSON includes symbols selected by `EXPORT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExportBehavior {
    Omit,
    Append,
}

/// Request-specific behavior for running a script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExecutionOptions {
    pub(crate) export_behavior: ExportBehavior,
    pub(crate) line_tracking: bool,
    pub(crate) line_numbers_header: bool,
}

impl ScriptError {
    fn report(&self) -> String {
        match self.line {
            Some(line) => format!("Line #{line}: {}", self.message),
            None => self.message.clone(),
        }
    }

    /// The line, message and execution metrics of a failure of the interpreter.
    fn of(err: &Error, stack: &Stack) -> ScriptError {
        let (line, failure) = match err {
            Error::Line { line, source } => (Some(*line), source.as_ref()),
            other => (None, other),
        };
        let mut current: &(dyn std::error::Error + 'static) = err;
        let message = loop {
            if let Some(authorization) = current.downcast_ref::<AuthorizationError>() {
                // Interpreter context can contain token literals even when the cause is redacted.
                break authorization.to_string();
            }
            match current.source() {
                Some(source) => current = source,
                None => break failure.to_string(),
            }
        };
        ScriptError {
            cause: Some(Box::new(err.clone())),
            line,
            message,
            ops: stack.ops(),
            fetched: stack.fetched_points(),
            response_headers: script_response_headers(stack),
        }
    }
}

/// Run a script on a new stack with the default limits of Warp 10, connected to a datastore.
///
/// # Errors
///
/// The failure of the script, with the line it happened on, or a stack that cannot be written
/// as JSON.
pub fn execute(
    script: &str,
    datastore: Option<Arc<dyn Datastore>>,
) -> Result<Execution, ScriptError> {
    execute_with_config(script, datastore, &HostConfig::default())
}

/// Run a script with the stack settings supplied by the host.
///
/// # Errors
///
/// The failure of the script, with the line it happened on, or a stack that cannot be written
/// as JSON.
pub fn execute_with_config(
    script: &str,
    datastore: Option<Arc<dyn Datastore>>,
    host_config: &HostConfig,
) -> Result<Execution, ScriptError> {
    execute_with_config_and_capability_tokens(script, datastore, host_config, &[])
}

/// Run a script with the host settings and request capability tokens supplied by the caller.
///
/// Each token is resolved by the host's configured token resolver. Its `.cap:` attributes are
/// added without overriding earlier per-stack grants, as with `CAPADD`. They take precedence
/// over host defaults.
///
/// # Errors
///
/// The failure of a capability token, the script, or writing its stack as JSON.
pub fn execute_with_config_and_capability_tokens(
    script: &str,
    datastore: Option<Arc<dyn Datastore>>,
    host_config: &HostConfig,
    capability_tokens: &[&str],
) -> Result<Execution, ScriptError> {
    execute_with_request_context(
        script,
        datastore,
        host_config,
        capability_tokens,
        IndexMap::new(),
        &[],
        ExecutionOptions {
            export_behavior: ExportBehavior::Omit,
            line_tracking: false,
            line_numbers_header: false,
        },
    )
}

/// Run a script with request-scoped capabilities and symbols installed before execution.
///
/// # Errors
///
/// A capability token, an initial symbol, the script, or its JSON result is invalid.
pub(crate) fn execute_with_request_context(
    script: &str,
    datastore: Option<Arc<dyn Datastore>>,
    host_config: &HostConfig,
    capability_tokens: &[&str],
    initial_symbols: IndexMap<String, Value>,
    path_parameters: &[PathParameter],
    options: ExecutionOptions,
) -> Result<Execution, ScriptError> {
    let mut stack = Stack::new();
    host_config.install(&mut stack);
    stack.set_datastore(datastore);
    if let Err(err) = add_capability_tokens(&mut stack, capability_tokens) {
        return Err(ScriptError::of(&err, &stack));
    }
    for (symbol, value) in initial_symbols {
        if let Err(err) = stack.store(&symbol, value) {
            return Err(ScriptError::of(&err, &stack));
        }
    }
    for parameter in path_parameters {
        let initial_depth = stack.depth();
        if let Err(err) = stack.exec_checked(&parameter.script) {
            return Err(ScriptError::of(&err, &stack));
        }
        if stack.depth() != initial_depth + 1 {
            return Err(ScriptError {
                cause: None,
                line: None,
                message: "Each symbol definition must output one element.".to_owned(),
                ops: stack.ops(),
                fetched: stack.fetched_points(),
                response_headers: script_response_headers(&stack),
            });
        }
        let value = match stack.pop() {
            Ok(value) => value,
            Err(err) => return Err(ScriptError::of(&err, &stack)),
        };
        if let Err(err) = stack.store(&parameter.symbol, value) {
            return Err(ScriptError::of(&err, &stack));
        }
    }
    if options.line_numbers_header {
        stack.set_attribute(
            warpscript::functions::runtime::ATTRIBUTE_LINENO,
            Some(Value::Boolean(true)),
        );
    }
    let execution = if options.line_tracking {
        stack.exec_checked_with_line_tracking(script)
    } else {
        stack.exec_checked(script)
    };
    execution.map_err(|err| ScriptError::of(&err, &stack))?;
    // The stack, top first.
    let mut levels: Vec<Value> = stack.elements().iter().rev().cloned().collect();
    if options.export_behavior == ExportBehavior::Append
        && let Some(exported_symbols) = exported_symbols(&stack)
    {
        levels.insert(0, exported_symbols);
    }
    let options = JsonOptions {
        max_size: stack.limits.max_json,
        ..JsonOptions::default()
    };
    let ops = stack.ops();
    let fetched = stack.fetched_points();
    let response_headers = script_response_headers(&stack);
    let json = to_json(&Value::list(levels), options).map_err(|err| ScriptError {
        cause: None,
        line: None,
        message: match err {
            JsonError::TooBig => "Resulting JSON is too big.".to_owned(),
            JsonError::TooDeep => {
                "The stack is too deep to be written as JSON, or it references itself.".to_owned()
            }
        },
        ops,
        fetched,
        response_headers: response_headers.clone(),
    })?;
    Ok(Execution {
        json,
        ops,
        fetched,
        response_headers,
    })
}

/// The response headers selected by `HEADER`, if any.
fn script_response_headers(stack: &Stack) -> Option<Vec<(String, String)>> {
    let Some(Value::Map(header_map)) =
        stack.attribute(warpscript::functions::runtime::ATTRIBUTE_HEADERS)
    else {
        return None;
    };
    let entries = header_map.borrow();
    Some(
        entries
            .iter()
            .filter_map(|(name, value)| match (name, value) {
                (Value::String(name), Value::String(value)) => {
                    Some((name.as_ref().to_owned(), value.as_ref().to_owned()))
                }
                _ => None,
            })
            .collect(),
    )
}

/// The map of symbols selected by `EXPORT`, if any.
fn exported_symbols(stack: &Stack) -> Option<Value> {
    let Some(Value::Set(exported)) =
        stack.attribute(warpscript::functions::runtime::ATTRIBUTE_EXPORTED_SYMBOLS)
    else {
        return None;
    };
    let exported = exported.borrow();
    if exported.is_empty() {
        return None;
    }
    let mut symbols = IndexMap::new();
    if exported.contains(&Value::Null) {
        for (symbol, value) in stack.symbols() {
            symbols.insert(Value::from(symbol.as_str()), value.clone());
        }
    } else {
        for exported_symbol in exported.iter() {
            if let Value::String(name) = exported_symbol {
                let value = match stack.symbols().get(name.as_ref()) {
                    Some(value) => value.clone(),
                    None => Value::Null,
                };
                symbols.insert(exported_symbol.clone(), value);
            }
        }
    }
    Some(Value::map(symbols))
}

/// Grant capabilities carried by tokens resolved by the host.
fn add_capability_tokens(stack: &mut Stack, tokens: &[&str]) -> Result<(), Error> {
    for token in tokens {
        let attributes = stack
            .token_resolver()
            .and_then(|resolver| resolver.token_attributes(token))
            .ok_or(PlatformError::InvalidCapabilityToken)?;
        for (attribute, value) in attributes {
            if let Some(name) = attribute.strip_prefix(CAPABILITIES_PREFIX) {
                stack
                    .capabilities_mut()
                    .entry(name.to_owned())
                    .or_insert(value);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "exec_tests.rs"]
mod exec_tests;
