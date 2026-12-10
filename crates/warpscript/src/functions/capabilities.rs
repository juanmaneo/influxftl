// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Capability functions of WarpLib: `CAPGET`, `CAPCHECK`, `CAPDEL`, `CAPADD` and
//! `CAPEXPORT` (`io.warp10.warp.sdk.Capabilities`).
//!
//! Capabilities are `STRING` → `STRING` attributes granted by the token a script runs with;
//! functions such as `ARGON2` or `MAXOPS` consult them to allow more than the defaults. The
//! host installs defaults with [`Stack::install_default_capabilities`]; per-stack token grants
//! take precedence over defaults without overriding earlier grants.

use super::Entry;
use super::args::fail;
use crate::error::Result;
use crate::error::platform::PlatformError;
use crate::functions::stringformat::{hash_code, java_value_order};
use crate::hash_order_map::HashOrderMap;
use crate::stack::{CAPABILITIES_PREFIX, Stack};
use crate::value::Value;

/// The functions of this module.
pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("CAPGET", Entry::Stack(capget)),
    ("CAPCHECK", Entry::Stack(capcheck)),
    ("CAPDEL", Entry::Stack(capdel)),
    ("CAPADD", Entry::Stack(capadd)),
    ("CAPEXPORT", Entry::Stack(capexport)),
];

/// `CAPGET`: the value of a capability (`NULL` when it is not granted), or a map of the
/// requested capabilities for a `LIST` of names (every capability for `NULL` or an empty
/// list).
fn capget(stack: &mut Stack) -> Result<()> {
    let value = match stack.pop()? {
        Value::String(name) => stack.capability(&name).map_or(Value::Null, Value::from),
        Value::List(names) => capabilities_map(stack, &names.borrow()),
        Value::Null => capabilities_map(stack, &[]),
        _ => {
            return Err(fail(
                "CAPGET",
                "expects a capability name (STRING) or a LIST thereof.",
            ));
        }
    };
    stack.push(value);
    Ok(())
}

/// List requests preserve requested-name order; the all-capabilities form begins with the
/// per-stack hash map's iteration order, followed by remaining defaults in configuration order.
fn capabilities_map(stack: &Stack, names: &[Value]) -> Value {
    let mut result = indexmap::IndexMap::new();
    if names.is_empty() {
        let mut granted = HashOrderMap::new().with_order(java_value_order);
        for (name, value) in stack.capabilities().iter() {
            let key = Value::from(name.as_str());
            granted.put(hash_code(&key), key, Value::from(value.as_str()));
        }
        result.extend(
            granted
                .into_entries()
                .into_iter()
                .map(|(_, key, value)| (key, value)),
        );
        for (name, value) in stack.default_capabilities() {
            result
                .entry(Value::from(name.as_str()))
                .or_insert_with(|| Value::from(value.as_str()));
        }
    } else {
        for name in names {
            if let Value::String(name) = name {
                if let Some(value) = stack.capability(name) {
                    result.insert(Value::String(name.clone()), Value::from(value));
                } else if stack.capabilities().is_present() {
                    result.insert(Value::String(name.clone()), Value::Null);
                }
            }
        }
    }
    Value::map(result)
}

/// `CAPCHECK`: whether a capability is granted.
fn capcheck(stack: &mut Stack) -> Result<()> {
    let Value::String(name) = stack.pop()? else {
        return Err(fail("CAPCHECK", "expects a STRING capability name."));
    };
    let granted = stack.capability(&name).is_some();
    stack.push(Value::Boolean(granted));
    Ok(())
}

/// `CAPDEL`: revoke per-stack grants for a capability, a `LIST`, or all of them for `NULL`.
fn capdel(stack: &mut Stack) -> Result<()> {
    match stack.pop()? {
        Value::String(name) => stack.revoke_capability(&name),
        Value::List(names) => {
            for name in names.borrow().iter() {
                if let Value::String(name) = name {
                    stack.revoke_capability(name);
                }
            }
        }
        Value::Null => stack.revoke_non_default_capabilities(),
        _ => {
            return Err(fail(
                "CAPDEL",
                "expects a capability name (STRING), a LIST thereof or NULL.",
            ));
        }
    }
    Ok(())
}

/// `CAPADD`: grant the capabilities carried by a token (its `.cap:` attributes), without
/// overriding those already granted.
fn capadd(stack: &mut Stack) -> Result<()> {
    let Value::String(token) = stack.pop()? else {
        return Err(fail("CAPADD", "expects a TOKEN."));
    };
    let attributes = stack
        .token_resolver()
        .and_then(|resolver| resolver.token_attributes(&token))
        .ok_or(PlatformError::InvalidCapabilityToken)?;
    for (key, value) in attributes {
        if let Some(name) = key.strip_prefix(CAPABILITIES_PREFIX) {
            stack
                .capabilities_mut()
                .entry(name.to_owned())
                .or_insert(value);
        }
    }
    Ok(())
}

/// `CAPEXPORT`: within a `GUARD`ed macro, mark a capability (or a `LIST` of them, or `NULL`)
/// as exported to the caller.
fn capexport(stack: &mut Stack) -> Result<()> {
    const NAME: &str = "CAPEXPORT";
    const MESSAGE: &str = "expects NULL, a capability name (STRING) or a LIST thereof.";
    let top = stack.pop()?;
    let Some(exported) = stack.exported_capabilities_mut() else {
        return Err(fail(NAME, "can only be called from a GUARDed macro."));
    };
    let mut add = |name: Option<String>| {
        if !exported.contains(&name) {
            exported.push(name);
        }
    };
    match top {
        Value::String(name) => add(Some(name.to_string())),
        Value::Null => add(None),
        Value::List(names) => {
            for name in names.borrow().iter() {
                match name {
                    Value::String(name) => add(Some(name.to_string())),
                    Value::Null => add(None),
                    _ => return Err(fail(NAME, MESSAGE)),
                }
            }
        }
        _ => return Err(fail(NAME, MESSAGE)),
    }
    Ok(())
}
