// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Capability precedence through the host execution API.

use std::error::Error;
use std::ffi::OsString;

use influxftl::HostConfig;
use influxftl::exec::{execute_with_config, execute_with_config_and_capability_tokens};
use influxftl::host::{CAPABILITIES_VARIABLE, CAPADD_TOKENS_VARIABLE};

fn config() -> Result<HostConfig, Box<dyn Error>> {
    Ok(HostConfig::from_lookup(&|name| match name {
        CAPABILITIES_VARIABLE => Some(OsString::from(r#"{"shared":"default","host":"only"}"#)),
        CAPADD_TOKENS_VARIABLE => Some(OsString::from(
            r#"{"first":{".cap:shared":"first",".cap:token":"yes"},"second":{".cap:shared":"second"},"empty":{}}"#,
        )),
        _ => None,
    })?)
}

#[test]
fn request_tokens_and_capadd_share_grant_precedence() -> Result<(), Box<dyn Error>> {
    let host = config()?;
    let execution = execute_with_config_and_capability_tokens(
        "'shared' CAPGET 'second' CAPADD 'shared' CAPGET 'shared' CAPDEL 'shared' CAPGET 'second' CAPADD 'shared' CAPGET NULL CAPDEL 'shared' CAPGET 'token' CAPCHECK",
        None,
        &host,
        &["first", "second"],
    )?;
    assert_eq!(
        execution.json,
        r#"[false,"default","second","default","first","first"]"#
    );

    let scripted = execute_with_config("'first' CAPADD 'shared' CAPGET", None, &host)?;
    assert_eq!(scripted.json, r#"["first"]"#);
    Ok(())
}

#[test]
fn request_tokens_control_capget_list_presence() -> Result<(), Box<dyn Error>> {
    let host = config()?;
    let script = "[ 'missing' 'shared' 1 ] CAPGET";
    let no_tokens = execute_with_config_and_capability_tokens(script, None, &host, &[])?;
    assert_eq!(no_tokens.json, r#"[{"shared":"default"}]"#);
    let empty_token = execute_with_config_and_capability_tokens(script, None, &host, &["empty"])?;
    assert_eq!(empty_token.json, no_tokens.json);
    let granted = execute_with_config_and_capability_tokens(script, None, &host, &["first"])?;
    assert_eq!(granted.json, r#"[{"missing":null,"shared":"first"}]"#);
    let cleared = execute_with_config_and_capability_tokens(
        "NULL CAPDEL [ 'missing' 'shared' ] CAPGET",
        None,
        &host,
        &["first"],
    )?;
    assert_eq!(cleared.json, r#"[{"missing":null,"shared":"default"}]"#);
    Ok(())
}

#[test]
fn an_invalid_request_token_fails_before_script_execution() -> Result<(), Box<dyn Error>> {
    let host = config()?;
    let error = execute_with_config_and_capability_tokens("1", None, &host, &["unknown"])
        .expect_err("an unknown request token must be rejected");
    assert!(error.message.contains("invalid token."));
    assert_eq!(error.ops, 0);
    Ok(())
}
